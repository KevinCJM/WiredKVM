#include "Microphone.h"
#include <math.h>
#include <stdatomic.h>
#include <stdlib.h>

enum { QUEUE = 32768, TAPS = 32, PHASES = 256 };
struct wk_mic_audio {
    _Atomic uint64_t written, read;
    _Atomic uint32_t dropped;
    double input_rate, position, ppm, filtered;
    uint32_t limit;
    float coefficients[PHASES][TAPS];
    float samples[QUEUE];
};

wk_mic_audio *wk_mic_audio_create(double rate) {
    if (!isfinite(rate) || rate < 8000 || rate > 192000)
        return NULL;
    wk_mic_audio *a = calloc(1, sizeof(*a));
    if (!a)
        return NULL;
    atomic_init(&a->written, 0);
    atomic_init(&a->read, 0);
    atomic_init(&a->dropped, 0);
    a->input_rate = rate;
    a->limit = (uint32_t)ceil(rate * 0.040);
    a->position = TAPS / 2 - 1;
    /* Precompute a normalized low-pass kernel; sample-rate changes never
       allocate or calculate trigonometry inside the capture callback. */
    double cutoff = 0.94 * fmin(1.0, 48000.0 / rate);
    for (unsigned p = 0; p < PHASES; p++) {
        double sum = 0;
        for (unsigned i = 0; i < TAPS; i++) {
            double x = (double)i - (TAPS / 2 - 1) - (double)p / PHASES;
            double window = 0.5 - 0.5 * cos(2 * M_PI * (i + 0.5) / TAPS);
            double k = (fabs(x) < 1e-10 ? cutoff : sin(M_PI * x * cutoff) / (M_PI * x)) * window;
            a->coefficients[p][i] = (float)k;
            sum += k;
        }
        for (unsigned i = 0; i < TAPS; i++)
            a->coefficients[p][i] /= (float)sum;
    }
    return a;
}
void wk_mic_audio_destroy(wk_mic_audio *a) { free(a); }

void wk_mic_audio_push(wk_mic_audio *a, const AudioBufferList *planes, uint32_t frames) {
    if (!a || !planes || !planes->mNumberBuffers || !frames)
        return;
    uint32_t channels = 0;
    for (uint32_t j = 0; j < planes->mNumberBuffers; j++) {
        const AudioBuffer *b = &planes->mBuffers[j];
        if (!b->mData || b->mNumberChannels == 0 ||
            b->mDataByteSize / (sizeof(float) * b->mNumberChannels) < frames)
            return;
        channels += b->mNumberChannels;
    }
    uint64_t w = atomic_load_explicit(&a->written, memory_order_relaxed);
    uint64_t r = atomic_load_explicit(&a->read, memory_order_acquire);
    /* Some Bluetooth devices deliver a single slice longer than 40 ms.
       Accommodate one such slice and FIR history; never queue two stale slices. */
    uint64_t limit = fmin(QUEUE, fmax(a->limit, (double)frames + TAPS));
    if (w - r + frames > limit) {
        atomic_fetch_add_explicit(&a->dropped, frames, memory_order_relaxed);
        return;
    }
    for (uint32_t i = 0; i < frames; i++) {
        float mono = 0;
        for (uint32_t j = 0; j < planes->mNumberBuffers; j++) {
            const AudioBuffer *b = &planes->mBuffers[j];
            const float *row = (const float *)b->mData + (size_t)i * b->mNumberChannels;
            for (uint32_t k = 0; k < b->mNumberChannels; k++)
                mono += row[k];
        }
        a->samples[(w + i) % QUEUE] = isfinite(mono) ? mono / channels : 0;
    }
    atomic_store_explicit(&a->written, w + frames, memory_order_release);
}

uint32_t wk_mic_audio_render(wk_mic_audio *a, int16_t *out, uint32_t count, uint32_t fill, uint32_t target) {
    if (!a || !out || !count)
        return 0;
    uint64_t r = atomic_load_explicit(&a->read, memory_order_relaxed);
    uint64_t w = atomic_load_explicit(&a->written, memory_order_acquire);
    uint64_t pending = w - r;
    /* Correct clock drift slowly. Remove the tap block's typical few ms of
       backlog from the estimate. A USB burst must not modulate pitch. */
    double total = fill + (double)pending * 48000.0 / a->input_rate;
    double error = total - target - 384;
    double correction = fmax(-2000, fmin(2000, a->ppm + a->filtered * 1.5));
    double step = a->input_rate / 48000.0 * (1 + correction / 1e6);
    uint32_t n = 0;
    while (n < count) {
        uint64_t whole = (uint64_t)a->position;
        uint64_t first = whole - (TAPS / 2 - 1);
        if (first + TAPS > pending)
            break;
        uint32_t phase = (uint32_t)((a->position - (double)whole) * PHASES);
        const float *coeff = a->coefficients[phase];
        float v = 0;
        for (unsigned i = 0; i < TAPS; i++)
            v += coeff[i] * a->samples[(r + first + i) % QUEUE];
        out[n++] = (int16_t)lrintf(fminf(32767, fmaxf(-32768, v * 32768)));
        a->position += step;
    }
    /* Integrate clock error over delivered frames, never over worker polls. */
    double elapsed = (double)n / 48000;
    a->filtered += (1 - exp(-elapsed)) * (error - a->filtered);
    a->ppm = fmax(-1500, fmin(1500, a->ppm + a->filtered * elapsed * 0.12));
    uint64_t advance = (uint64_t)a->position - (TAPS / 2 - 1);
    a->position -= advance;
    atomic_store_explicit(&a->read, r + advance, memory_order_release);
    return n;
}
uint32_t wk_mic_audio_dropped(const wk_mic_audio *a) {
    return atomic_load_explicit(&a->dropped, memory_order_relaxed);
}
