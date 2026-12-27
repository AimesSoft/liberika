#pragma once

#include <libavcodec/packet.h>
#include <stddef.h>
#include <stdint.h>

// Packet payloads include FFmpeg's required padding. The times here are
// relative to the playback timeline, in milliseconds.
typedef struct {
    AVPacket *packet;
    int64_t start, duration;
    size_t bytes;
} WebCue;

typedef struct {
    WebCue *items;
    int count, capacity;
    size_t bytes;
} WebCueList;

void web_cues_clear(WebCueList *list);
void web_cues_pop_front(WebCueList *list);
int web_cues_append(WebCueList *list, const AVPacket *packet,
                    int64_t start, int64_t duration, size_t budget);
