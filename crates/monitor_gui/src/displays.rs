//! The displays the wall may put a window on.
//!
//! Only Windows answers. An X11 window manager normally honours a position
//! request but the displays are behind `xrandr`, a Wayland compositor places
//! windows itself, and a full screen window on macOS is a Space of its own -
//! so everywhere else this returns nothing and the wall keeps to the count, the
//! pages and the full screen flags, which every platform can honour.
//!
//! The list answers three questions: how the work areas are laid out in
//! physical pixels, what each display calls itself, and how many pixels a point
//! is worth there. That last one is why the answers are in pixels at all: two
//! screens of the same size can be set to different scalings, and a rectangle
//! measured in points then means a different size on each of them.

use monitor_core::workspace::Screen;

/// The displays the wall may place a window on, in the platform's order.
///
/// Empty means this program does not know where the windows are, and must not
/// promise to put them back there - see [`monitor_core::workspace::caps`].
pub fn screens() -> Vec<Screen> {
    #[cfg(windows)]
    {
        windows::screens()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// The display adapters the platform reports, as `(device name, description)`.
///
/// Only for `--workspace-doctor`: when a window lands on the wrong screen, the
/// question is which of these the system thinks it has.
pub fn adapters() -> Vec<(String, String)> {
    #[cfg(windows)]
    {
        windows::adapters()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
mod windows {
    use monitor_core::workspace::{Screen, WindowRect};
    use windows_sys::Win32::Foundation::{BOOL, LPARAM, RECT, TRUE};
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, DISPLAY_DEVICEW, HDC, HMONITOR,
        MONITORINFO, MONITORINFOEXW,
    };
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    /// `MONITORINFOF_PRIMARY`: the monitor the system calls the main display.
    /// Absent from this version of the bindings, and not worth a newer one.
    const MONITORINFOF_PRIMARY: u32 = 0x0000_0001;

    /// `EDD_GET_DEVICE_INTERFACE_NAME`: ask for the device's own identifier
    /// rather than a name built from the driver and the output it is on. The
    /// identifier is what survives the monitor being moved to another port.
    const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 0x0000_0001;

    /// The most monitors the system will report. Only a ceiling for the walk
    /// below, which stops at the first failure anyway.
    const MAX_ADAPTERS: u32 = 16;
    const MAX_MONITORS: u32 = 8;

    pub(super) fn screens() -> Vec<Screen> {
        let mut found: Vec<Screen> = Vec::new();
        unsafe {
            EnumDisplayMonitors(
                0,
                std::ptr::null(),
                Some(collect),
                &mut found as *mut Vec<Screen> as LPARAM,
            );
        }
        // A display with no area is a display in the middle of being turned
        // off; placing a window on it would put it nowhere.
        found.retain(|screen| screen.work.width >= 1.0 && screen.work.height >= 1.0);
        found
    }

    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let list = &mut *(data as *mut Vec<Screen>);
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(monitor, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) == 0 {
            return TRUE;
        }
        // The work area, not the whole screen: a window placed on the whole
        // screen opens under the task bar.
        let work = info.monitorInfo.rcWork;
        let name = wide(&info.szDevice);
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let dpi = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let scale = if dpi == 0 && dpi_x > 0 { dpi_x as f32 / 96.0 } else { 1.0 };
        list.push(Screen {
            work: WindowRect {
                x: work.left as f32,
                y: work.top as f32,
                width: (work.right - work.left) as f32,
                height: (work.bottom - work.top) as f32,
            },
            id: identity(&name),
            name: Some(name),
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            scale,
        });
        TRUE
    }

    /// The `DeviceID` of the monitor attached to the adapter named `adapter`,
    /// which is `MONITOR\DEL4098\{4d36e96e-...}\0003` on Windows.
    ///
    /// The monitor is asked for by the adapter's name because that is the name
    /// `GetMonitorInfoW` reports for the same display; there is no call that
    /// goes from a monitor handle to its EDID.
    fn identity(adapter: &str) -> Option<String> {
        let adapter_wide: Vec<u16> = adapter.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            for index in 0..MAX_MONITORS {
                let mut monitor: DISPLAY_DEVICEW = std::mem::zeroed();
                monitor.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
                if EnumDisplayDevicesW(
                    adapter_wide.as_ptr(),
                    index,
                    &mut monitor,
                    EDD_GET_DEVICE_INTERFACE_NAME,
                ) == 0
                {
                    break;
                }
                let id = wide(&monitor.DeviceID);
                if !id.is_empty() {
                    return Some(id);
                }
            }
        }
        None
    }

    /// The adapters the system reports, for the diagnostic listing.
    pub(super) fn adapters() -> Vec<(String, String)> {
        let mut found = Vec::new();
        unsafe {
            for index in 0..MAX_ADAPTERS {
                let mut adapter: DISPLAY_DEVICEW = std::mem::zeroed();
                adapter.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
                if EnumDisplayDevicesW(std::ptr::null(), index, &mut adapter, 0) == 0 {
                    break;
                }
                found.push((wide(&adapter.DeviceName), wide(&adapter.DeviceString)));
            }
        }
        found
    }

    fn wide(bytes: &[u16]) -> String {
        let end = bytes.iter().position(|unit| *unit == 0).unwrap_or(bytes.len());
        String::from_utf16_lossy(&bytes[..end])
    }
}
