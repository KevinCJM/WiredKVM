/* Included after the generated macOS descriptor implementation.  The Windows
 * definitions come from a separate build of the unchanged base descriptor TU. */
#undef wk407_descriptor
#undef wk407_hid_descriptor
bool wk407_target_describing_windows(void);
usb_rst_e wk407_windows_descriptor(usbd_handle_t *,const usb_req_t *,void **,size_t *);
usb_rst_e wk407_windows_hid_descriptor(usbd_handle_t *,const usb_req_t *,void **,size_t *);

usb_rst_e wk407_descriptor(usbd_handle_t *h,const usb_req_t *r,void **buf,size_t *size) {
    if(wk407_port(h)==1 && wk407_target_describing_windows())
        return wk407_windows_descriptor(h,r,buf,size);
    return wk407_mac_descriptor(h,r,buf,size);
}
usb_rst_e wk407_hid_descriptor(usbd_handle_t *h,const usb_req_t *r,void **buf,size_t *size) {
    if(wk407_port(h)==1 && wk407_target_describing_windows())
        return wk407_windows_hid_descriptor(h,r,buf,size);
    return wk407_mac_hid_descriptor(h,r,buf,size);
}
