/* Synchronous codecs in a separate WASM instance, loaded by the player worker
 * only when a selected track cannot be configured through WebCodecs. */
#include <emscripten.h>
#include <libavcodec/avcodec.h>
#include <libavutil/channel_layout.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>
#include <math.h>
#include <string.h>

typedef struct {
    AVCodecContext *codec;
    AVPacket *packet;
    AVFrame *frame, *output;
    SwsContext *pixels;
    SwrContext *samples;
    int64_t timestamp, next;
    int64_t audio_start, audio_samples;
    int audio_rate, invalid_packets, decoded;
} Decoder;

static char error[AV_ERROR_MAX_STRING_SIZE];

static int fail(int code) {
    av_strerror(code, error, sizeof(error));
    return -1;
}

EMSCRIPTEN_KEEPALIVE const char *decoder_error(void) { return error; }

EMSCRIPTEN_KEEPALIVE void decoder_close(Decoder *d) {
    if (!d) return;
    avcodec_free_context(&d->codec);
    av_packet_free(&d->packet);
    av_frame_free(&d->frame);
    av_frame_free(&d->output);
    sws_free_context(&d->pixels);
    swr_free(&d->samples);
    av_free(d);
}

static const AVCodec *find_decoder(const char *name, int video) {
    const AVCodecDescriptor *desc = avcodec_descriptor_get_by_name(name);
    const AVCodec *codec = desc ? avcodec_find_decoder(desc->id) : NULL;
    return codec && codec->type == (video ? AVMEDIA_TYPE_VIDEO : AVMEDIA_TYPE_AUDIO) ? codec : NULL;
}

EMSCRIPTEN_KEEPALIVE int decoder_supports(const char *name, int video) {
    return find_decoder(name, video) != NULL;
}

EMSCRIPTEN_KEEPALIVE Decoder *decoder_open(const char *name, int video, int width,
        int height, int rate, int channels, unsigned tag, const uint8_t *extra, int size) {
    av_log_set_level(AV_LOG_ERROR);
    const AVCodec *codec = find_decoder(name, video);
    if (!codec) {
        fail(AVERROR_DECODER_NOT_FOUND);
        return NULL;
    }
    int rc = AVERROR(ENOMEM);
    Decoder *d = av_mallocz(sizeof(*d));
    if (!d) goto failed;
    AVCodecContext *c = d->codec = avcodec_alloc_context3(codec);
    d->packet = av_packet_alloc();
    d->frame = av_frame_alloc();
    d->output = av_frame_alloc();
    if (!c || !d->packet || !d->frame || !d->output) goto failed;
    c->thread_count = 1;
    c->pkt_timebase = AV_TIME_BASE_Q;
    c->codec_tag = tag;
    if (video) {
        d->pixels = sws_alloc_context();
        if (!d->pixels) goto failed;
        c->width = width;
        c->height = height;
    } else {
        d->samples = swr_alloc();
        if (!d->samples) goto failed;
        c->sample_rate = rate;
        if (channels > 0) av_channel_layout_default(&c->ch_layout, channels);
    }
    if (size > 0) {
        c->extradata = av_mallocz((size_t)size + AV_INPUT_BUFFER_PADDING_SIZE);
        if (!c->extradata) goto failed;
        memcpy(c->extradata, extra, size);
        c->extradata_size = size;
    }
    rc = avcodec_open2(c, codec, NULL);
    if (rc >= 0) return d;
failed:
    decoder_close(d);
    fail(rc);
    return NULL;
}

/* Let JS copy the compressed bytes straight into a padded, refcounted packet.
 * The demuxer's WASM memory can be reused immediately after submission. */
EMSCRIPTEN_KEEPALIVE uint8_t *decoder_reserve(Decoder *d, int size) {
    av_packet_unref(d->packet);
    int rc = av_new_packet(d->packet, size);
    if (rc < 0) {
        fail(rc);
        return NULL;
    }
    return d->packet->data;
}

/* Seeking in interleaved AVI can leave a partial audio frame before the
 * first complete one. Tolerate isolated bad packets, but fail broken streams. */
static int recoverable(Decoder *d, int rc) {
    // FFmpeg 8.1.2's Microsoft MPEG-4 header parser uses plain -1 for
    // damaged pictures. Only interpret that return code for these codecs.
    enum AVCodecID id = d->codec->codec_id;
    int bad_header = rc == -1 && (id == AV_CODEC_ID_MSMPEG4V1 ||
        id == AV_CODEC_ID_MSMPEG4V2 || id == AV_CODEC_ID_MSMPEG4V3);
    return (rc == AVERROR_INVALIDDATA || bad_header) && ++d->invalid_packets <= 8;
}

EMSCRIPTEN_KEEPALIVE int decoder_submit(Decoder *d, double pts, double dts,
                                        double duration, int key) {
    AVPacket *p = d->packet;
    p->pts = isfinite(pts) ? (int64_t)pts : AV_NOPTS_VALUE;
    p->dts = isfinite(dts) ? (int64_t)dts : AV_NOPTS_VALUE;
    p->duration = (int64_t)duration;
    if (key) p->flags |= AV_PKT_FLAG_KEY;
    int rc = avcodec_send_packet(d->codec, p);
    av_packet_unref(p);
    return rc < 0 && !recoverable(d, rc) ? fail(rc) : 0;
}

EMSCRIPTEN_KEEPALIVE int decoder_finish(Decoder *d) {
    int rc = avcodec_send_packet(d->codec, NULL);
    return rc < 0 && !recoverable(d, rc) ? fail(rc) : 0;
}

/* All output views expire on the next receive. VideoFrame copies the RGBA
 * bytes and the worker copies float planes before asking for another frame. */
EMSCRIPTEN_KEEPALIVE int decoder_receive(Decoder *d) {
    AVFrame *f = d->frame, *out = d->output;
    int rc;
    do {
        rc = avcodec_receive_frame(d->codec, f);
    } while (recoverable(d, rc));
    if (rc == AVERROR_EOF && d->invalid_packets && !d->decoded)
        return fail(AVERROR_INVALIDDATA);
    if (rc == AVERROR(EAGAIN) || rc == AVERROR_EOF) return 0;
    if (rc < 0) return fail(rc);
    d->decoded = 1;
    d->invalid_packets = 0;
    av_frame_unref(out);
    d->timestamp = f->best_effort_timestamp == AV_NOPTS_VALUE ? d->next : f->best_effort_timestamp;
    if (d->pixels) {
        out->format = AV_PIX_FMT_RGBA;
        out->flags |= f->flags & AV_FRAME_FLAG_INTERLACED;
        out->width = f->width;
        out->height = f->height;
        rc = sws_scale_frame(d->pixels, out, f);
        d->next = av_sat_add64(d->timestamp, f->duration);
    } else {
        /* Keep the source rate. Web Audio handles device resampling. */
        if (f->sample_rate <= 0 || f->ch_layout.nb_channels <= 0)
            return fail(AVERROR_INVALIDDATA);
        out->format = AV_SAMPLE_FMT_FLTP;
        out->sample_rate = f->sample_rate;
        av_channel_layout_default(&out->ch_layout, FFMIN(f->ch_layout.nb_channels, 2));
        rc = swr_convert_frame(d->samples, out, f);
        if (rc == AVERROR_INPUT_CHANGED || rc == AVERROR_OUTPUT_CHANGED ||
            rc == (AVERROR_INPUT_CHANGED | AVERROR_OUTPUT_CHANGED)) {
            swr_close(d->samples);
            rc = swr_convert_frame(d->samples, out, f);
        }
        /* Matroska rounds timestamps to milliseconds. Keep adjacent blocks
         * sample-contiguous without accumulating rounding drift or hiding gaps. */
        int64_t delta = av_sat_sub64(d->timestamp, d->next);
        if (d->audio_rate != f->sample_rate || delta < -2000 || delta > 2000) {
            d->audio_start = d->timestamp;
            d->audio_samples = 0;
            d->audio_rate = f->sample_rate;
        } else {
            d->timestamp = d->next;
        }
        d->audio_samples += f->nb_samples;
        d->next = av_sat_add64(d->audio_start, av_rescale(d->audio_samples, AV_TIME_BASE, d->audio_rate));
    }
    return rc < 0 ? fail(rc) : 1;
}

EMSCRIPTEN_KEEPALIVE double decoder_time(Decoder *d) { return d->timestamp; }
EMSCRIPTEN_KEEPALIVE double decoder_duration(Decoder *d) { return d->frame->duration; }
EMSCRIPTEN_KEEPALIVE uint8_t *decoder_data(Decoder *d, int plane) { return d->output->data[plane]; }
EMSCRIPTEN_KEEPALIVE int decoder_width(Decoder *d) { return d->output->width; }
EMSCRIPTEN_KEEPALIVE int decoder_height(Decoder *d) { return d->output->height; }
EMSCRIPTEN_KEEPALIVE int decoder_stride(Decoder *d) { return d->output->linesize[0]; }
EMSCRIPTEN_KEEPALIVE int decoder_channels(Decoder *d) { return d->output->ch_layout.nb_channels; }
EMSCRIPTEN_KEEPALIVE int decoder_rate(Decoder *d) { return d->output->sample_rate; }
EMSCRIPTEN_KEEPALIVE int decoder_samples(Decoder *d) { return d->output->nb_samples; }
