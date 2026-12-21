use super::{ClipboardHid, Interface, Port, Role};
use std::{
    io,
    mem::{offset_of, size_of},
    ptr::{null, null_mut},
};
use windows_sys::{
    core::GUID,
    Win32::{
        Devices::{
            DeviceAndDriverInstallation::*,
            HumanInterfaceDevice::HidD_GetHidGuid,
            Properties::{DEVPKEY_Device_BusReportedDeviceDesc, DEVPROP_TYPE_STRING},
        },
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS},
    },
};

const COM_CLASS: GUID = GUID::from_u128(0x86e0d1e0_8089_11d0_9ce4_08003e301f73);
struct Set(HDEVINFO);
impl Drop for Set {
    fn drop(&mut self) {
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Path {
    kind: Interface,
    name: Vec<u16>,
}
#[derive(Clone, Debug)]
pub struct Device {
    role: Role,
    parent: u32,
    paths: Vec<Path>,
}
fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
fn dev_id(node: u32) -> Option<String> {
    let mut id = [0u16; 512];
    if unsafe { CM_Get_Device_IDW(node, id.as_mut_ptr(), id.len() as u32, 0) } != CR_SUCCESS {
        return None;
    }
    String::from_utf16(&id[..id.iter().position(|&v| v == 0)?]).ok()
}
fn product(node: u32) -> Option<String> {
    let mut text = [0u16; 256];
    let mut bytes = size_of_val(&text) as u32;
    let mut ty = 0;
    if unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            &DEVPKEY_Device_BusReportedDeviceDesc,
            &mut ty,
            text.as_mut_ptr().cast(),
            &mut bytes,
            0,
        )
    } != CR_SUCCESS
        || ty != DEVPROP_TYPE_STRING
    {
        return None;
    }
    String::from_utf16(&text[..text.iter().position(|&v| v == 0)?]).ok()
}
fn owner(role: Role, mut node: u32, hid: bool) -> Option<(u32, Interface)> {
    let mut kind = None;
    for _ in 0..12 {
        let id = dev_id(node)?;
        if let Some(k) = role.interface(&id, hid) {
            kind = Some(k);
        }
        if let Some(k) = kind {
            if id
                .split('\\')
                .nth(1)
                .is_some_and(|s| s.eq_ignore_ascii_case(role.device_id()))
                && role.match_parent(&id, &product(node)?)
            {
                return Some((node, k));
            }
        }
        let child = node;
        if unsafe { CM_Get_Parent(&mut node, child, 0) } != CR_SUCCESS {
            break;
        }
    }
    None
}
fn enumerate(role: Role, class: &GUID, hid: bool, devices: &mut Vec<Device>) -> io::Result<()> {
    let list = unsafe {
        SetupDiGetClassDevsW(
            class,
            null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if list == -1 {
        return Err(io::Error::last_os_error());
    }
    let list = Set(list);
    for index in 0.. {
        let mut iface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInterfaces(list.0, null(), class, index, &mut iface) } == 0 {
            let err = io::Error::last_os_error();
            return if err.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as i32) {
                Ok(())
            } else {
                Err(err)
            };
        }
        let mut n = 0;
        let mut dev = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        unsafe {
            SetupDiGetDeviceInterfaceDetailW(list.0, &iface, null_mut(), 0, &mut n, &mut dev)
        };
        if io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            continue;
        }
        let Some((parent, kind)) = owner(role, dev.DevInst, hid) else {
            continue;
        };
        if !(8..=65536).contains(&n) {
            return Err(invalid("invalid USB path size"));
        }
        let mut data = vec![0u64; (n as usize).div_ceil(8)];
        let detail = data
            .as_mut_ptr()
            .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        let offset = offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
        let wide = unsafe {
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(list.0, &iface, detail, n, null_mut(), &mut dev)
                == 0
            {
                return Err(io::Error::last_os_error());
            }
            std::slice::from_raw_parts(
                data.as_ptr().cast::<u8>().add(offset).cast::<u16>(),
                (n as usize - offset) / 2,
            )
        };
        let end = wide
            .iter()
            .position(|&v| v == 0)
            .ok_or_else(|| invalid("unterminated USB path"))?;
        if end == 0 {
            return Err(invalid("empty USB path"));
        }
        let path = Path {
            kind,
            name: wide[..=end].to_vec(),
        };
        if let Some(device) = devices.iter_mut().find(|d| d.parent == parent) {
            device.paths.push(path);
        } else {
            devices.push(Device {
                role,
                parent,
                paths: vec![path],
            });
        }
    }
    unreachable!()
}
impl Device {
    /// Read PnP metadata only; never send probe bytes to unknown USB devices.
    pub fn discover(role: Role) -> io::Result<Self> {
        let mut devices = Vec::new();
        enumerate(role, &COM_CLASS, false, &mut devices)?;
        if role == Role::Target {
            let mut hid = GUID::default();
            unsafe {
                HidD_GetHidGuid(&mut hid);
            }
            enumerate(role, &hid, true, &mut devices)?;
        }
        match devices.len() {
            0 => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no matching WiredKVM USB device",
            )),
            1 => Ok(devices.pop().unwrap()),
            _ => Err(invalid("more than one matching WiredKVM device")),
        }
    }
    fn path(&self, kind: Interface) -> io::Result<&Path> {
        let mut paths = self.paths.iter().filter(|p| p.kind == kind);
        let path = paths.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "WiredKVM interface unavailable")
        })?;
        if paths.next().is_some() {
            return Err(invalid("ambiguous WiredKVM interface"));
        }
        Ok(path)
    }
    fn open(&self, kind: Interface) -> io::Result<Port> {
        let path = self.path(kind)?;
        let port = Port::open(&path.name, kind == Interface::Hid)?;
        let live = Self::discover(self.role)?;
        if live.parent != self.parent || live.path(kind)? != path {
            return Err(invalid("USB identity changed during open"));
        }
        Ok(port)
    }
    pub fn open_control(&self) -> io::Result<Port> {
        self.open(Interface::Control)
    }
    pub fn open_files(&self) -> io::Result<Port> {
        self.open(Interface::Files)
    }
    pub fn open_clipboard_hid(&self) -> io::Result<ClipboardHid> {
        ClipboardHid::checked(self.open(Interface::Hid)?)
    }
}
