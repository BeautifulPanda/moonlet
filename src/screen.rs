// Primary monitor rectangle and DPI. With per-monitor awareness
// GetDpiForSystem stays fixed for the whole session, so ask the monitor.

use windows::Win32::Foundation::POINT;
#[cfg(feature = "orbit")]
use windows::Win32::Foundation::RECT;
#[cfg(feature = "orbit")]
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
#[cfg(feature = "orbit")]
use windows::Win32::UI::Shell::{
    ABE_TOP, ABM_GETSTATE, ABM_GETTASKBARPOS, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
};

fn primary() -> HMONITOR {
    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
}

pub fn dpi() -> u32 {
    let (mut dpi, mut dpi_y) = (96, 96);
    unsafe {
        let _ = GetDpiForMonitor(primary(), MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
    }
    dpi
}

#[cfg(feature = "orbit")]
fn monitor_info() -> MONITORINFO {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetMonitorInfoW(primary(), &mut info);
    }
    info
}

#[cfg(feature = "orbit")]
pub fn orbit_area() -> RECT {
    let info = monitor_info();
    let monitor = info.rcMonitor;
    RECT {
        top: orbit_top(monitor.top, info.rcWork.top, autohide_top_height(&monitor)),
        ..monitor
    }
}

#[cfg(feature = "orbit")]
fn autohide_top_height(monitor: &RECT) -> i32 {
    let mut data = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    unsafe {
        if SHAppBarMessage(ABM_GETSTATE, &mut data) as u32 & ABS_AUTOHIDE == 0
            || SHAppBarMessage(ABM_GETTASKBARPOS, &mut data) == 0
        {
            return 0;
        }
    }
    let bar = data.rc;
    let center = (bar.left + bar.right) / 2;
    if data.uEdge != ABE_TOP || center < monitor.left || center >= monitor.right {
        return 0;
    }
    bar.bottom - bar.top
}

#[cfg(feature = "orbit")]
fn orbit_top(monitor_top: i32, work_top: i32, autohide_height: i32) -> i32 {
    work_top.max(monitor_top + autohide_height)
}

#[cfg(all(test, feature = "orbit"))]
mod tests {
    use super::orbit_top;

    #[test]
    fn bottom_taskbar_keeps_the_screen_top() {
        assert_eq!(orbit_top(0, 0, 0), 0);
    }

    #[test]
    fn top_taskbar_moves_the_orbit_below_it() {
        assert_eq!(orbit_top(0, 40, 0), 40);
    }

    #[test]
    fn hidden_top_taskbar_leaves_room_for_itself() {
        assert_eq!(orbit_top(0, 0, 40), 40);
    }
}
