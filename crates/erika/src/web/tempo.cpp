/* SoundTouch tempo (pitch-preserving rate) bridge for the browser worker.
 * Mirrors the native AudioTempoProcessor settings in crates/erika/src/audio.rs
 * (quickseek off, automatic sequence/seek window, 8 ms overlap). Samples are
 * interleaved float32; the processor is streaming: put() audio in, receive()
 * stretched audio out, flush() at end of stream, destroy() on seek/track/rate
 * change. */
#include <cmath>
#include "SoundTouch.h"

namespace {

constexpr int SOUNDTOUCH_MIN_SAMPLE_RATE = 8000;
constexpr int SOUNDTOUCH_MAX_SAMPLE_RATE = 192000;
constexpr int SOUNDTOUCH_MIN_CHANNELS = 1;
constexpr int SOUNDTOUCH_MAX_CHANNELS = 16;

int clamp_int(int value, int min_value, int max_value) {
    if (value < min_value) {
        return min_value;
    }
    if (value > max_value) {
        return max_value;
    }
    return value;
}

} // namespace

extern "C" {

void *erika_tempo_create(int sample_rate, int channels) {
    auto *st = new soundtouch::SoundTouch();
    st->setSampleRate(
        (uint)clamp_int(sample_rate, SOUNDTOUCH_MIN_SAMPLE_RATE, SOUNDTOUCH_MAX_SAMPLE_RATE));
    st->setChannels(
        (uint)clamp_int(channels, SOUNDTOUCH_MIN_CHANNELS, SOUNDTOUCH_MAX_CHANNELS));
    st->setSetting(SETTING_USE_QUICKSEEK, 0);
    st->setSetting(SETTING_SEQUENCE_MS, 0);
    st->setSetting(SETTING_SEEKWINDOW_MS, 0);
    st->setSetting(SETTING_OVERLAP_MS, 8);
    return st;
}

void erika_tempo_set_tempo(void *st, double tempo) {
    ((soundtouch::SoundTouch *)st)->setTempo(tempo);
}

void erika_tempo_put(void *st, const float *samples, int frames) {
    ((soundtouch::SoundTouch *)st)->putSamples(samples, (uint)frames);
}

int erika_tempo_receive(void *st, float *out, int max_frames) {
    auto *processor = (soundtouch::SoundTouch *)st;
    const int frames = (int)processor->receiveSamples(out, (uint)max_frames);
    const int total = frames * (int)processor->numChannels();
    for (int i = 0; i < total; ++i) {
        const float sample = out[i];
        if (!std::isfinite(sample)) {
            out[i] = 0.0f;
        } else if (sample > 1.0f) {
            out[i] = 1.0f;
        } else if (sample < -1.0f) {
            out[i] = -1.0f;
        }
    }
    return frames;
}

void erika_tempo_flush(void *st) {
    ((soundtouch::SoundTouch *)st)->flush();
}

void erika_tempo_destroy(void *st) {
    delete (soundtouch::SoundTouch *)st;
}

} // extern "C"
