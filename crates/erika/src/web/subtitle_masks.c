#include "subtitle_track.h"

// The Web build statically links the pinned libass. These two internal
// functions keep the previous masks alive during comparison, preventing
// false hits when the allocator recycles a bitmap address. Other builds
// and future libass versions use only the public change indication.
#if defined(__EMSCRIPTEN__) && LIBASS_VERSION == 0x01705000
#define ERIKA_ASS_FRAME_REFS 1
void ass_frame_ref(ASS_Image *image);
void ass_frame_unref(ASS_Image *image);

static int same_masks(const ASS_Image *a, const ASS_Image *b) {
    while (a && b) {
        if (a->bitmap != b->bitmap || a->w != b->w ||
            a->h != b->h || a->stride != b->stride) return 0;
        a = a->next;
        b = b->next;
    }
    return !a && !b;
}

// Bound both the retained mask footprint and the number of textures.
// Larger lists still render normally using the active texture set alone.
static int cacheable(const ASS_Image *frame) {
    uint64_t bytes = 0;
    unsigned count = 0;
    for (const ASS_Image *p = frame; p; p = p->next) {
        bytes += (uint64_t)p->stride * p->h;
        if (++count > 64 || bytes > 2 * 1024 * 1024) return 0;
    }
    return 1;
}

static void remember(WebMaskHistory *history, ASS_Image *frame, int *changed) {
    WebMaskEntry *last = &history->entries[history->current];
    if (last->images && same_masks(last->images, frame)) {
        // Positions and tint are read again independently by the renderer.
        if (*changed) *changed = 1;
        return;
    }
    for (unsigned i = 0; i < WEB_MASK_SLOTS; ++i) {
        WebMaskEntry *entry = &history->entries[i];
        if (entry == last || !entry->images || !same_masks(entry->images, frame)) continue;
        // Single-threaded, one WASM instance per player. The key outlives a
        // track switch and never depends on a pointer after releasing it.
        static double next_key = 1;
        if (!entry->key) entry->key = next_key++;
        history->current = i;
        return;
    }
    history->current = history->next;
    history->next = (history->next + 1) % WEB_MASK_SLOTS;
    WebMaskEntry *entry = &history->entries[history->current];
    ass_frame_ref(frame);
    ass_frame_unref(entry->images);
    *entry = (WebMaskEntry){ .images = frame };
}
#endif

void web_subtitle_clear_masks(WebSubtitleTrack *active) {
#ifdef ERIKA_ASS_FRAME_REFS
    for (unsigned i = 0; i < WEB_MASK_SLOTS; ++i)
        ass_frame_unref(active->masks.entries[i].images);
    active->masks = (WebMaskHistory){0};
#endif
}

ASS_Image *web_subtitle_render(WebSubtitleTrack *active, ASS_Renderer *renderer,
                               long long now, int *changed) {
    ASS_Image *frame = ass_render_frame(renderer, active->track, now, changed);
#ifdef ERIKA_ASS_FRAME_REFS
    if (frame && *changed < 2 && active->masks.entries[active->masks.current].images)
        return frame;
    if (frame && cacheable(frame)) {
        if (!active->masks.entries[active->masks.current].images) *changed = 2;
        remember(&active->masks, frame, changed);
    } else {
        web_subtitle_clear_masks(active);
    }
#endif
    return frame;
}
