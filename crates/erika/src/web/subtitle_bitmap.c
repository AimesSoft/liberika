// PGS and DVB display sets can replace or clear an earlier picture without
// a duration. Keep compressed packets until presentation, then decode in
// demux order so split objects and palette updates share decoder state.
#include "subtitle_bitmap.h"
#include <libavcodec/avcodec.h>
#include <libavutil/common.h>
#include <string.h>

#ifdef __EMSCRIPTEN__
_Static_assert(sizeof(WebBitmapPlane) == 20 && offsetof(WebBitmapView, planes) == 12,
               "WASM bitmap view must match subtitle_images.js");
#endif

#define LIVE_PACKET_BYTES (16 * 1024 * 1024)
#define LIVE_PACKETS 512
#define MAX_PIXELS (4096 * 2304)
#define MAX_SIDE 8192
#define REPLAY_PACKETS 32
#define REPLAY_BYTES (4 * 1024 * 1024)

typedef struct {
    AVSubtitle subtitle;
    int width, height;
    int64_t start, end;
} Picture;

struct WebBitmapTrack {
    const AVStream *stream;
    AVCodecContext *decoder;
    WebCueList live;
    int indexed, restart, cursor;
    int64_t last, next;
    Picture active, scheduled;
    WebBitmapView view;
    uint8_t *pixels;
};

int web_bitmap_codec(enum AVCodecID id) {
    return id == AV_CODEC_ID_HDMV_PGS_SUBTITLE ||
           id == AV_CODEC_ID_DVD_SUBTITLE || id == AV_CODEC_ID_DVB_SUBTITLE;
}

static int reset_decoder(WebBitmapTrack *track) {
    // Not all bitmap decoders implement flush. A fresh decoder must not
    // use an object, region or palette retained from the other side of a seek.
    avcodec_free_context(&track->decoder);
    const AVCodecParameters *par = track->stream->codecpar;
    const AVCodec *codec = avcodec_find_decoder(par->codec_id);
    if (!codec) return AVERROR_DECODER_NOT_FOUND;
    AVCodecContext *decoder = avcodec_alloc_context3(codec);
    if (!decoder) return AVERROR(ENOMEM);
    int result = avcodec_parameters_to_context(decoder, par);
    if (result >= 0) {
        decoder->pkt_timebase = (AVRational){1, 1000};
        decoder->max_pixels = MAX_PIXELS;
        result = avcodec_open2(decoder, codec, NULL);
    }
    if (result < 0) avcodec_free_context(&decoder);
    track->decoder = decoder;
    return result;
}

int web_bitmap_open(WebBitmapTrack **out, const AVStream *stream) {
    WebBitmapTrack *track = av_mallocz(sizeof(*track));
    if (!track) return AVERROR(ENOMEM);
    track->stream = stream;
    track->last = track->next = -1;
    int result = reset_decoder(track);
    if (result < 0) {
        av_free(track);
        return result;
    }
    *out = track;
    return 0;
}

static void clear_picture(Picture *p) {
    avsubtitle_free(&p->subtitle);
    *p = (Picture){0};
}

static void clear_display(WebBitmapTrack *track) {
    clear_picture(&track->active);
    clear_picture(&track->scheduled);
    av_freep(&track->pixels);
    track->view.count = 0;
}

void web_bitmap_seek(WebBitmapTrack *track) {
    if (!track) return;
    web_cues_clear(&track->live);
    clear_display(track);
    track->restart = 1;
    track->cursor = 0;
    track->last = track->next = -1;
}

void web_bitmap_close(WebBitmapTrack **track) {
    if (!*track) return;
    web_bitmap_seek(*track);
    avcodec_free_context(&(*track)->decoder);
    av_freep(track);
}

int web_bitmap_push(WebBitmapTrack *track, const AVPacket *packet, int64_t start, int64_t duration) {
    if (track->indexed) return 0;
    WebCueList *live = &track->live;
    for (;;) {
        int result = live->count >= LIVE_PACKETS ? AVERROR(EFBIG) :
            web_cues_append(live, packet, start, duration, LIVE_PACKET_BYTES);
        if (result != AVERROR(EFBIG)) return result;
        if (!live->count) return 0;
        web_cues_pop_front(live);
        if (track->cursor) --track->cursor;
    }
}

// Locate a bounded prefix for a seek. A long cue may have started hours
// ago. Decode by packet count and bytes, independently of elapsed time.
static int replay_start(const WebCueList *list, const AVStream *stream, int64_t now) {
    int start = list->count;
    size_t bytes = 0;
    int packets = 0;
    for (int i = list->count - 1; i >= 0; --i) {
        const WebCue *cue = &list->items[i];
        if (cue->packet->stream_index != stream->index) continue;
        if (cue->start > now) {
            start = i;
            continue;
        }
        if (packets && (packets >= REPLAY_PACKETS || bytes + cue->bytes > REPLAY_BYTES)) break;
        ++packets;
        bytes += cue->bytes;
        start = i;
        // A PGS epoch starts with a presentation segment whose composition
        // state discards all prior objects and palettes.
        const uint8_t *p = cue->packet->data;
        if (stream->codecpar->codec_id == AV_CODEC_ID_HDMV_PGS_SUBTITLE &&
            cue->packet->size >= 14 && p[0] == 0x16 && (p[1] || p[2] >= 11) &&
            (p[10] & 0xc0)) break;
    }
    return start;
}

static int decode(WebBitmapTrack *track, const WebCue *cue, int64_t now) {
    if (!track->decoder) return 0;
    // Supply normalized packet timestamps. PGS may report the timestamp
    // of an earlier composition segment on the packet containing END.
    AVPacket packet = *cue->packet;
    packet.pts = packet.dts = cue->start;
    packet.duration = cue->duration;
    Picture p = {0};
    int got = 0;
    int result = avcodec_decode_subtitle2(track->decoder, &p.subtitle, &got, &packet);
    if (result < 0 || !got) {
        avsubtitle_free(&p.subtitle);
        return 0;
    }
    p.width = track->decoder->width;
    p.height = track->decoder->height;
    int64_t pts = p.subtitle.pts == AV_NOPTS_VALUE ? cue->start :
        av_rescale_q(p.subtitle.pts, AV_TIME_BASE_Q, (AVRational){1, 1000});
    p.start = av_sat_add64(pts, p.subtitle.start_display_time);
    uint32_t end = p.subtitle.end_display_time;
    if (end != UINT32_MAX && end > p.subtitle.start_display_time)
        p.end = av_sat_add64(pts, end);
    else
        p.end = cue->duration > 0 ? av_sat_add64(pts, cue->duration) : INT64_MAX;

    clear_picture(&track->scheduled);
    if (p.start > now) {
        track->scheduled = p;
        return 0;
    }
    clear_picture(&track->active);
    track->active = p;
    return 1;
}

static int valid_plane(const AVSubtitleRect *r) {
    return r && r->type == SUBTITLE_BITMAP && r->w > 0 && r->h > 0 &&
           r->w <= MAX_SIDE && r->h <= MAX_SIDE &&
           r->linesize[0] >= r->w &&
           (r->h == 1 || (size_t)r->linesize[0] <= (SIZE_MAX - r->w) / (r->h - 1)) &&
           r->data[0] && r->data[1] &&
           r->nb_colors > 0 && r->nb_colors <= 256;
}

static void unpack(const AVSubtitleRect *r, uint8_t *dest) {
    uint8_t colors[256][4] = {{0}};
    for (int i = 0; i < r->nb_colors; ++i) {
        uint32_t argb;
        memcpy(&argb, r->data[1] + 4 * i, 4);
        unsigned a = argb >> 24;
        colors[i][0] = (((argb >> 16) & 255) * a + 127) / 255;
        colors[i][1] = (((argb >> 8) & 255) * a + 127) / 255;
        colors[i][2] = ((argb & 255) * a + 127) / 255;
        colors[i][3] = a;
    }
    for (int y = 0; y < r->h; ++y) {
        const uint8_t *row = r->data[0] + (size_t)y * r->linesize[0];
        for (int x = 0; x < r->w; ++x, dest += 4)
            memcpy(dest, colors[row[x]], 4);
    }
}

static void present(WebBitmapTrack *track) {
    const Picture *p = &track->active;
    const AVSubtitle *sub = &p->subtitle;
    WebBitmapView *view = &track->view;
    av_freep(&track->pixels);
    view->count = 0;
    if (sub->num_rects > WEB_BITMAP_PLANES) return;
    size_t pixels = 0;
    for (unsigned i = 0; i < sub->num_rects; ++i) {
        const AVSubtitleRect *r = sub->rects[i];
        if (!valid_plane(r)) continue;
        uint64_t area = (uint64_t)r->w * r->h;
        if (area > MAX_PIXELS - pixels) return;
        pixels += area;
    }
    if (!pixels) return;
    track->pixels = av_malloc(pixels * 4);
    if (!track->pixels) return;
    uint8_t *dest = track->pixels;
    view->width = FFMAX(0, p->width);
    view->height = FFMAX(0, p->height);
    for (unsigned i = 0; i < sub->num_rects; ++i) {
        const AVSubtitleRect *r = sub->rects[i];
        if (!valid_plane(r)) continue;
        unpack(r, dest);
        view->planes[view->count++] = (WebBitmapPlane){r->x, r->y, r->w, r->h, dest};
        dest += (size_t)r->w * r->h * 4;
    }
}

int web_bitmap_render(WebBitmapTrack *track, const WebCueList *index, int64_t now) {
    int changed = 0;
    const WebCueList *list = index ? index : &track->live;
    int stream = track->stream->index;
    if (track->restart || now < track->last || !!index != track->indexed) {
        if (index) web_cues_clear(&track->live);
        clear_display(track);
        track->indexed = !!index;
        track->cursor = replay_start(list, track->stream, now);
        track->restart = 0;
        reset_decoder(track);
        changed = 1;
    }
    track->last = now;
    if (track->scheduled.end && track->scheduled.start <= now) {
        clear_picture(&track->active);
        track->active = track->scheduled;
        track->scheduled = (Picture){0};
        changed = 1;
    }
    int64_t next = INT64_MAX;
    while (track->cursor < list->count) {
        const WebCue *cue = &list->items[track->cursor];
        if (cue->packet->stream_index == stream) {
            if (cue->start > now) {
                next = cue->start;
                break;
            }
            changed |= decode(track, cue, now);
        }
        ++track->cursor;
    }
    if (track->scheduled.end) next = FFMIN(next, track->scheduled.start);
    if (track->active.end && track->active.end <= now) {
        clear_picture(&track->active);
        changed = 1;
    }
    if (track->active.end) next = FFMIN(next, track->active.end);
    track->next = next == INT64_MAX ? -1 : next;
    if (changed) {
        present(track);
        // The view owns its RGBA pixels. Preserve the timing and the codec's
        // display-set state, but release the decoded index planes immediately.
        avsubtitle_free(&track->active.subtitle);
    }
    return changed ? 2 : 0;
}

int64_t web_bitmap_next(const WebBitmapTrack *track) { return track->next; }
const WebBitmapView *web_bitmap_view(const WebBitmapTrack *track) {
    return track && track->view.count ? &track->view : NULL;
}
