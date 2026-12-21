/* Exercises the same parser, profile selection, descriptors and callbacks
 * linked in the RISC-V candidate. USB operations are mocks. */
static unsigned target_opens,target_closes;
int usbd_close(usbd_handle_t *h) {
    assert(h==handles[1]);target_closes++;
    return USB_RST_OK;
}
int usbd_open(usbd_handle_t *h,int speed,int sof) {
    assert(h==handles[1]&&speed==USB_SPEED_HIGH&&!sof);target_opens++;
    return USB_RST_OK;
}
static void command_xy(unsigned seq,char op,int a,int b,bool accepted) {
    wk(seq,op,a,b);
    const wk407_control_packet *r=wk407_reply_peek(&bridge);
    char expected[20];int n=snprintf(expected,sizeof(expected),"%s,%u\n",accepted?"ACK":"WAIT",seq);
    assert(r&&r->size==n&&!memcmp(r->bytes,expected,(size_t)n));wk407_reply_done(&bridge);
}
static void command_reply(unsigned seq,char op,int value,bool accepted) {
    command_xy(seq,op,value,0,accepted);
}
static void descriptor_check(unsigned p,unsigned request,unsigned index,const uint8_t **data,size_t *size) {
    void *buf=NULL;usb_req_t r={.wValue=(uint16_t)(request<<8),.wIndex=(uint16_t)index,.wLength=512};
    int result=request==0x22?wk407_hid_descriptor(handles[p],&r,&buf,size):wk407_descriptor(handles[p],&r,&buf,size);
    assert(result==USB_RST_OK);*data=buf;
}
static void check_device(unsigned p,unsigned vid,unsigned pid) {
    const uint8_t *d=NULL;size_t n=0;descriptor_check(p,1,0,&d,&n);assert(n==18);
    assert((d[8]|((unsigned)d[9]<<8))==vid&&(d[10]|((unsigned)d[11]<<8))==pid);
}
static void expect_keyboard(unsigned key_mod,unsigned fn) {
    const wk407_hid_packet *key=wk407_hid_peek(&bridge);
    assert(key&&key->bytes[0]==1&&key->bytes[1]==key_mod);wk407_hid_done(&bridge);
    const wk407_hid_packet *globe=wk407_hid_peek(&bridge);
    assert(globe&&globe->bytes[0]==4&&globe->bytes[1]==(fn?0x9d:0));wk407_hid_done(&bridge);
}
static void expect_pointer(unsigned buttons,unsigned x,unsigned y,int wheel,int horizontal) {
    const wk407_hid_packet *p=wk407_hid_peek(&bridge);
    assert(p&&p->endpoint==2&&p->size==8&&p->bytes[0]==3&&p->bytes[1]==buttons);
    assert((unsigned)(p->bytes[2]|p->bytes[3]<<8)==x&&(unsigned)(p->bytes[4]|p->bytes[5]<<8)==y);
    assert((int8_t)p->bytes[6]==wheel&&(int8_t)p->bytes[7]==horizontal);
    wk407_hid_done(&bridge);
}
static void cross_target_test(void) {
    const uint8_t *d;size_t n;usb_req_t feature={0x21,9,0x0302,6,2};
    void *buf=NULL;
    wk407_connected(&bridge,0,true,1);
    check_device(0,0x1a86,0x4070);assert(!bridge.descriptors_seen);
    command_reply(1,'O',2,true);command_reply(2,'S',0,false);
    check_device(1,0x1a86,0x4071);
    for(mock_speed=1;mock_speed<=2;mock_speed++) {
        descriptor_check(1,2,0,&d,&n);assert(n==180&&d[4]==6);
        descriptor_check(1,7,0,&d,&n);assert(n==180&&d[1]==7);
        descriptor_check(1,0x22,1,&d,&n);assert(n>12&&d[3]==2&&d[5]==1);
    }
    mock_speed=2;
    assert(interface_setup(handles[1],&feature,&buf,&n)==USB_RST_FAILED);
    wk407_connected(&bridge,1,true,3);
    command_xy(21,'A',100,18500,true);expect_pointer(0,100,18500,0,0);
    command_reply(22,'B',1,true);expect_pointer(1,100,18500,0,0);
    command_xy(23,'W',-1,2,true);expect_pointer(1,100,18500,-1,2);
    command_reply(24,'B',0,true);expect_pointer(0,100,18500,0,0);
    command_reply(3,'S',0,true);command_reply(4,'U',0xf0,true);expect_keyboard(0xf0,0);
    command_xy(25,'T',4,1,true);assert(memchr(wk407_hid_peek(&bridge)->bytes+3,4,6));expect_keyboard(0xf0,0);
    command_xy(26,'T',4,0,true);assert(!memchr(wk407_hid_peek(&bridge)->bytes+3,4,6));expect_keyboard(0xf0,0);
    command_reply(5,'O',1,false); /* cannot take another profile while keys are held */
    command_reply(6,'U',0,true);expect_keyboard(0,0);
    command_reply(7,'O',1,false);command_reply(8,'S',0,false);
    service_target_attach(1010);assert(!target_closes); /* input was already used */
    wk407_reset_begin(1);reset_cb(handles[1],0); /* user reconnected USB2 */
    check_device(1,0x05ac,0x0265);descriptor_check(1,2,0,&d,&n);assert(n==205&&d[4]==7);
    descriptor_check(1,0x22,1,&d,&n);assert(d[3]==1&&d[9]==2);
    wk407_connected(&bridge,1,true,1011);command_reply(9,'O',1,true);
    command_reply(10,'C',16,true);expect_keyboard(0,1);
    command_reply(11,'C',0,true);expect_keyboard(0,0);
    command_reply(12,'U',16,true);expect_keyboard(16,0); /* Right Ctrl, never Fn */
    command_reply(13,'R',0,true);assert(!bridge.modifiers&&!bridge.fn_down);

    /* Common cold start: both cables were already plugged when host opened.
     * Queue a new profile, protect an active medium/session, then exercise
     * the no-medium/unused device's asynchronous soft re-enumeration. */
    wk407_init(&bridge);wk407_connected(&bridge,0,true,1);wk407_connected(&bridge,1,true,1);
    check_device(1,0x05ac,0x0265);command_reply(14,'U',16,false);assert(!bridge.hid.count);
    command_reply(15,'O',2,false);check_device(1,0x05ac,0x0265);
    setup.ports[1].announced=true;service_target_attach(15);assert(!target_closes);
    setup.ports[1].announced=false;bridge.stream_session[1]=1;service_target_attach(16);assert(!target_closes);
    bridge.stream_session[1]=0;service_target_attach(100);assert(target_closes==1&&target_detached&&!target_opens);
    command_reply(16,'S',0,false);command_reply(17,'O',2,true);
    service_target_attach(349);assert(!target_opens);
    service_target_attach(350);assert(target_opens==1&&!target_detached);
    wk407_reset_begin(1);reset_cb(handles[1],0);
    check_device(1,0x1a86,0x4071);check_device(0,0x1a86,0x4070);
    wk407_connected(&bridge,1,true,400);command_reply(18,'O',2,true);
    command_reply(19,'S',0,true);command_reply(20,'U',0xff,true);expect_keyboard(0xff,0);
    service_target_attach(500);assert(target_closes==1&&target_opens==1);
    wk407_reset_begin(0);assert(!bridge.profile_confirmed&&!bridge.modifiers);
    puts("CROSS_TARGET_PROFILE_PASS mac_legacy=true generic_windows=true late_host=true guard_busy=true USB2_only=true raw_modifiers=true physicalUSB=false");
}
