//! Verified WiredKVM composite-device discovery. Each interface has one owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Controller,
    Target,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Interface {
    Control,
    Files,
    Hid,
}

#[cfg(any(windows, test))]
impl Role {
    fn device_id(self) -> &'static str {
        match self {
            Self::Controller => "VID_1A86&PID_4070",
            Self::Target => "VID_1A86&PID_4071",
        }
    }
    fn product(self) -> &'static str {
        match self {
            Self::Controller => "WiredKVM Petros V467 Host",
            Self::Target => "WiredKVM CH32 Target",
        }
    }
    fn match_parent(self, id: &str, product: &str) -> bool {
        let mut parts = id.split('\\');
        parts.next().is_some_and(|s| s.eq_ignore_ascii_case("USB"))
            && parts
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case(self.device_id()))
            && parts
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case("CH32V407-DoNotShip"))
            && parts.next().is_none()
            && product == self.product()
    }
    fn interface(self, id: &str, hid: bool) -> Option<Interface> {
        let id = id.to_ascii_uppercase();
        let mut parts = id.split('\\');
        if parts.next()? != "USB" {
            return None;
        }
        let hardware = parts.next()?;
        let iface = hardware
            .strip_prefix(self.device_id())?
            .strip_prefix("&MI_")?;
        match (self, iface, hid) {
            (Self::Controller, "00", false) => Some(Interface::Control),
            (Self::Controller, "02", false) | (Self::Target, "03", false) => Some(Interface::Files),
            (Self::Target, "02", true) => Some(Interface::Hid),
            _ => None,
        }
    }
}

#[cfg(windows)]
mod discovery;
#[cfg(windows)]
mod port;
#[cfg(windows)]
pub use discovery::Device;
#[cfg(windows)]
pub use port::{ClipboardHid, Port};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parent_checks_product_serial_role_and_bus() {
        let id = r"USB\VID_1A86&PID_4070\CH32V407-DoNotShip";
        assert!(Role::Controller.match_parent(id, Role::Controller.product()));
        for other in [
            r"USB\VID_1A86&PID_4070\CH32V407-DoNotShip-2",
            r"HID\VID_1A86&PID_4070\CH32V407-DoNotShip",
            r"USB\VID_1A86&PID_4070&MI_02\CH32V407-DoNotShip",
        ] {
            assert!(!Role::Controller.match_parent(other, Role::Controller.product()));
        }
        assert!(!Role::Controller.match_parent(id, "USB Serial Device"));
        assert!(!Role::Target.match_parent(id, Role::Controller.product()));
    }
    #[test]
    fn only_exact_interface_collections_can_be_opened() {
        assert_eq!(
            Role::Controller.interface(r"USB\VID_1A86&PID_4070&MI_00\x", false),
            Some(Interface::Control)
        );
        assert_eq!(
            Role::Target.interface(r"usb\vid_1a86&pid_4071&mi_03\x", false),
            Some(Interface::Files)
        );
        assert_eq!(
            Role::Target.interface(r"USB\VID_1A86&PID_4071&MI_02\x", true),
            Some(Interface::Hid)
        );
        assert_eq!(
            Role::Target.interface(r"USB\VID_1A86&PID_4071&MI_00\x", true),
            None
        );
        assert_eq!(
            Role::Target.interface(r"USB\VID_1A86&PID_4071&MI_02\x", false),
            None
        );
        assert_eq!(
            Role::Target.interface(r"USB\VID_1A86&PID_4071&MI_020\x", true),
            None
        );
    }
}
