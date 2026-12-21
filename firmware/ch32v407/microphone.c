#include "microphone.h"
#include <string.h>

/* Every caller supplies an index below 2*capacity. */
static unsigned wrap(unsigned index) {return index>=WK_MIC_CAPACITY?index-WK_MIC_CAPACITY:index;}
static uint32_t le32(const uint8_t *p) {
    return (uint32_t)p[0] | (uint32_t)p[1]<<8 | (uint32_t)p[2]<<16 | (uint32_t)p[3]<<24;
}
static void put32(uint8_t *p,uint32_t v) {
    for (unsigned i=0;i<4;i++) p[i]=(uint8_t)(v>>(8*i));
}
static void put16(uint8_t *p,uint16_t v) {p[0]=(uint8_t)v;p[1]=(uint8_t)(v>>8);}

void wk_mic_reset(wk_microphone *m,bool target_reset) {
    if (++m->epoch==0) m->epoch=1;
    m->read=0; m->fill=0; m->enabled=false; m->primed=false; m->ever_primed=false; m->have_sequence=false; m->have_frame=false;
    if (target_reset) m->active=false;
}
void wk_mic_alt(wk_microphone *m,bool active) {
    if (m->active==active) return;
    wk_mic_reset(m,true); m->active=active;
}
bool wk_mic_command(wk_microphone *m,bool begin,uint32_t epoch,uint32_t now) {
#ifdef WK_MIC_TEST_TONE
    if (begin) return false;
#endif
    if (!epoch || epoch!=m->epoch || (begin && !m->active)) return false;
    if (!begin) wk_mic_reset(m,false);
    else if (!m->enabled) {m->enabled=true; m->last_input_ms=now;}
    return true;
}
void wk_mic_tick(wk_microphone *m,uint32_t now) {
    if (m->enabled && (uint32_t)(now-m->last_input_ms)>=250) wk_mic_reset(m,false);
}
bool wk_mic_offer(wk_microphone *m,const uint8_t *p,size_t n,uint32_t now) {
    if (!m->enabled || n!=WK_MIC_CHUNK || memcmp(p,"WKMA",4) ||
        p[4]!=1 || p[5]!=0 || p[6]!=WK_MIC_FRAMES || p[7]!=0 || le32(p+8)!=m->epoch) return false;
    uint32_t seq=le32(p+12);
    if (m->have_sequence) {
        uint32_t delta=seq-m->sequence;
        if (!delta || delta>=0x80000000u) return false;
    }
    m->have_sequence=true; m->sequence=seq; m->last_input_ms=now;
    /* Keep newest speech on an overrun. Absolute latency stays bounded. */
    unsigned excess=(unsigned)m->fill+WK_MIC_FRAMES;
    if (excess>WK_MIC_CAPACITY) {
        unsigned drop=excess-WK_MIC_CAPACITY;
        m->read=wrap(m->read+drop); m->fill-=drop; m->dropped+=drop;
    }
    unsigned tail=wrap(m->read+m->fill);
    for (unsigned i=0;i<WK_MIC_FRAMES;i++,p+=2)
        m->ring[wrap(tail+i)]=(int16_t)((uint16_t)p[16]|((uint16_t)p[17]<<8));
    m->fill+=WK_MIC_FRAMES; m->accepted+=WK_MIC_FRAMES;
    if (m->fill>=WK_MIC_TARGET) m->primed=m->ever_primed=true;
    return true;
}
void wk_mic_usb_frame(wk_microphone *m,uint16_t frame,bool complete) {
    frame&=2047;
    if (!m->active) return;
    if (!m->have_frame || frame!=m->frame_no) {
        if (m->have_frame && m->frame_expected) {
            unsigned elapsed=(frame-m->frame_no)&2047u;
            unsigned lost=(elapsed-(unsigned)m->frame_complete)*WK_MIC_PERIOD;
            m->underruns+=lost;m->missed_frames+=lost;
        }
        m->have_frame=true;m->frame_no=frame;m->frame_complete=false;
#ifdef WK_MIC_TEST_TONE
        m->frame_expected=true;
#else
        m->frame_expected=m->enabled && m->ever_primed;
#endif
    }
    if (complete && !m->frame_complete) {
        m->frame_complete=true;m->consumed+=WK_MIC_PERIOD;
    }
}
void wk_mic_render(wk_microphone *m,int16_t out[WK_MIC_PERIOD]) {
    memset(out,0,WK_MIC_PERIOD*sizeof(*out));
    if (!m->active) return;
#ifdef WK_MIC_TEST_TONE
    /* Fixed 1 kHz at -18 dBFS peak. This opt-in build never sends live PCM. */
    static const int16_t sine[12]={0,534,1059,1567,2048,2494,2896,3250,3547,3784,3956,4061};
    for (unsigned i=0;i<WK_MIC_PERIOD;i++) {
        unsigned phase=m->tone_phase++%48u, q=phase%24u;
        int16_t v=q==12?4096:sine[q<12?q:24-q];out[i]=phase<24?v:-v;
    }
#else
    if (!m->enabled) return;
    if (!m->primed) {
        if (m->ever_primed) m->underruns+=WK_MIC_PERIOD;
        else m->priming_frames+=WK_MIC_PERIOD;
        return;
    }
    unsigned count=m->fill<WK_MIC_PERIOD?m->fill:WK_MIC_PERIOD;
    for (unsigned i=0;i<count;i++) {
        out[i]=m->ring[m->read]; m->read=wrap(m->read+1);
    }
    m->fill-=count;
    if (count<WK_MIC_PERIOD) {m->underruns+=WK_MIC_PERIOD-count; m->primed=false;}
#endif
}
void wk_mic_status(const wk_microphone *m,uint8_t out[WK_MIC_STATE_SIZE]) {
    memcpy(out,"WKMS",4);out[4]=1;out[5]=m->active|(m->enabled<<1);
#ifdef WK_MIC_TEST_TONE
    out[5]|=4;
#endif
    put16(out+6,m->fill);put32(out+8,m->epoch);put32(out+12,m->consumed);
    put32(out+16,m->underruns);put32(out+20,m->dropped);put32(out+24,m->accepted);
    put16(out+28,WK_MIC_CAPACITY);put16(out+30,WK_MIC_TARGET);
}
