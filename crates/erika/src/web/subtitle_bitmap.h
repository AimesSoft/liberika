#pragma once

#include "subtitle_packets.h"
#include <libavformat/avformat.h>

typedef struct WebBitmapTrack WebBitmapTrack;

// A view into the current display set. RGBA is premultiplied so sampling
// across transparent edges works before the GPU blends with the video.
typedef struct {
    int32_t x, y;
    uint32_t width, height;
    uint8_t *rgba;
} WebBitmapPlane;

#define WEB_BITMAP_PLANES 64
typedef struct {
    uint32_t width, height, count;
    WebBitmapPlane planes[WEB_BITMAP_PLANES];
} WebBitmapView;

int web_bitmap_codec(enum AVCodecID id);
int web_bitmap_open(WebBitmapTrack **out, const AVStream *stream);
void web_bitmap_close(WebBitmapTrack **track);
void web_bitmap_seek(WebBitmapTrack *track);
int web_bitmap_push(WebBitmapTrack *track, const AVPacket *packet, int64_t start, int64_t duration);
int web_bitmap_render(WebBitmapTrack *track, const WebCueList *index, int64_t now);
int64_t web_bitmap_next(const WebBitmapTrack *track);
const WebBitmapView *web_bitmap_view(const WebBitmapTrack *track);
