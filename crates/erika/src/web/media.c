/* Browser demux and subtitle bridge. One instance per player worker. Pixel data is
 * decoded separately by WebCodecs or the optional software decoder. */
#include <emscripten.h>
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/bprint.h>
#include <libavutil/pixdesc.h>
#include <libavutil/common.h>
#include "subtitle_track.h"
#include "subtitle_packets.h"
#include "../ffmpeg/transport.h"
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static AVFormatContext *format, *scan_format;
static AVIOContext *io, *scan_io;
static AVPacket *packet, *scan_packet;
static ErikaTransport *transport;
static int64_t position, scan_position, scan_read_bytes, source_size;
static double origin;
static ASS_Library *library;
static ASS_Renderer *renderer;
static WebSubtitleTrack selected = { .stream = -1 };
static char error_text[256];
static char *info;
static int renderer_width, renderer_height, subtitle_changed;
static double renderer_scale;
static size_t font_bytes;
static char default_family[1024] = "Droid Sans Fallback";
/* Packets from supported subtitle streams, read once by a second demuxer
 * (erika_scan) after the first seek. The player's demuxer reads back only a
 * few seconds before a seek's target, so a cue that began earlier and is
 * still on (a sign, a song's lyrics) is found here instead. Subtitle packets
 * are small, so a whole film's worth fits in memory; a file whose packets
 * outgrow CUE_INDEX_BYTE_LIMIT keeps the read-back as its only backfill. */
static WebCueList cues;
enum { SCAN_IDLE, SCAN_RUNNING, SCAN_COMPLETE, SCAN_UNAVAILABLE };
static int scan_state, backfill_pending;
#define CUE_INDEX_BYTE_LIMIT (64*1024*1024)
#define SCAN_STEP_BYTES (1024*1024)
#define SCAN_STEP_PACKETS 4096

EM_ASYNC_JS(int, source_read, (double offset, int destination, int length), {
    try { return await Module.readSource(offset, destination, length); }
    catch (e) { Module.sourceError = String(e); return -5; }
});
// `opaque` is the reading position of the demuxer the I/O context belongs to.
static int read_packet(void *opaque, uint8_t *buffer, int size) {
    int64_t *at = opaque;
    if (*at >= source_size) return AVERROR_EOF;
    int remaining = (int)((source_size-*at) < size ? source_size-*at : size);
    int count = source_read((double)*at, (int)(uintptr_t)buffer, remaining);
    if (count > 0) {
        *at += count;
        if (at == &scan_position) scan_read_bytes += count;
    }
    return count == 0 ? AVERROR_EOF : count;
}
static int64_t seek_source(void *opaque, int64_t offset, int whence) {
    int64_t *at = opaque;
    if (whence == AVSEEK_SIZE) return source_size;
    whence &= ~AVSEEK_FORCE;
    int64_t next = whence == SEEK_SET ? offset : whence == SEEK_CUR ? *at+offset : whence == SEEK_END ? source_size+offset : -1;
    if (next < 0 || next > source_size) return AVERROR(EINVAL);
    return *at = next;
}
static int fail(int code) { av_strerror(code, error_text, sizeof(error_text)); return code; }
const char *erika_error(void) { return error_text; }
static void quote(AVBPrint *out, const char *text) {
    av_bprint_chars(out, '"', 1);
    for (const unsigned char *p = (const unsigned char *)(text ? text : ""); *p; ++p) {
        if (*p == '"' || *p == '\\') av_bprintf(out, "\\%c", *p);
        else if (*p < 32) av_bprintf(out, "\\u%04x", *p);
        else av_bprint_chars(out, *p, 1);
    }
    av_bprint_chars(out, '"', 1);
}
static const char *metadata(AVDictionary *dict, const char *key) {
    AVDictionaryEntry *entry = av_dict_get(dict, key, NULL, 0);
    return entry ? entry->value : "";
}
static int64_t cue_start(const AVStream *s, const AVPacket *p) {
    const AVRational ms = {1, 1000};
    int64_t pts = p->pts == AV_NOPTS_VALUE ? 0 : p->pts;
    int64_t base = format->start_time == AV_NOPTS_VALUE ? 0 : format->start_time;
    return av_sat_sub64(av_rescale_q(pts, s->time_base, ms), av_rescale_q(base, AV_TIME_BASE_Q, ms));
}
static int64_t cue_duration(const AVStream *s, const AVPacket *p) {
    return av_rescale_q(p->duration, s->time_base, (AVRational){1, 1000});
}
static void scan_close(void) {
    av_packet_free(&scan_packet);
    avformat_close_input(&scan_format);
    if (scan_io) { av_freep(&scan_io->buffer); avio_context_free(&scan_io); }
    scan_position = 0;
    scan_read_bytes = 0;
}
void erika_close(void) {
    scan_close(); web_cues_clear(&cues); scan_state = SCAN_IDLE; backfill_pending = 0;
    web_subtitle_close(&selected);
    if (renderer) ass_renderer_done(renderer);
    if (library) ass_library_done(library);
    renderer = NULL; library = NULL;
    renderer_width = renderer_height = 0; font_bytes = 0;
    av_packet_free(&packet);
    erika_transport_free(transport);
    transport = NULL;
    avformat_close_input(&format);
    if (io) { av_freep(&io->buffer); avio_context_free(&io); }
    av_freep(&info);
}
int erika_open(double size, const char *name) {
    erika_close(); position = 0; source_size = (int64_t)size;
    uint8_t *buffer = av_malloc(65536);
    if (!buffer) return fail(AVERROR(ENOMEM));
    io = avio_alloc_context(buffer, 65536, 0, &position, read_packet, NULL, seek_source);
    if (!io) { av_free(buffer); return fail(AVERROR(ENOMEM)); }
    format = avformat_alloc_context();
    if (!format) return fail(AVERROR(ENOMEM));
    format->pb = io; format->flags |= AVFMT_FLAG_CUSTOM_IO;
    format->probesize = 2 * 1024 * 1024;
    format->max_analyze_duration = 3 * AV_TIME_BASE;
    int code = avformat_open_input(&format, name, NULL, NULL);
    if (code < 0) return fail(code);
    code = avformat_find_stream_info(format, NULL);
    if (code < 0) return fail(code);
    transport = erika_transport_create(format, 1);
    packet = av_packet_alloc();
    if (!packet) return fail(AVERROR(ENOMEM));
    origin = format->start_time == AV_NOPTS_VALUE ? 0 : (double)format->start_time / AV_TIME_BASE;
    library = ass_library_init();
    if (!library) return fail(AVERROR(ENOMEM));
    renderer = ass_renderer_init(library);
    if (!renderer) return fail(AVERROR(ENOMEM));
    ass_set_cache_limits(renderer, 2048, 64);
    ass_set_fonts(renderer, NULL, default_family, ASS_FONTPROVIDER_NONE, NULL, 1);
    for (unsigned i = 0; i < format->nb_streams; ++i) {
        AVStream *s = format->streams[i]; AVCodecParameters *p = s->codecpar;
        if (p->codec_type == AVMEDIA_TYPE_ATTACHMENT && p->extradata_size > 0 && p->extradata_size <= 32*1024*1024 && font_bytes + p->extradata_size <= 128*1024*1024) {
            ass_add_font(library, metadata(s->metadata, "filename"), (char*)p->extradata, p->extradata_size);
            font_bytes += p->extradata_size;
        }
    }
    ass_set_fonts(renderer, NULL, default_family, ASS_FONTPROVIDER_NONE, NULL, 1);
    return 0;
}
const char *erika_info(void) {
    if (!format) return "{}";
    av_freep(&info);
    AVBPrint out; av_bprint_init(&out, 1024, 1024*1024);
    double duration = format->duration == AV_NOPTS_VALUE ? 0 : (double)format->duration/AV_TIME_BASE;
    av_bprintf(&out, "{\"duration\":%.6f,\"tracks\":[", duration);
    for (unsigned i=0; i<format->nb_streams; ++i) {
        AVStream *s=format->streams[i]; AVCodecParameters *p=s->codecpar;
        const AVPixFmtDescriptor *desc=av_pix_fmt_desc_get(p->format);
        av_bprintf(&out, "%s{\"id\":%u,\"type\":", i ? ",":"", i);
        quote(&out, av_get_media_type_string(p->codec_type));
        av_bprintf(&out, ",\"codec\":"); quote(&out, avcodec_get_name(p->codec_id));
        if (s->disposition & AV_DISPOSITION_ATTACHED_PIC) av_bprintf(&out, ",\"attachedPic\":true");
        if (p->codec_tag) av_bprintf(&out, ",\"codecTag\":%u", p->codec_tag);
        if (p->codec_type == AVMEDIA_TYPE_SUBTITLE)
            av_bprintf(&out, ",\"subtitleSupported\":%s", web_subtitle_supported(p) ? "true" : "false");
        av_bprintf(&out, ",\"name\":"); quote(&out, metadata(s->metadata,"title"));
        av_bprintf(&out, ",\"language\":"); quote(&out, metadata(s->metadata,"language"));
        av_bprintf(&out, ",\"width\":%d,\"height\":%d,\"sampleRate\":%d,\"channels\":%d,\"profile\":%d,\"level\":%d,\"bitDepth\":%d,\"extraPtr\":%u,\"extraSize\":%d}",
            p->width,p->height,p->sample_rate,p->ch_layout.nb_channels,p->profile,p->level,desc?desc->comp[0].depth:8,(unsigned)(uintptr_t)p->extradata,p->extradata_size);
    }
    av_bprintf(&out,"],\"chapters\":[");
    for (unsigned i=0; i<format->nb_chapters; ++i) {
        AVChapter *c = format->chapters[i];
        double start = c->start * av_q2d(c->time_base) - origin;
        double end = c->end * av_q2d(c->time_base) - origin;
        av_bprintf(&out, "%s{\"title\":", i ? "," : "");
        quote(&out, metadata(c->metadata, "title"));
        av_bprintf(&out, ",\"start\":%.6f,\"end\":%.6f}", start, end);
    }
    av_bprintf(&out, "],\"container\":{\"format\":");
    if (format->iformat && format->iformat->name) quote(&out, format->iformat->name);
    else av_bprintf(&out, "null");
    if (format->bit_rate > 0) av_bprintf(&out, ",\"bitRate\":%lld}", (long long)format->bit_rate);
    else av_bprintf(&out, ",\"bitRate\":null}");
    av_bprintf(&out, "}"); av_bprint_finalize(&out,&info); return info;
}
int erika_subtitle_select(int stream) {
    if (stream < 0) {
        web_subtitle_close(&selected);
        return 0;
    }
    if (!format || !library || (unsigned)stream >= format->nb_streams) return fail(AVERROR(EINVAL));
    int result = web_subtitle_select(&selected, library, format->streams[stream]);
    return result < 0 ? fail(result) : 0;
}
int erika_subtitle_load(char *data, int length) {
    int result = web_subtitle_script(&selected, library, data, length);
    return result < 0 ? fail(result) : 0;
}
int erika_set_default_family(const char *family) {
    snprintf(default_family, sizeof default_family, "%s", family);
    return 0;
}
int erika_add_font(char *name, char *data, int length) {
    if (!library || length<1 || length>32*1024*1024 || font_bytes + length > 128*1024*1024) return fail(AVERROR(EINVAL));
    web_subtitle_clear_masks(&selected);
    ass_add_font(library,name,data,length); font_bytes += length;
    ass_set_fonts(renderer,NULL,default_family,ASS_FONTPROVIDER_NONE,NULL,1); return 0;
}
// 0 at EOF, 1 for a regular packet, 2 when the selected subtitle track was
// updated. Negative values are FFmpeg errors.
int erika_read(void) {
    av_packet_unref(packet);
    int result=av_read_frame(format,packet);
    if (result==AVERROR_EOF) return 0;
    if (result<0) return fail(result);
    if (transport && (packet->flags & AV_PKT_FLAG_KEY)) erika_transport_observe(transport, packet);
    if (packet->stream_index == selected.stream) {
        AVStream *s = format->streams[selected.stream];
        int changed = web_subtitle_push(&selected, packet, cue_start(s, packet), cue_duration(s, packet));
        if (changed < 0) return fail(changed);
        // A new event may overlap the current one and change its next boundary.
        if (changed) return 2;
    }
    return 1;
}
uint8_t *erika_packet_data(void) { return packet->data; }
int erika_packet_size(void) { return packet->size; }
int erika_packet_stream(void) { return packet->stream_index; }
double erika_packet_time(void) { return ((packet->pts==AV_NOPTS_VALUE ? (packet->dts==AV_NOPTS_VALUE?0:packet->dts) : packet->pts)*av_q2d(format->streams[packet->stream_index]->time_base)-origin)*1000000; }
// An AVI with B-frames may only supply DTS. Preserve that distinction for
// libavcodec while keeping the scheduling timestamp used by WebCodecs.
double erika_packet_pts(void) { return packet->pts == AV_NOPTS_VALUE ? NAN : erika_packet_time(); }
double erika_packet_dts(void) {
    if (packet->dts == AV_NOPTS_VALUE) return NAN;
    return (packet->dts * av_q2d(format->streams[packet->stream_index]->time_base) - origin) * 1000000;
}
double erika_packet_duration(void) { return packet->duration*av_q2d(format->streams[packet->stream_index]->time_base)*1000000; }
int erika_packet_key(void) { return !!(packet->flags & AV_PKT_FLAG_KEY); }
int erika_seek(double seconds, int video) {
    if (!format || !isfinite(seconds) || seconds < 0 || seconds >= (double)INT64_MAX / AV_TIME_BASE)
        return fail(AVERROR(EINVAL));
    int64_t target = (int64_t)(seconds * AV_TIME_BASE);
    int result = erika_transport_seek(transport, video, target);
    if (!result) {
        // Keep the subtitle read-back until the independent cue index is
        // complete. Otherwise use the video time base and seek backwards:
        // nearest-time seeks can start after the picture covering the target.
        int64_t start = format->start_time == AV_NOPTS_VALUE ? 0 : format->start_time;
        int64_t readback = selected.stream >= 0 && scan_state != SCAN_COMPLETE
                         ? 5 * AV_TIME_BASE : 0;
        int64_t from = av_sat_add64(start, FFMAX(0, target - readback));
        result = AVERROR(EINVAL);
        if ((unsigned)video < format->nb_streams) {
            AVRational tb = format->streams[video]->time_base;
            int64_t pts = av_rescale_q_rnd(from, AV_TIME_BASE_Q, tb, AV_ROUND_DOWN);
            result = av_seek_frame(format, video, pts, AVSEEK_FLAG_BACKWARD);
        }
        if (result < 0)
            result = avformat_seek_file(format, -1, INT64_MIN, from, INT64_MAX, 0);
    }
    if (result<0) return fail(result);
    av_packet_unref(packet);
    // Keep observed long events. The index supplies any that were missed.
    web_bitmap_seek(selected.bitmap);
    if (selected.decoder) avcodec_flush_buffers(selected.decoder);
    backfill_pending = 1;
    return 0;
}
// A second demuxer over the same source. Nothing is parsed: the scan only
// looks at the subtitle packets' times and copies them.
static int scan_open(void) {
    int wanted = 0;
    for (unsigned i=0; i<format->nb_streams; ++i) wanted |= web_subtitle_supported(format->streams[i]->codecpar);
    if (!wanted) return AVERROR(ENOENT);
    uint8_t *buffer = av_malloc(65536);
    if (!buffer) return AVERROR(ENOMEM);
    scan_position = 0;
    scan_io = avio_alloc_context(buffer, 65536, 0, &scan_position, read_packet, NULL, seek_source);
    if (!scan_io) { av_free(buffer); return AVERROR(ENOMEM); }
    scan_format = avformat_alloc_context(); scan_packet = av_packet_alloc();
    if (!scan_format || !scan_packet) return AVERROR(ENOMEM);
    scan_format->pb = scan_io;
    scan_format->flags |= AVFMT_FLAG_CUSTOM_IO | AVFMT_FLAG_NOPARSE | AVFMT_FLAG_NOFILLIN;
    int code = avformat_open_input(&scan_format, NULL, format->iformat, NULL);
    if (code < 0) return code;
    if (scan_format->nb_streams != format->nb_streams) return AVERROR(EINVAL);
    for (unsigned i=0; i<format->nb_streams; ++i)
        if (scan_format->streams[i]->codecpar->codec_id != format->streams[i]->codecpar->codec_id) return AVERROR(EINVAL);
    return 0;
}
static int scan_abandon(void) {
    scan_close(); web_cues_clear(&cues); scan_state = SCAN_UNAVAILABLE; backfill_pending = 0;
    return 0;
}
/* Reads about SCAN_STEP_BYTES more of the file into the cue index. The worker
 * calls it in slices while its demuxer is idle, so neither playback nor a seek
 * waits for the whole file. Every stream stays on so that each read returns
 * after one packet, however far apart the subtitle packets are. Returns 1
 * while there is more to read, 0 once the index is complete or cannot be
 * built (a seek then shows only the cues that began in its read-back). */
int erika_scan(void) {
    int64_t read_until = scan_read_bytes + SCAN_STEP_BYTES;
    if (scan_state == SCAN_IDLE) {
        scan_state = SCAN_RUNNING;
        scan_read_bytes = 0;
        read_until = SCAN_STEP_BYTES;
        if (!format || scan_open() < 0) return scan_abandon();
    }
    if (scan_state != SCAN_RUNNING) return 0;
    for (int packets = 0; scan_read_bytes < read_until && packets < SCAN_STEP_PACKETS; ++packets) {
        av_packet_unref(scan_packet);
        int result = av_read_frame(scan_format, scan_packet);
        if (result == AVERROR_EOF) { scan_close(); scan_state = SCAN_COMPLETE; return 0; }
        if (result < 0) return scan_abandon();
        AVStream *s = scan_format->streams[scan_packet->stream_index];
        if (!web_subtitle_supported(s->codecpar)) continue;
        if (web_cues_append(&cues, scan_packet, cue_start(s, scan_packet),
                            cue_duration(s, scan_packet), CUE_INDEX_BYTE_LIMIT) < 0)
            return scan_abandon();
    }
    return 1;
}
// Both paths feed the selected decoder so seeks preserve the same styling.
static void backfill(int64_t ms) {
    if (!backfill_pending || scan_state == SCAN_IDLE || scan_state == SCAN_RUNNING) return;
    backfill_pending = 0;
    if (scan_state != SCAN_COMPLETE || selected.stream < 0) return;
    for (int i = 0; i < cues.count; ++i) {
        WebCue *c = &cues.items[i];
        if (c->packet->stream_index == selected.stream && c->start <= ms &&
            ms < av_sat_add64(c->start, c->duration))
            web_subtitle_push(&selected, c->packet, c->start, c->duration);
    }
}
ASS_Image *erika_subtitle_render(double seconds, int width, int height, double scale) {
    if (selected.bitmap) {
        const WebCueList *index = scan_state == SCAN_COMPLETE ? &cues : NULL;
        subtitle_changed = web_bitmap_render(selected.bitmap, index, (int64_t)(seconds * 1000));
        return NULL;
    }
    if (!selected.track || !renderer) {
        subtitle_changed = 2;
        return NULL;
    }
    if (renderer_width != width || renderer_height != height || renderer_scale != scale) {
        web_subtitle_clear_masks(&selected);
        ass_set_frame_size(renderer, width, height);
        ass_set_storage_size(renderer, width, height);
        ass_set_font_scale(renderer, scale);
        renderer_width = width;
        renderer_height = height;
        renderer_scale = scale;
    }
    backfill((long long)(seconds*1000));
    return web_subtitle_render(&selected, renderer, (long long)(seconds * 1000), &subtitle_changed);
}
// Transforms, fades, movement, karaoke and scrolling effects change
// within a cue. Static position and clipping overrides need no extra draw.
static int cue_is_animated(const ASS_Event *event) {
    if (event->Effect && *event->Effect) return 1;
    const char *text = event->Text;
    return text && (strstr(text, "\\t") || strstr(text, "\\fad") ||
                    strstr(text, "\\move") || strstr(text, "\\k") || strstr(text, "\\K"));
}
/* Next cue boundary (ms) strictly after `seconds`, or -1 when the track
 * has no later boundary. Lets the worker skip libass renders between
 * boundaries: at high playback rates a render per tick starves the
 * demux pump on the same thread and audibly gaps stretched audio. */
long long erika_subtitle_next_change(double seconds) {
    if (selected.bitmap) return web_bitmap_next(selected.bitmap);
    const ASS_Track *subtitles = selected.track;
    if (!subtitles) return -1;
    long long now = (long long)(seconds * 1000), next = -1;
    for (int i = 0; i < subtitles->n_events; ++i) {
        ASS_Event *e = &subtitles->events[i];
        long long start = e->Start, end = av_sat_add64(start, e->Duration);
        if (start <= now && now < end && cue_is_animated(e)) return 0;
        if (start > now && (next < 0 || start < next)) next = start;
        if (end > now && (next < 0 || end < next)) next = end;
    }
    return next;
}
ASS_Image *erika_image_next(ASS_Image *image) { return image->next; }
uint8_t *erika_image_data(ASS_Image *image) { return image->bitmap; }
int erika_image_width(ASS_Image *image) { return image->w; }
int erika_image_height(ASS_Image *image) { return image->h; }
int erika_image_stride(ASS_Image *image) { return image->stride; }
int erika_image_x(ASS_Image *image) { return image->dst_x; }
int erika_image_y(ASS_Image *image) { return image->dst_y; }
uint32_t erika_image_color(ASS_Image *image) { return image->color; }

const WebBitmapView *erika_subtitle_bitmaps(void) {
    return web_bitmap_view(selected.bitmap);
}

double erika_subtitle_mask_key(void) {
    return selected.masks.entries[selected.masks.current].key;
}

int erika_subtitle_changed(void) { return subtitle_changed; }
