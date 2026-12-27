#include "subtitle_track.h"
#include <string.h>

static int direct_ass(enum AVCodecID codec) {
    return codec == AV_CODEC_ID_ASS || codec == AV_CODEC_ID_SSA;
}

int web_subtitle_supported(const AVCodecParameters *p) {
    if (p->codec_type != AVMEDIA_TYPE_SUBTITLE) return 0;
    if (direct_ass(p->codec_id)) return 1;
    if (web_bitmap_codec(p->codec_id)) return avcodec_find_decoder(p->codec_id) != NULL;
    switch (p->codec_id) {
    case AV_CODEC_ID_SUBRIP:
    case AV_CODEC_ID_WEBVTT:
    case AV_CODEC_ID_TEXT:
    case AV_CODEC_ID_MOV_TEXT:
        return avcodec_find_decoder(p->codec_id) != NULL;
    default:
        return 0;
    }
}

void web_subtitle_close(WebSubtitleTrack *active) {
    web_bitmap_close(&active->bitmap);
    web_subtitle_clear_masks(active);
    if (active->track) ass_free_track(active->track);
    avcodec_free_context(&active->decoder);
    *active = (WebSubtitleTrack){ .stream = -1 };
}

static int open_decoder(WebSubtitleTrack *next, const AVStream *stream) {
    const AVCodec *codec = avcodec_find_decoder(stream->codecpar->codec_id);
    if (!codec) return AVERROR_DECODER_NOT_FOUND;
    next->decoder = avcodec_alloc_context3(codec);
    if (!next->decoder) return AVERROR(ENOMEM);
    int result = avcodec_parameters_to_context(next->decoder, stream->codecpar);
    if (result < 0) return result;
    next->decoder->pkt_timebase = stream->time_base;
    // A seek keeps earlier long events in libass. New decoded rows still
    // need distinct read-order IDs after a decoder flush.
    next->decoder->flags2 |= AV_CODEC_FLAG2_RO_FLUSH_NOOP;
    return avcodec_open2(next->decoder, codec, NULL);
}

int web_subtitle_select(WebSubtitleTrack *active, ASS_Library *library, const AVStream *stream) {
    if (!web_subtitle_supported(stream->codecpar)) return AVERROR(ENOSYS);
    WebSubtitleTrack next = { .stream = stream->index };
    if (web_bitmap_codec(stream->codecpar->codec_id)) {
        int result = web_bitmap_open(&next.bitmap, stream);
        if (result < 0) return result;
        web_subtitle_close(active);
        *active = next;
        return 0;
    }
    const uint8_t *header = stream->codecpar->extradata;
    int length = stream->codecpar->extradata_size;
    if (!direct_ass(stream->codecpar->codec_id)) {
        int result = open_decoder(&next, stream);
        if (result < 0) {
            web_subtitle_close(&next);
            return result;
        }
        header = next.decoder->subtitle_header;
        length = next.decoder->subtitle_header_size;
    }
    next.track = ass_new_track(library);
    if (!next.track) {
        web_subtitle_close(&next);
        return AVERROR(ENOMEM);
    }
    ass_process_codec_private(next.track, (const char *)header, length);
    ass_configure_prune(next.track, 60000);
    // Leave the previous selection usable on any failure above.
    web_subtitle_close(active);
    *active = next;
    return 0;
}

int web_subtitle_script(WebSubtitleTrack *active, ASS_Library *library, char *data, int length) {
    if (!library || !data || length <= 0) return AVERROR(EINVAL);
    ASS_Track *track = ass_read_memory(library, data, length, NULL);
    if (!track) return AVERROR_INVALIDDATA;
    web_subtitle_close(active);
    active->track = track;
    return 0;
}

// FFmpeg creates a new ReadOrder for each decode of the same text packet.
// Compare the decoded payload with live events, including style overrides.
// Other rows with identical timing (e.g. bilingual subtitles) must survive.
static int already_present(const ASS_Track *track, const char *line, int64_t start, int64_t duration) {
    // ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text
    for (int i = 0; i < 8; ++i) {
        const char *comma = strchr(line, ',');
        if (!comma) return 0;
        line = comma + 1;
    }
    for (int i = track->n_events - 1; i >= 0; --i) {
        const ASS_Event *event = &track->events[i];
        if (event->Start == start && event->Duration == duration &&
            event->Text && !strcmp(event->Text, line)) return 1;
    }
    return 0;
}

int web_subtitle_push(WebSubtitleTrack *active, const AVPacket *packet, int64_t start, int64_t duration) {
    if (packet->stream_index != active->stream || !packet->data || packet->size <= 0) return 0;
    if (active->bitmap) return web_bitmap_push(active->bitmap, packet, start, duration);
    if (!active->track || duration <= 0) return 0;
    if (!active->decoder) {
        // ASS/SSA carries its own stable ReadOrder. Let libass handle replay.
        ass_process_chunk(active->track, (const char *)packet->data, packet->size, start, duration);
        return 1;
    }
    AVSubtitle subtitle = {0};
    int got = 0, changed = 0;
    int result = avcodec_decode_subtitle2(active->decoder, &subtitle, &got, packet);
    // A damaged subtitle packet must not interrupt audio and video playback.
    if (result < 0) return result == AVERROR(ENOMEM) ? result : 0;
    if (got) {
        for (unsigned i = 0; i < subtitle.num_rects; ++i) {
            const char *line = subtitle.rects[i]->ass;
            if (!line || already_present(active->track, line, start, duration)) continue;
            ass_process_chunk(active->track, line, (int)strlen(line), start, duration);
            changed = 1;
        }
    }
    avsubtitle_free(&subtitle);
    return changed;
}
