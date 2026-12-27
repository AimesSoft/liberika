/* Shared by the native demuxer and the browser's FFmpeg worker. */
#include "transport.h"

#include <libavutil/common.h>
#include <libavutil/mem.h>
#include <string.h>

/* The TS demuxer searches by DTS. In particular mpegts_get_dts can index
 * a delta picture as AVINDEX_KEYFRAME. Keep a small per-input ring of
 * verified access points instead. No packet data survives the read. */
enum { ENTRY_COUNT = 128, NEAR_US = 2 * AV_TIME_BASE };
static const AVRational us = {1, AV_TIME_BASE};

typedef struct {
    int stream;
    int64_t pos, time_us, through_us;
} Entry;

struct ErikaTransport {
    AVFormatContext *format;
    int64_t origin;
    int require_idr;
    unsigned count, next;
    Entry entries[ENTRY_COUNT];
};

ErikaTransport *erika_transport_create(AVFormatContext *format, int require_idr) {
    if (!format || !format->iformat || strcmp(format->iformat->name, "mpegts") != 0 ||
        !format->pb || !(format->pb->seekable & AVIO_SEEKABLE_NORMAL))
        return NULL;
    ErikaTransport *ts = av_mallocz(sizeof(*ts));
    if (ts) {
        ts->format = format;
        ts->require_idr = require_idr;
        ts->origin = format->start_time == AV_NOPTS_VALUE ? 0 : format->start_time;
    }
    return ts;
}

void erika_transport_free(ErikaTransport *ts) {
    av_free(ts);
}

/* AVC recovery-point SEI can set AV_PKT_FLAG_KEY on a non-IDR I picture.
 * A fresh WebCodecs decoder requires an IDR. Stop at the first VCL NAL,
 * without walking the (potentially large) compressed slice. */
static int has_idr(const uint8_t *data, int size) {
    for (int i = 2; i < size - 1; ++i) {
        if (data[i] != 1 || data[i - 1] || data[i - 2]) continue;
        int type = data[i + 1] & 31;
        if (type >= 1 && type <= 5) return type == 5;
        i += 2;
    }
    return 0;
}

static Entry *remember(ErikaTransport *ts, const AVPacket *p) {
    if ((p->flags & (AV_PKT_FLAG_KEY | AV_PKT_FLAG_CORRUPT)) != AV_PKT_FLAG_KEY ||
        p->pos < 0 || (unsigned)p->stream_index >= ts->format->nb_streams)
        return NULL;
    const AVStream *s = ts->format->streams[p->stream_index];
    if (s->codecpar->codec_type != AVMEDIA_TYPE_VIDEO) return NULL;
    int64_t pts = p->pts == AV_NOPTS_VALUE ? p->dts : p->pts;
    if (pts == AV_NOPTS_VALUE) return NULL;
    if (ts->require_idr && s->codecpar->codec_id == AV_CODEC_ID_H264 &&
        !has_idr(p->data, p->size))
        return NULL;
    for (unsigned i = 0; i < ts->count; ++i) {
        Entry *e = &ts->entries[i];
        if (e->pos == p->pos && e->stream == p->stream_index) return e;
    }
    Entry *e = &ts->entries[ts->next];
    ts->next = (ts->next + 1) % ENTRY_COUNT;
    if (ts->count < ENTRY_COUNT) ++ts->count;
    e->stream = p->stream_index;
    e->pos = p->pos;
    e->time_us = av_sat_sub64(av_rescale_q(pts, s->time_base, us), ts->origin);
    e->through_us = e->time_us;
    return e;
}

void erika_transport_observe(ErikaTransport *ts, const AVPacket *packet) {
    if (ts) remember(ts, packet);
}

static const Entry *nearby(const ErikaTransport *ts, int video, int64_t target) {
    const Entry *best = NULL;
    for (unsigned i = 0; i < ts->count; ++i) {
        const Entry *e = &ts->entries[i];
        if (e->stream != video || e->time_us > target) continue;
        /* A distant key from an earlier playback may skip intervening GOPs.
         * Reuse it only within an interval already probed for this stream. */
        if (e->time_us < target - NEAR_US && e->through_us < target) continue;
        if (!best || e->time_us > best->time_us) best = e;
    }
    return best;
}

int64_t erika_transport_keyframe(const ErikaTransport *ts, int video, int64_t position_us) {
    const Entry *e = nearby(ts, video, position_us);
    return e ? e->time_us : AV_NOPTS_VALUE;
}

static int at_offset(AVFormatContext *format, int64_t offset) {
    int result = av_seek_frame(format, -1, offset, AVSEEK_FLAG_BYTE);
    if (result < 0) return result;
    /* The generic byte seek can succeed even if the underlying seek failed. */
    if (format->pb->error < 0) return format->pb->error;
    return avio_tell(format->pb) == offset ? 1 : AVERROR(EIO);
}

static int seek_picture(ErikaTransport *ts, int video, int64_t position_us, AVPacket *p) {
    AVFormatContext *format = ts->format;
    const AVRational base = format->streams[video]->time_base;
    const int64_t target = av_rescale_q(av_sat_add64(ts->origin, position_us), us, base);
    int64_t until = INT64_MAX;
    /* Bound speculative demuxing even for a damaged or very sparse stream.
     * Only a single packet is retained. Never crawl a whole network file. */
    int packets = 8192;
    int64_t bytes = 32 * 1024 * 1024;
    for (int back = 2; back <= 64; back *= 2) {
        int64_t from = position_us - back * AV_TIME_BASE;
        if (from <= 0) return at_offset(format, 0);
        int64_t start = av_rescale_q(av_sat_add64(ts->origin, from), us, base);
        int result = av_seek_frame(format, video, start, AVSEEK_FLAG_BACKWARD);
        if (format->pb->error < 0) return format->pb->error;
        if (result == AVERROR_EXIT) return result;
        if (result < 0) continue;

        int64_t first = INT64_MAX;
        while (packets > 0 && bytes > 0) {
            result = av_read_frame(format, p);
            if (format->pb->error < 0) return format->pb->error;
            if (result == AVERROR_EOF) break;
            if (result < 0) return result;
            --packets;
            bytes -= p->size;
            if (p->stream_index == video) {
                Entry *e = remember(ts, p);
                if (e && e->time_us <= position_us) {
                    e->through_us = FFMAX(e->through_us, position_us);
                    return at_offset(format, e->pos);
                }
                /* Decode order, unlike presentation order, is monotonic for
                 * B pictures. Stop on reaching a previously searched window. */
                if (p->dts != AV_NOPTS_VALUE) {
                    if (p->dts > target || p->dts >= until) break;
                    if (first == INT64_MAX) first = p->dts;
                }
            }
            av_packet_unref(p);
        }
        av_packet_unref(p);
        if (first < until) until = first;
        if (packets <= 0 || bytes <= 0) break;
    }
    /* No verifiable packet within the search budget. Leave the ordinary
     * demuxer fallback available for streams with missing timestamps. */
    return 0;
}

int erika_transport_seek(ErikaTransport *ts, int video, int64_t position_us) {
    if (!ts) return 0;
    AVFormatContext *format = ts->format;
    if ((unsigned)video >= format->nb_streams ||
        format->streams[video]->codecpar->codec_type != AVMEDIA_TYPE_VIDEO)
        return 0;
    int64_t size = avio_size(format->pb);
    if (size == AVERROR_EXIT) return AVERROR_EXIT;
    if (size <= 0) return 0;
    if (position_us <= NEAR_US) return at_offset(format, 0);
    const Entry *e = nearby(ts, video, position_us);
    if (e) return at_offset(format, e->pos);
    AVPacket *p = av_packet_alloc();
    if (!p) return AVERROR(ENOMEM);
    int result = seek_picture(ts, video, position_us, p);
    av_packet_free(&p);
    return result;
}
