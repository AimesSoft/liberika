#pragma once

#include "subtitle_bitmap.h"
#include <ass/ass.h>
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>

// Only recurrent mask lists receive a nonzero texture cache key.
#define WEB_MASK_SLOTS 8
typedef struct {
    ASS_Image *images;
    double key;
} WebMaskEntry;

typedef struct {
    WebMaskEntry entries[WEB_MASK_SLOTS];
    unsigned current, next;
} WebMaskHistory;

// One active track per player worker. The optional decoder converts embedded
// text into the same timed ASS packets as the native Matroska ASS path.
typedef struct {
    int stream;
    ASS_Track *track;
    WebMaskHistory masks;
    AVCodecContext *decoder;
    WebBitmapTrack *bitmap;
} WebSubtitleTrack;

int web_subtitle_supported(const AVCodecParameters *parameters);
int web_subtitle_select(WebSubtitleTrack *active, ASS_Library *library, const AVStream *stream);
int web_subtitle_script(WebSubtitleTrack *active, ASS_Library *library, char *data, int length);
// 0 = identical, 1 = only positions or colors, 2 = upload new masks.
ASS_Image *web_subtitle_render(WebSubtitleTrack *active, ASS_Renderer *renderer,
                               long long now, int *changed);
void web_subtitle_clear_masks(WebSubtitleTrack *active);
void web_subtitle_close(WebSubtitleTrack *active);
int web_subtitle_push(WebSubtitleTrack *active, const AVPacket *packet, int64_t start, int64_t duration);
