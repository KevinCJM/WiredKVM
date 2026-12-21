"""Apply the optional microphone USB topology after the normal cross-target overlays."""

def apply(main, descriptors, once):
    # Keep both Windows' CDC file interface and its HID layout in the unmodified
    # windows_descriptors.c TU. These strings occur in the Mac/source TU only.
    descriptors=once(descriptors,'#define HOST(packet)', '#include "microphone_descriptors.h"\n#define HOST(packet)')
    descriptors=once(descriptors,'9,2,164,0,5,1,0,0x80,50','9,2,180,0,6,1,0,0x80,50')
    descriptors=once(descriptors,'MSC(4,5,packet)\n','MSC(4,5,packet),WK_MIC_SOURCE_DESC(packet)\n')
    descriptors=once(descriptors,'9,2,205,0,7,1,0,0x80,50','9,2,24,1,8,1,0,0x80,50')
    descriptors=once(descriptors,'CDC(3,4,5,packet,5)','WK_MIC_AUDIO_DESC(interval)')
    descriptors=once(descriptors,'HID(6,7,WKMT2_REPORT_DESCRIPTOR_SIZE,interval)\n',
                     'HID(6,7,WKMT2_REPORT_DESCRIPTOR_SIZE,interval),WK_MIC_FILES_DESC(packet)\n')
    descriptors=once(descriptors,'sizeof(host_hs)==164','sizeof(host_hs)==180 && sizeof(host_fs)==180')
    descriptors=once(descriptors,'sizeof(target_hs)==205','sizeof(target_hs)==280 && sizeof(target_fs)==280')
    descriptors=once(descriptors,'other[2][205]','other[2][280]')
    # Existing ASCII strings 0..6 remain exactly as before. USB strings use
    # UTF-16LE, independent of the compiler execution character set.
    label="WiredKVM 麦克风".encode("utf-16le")
    raw=bytes((len(label)+2,3))+label
    label_bytes=",".join(str(byte) for byte in raw)
    descriptors=once(descriptors,"    if(type==1){",f"""    if(type==3 && p==1 && index==7){{
        static const uint8_t name[]={{{label_bytes}}};
        *buf=(void *)name;*size=sizeof(name)<r->wLength?sizeof(name):r->wLength;return USB_RST_OK;
    }}
    if(type==1){{""")
    main=once(main,'void wk407_reset_begin(unsigned p){',
              '#include "microphone_usb.h"\nvoid wk407_reset_begin(unsigned p){\n    mic_disconnect(p);')
    main=once(main,'bool online=usbd_is_enum(handles[p])&&!suspended&&!reset_pending[p];',
              'bool configured=usbd_is_enum(handles[p])&&!reset_pending[p];\n'
              '        bool online=configured&&!suspended;\n'
              '        mic_power_state(p,configured,suspended,online,bridge.online[p]);')
    main=once(main,'usbd_endp_open(h,0x81,0,8);','usbd_endp_open(h,6,0,packet);\n        usbd_endp_open(h,0x81,0,8);')
    main=once(main,'usbd_endp_open(h,3,0,64);usbd_endp_open(h,0x84,0,8);',
              'usbd_endp_open(h,3,0,64);if(bridge.target_profile==WK407_TARGET_WINDOWS)usbd_endp_open(h,0x84,0,8);')
    main=once(main,'if(e>=8)return ENDP_RESP_STALL;', '''if(e>=8)return ENDP_RESP_STALL;
    if(p==0 && ep==6) {
        armed[0][6]=false; (void)wk_mic_offer(&mic,buf,size,wk407_now_ms()); return ENDP_RESP_NAK;
    }
    if(p==1 && ep==0x84 && bridge.target_profile==WK407_TARGET_MAC) {
        wk_mic_usb_frame(&mic,(uint16_t)USBHS2D->FRAME_NO,true);
        busy[1][4]=false; mic_due=true; return ENDP_RESP_NAK;
    }''')
    main=once(main,'unsigned p=wk407_port(h),i=r->wIndex;*size=0;', '''unsigned p=wk407_port(h),i=r->wIndex;*size=0;
    if(p==0 && i==5)return mic_source_setup(r,buf,size);
    if(p==1 && bridge.target_profile==WK407_TARGET_MAC && ((i&255)==3 || i==4 || i==7))
        return mic_target_setup(r,buf,size);''')
    main=once(main,'static usb_rst_e interface_data(usbd_handle_t *h,const usb_req_t *r,void *buf,size_t size) {',
              '''static usb_rst_e interface_data(usbd_handle_t *h,const usb_req_t *r,void *buf,size_t size) {
    if(wk407_port(h)==0 && r->wIndex==5)return mic_source_data(r,buf,size);''')
    main=once(main,'    /* One 512-byte OUT arm and one bounded IN batch per direction; no fill wait. */',
              '''    /* HID was serviced first; audio gets one periodic packet ahead of file I/O. */
    mic_iso_service(now);
    if(bridge.online[0])arm(0,6,WK_MIC_CHUNK);
    /* One 512-byte OUT arm and one bounded IN batch per direction; no fill wait. */''')
    main=once(main,'wk407_init(&bridge);','wk_mic_reset(&mic,true);wk407_init(&bridge);')
    main=once(main,'i<(p?7:5)','i<(p?8:6)')
    main=once(main,'usbd_register_event_callback(h,USBD_CB_EVENT_RESET,reset_cb);',
              '''usbd_register_event_callback(h,USBD_CB_EVENT_RESET,reset_cb);
        usbd_register_event_callback(h,USBD_CB_EVENT_ENUM_COMPLETED,mic_configured);
        if(p==1)usbd_register_event_callback(h,USBD_CB_EVENT_SOF,mic_sof);''')
    return main,descriptors

def patch_control_dispatch(text,once):
    # UAC2 addresses terminal/clock entities in wIndex[15:8]. Other class
    # handlers, including those present on Windows, keep the exact WCH mapping.
    text=once(text,'#include "usb_driver.h"','#include "usb_driver.h"\n#include "usbhs2_dcp.h"')
    return once(text,'    /* Priority query interface control requests */','''    /* Route the microphone's entity requests through USB2 AC IF3 only. */
    unsigned cb_index=ctx->req.wIndex;
    if (h==&usbhs2d_handle && ctx->req.wIndex==0x1003 &&
        ctx->req.bmRequestType==0xa1 && (ctx->req.bRequest==1 || ctx->req.bRequest==2))
        cb_index=3;
    /* Priority query interface control requests */''').replace(
        'ctx->req.wIndex < USB_ARRAY_SIZE(h->ctrl_itf_cb_items)',
        'cb_index < USB_ARRAY_SIZE(h->ctrl_itf_cb_items)').replace(
        'h->ctrl_itf_cb_items[ctx->req.wIndex]', 'h->ctrl_itf_cb_items[cb_index]')
