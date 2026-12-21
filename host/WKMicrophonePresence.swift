import Foundation
import IOKit
import IOKit.serial

// A Mac-only Book must not issue a new target-selection command to legacy
// firmware. Probe the registry without opening either the USB device or IF5.
extension WKUSBDiscovery {
    private static func micProperty(_ entry: io_registry_entry_t, _ key: String) -> Any? {
        IORegistryEntryCreateCFProperty(entry, key as CFString, kCFAllocatorDefault, 0)?.takeRetainedValue()
    }

    private static func usbDeviceID(_ service: io_registry_entry_t) -> UInt64? {
        var current = service
        IOObjectRetain(current)
        while IOObjectConformsTo(current, "IOUSBHostDevice") == 0 {
            var parent: io_registry_entry_t = 0
            let status = IORegistryEntryGetParentEntry(current, kIOServicePlane, &parent)
            IOObjectRelease(current)
            guard status == KERN_SUCCESS else { return nil }
            current = parent
        }
        defer { IOObjectRelease(current) }
        var id: UInt64 = 0
        return IORegistryEntryGetRegistryEntryID(current, &id) == KERN_SUCCESS ? id : nil
    }

    private static func owningDevices(serviceClass: String, matches: (io_registry_entry_t) -> Bool) -> [UInt64] {
        var iterator: io_iterator_t = 0
        guard IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching(serviceClass), &iterator) == KERN_SUCCESS else { return [] }
        defer { IOObjectRelease(iterator) }
        var owners: [UInt64] = []
        while case let entry = IOIteratorNext(iterator), entry != 0 {
            if matches(entry), let owner = usbDeviceID(entry) { owners.append(owner) }
            IOObjectRelease(entry)
        }
        return owners
    }

    static func hasHostMicrophone(controlPath: String? = nil) -> Bool {
        guard let control = unique(role: "host", files: false), controlPath == nil || controlPath == control else { return false }
        let controls = owningDevices(serviceClass: kIOSerialBSDServiceValue) {
            micProperty($0, kIOCalloutDeviceKey) as? String == control
        }
        guard controls.count == 1 else { return false }
        let interfaces = owningDevices(serviceClass: "IOUSBHostInterface") { entry in
            guard micProperty(entry, "bInterfaceNumber") as? Int == 5,
                  micProperty(entry, "bInterfaceClass") as? Int == 0xff,
                  micProperty(entry, "bInterfaceSubClass") as? Int == 0x57,
                  micProperty(entry, "bInterfaceProtocol") as? Int == 1 else { return false }
            var device: io_registry_entry_t = 0
            guard IORegistryEntryGetParentEntry(entry, kIOServicePlane, &device) == KERN_SUCCESS else { return false }
            defer { IOObjectRelease(device) }
            return IOObjectConformsTo(device, "IOUSBHostDevice") != 0 &&
                micProperty(device, "idVendor") as? Int == 0x1a86 && micProperty(device, "idProduct") as? Int == 0x4070 &&
                micProperty(device, "bcdDevice") as? Int == 0x0200 &&
                micProperty(device, "USB Serial Number") as? String == "CH32V407-DoNotShip" &&
                micProperty(device, "USB Vendor Name") as? String == "WiredKVM Prototype" &&
                micProperty(device, "USB Product Name") as? String == "WiredKVM Petros V467 Host"
        }
        return controls == interfaces
    }
}
