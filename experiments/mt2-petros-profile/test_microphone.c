#include "microphone.h"
#include <assert.h>
#include <string.h>
static wk_microphone m;
static int16_t samples[WK_MIC_PERIOD];
#ifndef WK_MIC_TEST_TONE
static uint8_t packet[WK_MIC_CHUNK]={'W','K','M','A',1,0,WK_MIC_FRAMES,0};
static void wr32(uint8_t *p,uint32_t v) {for(unsigned i=0;i<4;i++)p[i]=(uint8_t)(v>>(i*8));}
static bool offer(uint32_t epoch, uint32_t seq,uint32_t now) {
    wr32(packet+8,epoch);wr32(packet+12,seq);
    for(unsigned i=0;i<WK_MIC_FRAMES;i++) {
        uint16_t value=(uint16_t)(seq*WK_MIC_FRAMES+i);
        packet[16+i*2]=(uint8_t)value;packet[17+i*2]=(uint8_t)(value>>8);
    }
    return wk_mic_offer(&m,packet,sizeof(packet),now);
}
#endif
int main(void) {
    wk_mic_reset(&m,true);
    assert(m.epoch && !m.active && !wk_mic_command(&m,true,m.epoch,1));
    wk_mic_alt(&m,true);
#ifdef WK_MIC_TEST_TONE
    assert(!wk_mic_command(&m,true,m.epoch,1));
    wk_mic_render(&m,samples);
    assert(samples[0]==0 && samples[12]==4096 && samples[24]==0 && samples[36]==-4096);
    int16_t again[WK_MIC_PERIOD];wk_mic_render(&m,again);assert(!memcmp(again,samples,sizeof(again)));
#else
    wk_mic_render(&m,samples);assert(!samples[12] && !m.primed);
    assert(!offer(m.epoch,0,1));
    assert(wk_mic_command(&m,true,m.epoch,2));assert(!offer(m.epoch-1,0,2));
    for(unsigned seq=1;seq<=5;seq++) assert(offer(m.epoch,seq,3));
    assert(m.primed && !offer(m.epoch,5,3) && !offer(m.epoch,4,3));
    wk_mic_render(&m,samples);
    for(unsigned i=0;i<WK_MIC_PERIOD;i++)assert(samples[i]==(int16_t)(WK_MIC_FRAMES+i));
    wk_mic_usb_frame(&m,2047,true);wk_mic_usb_frame(&m,0,false);
    wk_mic_usb_frame(&m,2,true);assert(m.missed_frames==96 && m.underruns==96 && m.consumed==96);
    wk_mic_usb_frame(&m,2,true);assert(m.consumed==96);
    for(unsigned seq=6;seq<=30;seq++)assert(offer(m.epoch,seq,4));
    assert(m.fill==WK_MIC_CAPACITY && m.dropped>0);
    for(unsigned block=0;block<WK_MIC_CAPACITY/WK_MIC_PERIOD;block++) {
        wk_mic_render(&m,samples);
        for(unsigned i=0;i<WK_MIC_PERIOD;i++)
            assert(samples[i]==(int16_t)(31*WK_MIC_FRAMES-WK_MIC_CAPACITY+block*WK_MIC_PERIOD+i));
    }
    wk_mic_render(&m,samples);assert(!m.primed && m.underruns==144);
    wk_mic_render(&m,samples);assert(m.underruns==192);
    uint32_t epoch=m.epoch;
    assert(wk_mic_command(&m,false,epoch,5) && !m.fill && m.active && m.epoch!=epoch);
    assert(!wk_mic_command(&m,true,epoch,6));
    assert(wk_mic_command(&m,true,m.epoch,UINT32_MAX-9));
    assert(offer(m.epoch,UINT32_MAX,0) && offer(m.epoch,0,1));
    assert(!wk_mic_offer(&m,packet,sizeof(packet)-1,100));
    wk_mic_tick(&m,250);assert(m.enabled);
    wk_mic_tick(&m,251);assert(!m.enabled && !m.fill && m.active);
#endif
    wk_mic_alt(&m,false);wk_mic_render(&m,samples);
    for(unsigned i=0;i<WK_MIC_PERIOD;i++) assert(samples[i]==0);
    uint8_t status[32];wk_mic_status(&m,status);
    assert(!memcmp(status,"WKMS",4) && status[4]==1 && !(status[5]&3));
    assert((status[28]|status[29]<<8)==1920 && (status[30]|status[31]<<8)==960);
    return 0;
}
