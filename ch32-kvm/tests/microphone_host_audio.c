/* Offline tests. No call opens a device, USB interface, or audio unit. */
#include "../firmware/ch32v407/microphone.h"
#include "../host/microphone/Microphone.h"
#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void push(wk_mic_audio *audio, float *samples, unsigned count, unsigned channels) {
    AudioBufferList list = {.mNumberBuffers = 1,
                            .mBuffers = {{.mNumberChannels = channels,
                                          .mDataByteSize = count * channels * sizeof(float),
                                          .mData = samples}}};
    wk_mic_audio_push(audio, &list, count);
}

static void test_wire(void) {
    uint8_t state[32] = {'W',  'K',  'M',  'S', 1, 3,    0x00, 0x02, 0x12, 0x34, 0x56,
                         0x78, 0x11, 0,    0,   0, 0x22, 0,    0,    0,    0x33, 0,
                         0,    0,    0x44, 0,   0, 0,    0x80, 0x07, 0xc0, 0x03};
    wk_mic_device_state decoded;
    assert(wk_mic_decode_state(state, sizeof(state), &decoded));
    assert(decoded.streaming && decoded.enabled && !decoded.tone);
    assert(decoded.epoch == 0x78563412 && decoded.queued == 512 && decoded.target == 960 &&
           decoded.capacity == 1920);
    assert(decoded.consumed == 0x11 && decoded.underruns == 0x22 && decoded.overruns == 0x33 &&
           decoded.accepted == 0x44);
    assert(!wk_mic_decode_state(state, 31, &decoded));
    state[5] = 8;
    assert(!wk_mic_decode_state(state, 32, &decoded));
    state[5] = 1;
    state[7] = 8;
    assert(!wk_mic_decode_state(state, 32, &decoded));
    int16_t samples[192] = {-32768, 32767, -1};
    uint8_t wire[400] = {0};
    const uint8_t expected[] = {'W',  'K',  'M',  'A',  1,    0, 192,  0,    0x78, 0x56, 0x34,
                                0x12, 0xef, 0xcd, 0xab, 0x89, 0, 0x80, 0xff, 0x7f, 0xff, 0xff};
    assert(wk_mic_usb_max_samples() == 192);
    assert(wk_mic_encode_block(wire, sizeof(wire), 0x12345678, 0x89abcdef, samples, 192));
    assert(!memcmp(wire, expected, sizeof(expected)) && wire[399] == 0);
    assert(!wk_mic_encode_block(wire, sizeof(wire), 0, 1, samples, 192));
    assert(!wk_mic_encode_block(wire, sizeof(wire) - 1, 1, 1, samples, 192));
    assert(!wk_mic_encode_block(wire, sizeof(wire), 1, 1, samples, 191));
}

static void test_pcm_across_firmware(void) {
    wk_microphone board = {0};
    wk_mic_alt(&board, true);
    const uint32_t epoch = board.epoch;
    assert(wk_mic_command(&board, true, epoch, 0));
    int16_t samples[192], played[48];
    uint8_t wire[400];
    for (unsigned i = 0; i < 192; i++)
        samples[i] = (int16_t)((i - 96) * 97);
    for (uint32_t seq = 0; seq < 5; seq++) {
        assert(wk_mic_encode_block(wire, sizeof(wire), epoch, seq, samples, 192));
        assert(wk_mic_offer(&board, wire, sizeof(wire), seq * 4));
    }
    for (unsigned i = 0; i < 4; i++) {
        wk_mic_render(&board, played);
        assert(memcmp(played, samples + 48 * i, sizeof(played)) == 0);
    }
    assert(wk_mic_command(&board, false, epoch, 20));
    assert(!wk_mic_offer(&board, wire, sizeof(wire), 20));
    wk_mic_render(&board, played);
    for (unsigned i = 0; i < 48; i++)
        assert(played[i] == 0);
}

static void test_tone(double rate) {
    wk_mic_audio *audio = wk_mic_audio_create(rate);
    assert(audio);
    float input[512];
    int16_t output[192];
    int crossings = 0;
    int16_t previous = 0;
    unsigned frames = 0;
    for (unsigned block = 0; block < 200; block++) {
        for (unsigned i = 0; i < 256; i++) {
            const double t = (block * 256 + i) / rate;
            input[i * 2] = (float)(0.8 * sin(2 * M_PI * 1000 * t));
            input[i * 2 + 1] = 0;
        }
        push(audio, input, 256, 2);
        unsigned n;
        while ((n = wk_mic_audio_render(audio, output, 192, 960, 960)) > 0) {
            for (unsigned i = 0; i < n; i++) {
                assert(abs(output[i]) <= 14000);
                if (previous <= 0 && output[i] > 0)
                    crossings++;
                previous = output[i];
            }
            frames += n;
        }
    }
    assert(frames > 10000 && fabs(crossings * 48000.0 / frames - 1000) < 5 &&
           wk_mic_audio_dropped(audio) == 0);
    wk_mic_audio_destroy(audio);
}

static void test_ring(void) {
    assert(!wk_mic_audio_create(0) && !wk_mic_audio_create(NAN));
    wk_mic_audio *audio = wk_mic_audio_create(48000);
    float in[256] = {0};
    int16_t out[192];
    for (unsigned i = 0; i < 50; i++)
        push(audio, in, 256, 1);
    assert(wk_mic_audio_dropped(audio) > 0);
    wk_mic_audio_destroy(audio);
    audio = wk_mic_audio_create(48000);
    assert(wk_mic_audio_dropped(audio) == 0 && wk_mic_audio_render(audio, out, 192, 960, 960) == 0);
    wk_mic_audio_destroy(audio);
}

/* Every 4 ms the capture clock produces an independent number of frames.
   Mini consumes from its own 48 kHz clock after the firmware's 960-frame
   priming threshold. The host polls the board every 12 ms. */
static void test_drift(double ppm) {
    wk_mic_audio *audio = wk_mic_audio_create(48000);
    float in[200] = {0};
    int16_t block[192];
    uint8_t packet[WK_MIC_CHUNK], status[WK_MIC_STATE_SIZE];
    wk_microphone board = {0};
    wk_mic_device_state state;
    wk_mic_alt(&board, true);
    wk_mic_status(&board, status);
    assert(wk_mic_decode_state(status, sizeof(status), &state));
    assert(state.streaming && !state.enabled && state.capacity == WK_MIC_CAPACITY);
    assert(wk_mic_command(&board, true, state.epoch, 0));
    unsigned estimated = 0, used = 0, next = 0, high = 0, low = state.capacity, last_poll = 0;
    double phase = 0;
    for (unsigned tick = 0; tick < 1800000; tick++) {
        int16_t speaker[WK_MIC_PERIOD];
        wk_mic_tick(&board, tick);
        wk_mic_usb_frame(&board, tick, true);
        wk_mic_render(&board, speaker);
        if (tick % 4 == 0) {
            phase += 192.0 * (1.0 + ppm / 1000000.0);
            unsigned count = (unsigned)phase;
            phase -= count;
            push(audio, in, count, 1);
        }
        // Apart from the regular 2 ms worker timer, inject an 8 ms scheduling
        // delay once per second. Use the real firmware ring and packet parser.
        if (tick % 2 == 0 && tick % 1000 >= 8) {
            unsigned consumed = 48 * (tick - last_poll);
            last_poll = tick;
            estimated = estimated < consumed ? 0 : estimated - consumed;
            if (tick % 12 == 0) {
                wk_mic_status(&board, status);
                assert(wk_mic_decode_state(status, sizeof(status), &state));
                estimated = state.queued;
            }
            for (unsigned j = 0; j < 4 && estimated + 192 <= state.target + 192; j++) {
                used += wk_mic_audio_render(audio, block + used, 192 - used, estimated, state.target);
                if (used < 192)
                    break;
                assert(wk_mic_encode_block(packet, sizeof(packet), state.epoch, next++, block, 192));
                assert(wk_mic_offer(&board, packet, sizeof(packet), tick));
                used = 0;
                estimated += 192;
            }
        }
        if (tick > 30000) {
            if (board.fill > high)
                high = board.fill;
            if (board.fill < low)
                low = board.fill;
        }
    }
    printf("1800s %.0f ppm: FIFO %u..%u, underrun %u, overrun %u, accepted %u\n", ppm, low, high,
           board.underruns, board.dropped, board.accepted);
    assert(board.primed && board.underruns == 0 && low >= 96 && high <= state.capacity &&
           board.dropped == 0 && wk_mic_audio_dropped(audio) == 0 && board.accepted > 86390000u);
    assert(wk_mic_command(&board, false, state.epoch, 1800000));
    assert(!wk_mic_offer(&board, packet, sizeof(packet), 1800000));
    wk_mic_audio_destroy(audio);
}

int main(void) {
    test_wire();
    test_pcm_across_firmware();
    test_ring();
    test_tone(44100);
    test_tone(48000);
    test_tone(96000);
    test_drift(-500);
    test_drift(500);
    return 0;
}
