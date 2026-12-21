/* Polled only by the USB service owner after both WCH interrupt handlers.
 * Changing VID, top-level collections or interface count requires a fresh
 * enumeration. Only a cold and unused USB2 can be detached on our initiative. */
static bool target_detached;
static uint32_t target_detach_at;

bool wk407_target_describing_windows(void) {
    return wk407_windows_descriptors(&bridge);
}
static void service_target_attach(uint32_t now) {
    if(target_detached) {
        if((uint32_t)(now-target_detach_at)<250)return;
        if(usbd_open(handles[1],USB_SPEED_HIGH,USB_FALSE)==USB_RST_OK)
            target_detached=false;
        else target_detach_at=now;
        return;
    }
    if(bridge.target_profile==bridge.requested_profile || !bridge.online[0] ||
       reset_pending[1] || bridge.target_used || bridge.buttons || bridge.modifiers ||
       bridge.hid.count || bridge.reply.count || busy[0][2] || wk_cable_setup_size() ||
       wk_cable_setup_pending() || !wk_cable_setup_at_boundary() ||
       bridge.stream_session[0] || bridge.stream_session[1] ||
       setup.ports[1].announced || setup.ports[1].prevent)return;
    for(unsigned p=0;p<2;p++) {
        if(bridge.urgent[p].count||bridge.clipboard[p].count||bridge.bulk[p].count||
           bridge.cell_size[p])return;
#ifdef WK_BULK_PROBE
        if(wk_probe_active(p))return;
#endif
    }
    if(usbd_close(handles[1])==USB_RST_OK) {
        target_detached=true;target_detach_at=now;
        /* The SDK retains config_num on close. reset_pending blocks service
         * until the next real USB2 bus reset reopens all endpoints. */
        wk407_reset_begin(1);
    }
}
