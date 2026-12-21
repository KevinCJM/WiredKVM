#ifndef WK_MICROPHONE_H
#define WK_MICROPHONE_H
#include <CoreAudio/CoreAudioTypes.h>
#include <stdbool.h>
#include <stdint.h>

typedef struct wk_mic_audio wk_mic_audio;
/* One tap producer, one USB worker. Each recording uses a fresh instance. */
wk_mic_audio *wk_mic_audio_create(double input_rate);
void wk_mic_audio_destroy(wk_mic_audio *audio);
void wk_mic_audio_push(wk_mic_audio *audio, const AudioBufferList *planes, uint32_t frames);
uint32_t wk_mic_audio_render(wk_mic_audio *audio, int16_t *out, uint32_t capacity, uint32_t board_fill,
                             uint32_t board_target);
uint32_t wk_mic_audio_dropped(const wk_mic_audio *audio);

typedef struct wk_mic_capture wk_mic_capture;
wk_mic_capture *wk_mic_capture_prepare(uint32_t device);
bool wk_mic_capture_start(wk_mic_capture *capture);
wk_mic_audio *wk_mic_capture_fifo(wk_mic_capture *c);
void wk_mic_capture_stop(wk_mic_capture *c);

typedef struct wk_mic_usb wk_mic_usb;
typedef struct {
    uint32_t epoch, queued, capacity, target, consumed, accepted, underruns, overruns;
    bool streaming, enabled, tone;
} wk_mic_device_state;
bool wk_mic_decode_state(const uint8_t *bytes, uint32_t length, wk_mic_device_state *out);
bool wk_mic_encode_block(uint8_t *bytes, uint32_t length, uint32_t epoch, uint32_t sequence,
                         const int16_t *samples, uint32_t frames);
wk_mic_usb *wk_mic_usb_open(void);
void wk_mic_usb_close(wk_mic_usb *port);
bool wk_mic_usb_status(wk_mic_usb *port, wk_mic_device_state *out);
bool wk_mic_usb_begin(wk_mic_usb *port, uint32_t epoch);
bool wk_mic_usb_clear(wk_mic_usb *port, uint32_t epoch);
bool wk_mic_usb_write(wk_mic_usb *port, uint32_t epoch, uint32_t sequence, const int16_t *samples,
                      uint32_t count);
uint32_t wk_mic_usb_max_samples(void);
#endif
