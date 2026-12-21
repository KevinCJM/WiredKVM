/* Single deterministic owner, as in CH32 polling mode. Logical time only.
 * Two real admitted file transactions use nonidentical prehashed WKS5 cells. */
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "bridge.h"
#include "microphone.h"

enum { TICKS = 8192, CELLS = 2*TICKS, CELL = 512 };
static wk407_bridge bridge;
static wk_microphone mic;
static uint8_t (*input[2])[CELL];
static unsigned produced[2], delivered[2], pressure[2];

static void put32(uint8_t *p,uint32_t value) {
    for (unsigned i=0;i<4;i++) p[i]=(uint8_t)(value>>(8*i));
}
static void control(unsigned source,unsigned kind,unsigned origin) {
    uint8_t report[64]={0};memcpy(report,"WKB5",4);
    report[4]=(uint8_t)kind;report[5]=(uint8_t)origin;report[8]=17;
    memset(report+16,(int)origin+1,16);report[32]=1;
    uint32_t crc=UINT32_MAX;
    for (unsigned i=0;i<60;i++) {
        crc^=report[i];
        for (unsigned b=0;b<8;b++) crc=(crc>>1)^((crc&1)?0xedb88320u:0);
    }
    put32(report+60,~crc);assert(wk407_clipboard(&bridge,source,report,sizeof(report)));
}
static uint16_t sample(unsigned frame) {
    return (uint16_t)((frame*109u+7u)^(frame>>5));
}
static void pcm(unsigned tick) {
    if (tick%4==0) {
        uint8_t block[WK_MIC_CHUNK]={'W','K','M','A',1,0,WK_MIC_FRAMES,0};
        put32(block+8,mic.epoch);put32(block+12,tick/4);
        for (unsigned i=0;i<WK_MIC_FRAMES;i++) {
            uint16_t v=sample(tick*WK_MIC_PERIOD+i);
            block[16+2*i]=(uint8_t)v;block[17+2*i]=(uint8_t)(v>>8);
        }
        assert(wk_mic_offer(&mic,block,sizeof(block),tick));
    }
    int16_t out[WK_MIC_PERIOD];
    wk_mic_usb_frame(&mic,(uint16_t)tick,false);wk_mic_tick(&mic,tick);wk_mic_render(&mic,out);
    /* Fifth 4-ms block reaches the 20-ms prefill at virtual t=16ms. */
    for (unsigned i=0;i<WK_MIC_PERIOD;i++)
        assert((uint16_t)out[i]==(tick<16?0:sample((tick-16)*WK_MIC_PERIOD+i)));
    wk_mic_usb_frame(&mic,(uint16_t)tick,true);
}
static void hid(unsigned tick) {
    char payload[76],line[96],expected_ack[32];
    bool keyboard=tick%2!=0;
    int a=keyboard?0:((int)(tick%127)-63);
    int b=keyboard?(tick%4==1?(int)(tick%26)+4:0):((int)(tick%17)-8);
    int n=snprintf(payload,sizeof(payload),"WK1,%u,%c,%d,%d",tick+1,keyboard?'K':'M',a,b);
    n=snprintf(line,sizeof(line),"%s,%02X\n",payload,wk_crc8((const uint8_t *)payload,(size_t)n));
    wk407_control(&bridge,(const uint8_t *)line,(size_t)n,tick);
    n=snprintf(expected_ack,sizeof(expected_ack),"ACK,%u\n",tick+1);
    const wk407_control_packet *reply=wk407_reply_peek(&bridge);
    assert(reply && reply->size==n && !memcmp(reply->bytes,expected_ack,(size_t)n));
    wk407_reply_done(&bridge);
    const wk407_hid_packet *v=wk407_hid_peek(&bridge);
    if (keyboard) {
        const uint8_t key[9]={1,0,0,(uint8_t)b};
        assert(v && v->endpoint==1 && v->size==9 && !memcmp(v->bytes,key,9));wk407_hid_done(&bridge);
        v=wk407_hid_peek(&bridge);
        assert(v && v->size==3 && !memcmp(v->bytes,(uint8_t[]){4,0,0},3));
    } else {
        const uint8_t move[6]={2,0,(uint8_t)a,(uint8_t)b};
        assert(v && v->endpoint==1 && v->size==6 && !memcmp(v->bytes,move,6));
    }
    wk407_hid_done(&bridge);assert(!wk407_hid_peek(&bridge));
}
static void offer_files(unsigned source) {
    for(unsigned i=0;i<8 && produced[source]<CELLS;i++) {
        if(!wk407_bulk_space(&bridge,source)) {pressure[source]++;break;}
        uint8_t *p=input[source][produced[source]];
        /* Exercise both one DMA packet and seven independent fragment calls. */
        if(produced[source]%2) {
            for(unsigned at=0;at<CELL;at+=77) {
                unsigned count=CELL-at<77?CELL-at:77;
                assert(wk407_bulk_accept(&bridge,source,p+at,count));
            }
        } else assert(wk407_bulk_accept(&bridge,source,p,CELL));
        produced[source]++;
    }
}
static void drain(unsigned source,unsigned budget) {
    unsigned dest=1-source;
    for(unsigned i=0;i<budget && delivered[source]<CELLS;i++) {
        const wk407_bulk_packet *v=wk407_bulk_peek(&bridge,dest);
        assert(v && v->size==CELL && !memcmp(v->bytes,input[source][delivered[source]],CELL));
        wk407_bulk_done(&bridge,dest);delivered[source]++;
    }
}
int main(int argc,char **argv) {
    assert(argc==3);wk407_init(&bridge);
    for(unsigned s=0;s<2;s++) {
        FILE *f=fopen(argv[1+s],"rb");assert(f);
        input[s]=malloc((size_t)CELLS*CELL);assert(input[s]);
        assert(fread(input[s],CELL,CELLS,f)==CELLS && fgetc(f)==EOF);fclose(f);
        wk407_connected(&bridge,s,true,0);
    }
    control(0,1,0);control(1,1,1);control(1,2,0);control(0,2,1);
    wk_mic_reset(&mic,true);wk_mic_alt(&mic,true);assert(wk_mic_command(&mic,true,mic.epoch,0));
    for(unsigned t=0;t<TICKS;t++) {
        offer_files(0);offer_files(1);
        /* Simulate periodic audio, keyboard and mouse with file queues full. */
        wk407_tick(&bridge,t);hid(t);pcm(t);
        drain(0,2);drain(1,t%2?4:0);
    }
    assert(mic.accepted==TICKS*WK_MIC_PERIOD && mic.consumed==TICKS*WK_MIC_PERIOD);
    assert(!mic.underruns && !mic.dropped && mic.priming_frames==16*WK_MIC_PERIOD);
    assert(!bridge.rejected && bridge.bulk_high_water==WK407_BULK_SLOTS);
    for(unsigned s=0;s<2;s++) {
        assert(pressure[s]>TICKS/2 && delivered[s]==CELLS && !wk407_bulk_peek(&bridge,s));
        assert(bridge.forwarded[s]==CELLS*CELL);free(input[s]);
    }
    printf("PASS %u simulated ms; %u PCM frames, %u input commands, %u WKS5 cells per direction\n",
           TICKS,mic.consumed,TICKS,CELLS);
}
