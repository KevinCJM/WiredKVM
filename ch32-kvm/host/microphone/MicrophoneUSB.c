#include "Microphone.h"
#include <CoreFoundation/CoreFoundation.h>
#include <IOKit/IOCFPlugIn.h>
#include <IOKit/IOKitLib.h>
#include <IOKit/usb/IOUSBLib.h>
#include <stdlib.h>
#include <string.h>

enum { MIC_INTERFACE = 5, MIC_ENDPOINT = 6, FRAMES = 192 };
struct wk_mic_usb {
    IOUSBInterfaceInterface942 **usb;
    UInt8 pipe;
};
static uint16_t le16(const uint8_t *p) { return p[0] | ((uint16_t)p[1] << 8); }
static uint32_t le32(const uint8_t *p) { return le16(p) | ((uint32_t)le16(p + 2) << 16); }
static void put32(uint8_t *p, uint32_t n) {
    for (unsigned i = 0; i < 4; i++)
        p[i] = (uint8_t)(n >> (i * 8));
}
static bool property(io_registry_entry_t e, CFStringRef key, int32_t expected) {
    CFTypeRef v = IORegistryEntrySearchCFProperty(e, kIOServicePlane, key, kCFAllocatorDefault,
                                                  kIORegistryIterateRecursively | kIORegistryIterateParents);
    int32_t n = 0;
    bool match = v && CFGetTypeID(v) == CFNumberGetTypeID() && CFNumberGetValue(v, kCFNumberSInt32Type, &n) &&
                 n == expected;
    if (v)
        CFRelease(v);
    return match;
}
static bool string_property(io_registry_entry_t e, CFStringRef key, CFStringRef expected) {
    CFTypeRef v = IORegistryEntrySearchCFProperty(e, kIOServicePlane, key, kCFAllocatorDefault,
                                                  kIORegistryIterateRecursively | kIORegistryIterateParents);
    bool match = v && CFGetTypeID(v) == CFStringGetTypeID() && CFEqual(v, expected);
    if (v)
        CFRelease(v);
    return match;
}
void wk_mic_usb_close(wk_mic_usb *p) {
    if (!p)
        return;
    (*p->usb)->USBInterfaceClose(p->usb);
    (*p->usb)->Release(p->usb);
    free(p);
}
wk_mic_usb *wk_mic_usb_open(void) {
    io_iterator_t it = 0;
    if (IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching("IOUSBHostInterface"), &it))
        return NULL;
    io_registry_entry_t e, found = 0;
    unsigned count = 0;
    while ((e = IOIteratorNext(it))) {
        if (property(e, CFSTR("bInterfaceClass"), 255) && property(e, CFSTR("bInterfaceSubClass"), 0x57) &&
            property(e, CFSTR("bInterfaceProtocol"), 1) &&
            property(e, CFSTR("bInterfaceNumber"), MIC_INTERFACE) && property(e, CFSTR("idVendor"), 0x1a86) &&
            property(e, CFSTR("idProduct"), 0x4070) &&
            string_property(e, CFSTR("USB Serial Number"), CFSTR("CH32V407-DoNotShip")) &&
            string_property(e, CFSTR("USB Product Name"), CFSTR("WiredKVM Petros V467 Host"))) {
            if (!found) {
                found = e;
                IOObjectRetain(found);
            }
            count++;
        }
        IOObjectRelease(e);
    }
    IOObjectRelease(it);
    if (!found)
        return NULL;
    if (count != 1) {
        IOObjectRelease(found);
        return NULL;
    }
    IOCFPlugInInterface **plug = NULL;
    SInt32 score = 0;
    IOReturn err = IOCreatePlugInInterfaceForService(found, kIOUSBInterfaceUserClientTypeID,
                                                     kIOCFPlugInInterfaceID, &plug, &score);
    IOObjectRelease(found);
    if (err || !plug)
        return NULL;
    IOUSBInterfaceInterface942 **usb = NULL;
    HRESULT hr =
        (*plug)->QueryInterface(plug, CFUUIDGetUUIDBytes(kIOUSBInterfaceInterfaceID942), (LPVOID *)&usb);
    IODestroyPlugInInterface(plug);
    if (hr || !usb)
        return NULL;
    if ((*usb)->USBInterfaceOpen(usb)) {
        (*usb)->Release(usb);
        return NULL;
    }
    UInt8 n = 0, dir = 0, ep = 0, type = 0, interval = 0;
    UInt16 packet = 0;
    wk_mic_usb *p = NULL;
    if (!(*usb)->GetNumEndpoints(usb, &n) && n == 1 &&
        !(*usb)->GetPipeProperties(usb, 1, &dir, &ep, &type, &packet, &interval) && dir == kUSBOut &&
        ep == MIC_ENDPOINT && type == kUSBBulk && (packet == 512 || packet == 64)) {
        p = calloc(1, sizeof(*p));
        if (p) {
            p->usb = usb;
            p->pipe = 1;
            return p;
        }
    }
    (*usb)->USBInterfaceClose(usb);
    (*usb)->Release(usb);
    return NULL;
}
static bool control(wk_mic_usb *p, UInt8 direction, UInt8 request, void *buf, UInt16 length) {
    if (!p)
        return false;
    IOUSBDevRequestTO r = {0};
    r.bmRequestType = direction;
    r.bRequest = request;
    r.wIndex = MIC_INTERFACE;
    r.wLength = length;
    r.pData = buf;
    r.noDataTimeout = 30;
    r.completionTimeout = 60;
    return !(*p->usb)->ControlRequestTO(p->usb, 0, &r) && r.wLenDone == length;
}
bool wk_mic_decode_state(const uint8_t *buf, uint32_t length, wk_mic_device_state *s) {
    if (!s || !buf || length != 32 || memcmp(buf, "WKMS", 4) || buf[4] != 1 || (buf[5] & ~7) != 0)
        return false;
    *s = (wk_mic_device_state){.epoch = le32(buf + 8),
                         .queued = le16(buf + 6),
                         .capacity = le16(buf + 28),
                         .target = le16(buf + 30),
                         .consumed = le32(buf + 12),
                         .accepted = le32(buf + 24),
                         .underruns = le32(buf + 16),
                         .overruns = le32(buf + 20),
                         .streaming = (buf[5] & 1) != 0,
                         .enabled = (buf[5] & 2) != 0,
                         .tone = (buf[5] & 4) != 0};
    return s->epoch != 0 && s->capacity >= s->target && s->target >= FRAMES && s->queued <= s->capacity;
}
bool wk_mic_usb_status(wk_mic_usb *p, wk_mic_device_state *s) {
    uint8_t buf[32] = {0};
    return control(p, 0xc1, 0x51, buf, sizeof(buf)) && wk_mic_decode_state(buf, sizeof(buf), s);
}
static bool epoch_control(wk_mic_usb *p, uint8_t request, uint32_t epoch) {
    uint8_t buf[4];
    put32(buf, epoch);
    return epoch && control(p, 0x41, request, buf, 4);
}
bool wk_mic_usb_begin(wk_mic_usb *p, uint32_t epoch) { return epoch_control(p, 0x52, epoch); }
bool wk_mic_usb_clear(wk_mic_usb *p, uint32_t epoch) { return epoch_control(p, 0x53, epoch); }
uint32_t wk_mic_usb_max_samples(void) { return FRAMES; }
bool wk_mic_encode_block(uint8_t *buf, uint32_t length, uint32_t epoch, uint32_t seq, const int16_t *samples,
                         uint32_t count) {
    if (!buf || length != 16 + 2 * FRAMES || !samples || !epoch || count != FRAMES)
        return false;
    memcpy(buf, "WKMA", 4);
    buf[4] = 1;
    buf[5] = 0;
    buf[6] = FRAMES;
    buf[7] = 0;
    put32(buf + 8, epoch);
    put32(buf + 12, seq);
    for (unsigned i = 0; i < count; i++) {
        uint16_t u = (uint16_t)samples[i];
        buf[16 + 2 * i] = (uint8_t)u;
        buf[17 + 2 * i] = (uint8_t)(u >> 8);
    }
    return true;
}
bool wk_mic_usb_write(wk_mic_usb *p, uint32_t epoch, uint32_t seq, const int16_t *samples, uint32_t count) {
    uint8_t buf[16 + 2 * FRAMES];
    if (!p || !wk_mic_encode_block(buf, sizeof(buf), epoch, seq, samples, count))
        return false;
    return !(*p->usb)->WritePipeTO(p->usb, p->pipe, buf, sizeof(buf), 12, 24);
}
