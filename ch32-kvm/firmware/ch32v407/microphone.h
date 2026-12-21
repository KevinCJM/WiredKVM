#ifndef WK407_MICROPHONE_H
#define WK407_MICROPHONE_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* WKMA and WKMS use little endian on the wire. One WKMA is one bulk transfer. */
enum { WK_MIC_FRAMES=192, WK_MIC_CHUNK=400, WK_MIC_PERIOD=48,
       WK_MIC_CAPACITY=1920, WK_MIC_TARGET=960, WK_MIC_STATE_SIZE=32 };
typedef struct {
    int16_t ring[WK_MIC_CAPACITY];
    uint16_t read, fill;
    uint32_t epoch, sequence, accepted, dropped, consumed, underruns, last_input_ms;
    uint32_t missed_frames, priming_frames;
    uint16_t frame_no;
    bool active, enabled, have_sequence, primed, ever_primed, have_frame, frame_complete, frame_expected;
#ifdef WK_MIC_TEST_TONE
    unsigned tone_phase;
#endif
} wk_microphone;

void wk_mic_reset(wk_microphone *, bool target_reset);
void wk_mic_alt(wk_microphone *, bool active);
bool wk_mic_command(wk_microphone *, bool begin, uint32_t epoch, uint32_t now);
bool wk_mic_offer(wk_microphone *, const uint8_t *, size_t, uint32_t now);
void wk_mic_tick(wk_microphone *, uint32_t now);
void wk_mic_usb_frame(wk_microphone *, uint16_t frame, bool complete);
void wk_mic_render(wk_microphone *, int16_t out[WK_MIC_PERIOD]);
void wk_mic_status(const wk_microphone *, uint8_t out[WK_MIC_STATE_SIZE]);
#endif
