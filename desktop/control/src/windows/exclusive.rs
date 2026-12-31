// Whether one program holds a monitor's picture to itself, so that no other window shows on it.

use windows_sys::Wdk::Graphics::Direct3D::{
  D3DKMT_CHECKVIDPNEXCLUSIVEOWNERSHIP, D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME,
  D3DKMTCheckVidPnExclusiveOwnership, D3DKMTCloseAdapter, D3DKMTOpenAdapterFromGdiDisplayName,
};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFOEXW};

use crate::listed::exclusive;

/// Whether the monitor is held. One that cannot be opened is taken as free, which leaves it to whether a notice
/// shows on it.
pub fn held(monitor: HMONITOR) -> bool {
  let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
  info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
  if unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) } == 0 {
    return false;
  }
  let mut open = D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME {
    DeviceName: info.szDevice,
    ..Default::default()
  };
  if unsafe { D3DKMTOpenAdapterFromGdiDisplayName(&mut open) } != 0 {
    return false;
  }
  let asked = D3DKMT_CHECKVIDPNEXCLUSIVEOWNERSHIP {
    hAdapter: open.hAdapter,
    VidPnSourceId: open.VidPnSourceId,
  };
  let status = unsafe { D3DKMTCheckVidPnExclusiveOwnership(&asked) };
  let adapter = D3DKMT_CLOSEADAPTER {
    hAdapter: open.hAdapter,
  };
  unsafe { D3DKMTCloseAdapter(&adapter) };
  exclusive(status)
}
