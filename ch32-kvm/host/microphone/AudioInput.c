#include "Microphone.h"
#include <AudioUnit/AudioUnit.h>
#include <stdlib.h>

struct wk_mic_capture {
    AudioUnit unit;
    wk_mic_audio *fifo;
    float *buffer;
    UInt32 channels, max_frames;
};

static OSStatus capture(void *ref, AudioUnitRenderActionFlags *flags, const AudioTimeStamp *timestamp,
                        UInt32 bus, UInt32 frames, AudioBufferList *unused) {
    (void)unused;
    wk_mic_capture *c = ref;
    if (frames > c->max_frames || !frames)
        return kAudioUnitErr_TooManyFramesToProcess;
    AudioBufferList list = {.mNumberBuffers = 1,
                            .mBuffers = {{.mNumberChannels = c->channels,
                                          .mDataByteSize = sizeof(float) * frames * c->channels,
                                          .mData = c->buffer}}};
    OSStatus rc = AudioUnitRender(c->unit, flags, timestamp, bus, frames, &list);
    if (rc == noErr)
        wk_mic_audio_push(c->fifo, &list, frames);
    return rc;
}
bool wk_mic_capture_start(wk_mic_capture *c) { return c && AudioOutputUnitStart(c->unit) == noErr; }
wk_mic_audio *wk_mic_capture_fifo(wk_mic_capture *c) { return c->fifo; }

void wk_mic_capture_stop(wk_mic_capture *c) {
    if (!c)
        return;
    if (c->unit) {
        AudioOutputUnitStop(c->unit);
        AudioUnitUninitialize(c->unit);
        AudioComponentInstanceDispose(c->unit);
    }
    wk_mic_audio_destroy(c->fifo);
    free(c->buffer);
    free(c);
}
wk_mic_capture *wk_mic_capture_prepare(UInt32 device) {
    if (!device)
        return NULL;
    AudioComponentDescription desc = {.componentType = kAudioUnitType_Output,
                                      .componentSubType = kAudioUnitSubType_HALOutput,
                                      .componentManufacturer = kAudioUnitManufacturer_Apple};
    AudioComponent component = AudioComponentFindNext(NULL, &desc);
    if (!component)
        return NULL;
    wk_mic_capture *c = calloc(1, sizeof(*c));
    if (!c)
        return NULL;
    UInt32 on = 1, off = 0, n = sizeof(AudioStreamBasicDescription);
    AudioStreamBasicDescription format = {0};
    if (AudioComponentInstanceNew(component, &c->unit) ||
        AudioUnitSetProperty(c->unit, kAudioOutputUnitProperty_EnableIO, kAudioUnitScope_Input, 1, &on,
                             sizeof(on)) ||
        AudioUnitSetProperty(c->unit, kAudioOutputUnitProperty_EnableIO, kAudioUnitScope_Output, 0, &off,
                             sizeof(off)) ||
        AudioUnitSetProperty(c->unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                             &device, sizeof(device)) ||
        AudioUnitGetProperty(c->unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 1, &format, &n))
        goto failed;
    c->channels = format.mChannelsPerFrame;
    if (!c->channels || c->channels > 128)
        goto failed;
    c->fifo = wk_mic_audio_create(format.mSampleRate);
    if (!c->fifo)
        goto failed;
    AudioStreamBasicDescription client = {.mSampleRate = format.mSampleRate,
                                          .mFormatID = kAudioFormatLinearPCM,
                                          .mFormatFlags = kAudioFormatFlagsNativeFloatPacked,
                                          .mBytesPerPacket = sizeof(float) * c->channels,
                                          .mFramesPerPacket = 1,
                                          .mBytesPerFrame = sizeof(float) * c->channels,
                                          .mChannelsPerFrame = c->channels,
                                          .mBitsPerChannel = 32};
    AURenderCallbackStruct callback = {capture, c};
    if (AudioUnitSetProperty(c->unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 1, &client,
                             sizeof(client)) ||
        AudioUnitSetProperty(c->unit, kAudioOutputUnitProperty_SetInputCallback, kAudioUnitScope_Global, 0,
                             &callback, sizeof(callback)) ||
        AudioUnitInitialize(c->unit))
        goto failed;
    n = sizeof(c->max_frames);
    if (AudioUnitGetProperty(c->unit, kAudioUnitProperty_MaximumFramesPerSlice, kAudioUnitScope_Global, 0,
                             &c->max_frames, &n) ||
        !c->max_frames || c->max_frames > 32768)
        goto failed;
    c->buffer = calloc((size_t)c->max_frames * c->channels, sizeof(float));
    if (!c->buffer)
        goto failed;
    return c;
failed:
    wk_mic_capture_stop(c);
    return NULL;
}
