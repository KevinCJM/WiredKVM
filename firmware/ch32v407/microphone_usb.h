/* Included in the generated polling adapter only in the microphone profile.
 * All state, EP0 requests, and SOF/events share that single owner. */
#include "microphone.h"
static wk_microphone mic;
static uint8_t mic_ctrl[WK_MIC_STATE_SIZE] __attribute__((aligned(4)));
static int16_t mic_packet[WK_MIC_PERIOD] __attribute__((aligned(4)));
static uint8_t mic_alt_value;
static bool mic_due, mic_prepared, mic_alt_selected;
static uint16_t mic_frame=UINT16_MAX;

static void mic_sof(usbd_handle_t *h,uint32_t frame) {
    (void)h; wk_mic_usb_frame(&mic,(uint16_t)frame,false);
    if (mic.active && mic_frame!=(uint16_t)frame) {mic_frame=(uint16_t)frame;mic_due=true;}
}
static void mic_iso_close(void) {
    USBHS2D->INT_EN &= (uint8_t)~USBHS_UDIE_SOF_ACT;
    usbd_endp_close(handles[1],0x84);
    busy[1][4]=false; mic_due=false; mic_prepared=false; mic_frame=UINT16_MAX;
}
static bool mic_iso_open(void) {
    if (usbd_endp_open(handles[1],0x84,USBD_ENDP_FEATURE_ISO,96)!=USB_RST_OK) return false;
    USBHS2D->INT_FG=USBHS_UDIF_RX_SOF;
    USBHS2D->INT_EN |= USBHS_UDIE_SOF_ACT;
    mic_due=true; return true;
}
static void mic_disconnect(unsigned port) {
    if (port==1) mic_alt_selected=false;
    if (mic.active) mic_iso_close();
    wk_mic_reset(&mic,port==1);
    if (mic.active && !mic_iso_open()) wk_mic_alt(&mic,false);
}
/* WCH emits this after any SET_CONFIGURATION status, including selecting
 * the same configuration twice with no intervening offline poll. */
static void mic_configured(usbd_handle_t *h,uint32_t configuration) {
    (void)configuration;
    if (h==handles[1]) {
        if (mic_alt_selected || mic.active) mic_disconnect(1);
    } else {
        if (mic.enabled) mic_disconnect(0);
        armed[0][6]=false;
    }
}
static void mic_power_state(unsigned port,bool configured,bool suspended,bool online,bool previous) {
    if (port==0) {
        if (!online && previous) mic_disconnect(0);
        /* Reset the software receive offset, preserving the USB data toggle.
         * A partial FS transfer from before suspend cannot prefix new PCM. */
        if (online && !previous) armed[0][6]=false;
        return;
    }
    if (!configured) {
        if (mic_alt_selected || mic.active) mic_disconnect(1);
        return;
    }
    if (suspended && mic.active) {
        /* USB suspend preserves the selected alternate setting. Revoke the
         * Book's capture epoch now, and keep only the host's selection. */
        mic_iso_close();wk_mic_reset(&mic,true);
    }
    if (!suspended && mic_alt_selected && !mic.active && mic_iso_open())
        wk_mic_alt(&mic,true);
}
static usb_rst_e mic_source_setup(const usb_req_t *r,void **buf,size_t *size) {
    if (r->wValue || r->wIndex!=5) return USB_RST_FAILED;
    if (r->bmRequestType==0x81 && r->bRequest==10 && r->wLength==1) {
        mic_ctrl[0]=0;*buf=mic_ctrl;*size=1;return USB_RST_OK;
    }
    if (r->bmRequestType==1 && r->bRequest==11 && !r->wLength) return USB_RST_OK;
    if (r->bmRequestType==0xc1 && r->bRequest==0x51 && r->wLength==WK_MIC_STATE_SIZE) {
        wk_mic_status(&mic,mic_ctrl);*buf=mic_ctrl;*size=WK_MIC_STATE_SIZE;return USB_RST_OK;
    }
    if (r->bmRequestType==0x41 && (r->bRequest==0x52 || r->bRequest==0x53) && r->wLength==4) {
        *buf=mic_ctrl;*size=4;return USB_RST_OK;
    }
    return USB_RST_FAILED;
}
static usb_rst_e mic_source_data(const usb_req_t *r,const void *buf,size_t size) {
    if (r->bmRequestType!=0x41) return USB_RST_OK;
    if (size!=4 || !buf) return USB_RST_FAILED;
    const uint8_t *b=buf;
    uint32_t epoch=(uint32_t)b[0]|(uint32_t)b[1]<<8|(uint32_t)b[2]<<16|(uint32_t)b[3]<<24;
    if (!wk_mic_command(&mic,r->bRequest==0x52,epoch,wk407_now_ms())) return USB_RST_FAILED;
    if (r->bRequest==0x53 && mic.active) {
        mic_iso_close();
        if (!mic_iso_open()) wk_mic_alt(&mic,false);
    }
    return USB_RST_OK;
}
static usb_rst_e mic_target_setup(const usb_req_t *r,void **buf,size_t *size) {
    static const uint8_t rate[4]={0x80,0xbb,0,0};
    static const uint8_t range[14]={1,0,0x80,0xbb,0,0,0x80,0xbb,0,0,0,0,0,0};
    if (r->wIndex==0x1003 && r->bmRequestType==0xa1 && r->wValue==0x0100 &&
        (r->bRequest==1 || r->bRequest==2)) {
        *buf=(void *)(r->bRequest==1?rate:range);
        size_t length=r->bRequest==1?sizeof(rate):sizeof(range);
        *size=r->wLength<length?r->wLength:length;return USB_RST_OK;
    }
    if (r->wIndex!=3 && r->wIndex!=4 && r->wIndex!=7) return USB_RST_FAILED;
    bool stream=r->wIndex==4;
    if (r->bmRequestType==0x81 && r->bRequest==10 && !r->wValue && r->wLength==1) {
        mic_alt_value=stream && mic_alt_selected;*buf=&mic_alt_value;*size=1;return USB_RST_OK;
    }
    if (r->bmRequestType!=1 || r->bRequest!=11 || r->wLength || r->wValue>(stream?1u:0u))
        return USB_RST_FAILED;
    if (!stream) return USB_RST_OK;
    /* A repeated SET_INTERFACE resets that interface even if alt is unchanged. */
    mic_alt_selected=false;
    if (mic.active) {mic_iso_close();wk_mic_alt(&mic,false);}
    if (r->wValue) {
        if (!mic_iso_open()) return USB_RST_FAILED;
        wk_mic_alt(&mic,true);mic_alt_selected=true;bridge.target_used=true;
    }
    return USB_RST_OK;
}
static void mic_iso_service(uint32_t now) {
    uint32_t before=mic.epoch;
    wk_mic_tick(&mic,now);
    if (before!=mic.epoch && mic.active) {
        mic_iso_close();
        if (!mic_iso_open()) wk_mic_alt(&mic,false);
    }
    if (!mic_due || !mic.active || !bridge.online[1] || busy[1][4]) return;
    if (!mic_prepared) {wk_mic_render(&mic,mic_packet);mic_prepared=true;}
    if (usbd_upload(handles[1],0x84,mic_packet,sizeof(mic_packet))==USB_RST_OK) {
        busy[1][4]=true;mic_due=false;mic_prepared=false;
    }
}
