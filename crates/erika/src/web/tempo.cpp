/* SoundTouch tempo (pitch-preserving rate) bridge for the browser worker.
 * Mirrors the native AudioTempoProcessor settings in crates/erika/src/audio.rs
 * (sequence 25 ms, seek window 12 ms, overlap 6 ms). Samples are interleaved
 * float32; the processor is streaming: put() audio in, receive() stretched
 * audio out, flush() at end of stream, destroy() on seek/track/rate change. */
#include "SoundTouch.h"

extern "C" {

void *erika_tempo_create(int sample_rate, int channels) {
    auto *st = new soundtouch::SoundTouch();
    st->setSampleRate(sample_rate);
    st->setChannels(channels);
    st->setSetting(SETTING_USE_QUICKSEEK, 1);
    st->setSetting(SETTING_SEQUENCE_MS, 25);
    st->setSetting(SETTING_SEEKWINDOW_MS, 12);
    st->setSetting(SETTING_OVERLAP_MS, 6);
    return st;
}

void erika_tempo_set_tempo(void *st, double tempo) {
    ((soundtouch::SoundTouch *)st)->setTempo(tempo);
}

void erika_tempo_put(void *st, const float *samples, int frames) {
    ((soundtouch::SoundTouch *)st)->putSamples(samples, (uint)frames);
}

int erika_tempo_receive(void *st, float *out, int max_frames) {
    return (int)((soundtouch::SoundTouch *)st)->receiveSamples(out, (uint)max_frames);
}

void erika_tempo_flush(void *st) {
    ((soundtouch::SoundTouch *)st)->flush();
}

void erika_tempo_destroy(void *st) {
    delete (soundtouch::SoundTouch *)st;
}

} // extern "C"
