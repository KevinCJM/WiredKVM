/* Reuse WCH's isolated register-boundary fixture. Exercise the real WCH
 * control dispatcher and FS/HS transfer assembly, with no USB device access. */
#define main existing_bulk_fixture
#include "test_bulk_rx_sdk.c"
#undef main
#include "microphone.h"
usbd_handle_t usbhs2d_handle;
static usbd_handle_t *handles[2]={&h,&usbhs2d_handle};
static bool busy[2][8],armed[2][8];
static struct {bool online[2],target_used;} bridge;
static struct {uint8_t INT_EN,INT_FG;} registers;
#define USBHS2D (&registers)
#define USBHS_UDIF_RX_SOF 32
#define USBHS_UDIE_SOF_ACT 32
static uint32_t wk407_now_ms(void){return 42;}
#include "microphone_usb.h"

static uint8_t wire[400]={'W','K','M','A',1,0,192,0};
static unsigned pcm_callbacks,clock_requests,iso_opens;
static usb_rst_e iso_open(usb_endp_t ep,uint8_t feature,uint16_t max) {
    assert(ep==0x84 && feature==USBD_ENDP_FEATURE_ISO && max==96);iso_opens++;return USB_RST_OK;
}
static void interface_contract(void) {
    usb_req_t r={.bmRequestType=1,.bRequest=11,.wIndex=4,.wValue=1};
    size_t n=0;void *b=NULL;
    handles[1]->endp_open=iso_open;
    assert(!mic_target_setup(&r,&b,&n) && iso_opens==1 && mic.active && registers.INT_EN==32);
    uint32_t epoch=mic.epoch;
    r=(usb_req_t){.bmRequestType=0x81,.bRequest=10,.wIndex=4,.wLength=1};
    assert(!mic_target_setup(&r,&b,&n) && n==1 && *(uint8_t*)b==1);
    r=(usb_req_t){.bmRequestType=0x41,.bRequest=0x52,.wIndex=5,.wLength=4};
    assert(!mic_source_setup(&r,&b,&n) && n==4);
    memset(b,0,4);assert(mic_source_data(&r,b,4)==USB_RST_FAILED);
    ((uint8_t*)b)[0]=epoch;assert(!mic_source_data(&r,b,4) && mic.enabled);
    bridge.online[1]=true;mic_iso_service(42);
    assert(busy[1][4] && length[1][4]==96);
    for(unsigned i=0;i<96;i++)assert(((uint8_t*)dma[1][4])[i]==0);
    r.bRequest=0x53;assert(!mic_source_data(&r,b,4) && !mic.enabled && mic.active);
    assert(!busy[1][4] && mic.epoch!=epoch && iso_opens==2);
    r=(usb_req_t){.bmRequestType=0xc1,.bRequest=0x51,.wIndex=5,.wLength=32};
    assert(!mic_source_setup(&r,&b,&n) && n==32 && !memcmp(b,"WKMS",4) && ((uint8_t*)b)[5]==1);
    r.wLength=31;assert(mic_source_setup(&r,&b,&n)==USB_RST_FAILED);
    r=(usb_req_t){.bmRequestType=1,.bRequest=11,.wIndex=4,.wValue=2};
    assert(mic_target_setup(&r,&b,&n)==USB_RST_FAILED);
    r.wValue=0;assert(!mic_target_setup(&r,&b,&n) && !mic.active && !(registers.INT_EN&32));
}
static void suspend_contract(void) {
    usb_req_t r={.bmRequestType=1,.bRequest=11,.wIndex=4,.wValue=1};
    size_t n=0;void *b=NULL;
    assert(!mic_target_setup(&r,&b,&n) && mic_alt_selected);
    uint32_t epoch=mic.epoch;
    assert(wk_mic_command(&mic,true,epoch,42));
    wire[8]=(uint8_t)epoch;assert(wk_mic_offer(&mic,wire,sizeof(wire),42));
    mic_power_state(1,true,true,false,true);
    assert(mic_alt_selected && !mic.active && !mic.enabled && !mic.fill && !(registers.INT_EN&32));
    assert(!wk_mic_command(&mic,true,epoch,42));
    r=(usb_req_t){.bmRequestType=0x81,.bRequest=10,.wIndex=4,.wLength=1};
    assert(!mic_target_setup(&r,&b,&n) && *(uint8_t*)b==1);
    mic_power_state(1,true,false,true,false);
    assert(mic.active && mic_alt_selected && !mic.enabled && (registers.INT_EN&32));
    assert(!wk_mic_offer(&mic,wire,sizeof(wire),42));
    mic_iso_service(42);
    for(unsigned i=0;i<96;i++)assert(((uint8_t*)dma[1][4])[i]==0);
    assert(wk_mic_command(&mic,true,mic.epoch,42));
    wire[8]=(uint8_t)mic.epoch;assert(wk_mic_offer(&mic,wire,sizeof(wire),42));
    epoch=mic.epoch;armed[0][6]=true;
    mic_power_state(0,true,true,false,true);
    assert(mic_alt_selected && mic.active && !mic.enabled && !mic.fill && epoch!=mic.epoch);
    mic_power_state(0,true,false,true,false);
    assert(!armed[0][6] && !wk_mic_offer(&mic,wire,sizeof(wire),42));
    /* Deconfiguration or a real reset during suspend must revoke alt1. */
    mic_power_state(1,true,true,false,true);mic_power_state(1,false,true,false,false);
    mic_power_state(1,true,false,true,false);
    assert(!mic_alt_selected && !mic.active);
    r=(usb_req_t){.bmRequestType=1,.bRequest=11,.wIndex=4,.wValue=1};
    assert(!mic_target_setup(&r,&b,&n));
    mic_power_state(1,true,true,false,true);mic_disconnect(1);
    mic_power_state(1,true,false,true,false);assert(!mic_alt_selected && !mic.active);
    assert(!mic_target_setup(&r,&b,&n));
    mic_configured(handles[1],1);assert(!mic_alt_selected && !mic.active);
}
static endp_resp_e pcm_received(usbd_handle_t *host,usb_endp_t ep,void *buf,size_t size){
    assert(host==&h && ep==6 && size==sizeof(wire) && !memcmp(buf,wire,size));
    assert(wk_mic_offer(&mic,buf,size,42));pcm_callbacks++;return ENDP_RESP_NAK;
}
static usb_rst_e clock_setup(usbd_handle_t *usb,const usb_req_t *r,void **buf,size_t *size) {
    assert(usb==handles[1]);clock_requests++;return mic_target_setup(r,buf,size);
}
int main(void) {
    h.enable=h.disable=h.close=h.resume=ok;h.open=open_controller;
    h.set_address=set_address;h.interrupt_ctrl=interrupt_ctrl;
    h.endp_open=ep_open;h.endp_close=ep_close;h.set_endp_toggle=set_toggle;
    h.set_endp_buf=set_buf;h.set_endp_size=set_size;h.set_endp_response=set_response;
    usbhs2d_handle=h;
    assert(usbd_drv_init(&h)==USB_RST_OK && usbd_drv_init(handles[1])==USB_RST_OK);
    h.feature.ep0_size=usbhs2d_handle.feature.ep0_size=64;
    assert(usbd_register_itf_callback(handles[1],3,clock_setup,NULL,NULL)==USB_RST_OK);
    usbd_event_t event={.e=USBD_EVENT_SETUP};
    usb_req_t req={.bmRequestType=0xa1,.bRequest=2,.wValue=0x100,.wIndex=0x1003,.wLength=14};
    memcpy(usbhs2d_handle.ctrl_ctx.buf,&req,sizeof(req));usbd_event_handle(handles[1],&event);
    assert(clock_requests==1 && length[1][0]==14);
    assert(!memcmp(usbhs2d_handle.ctrl_ctx.buf,(uint8_t[]){1,0,128,187,0,0,128,187,0,0,0,0,0,0},14));
    req.wIndex=0x1103;memcpy(usbhs2d_handle.ctrl_ctx.buf,&req,sizeof(req));usbd_event_handle(handles[1],&event);
    assert(clock_requests==1 && response[1][0]==ENDP_RESP_STALL);
    wk_mic_reset(&mic,true);interface_contract();suspend_contract();uint32_t before=mic.accepted;wk_mic_alt(&mic,true);assert(wk_mic_command(&mic,true,mic.epoch,42));
    wire[8]=(uint8_t)mic.epoch;
    for(unsigned max=64;max<=512;max*=8) {
        assert(usbd_endp_open(&h,6,0,max)==USB_RST_OK);
        assert(usbd_register_data_callback(&h,6,pcm_received)==USB_RST_OK);
        assert(usbd_download(&h,6,receive[0],sizeof(wire))==USB_RST_OK);
        unsigned previous=pcm_callbacks;wire[12]++;
        for(unsigned at=0;at<sizeof(wire);) {
            size_t chunk=length[0][6];
            assert(chunk>0 && chunk<=max && chunk<=sizeof(wire)-at && dma[0][6]==receive[0]+at);
            memcpy(dma[0][6],wire+at,chunk);at+=chunk;
            usbd_event_t xfer={.e=USBD_EVENT_XFER,.xfer={.ep=6,.size=chunk,.buf=dma[0][6]}};
            usbd_event_handle(&h,&xfer);
            assert(pcm_callbacks==previous+(at==sizeof(wire)));
        }
    }
    assert(mic.accepted-before==384 && response[0][6]==ENDP_RESP_NAK);
    puts("real WCH EP0 clock entity and HS/FS PCM transfers passed");
}
