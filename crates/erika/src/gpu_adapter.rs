//! Which DXGI adapter Erika decodes, upscales and renders on (Windows).
//!
//! Erika otherwise uses the system default adapter: the one that drives the
//! primary display, which on a hybrid machine can be the integrated GPU. The
//! host may name another adapter by LUID; the D3D11VA decoder and the D3D11
//! renderer then create their devices on it, and the upscalers follow the
//! renderer. The choice is process-wide and applies to devices created after
//! it is set, so hosts set it before opening media.

use std::sync::atomic::{AtomicU64, Ordering};

use ::windows::Wdk::Graphics::Direct3D::{
    D3DKMT_ADAPTERADDRESS, D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMLUID,
    D3DKMT_QUERYADAPTERINFO, D3DKMTCloseAdapter, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo,
    KMTQAITYPE_ADAPTERADDRESS,
};
use ::windows::Win32::Foundation::LUID;
use ::windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
    IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6,
};
use ::windows::core::Interface;

static PREFERRED_LUID: AtomicU64 = AtomicU64::new(0);

/// Names the adapter to use by LUID (`HighPart << 32 | LowPart`); 0 restores
/// the system default.
pub fn set_preferred_adapter_luid(luid: u64) {
    PREFERRED_LUID.store(luid, Ordering::Relaxed);
}

pub fn preferred_adapter_luid() -> Option<u64> {
    match PREFERRED_LUID.load(Ordering::Relaxed) {
        0 => None,
        luid => Some(luid),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterInfo {
    pub name: String,
    pub luid: u64,
    pub vendor_id: u32,
    pub device_id: u32,
    pub dedicated_video_memory: u64,
    pub software: bool,
    /// The adapter the system uses when none is named (DXGI enumeration 0).
    pub system_default: bool,
    /// The adapter DXGI ranks first for high performance.
    pub high_performance: bool,
    /// The GPU's PCI bus, device and function. None for adapters with no
    /// device of their own (software and virtual ones), which can repeat a
    /// physical GPU's name.
    pub pci_location: Option<(u32, u32, u32)>,
}

/// Asks the kernel graphics driver where the adapter with `luid` sits on PCI.
fn pci_location(luid: LUID) -> Option<(u32, u32, u32)> {
    let mut open = D3DKMT_OPENADAPTERFROMLUID {
        AdapterLuid: luid,
        hAdapter: 0,
    };
    if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) }.is_err() {
        return None;
    }
    let mut address = D3DKMT_ADAPTERADDRESS::default();
    let mut query = D3DKMT_QUERYADAPTERINFO {
        hAdapter: open.hAdapter,
        Type: KMTQAITYPE_ADAPTERADDRESS,
        pPrivateDriverData: (&mut address as *mut D3DKMT_ADAPTERADDRESS).cast(),
        PrivateDriverDataSize: size_of::<D3DKMT_ADAPTERADDRESS>() as u32,
    };
    let queried = unsafe { D3DKMTQueryAdapterInfo(&mut query) }.is_ok();
    let _ = unsafe {
        D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
            hAdapter: open.hAdapter,
        })
    };
    (queried && address.BusNumber != u32::MAX).then_some((
        address.BusNumber,
        address.DeviceNumber,
        address.FunctionNumber,
    ))
}

fn luid_of(adapter: &IDXGIAdapter1) -> Option<u64> {
    let desc = unsafe { adapter.GetDesc1() }.ok()?;
    Some(((desc.AdapterLuid.HighPart as u32 as u64) << 32) | desc.AdapterLuid.LowPart as u64)
}

/// Lists the adapters in DXGI enumeration order.
pub fn adapters() -> Vec<AdapterInfo> {
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return Vec::new();
    };
    let high_performance = factory.cast::<IDXGIFactory6>().ok().and_then(|factory| {
        let adapter: IDXGIAdapter1 =
            unsafe { factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE) }
                .ok()?;
        luid_of(&adapter)
    });
    let mut list = Vec::new();
    let mut index = 0;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(index) } {
        if let (Ok(desc), Some(luid)) = (unsafe { adapter.GetDesc1() }, luid_of(&adapter)) {
            let name_len = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            list.push(AdapterInfo {
                name: String::from_utf16_lossy(&desc.Description[..name_len]),
                luid,
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                dedicated_video_memory: desc.DedicatedVideoMemory as u64,
                software: desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
                system_default: index == 0,
                high_performance: high_performance == Some(luid),
                pci_location: pci_location(desc.AdapterLuid),
            });
        }
        index += 1;
    }
    list
}

/// The preferred adapter and its DXGI enumeration index, when one is set and
/// still present.
pub(crate) fn preferred_adapter() -> Option<(IDXGIAdapter1, u32)> {
    let luid = preferred_adapter_luid()?;
    let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok()?;
    let mut index = 0;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(index) } {
        if luid_of(&adapter) == Some(luid) {
            return Some((adapter, index));
        }
        index += 1;
    }
    None
}

/// The name of the GPU `device` is on, with its PCI location, for the debug
/// HUD and diagnostics.
pub(crate) fn device_adapter_label(
    device: &::windows::Win32::Graphics::Direct3D11::ID3D11Device,
) -> Option<String> {
    use ::windows::Win32::Graphics::Dxgi::IDXGIDevice;
    let adapter = unsafe { device.cast::<IDXGIDevice>().ok()?.GetAdapter() }.ok()?;
    let desc = unsafe { adapter.GetDesc() }.ok()?;
    let name_len = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..name_len]);
    Some(match pci_location(desc.AdapterLuid) {
        Some((bus, device, function)) => {
            format!("{name} (PCI {bus:02x}:{device:02x}.{function:x})")
        }
        None => name,
    })
}
