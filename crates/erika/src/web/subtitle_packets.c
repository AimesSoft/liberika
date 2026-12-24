#include "subtitle_packets.h"

#include <libavcodec/defs.h>
#include <libavutil/error.h>
#include <libavutil/mem.h>
#include <string.h>

void web_cues_clear(WebCueList *list) {
    for (int i = 0; i < list->count; ++i) av_packet_free(&list->items[i].packet);
    av_freep(&list->items);
    *list = (WebCueList){0};
}

void web_cues_pop_front(WebCueList *list) {
    if (!list->count) return;
    list->bytes -= list->items[0].bytes;
    av_packet_free(&list->items[0].packet);
    memmove(list->items, list->items + 1, --list->count * sizeof(WebCue));
}

int web_cues_append(WebCueList *list, const AVPacket *packet,
                    int64_t start, int64_t duration, size_t budget) {
    if (packet->size <= 0 || !packet->data) return 0;
    size_t bytes = sizeof(WebCue) + sizeof(AVPacket) + AV_INPUT_BUFFER_PADDING_SIZE;
    if (bytes > budget || (size_t)packet->size > budget - bytes) return AVERROR(EFBIG);
    bytes += packet->size;
    for (int i = 0; i < packet->side_data_elems; ++i) {
        size_t overhead = sizeof(AVPacketSideData) + AV_INPUT_BUFFER_PADDING_SIZE;
        if (overhead > budget - bytes) return AVERROR(EFBIG);
        bytes += overhead;
        if (packet->side_data[i].size > budget - bytes) return AVERROR(EFBIG);
        bytes += packet->side_data[i].size;
    }
    if (list->bytes > budget - bytes) return AVERROR(EFBIG);
    if (list->count == list->capacity) {
        int capacity = list->capacity ? list->capacity * 2 : 32;
        WebCue *grown = av_realloc_array(list->items, capacity, sizeof(*grown));
        if (!grown) return AVERROR(ENOMEM);
        list->items = grown;
        list->capacity = capacity;
    }
    // A demuxer can return a tiny slice backed by a much larger allocation.
    // Keep exactly the bytes charged above, including decoder side data.
    AVPacket *copy = av_packet_alloc();
    if (!copy || av_new_packet(copy, packet->size) < 0 ||
        av_packet_copy_props(copy, packet) < 0) {
        av_packet_free(&copy);
        return AVERROR(ENOMEM);
    }
    memcpy(copy->data, packet->data, packet->size);
    list->items[list->count++] = (WebCue){copy, start, duration, bytes};
    list->bytes += bytes;
    return 1;
}
