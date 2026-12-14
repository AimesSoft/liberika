/* Browser demux and ASS bridge. One instance per player worker. Pixel data is
 * never decoded here: compressed AV packets go to the browser's WebCodecs. */
#include <emscripten.h>
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/bprint.h>
#include <libavutil/pixdesc.h>
#include <ass/ass.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static AVFormatContext *format, *scan_format;
static AVIOContext *io, *scan_io;
static AVPacket *packet, *scan_packet;
static int64_t position, scan_position, scan_read_bytes, source_size;
static double origin;
static ASS_Library *library;
static ASS_Renderer *renderer;
static ASS_Track *subtitles;
static int subtitle_stream = -1;
static char error_text[256];
static char *info;
static int renderer_width, renderer_height, subtitle_changed;
static size_t font_bytes;
static char default_family[1024] = "Droid Sans Fallback";
/* Every packet of the file's ASS/SSA streams, read once by a second demuxer
 * (erika_scan) after the first seek. The player's demuxer reads back only a
 * few seconds before a seek's target, so a cue that began earlier and is
 * still on (a sign, a song's lyrics) is found here instead. Subtitle packets
 * are small, so a whole film's worth fits in memory; a file whose packets
 * outgrow CUE_INDEX_BYTE_LIMIT keeps the read-back as its only backfill. */
typedef struct { int stream; long long start, duration; char *data; int size; } Cue;
static Cue *cues;
static int cue_count, cue_capacity;
static size_t cue_bytes;
enum { SCAN_IDLE, SCAN_RUNNING, SCAN_COMPLETE, SCAN_UNAVAILABLE };
static int scan_state, backfill_pending, demux_eof;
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
static int is_ass(const AVCodecParameters *p) { return p->codec_id==AV_CODEC_ID_ASS || p->codec_id==AV_CODEC_ID_SSA; }
static long long cue_start(const AVStream *s, const AVPacket *p) { return (long long)(((p->pts==AV_NOPTS_VALUE?0:p->pts*av_q2d(s->time_base))-origin)*1000); }
static long long cue_duration(const AVStream *s, const AVPacket *p) { return (long long)(p->duration*av_q2d(s->time_base)*1000); }
static void scan_close(void) {
    av_packet_free(&scan_packet);
    avformat_close_input(&scan_format);
    if (scan_io) { av_freep(&scan_io->buffer); avio_context_free(&scan_io); }
    scan_position = 0;
    scan_read_bytes = 0;
}
static void cues_free(void) {
    for (int i=0; i<cue_count; ++i) av_free(cues[i].data);
    av_freep(&cues); cue_count = cue_capacity = 0; cue_bytes = 0;
}
void erika_close(void) {
    scan_close(); cues_free(); scan_state = SCAN_IDLE; backfill_pending = 0;
    if (subtitles) ass_free_track(subtitles);
    if (renderer) ass_renderer_done(renderer);
    if (library) ass_library_done(library);
    subtitles = NULL; renderer = NULL; library = NULL; subtitle_stream = -1;
    renderer_width = renderer_height = 0; font_bytes = 0;
    av_packet_free(&packet);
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
    if (subtitles) ass_free_track(subtitles);
    subtitles=NULL; subtitle_stream=-1;
    if (stream < 0) return 0;
    if (!format || (unsigned)stream>=format->nb_streams) return fail(AVERROR(EINVAL));
    AVCodecParameters *p=format->streams[stream]->codecpar;
    if (!is_ass(p)) return fail(AVERROR(ENOSYS));
    subtitles=ass_new_track(library);
    if (!subtitles) return fail(AVERROR(ENOMEM));
    ass_process_codec_private(subtitles,(char*)p->extradata,p->extradata_size);
    ass_configure_prune(subtitles, 60000);
    subtitle_stream=stream; return 0;
}
int erika_subtitle_load(char *data, int length) {
    if (subtitles) ass_free_track(subtitles);
    subtitles=ass_read_memory(library,data,length,NULL); subtitle_stream=-1;
    return subtitles ? 0 : fail(AVERROR_INVALIDDATA);
}
int erika_set_default_family(const char *family) {
    snprintf(default_family, sizeof default_family, "%s", family);
    return 0;
}
int erika_add_font(char *name, char *data, int length) {
    if (!library || length<1 || length>32*1024*1024 || font_bytes + length > 128*1024*1024) return fail(AVERROR(EINVAL));
    ass_add_font(library,name,data,length); font_bytes += length;
    ass_set_fonts(renderer,NULL,default_family,ASS_FONTPROVIDER_NONE,NULL,1); return 0;
}
int erika_read(void) {
    av_packet_unref(packet);
    int result=av_read_frame(format,packet);
    if (result==AVERROR_EOF) { demux_eof = 1; return 0; }
    if (result<0) return fail(result);
    if (packet->stream_index==subtitle_stream && subtitles) {
        AVStream *s=format->streams[subtitle_stream];
        ass_process_chunk(subtitles,(char*)packet->data,packet->size,cue_start(s,packet),cue_duration(s,packet));
    }
    return 1;
}
uint8_t *erika_packet_data(void) { return packet->data; }
int erika_packet_size(void) { return packet->size; }
int erika_packet_stream(void) { return packet->stream_index; }
double erika_packet_time(void) { return ((packet->pts==AV_NOPTS_VALUE ? (packet->dts==AV_NOPTS_VALUE?0:packet->dts) : packet->pts)*av_q2d(format->streams[packet->stream_index]->time_base)-origin)*1000000; }
double erika_packet_duration(void) { return packet->duration*av_q2d(format->streams[packet->stream_index]->time_base)*1000000; }
int erika_packet_key(void) { return !!(packet->flags & AV_PKT_FLAG_KEY); }
int erika_seek(double seconds) {
    int result=avformat_seek_file(format,-1,INT64_MIN,(int64_t)((seconds+origin)*AV_TIME_BASE),INT64_MAX,0);
    if (result<0) return fail(result);
    av_packet_unref(packet);
    demux_eof = 0;
    // ASS events are on an absolute timeline. Keep already observed long events
    // across seeks; libass read-order checking suppresses replayed duplicates.
    // Those that began before the read-back come from the cue index.
    backfill_pending = 1;
    return 0;
}
// A second demuxer over the same source. Nothing is parsed: the scan only
// looks at the subtitle packets' times and copies them.
static int scan_open(void) {
    int wanted = 0;
    for (unsigned i=0; i<format->nb_streams; ++i) wanted |= is_ass(format->streams[i]->codecpar);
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
    scan_close(); cues_free(); scan_state = SCAN_UNAVAILABLE; backfill_pending = 0;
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
        if (!is_ass(s->codecpar)) continue;
        if (scan_packet->size <= 0 || !scan_packet->data) continue;
        size_t entry_bytes = sizeof(*cues) + (size_t)scan_packet->size;
        if (entry_bytes > CUE_INDEX_BYTE_LIMIT || cue_bytes > CUE_INDEX_BYTE_LIMIT - entry_bytes) return scan_abandon();
        if (cue_count == cue_capacity) {
            int capacity = cue_capacity ? cue_capacity*2 : 256;
            Cue *grown = av_realloc_array(cues, capacity, sizeof(*cues));
            if (!grown) return scan_abandon();
            cues = grown; cue_capacity = capacity;
        }
        char *data = av_memdup(scan_packet->data, scan_packet->size);
        if (!data) return scan_abandon();
        cues[cue_count++] = (Cue){ scan_packet->stream_index, cue_start(s,scan_packet), cue_duration(s,scan_packet), data, scan_packet->size };
        cue_bytes += entry_bytes;
    }
    return 1;
}
// Once the index is complete, gives libass the indexed cues on at `ms`; its
// read-order check drops those it already has.
static void backfill(long long ms) {
    if (!backfill_pending || scan_state == SCAN_IDLE || scan_state == SCAN_RUNNING) return;
    backfill_pending = 0;
    if (scan_state != SCAN_COMPLETE || subtitle_stream < 0 || !subtitles) return;
    for (int i=0; i<cue_count; ++i) {
        Cue *c = &cues[i];
        if (c->stream == subtitle_stream && c->start <= ms && ms < c->start + c->duration)
            ass_process_chunk(subtitles, c->data, c->size, c->start, c->duration);
    }
}
ASS_Image *erika_subtitle_render(double seconds, int width, int height, double scale) {
    if (!subtitles || !renderer) return NULL;
    if (renderer_width != width || renderer_height != height) {
        ass_set_frame_size(renderer,width,height); ass_set_storage_size(renderer,width,height);
        renderer_width=width; renderer_height=height;
    }
    ass_set_font_scale(renderer,scale);
    backfill((long long)(seconds*1000));
    return ass_render_frame(renderer,subtitles,(long long)(seconds*1000),&subtitle_changed);
}
/* Next cue boundary (ms) strictly after `seconds`, or -1 when the track
 * has no later boundary. Lets the worker skip libass renders between
 * boundaries: at high playback rates a render per tick starves the
 * demux pump on the same thread and audibly gaps stretched audio. */
long long erika_subtitle_next_change(double seconds) {
    /* -2: no track loaded right now (e.g. just after a seek, before the
     * demuxer re-reads subtitle packets). The caller must retry on the
     * next tick instead of caching "no boundary". */
    if (!subtitles) return -2;
    /* A pending cue-index backfill must run through a render first;
     * reporting an immediate boundary forces one — but only once the
     * scan is complete, when the backfill can actually run. */
    if (backfill_pending && scan_state == SCAN_COMPLETE) return 0;
    long long now = (long long)(seconds * 1000), next = -1;
    for (int i = 0; i < subtitles->n_events; ++i) {
        ASS_Event *e = &subtitles->events[i];
        long long start = e->Start, end = start + e->Duration;
        if (start <= now && now < end &&
            (strstr(e->Text, "\\fad") || strstr(e->Text, "\\pos") ||
             strstr(e->Text, "\\move") || strstr(e->Text, "\\clip") ||
             strstr(e->Text, "\\k")))
            return 0; /* animated or karaoke cue: changes per frame */
        if (start > now && (next < 0 || start < next)) next = start;
        if (end > now && (next < 0 || end < next)) next = end;
    }
    /* No known future boundary, but more subtitle packets may still be
     * read in (e.g. right after a seek): report "retry" instead of
     * "no boundary" so the caller does not cache forever. */
    if (next < 0 && !demux_eof) return -2;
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

int erika_subtitle_changed(void) { return subtitle_changed; }
