//! Facts about the machine that explain a result: CPU, RAM, driver version and the state
//! of the GPU's PCIe link, which on a discrete card decides how fast it reads system memory.

use windows::core::{w, Interface, GUID, HSTRING};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW, CM_Locate_DevNodeW,
    CM_GETIDLIST_FILTER_ENUMERATOR, CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS,
};
use windows::Win32::Devices::Properties::DEVPROPTYPE;
use windows::Win32::Foundation::DEVPROPKEY;
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter1, IDXGIDevice};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

/// The PCIe link of the GPU as Windows reports it (`DEVPKEY_PciDevice_*`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Link {
    pub(crate) speed: u32,
    pub(crate) width: u32,
    pub(crate) max_speed: u32,
    pub(crate) max_width: u32,
}

impl Link {
    pub(crate) fn current(&self) -> String {
        format!("Gen{} x{}", self.speed, self.width)
    }
    pub(crate) fn maximum(&self) -> String {
        format!("Gen{} x{}", self.max_speed, self.max_width)
    }
    pub(crate) fn max_speed_rank(&self) -> f64 {
        Link {
            speed: self.max_speed,
            width: self.max_width,
            ..*self
        }
        .rank()
    }
    /// Rough one-direction bandwidth in GB/s, to compare links with each other.
    pub(crate) fn rank(&self) -> f64 {
        let per_lane = match self.speed {
            1 => 0.25,
            2 => 0.5,
            3 => 0.985,
            4 => 1.969,
            5 => 3.938,
            _ => 0.0,
        };
        per_lane * self.width as f64
    }
}

const PCI_DEVICE: GUID = GUID::from_u128(0x3ab22e31_8264_4b4e_9af5_a8d2d8e33e62);

fn key(pid: u32) -> DEVPROPKEY {
    DEVPROPKEY {
        fmtid: PCI_DEVICE,
        pid,
    }
}

fn prop_u32(inst: u32, k: &DEVPROPKEY) -> Option<u32> {
    let mut ty = DEVPROPTYPE(0);
    let mut buf = [0u8; 4];
    let mut size = 4u32;
    let r = unsafe { CM_Get_DevNode_PropertyW(inst, k, &mut ty, Some(buf.as_mut_ptr()), &mut size, 0) };
    (r == CR_SUCCESS && size == 4).then(|| u32::from_le_bytes(buf))
}

fn pci_instance_ids() -> Vec<String> {
    unsafe {
        let mut len = 0u32;
        if CM_Get_Device_ID_List_SizeW(&mut len, w!("PCI"), CM_GETIDLIST_FILTER_ENUMERATOR) != CR_SUCCESS {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_ID_ListW(w!("PCI"), &mut buf, CM_GETIDLIST_FILTER_ENUMERATOR) != CR_SUCCESS {
            return Vec::new();
        }
        buf.split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect()
    }
}

/// Reads the current and maximum PCIe link of the PCI device with this vendor and device id.
/// `None` when Windows does not expose it (integrated GPUs, some drivers, old Windows).
pub(crate) fn pcie_link(vendor: u32, device: u32) -> Option<Link> {
    let tag = format!("VEN_{vendor:04X}&DEV_{device:04X}");
    for id in pci_instance_ids()
        .into_iter()
        .filter(|i| i.to_ascii_uppercase().contains(&tag))
    {
        let mut inst = 0u32;
        let r =
            unsafe { CM_Locate_DevNodeW(&mut inst, &HSTRING::from(id.as_str()), CM_LOCATE_DEVNODE_NORMAL) };
        if r != CR_SUCCESS {
            continue;
        }
        if let (Some(speed), Some(width), Some(max_speed), Some(max_width)) = (
            prop_u32(inst, &key(9)),
            prop_u32(inst, &key(10)),
            prop_u32(inst, &key(11)),
            prop_u32(inst, &key(12)),
        ) {
            return Some(Link {
                speed,
                width,
                max_speed,
                max_width,
            });
        }
    }
    None
}

/// CPU, RAM and driver version lines for the result header.
pub(crate) fn machine_lines(adapter: &IDXGIAdapter1) -> String {
    let mut s = String::new();
    let cpu = std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| "unknown".into());
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0);
    s.push_str(&format!("cpu: {cpu}, {threads} logical processors\n"));
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() {
        s.push_str(&format!(
            "system RAM: {:.1} GiB\n",
            m.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0)
        ));
    }
    if let Ok(v) = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) } {
        let v = v as u64;
        s.push_str(&format!(
            "display driver: {}.{}.{}.{}\n",
            (v >> 48) & 0xffff,
            (v >> 32) & 0xffff,
            (v >> 16) & 0xffff,
            v & 0xffff
        ));
    }
    s
}
