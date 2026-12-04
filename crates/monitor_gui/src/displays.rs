//! The displays the wall may put a window on.
//!
//! Windows, X11 and macOS answer. An X11 client - including XWayland one
//! inside a Wayland session - can be given a position and can ask RandR where
//! the displays are; macOS asks CoreGraphics, the same source winit uses.
//! A native Wayland client has neither: a compositor places windows itself and
//! winit has no call to name the output a window belongs on. Where a platform
//! cannot answer, this returns nothing and the wall keeps to the count, the
//! pages and the full screen flags, which every platform can honour. The
//! rectangles are in physical pixels in the global desktop space, whose origin
//! is top left on all three - CoreGraphics already reports it that way, and
//! winit flips AppKit's bottom-left origin before an app ever sees it.
//!
//! The list answers three questions: how the work areas are laid out in
//! physical pixels, what each display calls itself, and how many pixels a point
//! is worth there. That last one is why the answers are in pixels at all: two
//! screens of the same size can be set to different scalings, and a rectangle
//! measured in points then means a different size on each of them.

use monitor_core::workspace::Screen;

/// A global pointer sample, in egui points with a top-left origin.
///
/// Winit's events stop at the viewport the pointer left; this is the outside
/// view a drag needs while it is crossing to another window. `None` on a
/// platform that cannot answer - a native Wayland client has no global
/// pointer - means a drag stays in the viewport it started in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pointer {
    /// Global position in egui points, using the scale of the display the
    /// pointer is on. A viewport may use a different `pixels_per_point` (a UI
    /// zoom, or a window born on another display), so `scale` travels with the
    /// position: multiply back to physical pixels, then divide by the
    /// viewport's own ppp before comparing with its rectangles.
    pub pos: egui::Pos2,
    pub scale: f32,
    pub primary_down: bool,
}

impl Pointer {
    /// This pointer in one viewport's point space.
    pub fn in_points(self, pixels_per_point: f32) -> egui::Pos2 {
        if pixels_per_point > 0.0 {
            self.pos * (self.scale / pixels_per_point)
        } else {
            self.pos
        }
    }
}

/// Where the pointer is on the whole desktop, if the platform can say.
///
/// This exists only to find a cell in *another* viewport, so it is worth
/// nothing on a session that cannot drag across windows. Asking for it there
/// is worse than useless: under Wayland the only X server to connect to is
/// Xwayland, whose root-window `query_pointer` does not carry the compositor's
/// button state. A release the compositor never delivered still reads as
/// "button up", which ends a long press the instant it becomes active - the
/// swap flashes and dies. Gate on the capability so such a session falls back
/// to egui's own pointer and release events, which it does receive.
pub fn pointer() -> Option<Pointer> {
    if !monitor_core::workspace::caps().can_drag_across_windows {
        return None;
    }
    #[cfg(windows)]
    {
        windows::pointer()
    }
    #[cfg(target_os = "linux")]
    {
        x11::pointer()
    }
    #[cfg(target_os = "macos")]
    {
        macos::pointer()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// The displays the wall may place a window on, in the platform's order.
///
/// Empty means this program does not know where the windows are, and must not
/// promise to put them back there - see [`monitor_core::workspace::caps`].
pub fn screens() -> Vec<Screen> {
    #[cfg(windows)]
    {
        windows::screens()
    }
    #[cfg(target_os = "linux")]
    {
        x11::screens()
    }
    #[cfg(target_os = "macos")]
    {
        macos::screens()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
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
    #[cfg(target_os = "linux")]
    {
        x11::adapters()
    }
    #[cfg(target_os = "macos")]
    {
        macos::adapters()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Vec::new()
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::Pointer;
    use std::collections::HashMap;

    use cocoa::appkit::{NSEvent, NSScreen};
    use cocoa::base::{id, nil};
    use cocoa::foundation::{NSArray, NSDictionary, NSAutoreleasePool, NSString};
    use core_graphics::display::{CGDirectDisplayID, CGDisplay};
    use objc::{msg_send, sel, sel_impl};

    use monitor_core::workspace::{Screen, WindowRect};

    /// The bytes of a UUID as returned by CoreFoundation. Laid out this way
    /// because `CFUUIDGetUUIDBytes` is a C struct passed by value.
    #[repr(C)]
    #[derive(Default)]
    struct UuidBytes {
        byte0: u8,
        byte1: u8,
        byte2: u8,
        byte3: u8,
        byte4: u8,
        byte5: u8,
        byte6: u8,
        byte7: u8,
        byte8: u8,
        byte9: u8,
        byte10: u8,
        byte11: u8,
        byte12: u8,
        byte13: u8,
        byte14: u8,
        byte15: u8,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGDisplayCreateUUIDFromDisplayID(display: CGDirectDisplayID) -> *mut std::ffi::c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFUUIDGetUUIDBytes(uuid: *const std::ffi::c_void) -> UuidBytes;
        fn CFRelease(obj: *const std::ffi::c_void);
    }

    /// The displays CoreGraphics reports, in its own order. `CGDisplayBounds`
    /// is in points with a top-left origin, the space winit's public position
    /// API uses; the work rectangles here are in physical pixels, so each is
    /// scaled by the display it belongs to.
    ///
    /// Called on the main UI thread: `NSScreen` is main-thread-only in AppKit,
    /// and winit defers its own screen queries onto that thread for the same
    /// reason. All callers here (startup restore, doctor, the settle watch)
    /// already run there.
    pub(super) fn screens() -> Vec<Screen> {
        let Ok(displays) = CGDisplay::active_displays() else {
            return Vec::new();
        };
        let main = CGDisplay::main().id;
        let work_areas = work_areas();
        let mut found = Vec::new();
        for id in displays {
            let display = CGDisplay::new(id);
            let bounds = display.bounds();
            let points_width = bounds.size.width as f32;
            let points_height = bounds.size.height as f32;
            if points_width < 1.0 || points_height < 1.0 {
                continue;
            }
            // `CGDisplayPixelsWide` is a legacy call that reports the logical
            // width in a scaled Retina mode, so dividing it by the bounds
            // would always answer one. The mode's two widths are the pair
            // winit's `backingScaleFactor` stands for.
            let factor = display
                .display_mode()
                .map(|mode| scale(mode.pixel_width(), mode.width()))
                .unwrap_or(1.0);
            // NSScreen's visibleFrame is the only work area that leaves room
            // for the menu bar and Dock; CGDisplayBounds alone includes them.
            // Windows uses rcWork and X11 uses _NET_WORKAREA for the same job.
            // The two APIs use opposite Y origins, so work_areas() has already
            // flipped Cocoa's frame into CG's top-left space, in points.
            let area = work_areas.get(&id).copied().unwrap_or(WorkArea {
                x: bounds.origin.x as f32,
                y: bounds.origin.y as f32,
                width: points_width,
                height: points_height,
            });
            let work = WindowRect {
                x: area.x * factor,
                y: area.y * factor,
                width: area.width * factor,
                height: area.height * factor,
            };
            found.push(Screen {
                work,
                // A CGDirectDisplayID names a framebuffer and can change with
                // a cable or a mode change; the UUID names the display itself,
                // which is what winit uses for its own identity.
                id: identity(id).map(|uuid| format!("cguuid:{uuid}")),
                name: Some(format!("Display {id}")),
                primary: id == main,
                scale: factor,
            });
        }
        found
    }

    /// A display's usable rectangle in points, top-left origin (CG's space).
    #[derive(Clone, Copy)]
    struct WorkArea {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    }

    /// The menu-bar-and-Dock-free area of each display, keyed by CG display id.
    ///
    /// Cocoa and CoreGraphics disagree on the Y axis: Cocoa puts the origin at
    /// the bottom left of the main display and Y grows upward, CoreGraphics at
    /// the top left and Y grows downward. Both report a display's full frame,
    /// so the insets can be taken in Cocoa space and applied to the CG frame:
    /// what is inset from the top in Cocoa is inset from the top in CG too.
    fn work_areas() -> HashMap<CGDirectDisplayID, WorkArea> {
        // Cocoa hands back autoreleased objects; the key below is alloc/init'd
        // and made autoreleased explicitly. A pool drains all of them on exit.
        objc::rc::autoreleasepool(|| unsafe {
            let mut found = HashMap::new();
            let screens: id = NSScreen::screens(nil);
            if screens.is_null() {
                return found;
            }
            let count = NSArray::count(screens);
            let key: id = NSString::alloc(nil).init_str("NSScreenNumber").autorelease();
            for i in 0..count {
                let screen: id = NSArray::objectAtIndex(screens, i);
                if screen.is_null() {
                    continue;
                }
                let description: id = NSScreen::deviceDescription(screen);
                if description.is_null() {
                    continue;
                }
                // AppKit guarantees NSScreenNumber is an NSNumber.
                let number: id = NSDictionary::objectForKey_(description, key);
                if number.is_null() {
                    continue;
                }
                // objc 0.2's msg_send! expands a `cargo-clippy` cfg that the
                // current check-cfg lint does not know about.
                #[allow(unexpected_cfgs)]
                let display_id: CGDirectDisplayID = msg_send![number, unsignedIntValue];
                let frame = NSScreen::frame(screen);
                let visible = NSScreen::visibleFrame(screen);
                let frame_top = frame.origin.y + frame.size.height;
                let visible_top = visible.origin.y + visible.size.height;
                let inset_top = (frame_top - visible_top) as f32;
                let inset_left = (visible.origin.x - frame.origin.x) as f32;
                let width = visible.size.width as f32;
                let height = visible.size.height as f32;
                if width < 1.0 || height < 1.0 {
                    continue;
                }
                // In CG space the display's top edge is its bounds origin Y;
                // inset from there by the same amount Cocoa reported.
                let bounds = CGDisplay::new(display_id).bounds();
                found.insert(
                    display_id,
                    WorkArea {
                        x: (bounds.origin.x as f32) + inset_left,
                        y: (bounds.origin.y as f32) + inset_top,
                        width,
                        height,
                    },
                );
            }
            found
        })
    }

    /// The displays for the diagnostic listing.
    pub(super) fn adapters() -> Vec<(String, String)> {
        let Ok(displays) = CGDisplay::active_displays() else {
            return Vec::new();
        };
        displays
            .iter()
            .map(|id| {
                let display = CGDisplay::new(*id);
                (
                    format!("CG display {id}"),
                    format!("model {} vendor {}", display.model_number(), display.vendor_number()),
                )
            })
            .collect()
    }

    /// Physical pixels per point. Both numbers come from the current display
    /// mode, so a Retina display in a scaled mode still reports its real two.
    fn scale(pixels: u64, points: u64) -> f32 {
        if points > 0 && pixels > 0 {
            (pixels as f32 / points as f32).clamp(0.25, 8.0)
        } else {
            1.0
        }
    }

    /// The display's own UUID, as sixteen hex bytes. Like winit, this is the
    /// identity that survives a restart, a mode change and a different port.
    fn identity(id: CGDirectDisplayID) -> Option<String> {
        let uuid = unsafe { CGDisplayCreateUUIDFromDisplayID(id) };
        if uuid.is_null() {
            return None;
        }
        let bytes = unsafe { CFUUIDGetUUIDBytes(uuid) };
        unsafe { CFRelease(uuid) };
        let fields = [
            bytes.byte0, bytes.byte1, bytes.byte2, bytes.byte3, bytes.byte4, bytes.byte5,
            bytes.byte6, bytes.byte7, bytes.byte8, bytes.byte9, bytes.byte10, bytes.byte11,
            bytes.byte12, bytes.byte13, bytes.byte14, bytes.byte15,
        ];
        Some(fields.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    /// AppKit's global mouse position, in points with a bottom-left origin.
    /// Flip it into the top-left space the rest of this file uses. The point
    /// is in points, but a viewport's `inner_rect` is physical pixels divided
    /// by that viewport's ppp, so `scale` carries the backing factor of the
    /// display the pointer is on: a Retina window and a non-Retina one must
    /// not read the same global point as different local positions.
    pub(super) fn pointer() -> Option<Pointer> {
        let point = unsafe { NSEvent::mouseLocation(nil) };
        let buttons = unsafe { NSEvent::pressedMouseButtons(nil) };
        let main = CGDisplay::main();
        let height = main.bounds().size.height as f32;
        let pos = egui::pos2(point.x as f32, height - point.y as f32);
        let display = CGDisplay::active_displays()
            .ok()
            .and_then(|ids| ids.into_iter().map(CGDisplay::new).find(|display| {
                let bounds = display.bounds();
                let x = bounds.origin.x as f32;
                let y = bounds.origin.y as f32;
                pos.x >= x
                    && pos.x <= x + bounds.size.width as f32
                    && pos.y >= y
                    && pos.y <= y + bounds.size.height as f32
            }))
            .unwrap_or(main);
        let scale = display
            .display_mode()
            .map(|mode| super::macos::scale(mode.pixel_width(), mode.width()))
            .unwrap_or(1.0);
        Some(Pointer {
            pos,
            scale,
            primary_down: buttons & 1 == 1,
        })
    }

}

#[cfg(target_os = "linux")]
mod x11 {
    use super::Pointer;
    use monitor_core::workspace::{Screen, WindowRect};
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::{self, ConnectionExt as Randr};
    use x11rb::protocol::xproto::{self, ConnectionExt as Xproto};

    /// `GetMonitors` arrived in RandR 1.5. Older servers only describe CRTCs,
    /// which cannot tell a monitor from two outputs cloned onto one.
    const RANDR_VERSION: (u32, u32) = (1, 5);

    pub(super) fn screens() -> Vec<Screen> {
        let Ok((conn, number)) = x11rb::connect(None) else {
            return Vec::new();
        };
        let Some(screen) = conn.setup().roots.get(number) else {
            return Vec::new();
        };
        let root = screen.root;
        let Some(version) = conn
            .randr_query_version(RANDR_VERSION.0, RANDR_VERSION.1)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
        else {
            return Vec::new();
        };
        if (version.major_version, version.minor_version) < RANDR_VERSION {
            return Vec::new();
        }
        let Some(reply) = conn
            .randr_get_monitors(root, true)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
        else {
            return Vec::new();
        };
        // RandR reports the whole output. A panel along an edge is not part of
        // the area a window may use, and EWMH names that area on the root.
        let workarea = net_workarea(&conn, root);
        let mut found = Vec::new();
        for info in reply.monitors {
            if info.width == 0 || info.height == 0 {
                continue;
            }
            let full = WindowRect {
                x: info.x as f32,
                y: info.y as f32,
                width: info.width as f32,
                height: info.height as f32,
            };
            let work = workarea
                .and_then(|area| clip(full, area))
                .filter(|rect| rect.width >= 1.0 && rect.height >= 1.0)
                .unwrap_or(full);
            found.push(Screen {
                work,
                id: info.outputs.first().and_then(|output| identity(&conn, *output)),
                name: atom_text(&conn, info.name),
                primary: info.primary,
                scale: scaling(
                    &conn,
                    root,
                    number,
                    info.width,
                    info.height,
                    info.width_in_millimeters,
                    info.height_in_millimeters,
                ),
            });
        }
        found
    }

    /// The outputs the server reports, for the diagnostic listing.
    pub(super) fn adapters() -> Vec<(String, String)> {
        let Ok((conn, number)) = x11rb::connect(None) else {
            return Vec::new();
        };
        let Some(screen) = conn.setup().roots.get(number) else {
            return Vec::new();
        };
        let Some(resources) = conn
            .randr_get_screen_resources_current(screen.root)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
        else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for output in resources.outputs {
            let Some(info) = conn
                .randr_get_output_info(output, resources.config_timestamp)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
            else {
                continue;
            };
            let state = match info.connection {
                randr::Connection::CONNECTED => "connected",
                randr::Connection::DISCONNECTED => "disconnected",
                _ => "unknown",
            };
            found.push((String::from_utf8_lossy(&info.name).into_owned(), state.to_owned()));
        }
        found
    }

    /// The area EWMH says a window may use, or `None` when the window manager
    /// does not publish it. Only the first desktop's rectangle is taken: the
    /// wall does not change desktops while it is running.
    fn net_workarea<C: Connection>(conn: &C, root: xproto::Window) -> Option<WindowRect> {
        let atom = conn.intern_atom(false, b"_NET_WORKAREA").ok()?.reply().ok()?.atom;
        let reply = conn
            .get_property(false, root, atom, xproto::AtomEnum::CARDINAL, 0, 4)
            .ok()?
            .reply()
            .ok()?;
        let values: Vec<u32> = reply.value32()?.collect();
        let values: [u32; 4] = values.as_slice().try_into().ok()?;
        let rect = WindowRect {
            x: values[0] as f32,
            y: values[1] as f32,
            width: values[2] as f32,
            height: values[3] as f32,
        };
        rect.is_sane().then_some(rect)
    }

    /// The part of `inner` inside `outer`.
    fn clip(inner: WindowRect, outer: WindowRect) -> Option<WindowRect> {
        let x = inner.x.max(outer.x);
        let y = inner.y.max(outer.y);
        let right = inner.right().min(outer.right());
        let bottom = inner.bottom().min(outer.bottom());
        (right > x && bottom > y).then_some(WindowRect {
            x,
            y,
            width: right - x,
            height: bottom - y,
        })
    }

    /// Physical pixels per point, by the same rules winit uses to size and
    /// place an X11 window. A rectangle in points converted with a different
    /// scale than the one winit applies would land somewhere else entirely, so
    /// the order matters: the environment first, then the desktop's Xft DPI,
    /// then what RandR says the glass measures.
    fn scaling<C: Connection>(
        conn: &C,
        root: xproto::Window,
        screen: usize,
        width: u16,
        height: u16,
        mm_width: u32,
        mm_height: u32,
    ) -> f32 {
        if let Ok(override_) = std::env::var("WINIT_X11_SCALE_FACTOR") {
            if override_.eq_ignore_ascii_case("randr") {
                return randr_scaling(width, height, mm_width, mm_height);
            }
            // winit panics on an invalid value; this is a reader, so an
            // answer it cannot use is simply skipped.
            if let Ok(value) = override_.parse::<f32>() {
                if value.is_finite() && value > 0.0 {
                    return value;
                }
            }
        }
        if let Some(dpi) = xsettings_dpi(conn, screen).or_else(|| resource_dpi(conn, root)) {
            if dpi > 0.0 {
                return dpi / 96.0;
            }
        }
        randr_scaling(width, height, mm_width, mm_height)
    }

    /// winit's RandR fallback: the geometric mean of the two axes, rounded to
    /// twelfths, never below one, and treated as unset above twenty.
    fn randr_scaling(width: u16, height: u16, mm_width: u32, mm_height: u32) -> f32 {
        if mm_width == 0 || mm_height == 0 {
            return 1.0;
        }
        let ppmm = ((width as f64 * height as f64) / (mm_width as f64 * mm_height as f64)).sqrt();
        let factor = (ppmm * (12.0 * 25.4 / 96.0)).round() / 12.0;
        let factor = factor.max(1.0);
        if factor <= 20.0 { factor as f32 } else { 1.0 }
    }

    /// `Xft/DPI` from the XSettings manager, in 1024ths of a point. This is
    /// what a GNOME desktop with a scaling above one actually publishes.
    fn xsettings_dpi<C: Connection>(conn: &C, screen: usize) -> Option<f32> {
        let name = format!("_XSETTINGS_S{screen}");
        let atom = conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom;
        let owner = conn.get_selection_owner(atom).ok()?.reply().ok()?.owner;
        if owner == 0 {
            return None;
        }
        let settings = atom_id(conn, b"_XSETTINGS_SETTINGS")?;
        let reply = conn
            .get_property(false, owner, settings, xproto::AtomEnum::ANY, 0, 1 << 16)
            .ok()?
            .reply()
            .ok()?;
        let data: Vec<u8> = reply.value8()?.collect();
        parse_xsettings_dpi(&data)
    }

    /// The integer setting named `Xft/DPI` in an XSettings block. A desktop
    /// publishes strings and colours alongside it, and their order is not
    /// fixed, so every kind has to be walked over rather than stopping at the
    /// first one that is not a number.
    fn parse_xsettings_dpi(data: &[u8]) -> Option<f32> {
        if data.len() < 12 {
            return None;
        }
        // Byte order (1), three pad bytes, then a serial: the first setting
        // starts at twelve and every setting is four-byte aligned.
        let little = match data[0] {
            b'l' => true,
            b'B' => false,
            // winit uses the machine's order for a block that says neither.
            _ => cfg!(target_endian = "little"),
        };
        let u32_at = |bytes: &[u8]| -> Option<u32> {
            let bytes: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
            Some(if little { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) })
        };
        let u16_at = |bytes: &[u8]| -> Option<u16> {
            let bytes: [u8; 2] = bytes.get(..2)?.try_into().ok()?;
            Some(if little { u16::from_le_bytes(bytes) } else { u16::from_be_bytes(bytes) })
        };
        let count = u32_at(&data[8..])? as usize;
        let mut at = 12;
        for _ in 0..count {
            // type (1), padding (1), name length (2), name padded to four,
            // last-change serial (4), then the value.
            let kind = *data.get(at)?;
            let length = u16_at(data.get(at + 2..)?)? as usize;
            at += 4;
            let name = data.get(at..at + length)?;
            at += length;
            at += (4 - length % 4) % 4;
            at += 4;
            match kind {
                0 => {
                    let value = u32_at(data.get(at..)?)?;
                    at += 4;
                    if name == b"Xft/DPI" {
                        return Some(value as f32 / 1024.0);
                    }
                }
                1 => {
                    // A string is a length followed by its bytes, padded.
                    let size = u32_at(data.get(at..)?)? as usize;
                    at += 4 + size + (4 - size % 4) % 4;
                }
                2 => at += 8, // four signed 16-bit channels
                _ => return None,
            }
        }
        None
    }

    /// `Xft.dpi` from the resource manager, for desktops without XSettings.
    fn resource_dpi<C: Connection>(conn: &C, root: xproto::Window) -> Option<f32> {
        let atom = atom_id(conn, b"RESOURCE_MANAGER")?;
        let reply = conn
            .get_property(false, root, atom, xproto::AtomEnum::ANY, 0, 1 << 16)
            .ok()?
            .reply()
            .ok()?;
        let text = String::from_utf8_lossy(&reply.value).into_owned();
        for line in text.lines() {
            if let Some((key, value)) = line.split_once(':') {
                if key.trim() == "Xft.dpi" {
                    return value.trim().parse::<f32>().ok();
                }
            }
        }
        None
    }

    fn atom_id<C: Connection>(conn: &C, name: &[u8]) -> Option<xproto::Atom> {
        conn.intern_atom(false, name).ok()?.reply().ok().map(|reply| reply.atom)
    }

    /// The EDID of the first output, hashed so it can name the monitor even
    /// when it is moved to another connector. An output with no EDID - a
    /// virtual display, most often - has no identity beyond its name.
    fn identity<C: Connection>(conn: &C, output: randr::Output) -> Option<String> {
        let atom = conn.intern_atom(false, b"EDID").ok()?.reply().ok()?.atom;
        let reply = conn
            .get_property(false, output, atom, xproto::AtomEnum::ANY, 0, 128)
            .ok()?
            .reply()
            .ok()?;
        let bytes: Vec<u8> = reply.value8()?.collect();
        if bytes.len() < 16 {
            return None;
        }
        let mut hash = 0xcbf29ce484222325u64;
        for byte in bytes {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        Some(format!("edid:{hash:016x}"))
    }

    fn atom_text<C: Connection>(conn: &C, atom: xproto::Atom) -> Option<String> {
        let reply = conn.get_atom_name(atom).ok()?.reply().ok()?;
        Some(String::from_utf8_lossy(&reply.name).into_owned())
    }

    // One X connection for the life of the thread: a drag samples the pointer
    // every frame, and reconnecting each time would also race winit's own
    // connection for the same display.
    std::thread_local! {
        static POINTER_CONNECTION: std::cell::RefCell<
            Option<(x11rb::rust_connection::RustConnection, usize)>,
        > = const { std::cell::RefCell::new(None) };
    }

    /// The root-window pointer, in points with a top-left origin. X11 gives
    /// physical pixels; the scale of the display under the pointer converts
    /// them into the space egui draws in. The implicit pointer grab X server
    /// applies on ButtonPress keeps the release coming to the source window,
    /// but the mask here is the authoritative button state while crossing.
    pub(super) fn pointer() -> Option<Pointer> {
        use x11rb::connection::Connection;

        let (physical, down) = POINTER_CONNECTION.with(|cell| {
            let mut held = cell.borrow_mut();
            if held.is_none() {
                *held = x11rb::connect(None).ok();
            }
            let (connection, number) = held.as_ref()?;
            let root = connection.setup().roots.get(*number)?.root;
            let reply = connection.query_pointer(root).ok()?.reply().ok()?;
            let down = u16::from(reply.mask) & u16::from(xproto::KeyButMask::BUTTON1);
            Some((egui::pos2(reply.root_x as f32, reply.root_y as f32), down))
        })?;
        let scale = super::screens()
            .iter()
            .find(|screen| {
                let work = screen.work;
                physical.x >= work.x
                    && physical.x <= work.x + work.width
                    && physical.y >= work.y
                    && physical.y <= work.y + work.height
            })
            .map(|screen| screen.scale)
            .filter(|scale| *scale > 0.0)
            .unwrap_or(1.0);
        Some(Pointer {
            pos: physical / scale,
            scale,
            primary_down: down != 0,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::{clip, parse_xsettings_dpi, randr_scaling};
        use monitor_core::workspace::WindowRect;

        /// Build one XSettings entry: type, name, serial, then its value.
        fn setting(little: bool, kind: u8, name: &[u8], value: &[u8]) -> Vec<u8> {
            let word = |n: u32| if little { n.to_le_bytes().to_vec() } else { n.to_be_bytes().to_vec() };
            let half = |n: u16| if little { n.to_le_bytes().to_vec() } else { n.to_be_bytes().to_vec() };
            let mut out = vec![kind, 0];
            out.extend(half(name.len() as u16));
            out.extend_from_slice(name);
            out.resize(out.len() + (4 - name.len() % 4) % 4, 0);
            out.extend(word(0));
            out.extend_from_slice(value);
            out.resize(out.len() + (4 - value.len() % 4) % 4, 0);
            out
        }

        fn block(little: bool, settings: &[Vec<u8>]) -> Vec<u8> {
            let word = |n: u32| if little { n.to_le_bytes().to_vec() } else { n.to_be_bytes().to_vec() };
            let mut out = vec![if little { b'l' } else { b'B' }, 0, 0, 0];
            out.extend(word(0));
            out.extend(word(settings.len() as u32));
            for entry in settings {
                out.extend_from_slice(entry);
            }
            out
        }

        #[test]
        fn xsettings_finds_dpi_after_a_string_and_an_odd_length_name() {
            let string = setting(
                true,
                1,
                b"Net/ThemeName",
                &{ let mut v = 7u32.to_le_bytes().to_vec(); v.extend(b"Adwaita"); v },
            );
            let dpi = setting(true, 0, b"Xft/DPI", &(192u32 * 1024).to_le_bytes());
            assert_eq!(parse_xsettings_dpi(&block(true, &[string, dpi])), Some(192.0));
        }

        #[test]
        fn xsettings_reads_big_endian_blocks_past_a_colour() {
            let colour = setting(false, 2, b"Net/CursorColor", &[0u8; 8]);
            let dpi = setting(false, 0, b"Xft/DPI", &(96u32 * 1024).to_be_bytes());
            assert_eq!(parse_xsettings_dpi(&block(false, &[colour, dpi])), Some(96.0));
        }

        #[test]
        fn xsettings_without_a_dpi_setting_is_absent() {
            let theme = setting(true, 1, b"Gtk/FontName", &{ let mut v = 5u32.to_le_bytes().to_vec(); v.extend(b"Sans"); v });
            assert_eq!(parse_xsettings_dpi(&block(true, &[theme])), None);
        }

        #[test]
        fn scale_of_a_monitor_without_a_physical_size_is_neutral() {
            assert_eq!(randr_scaling(2560, 1600, 0, 0), 1.0);
        }

        #[test]
        fn scale_of_a_ninety_six_dpi_monitor_is_one() {
            let mm_width = (2560.0_f32 * 25.4 / 96.0).round() as u32;
            let mm_height = (1600.0_f32 * 25.4 / 96.0).round() as u32;
            assert!((randr_scaling(2560, 1600, mm_width, mm_height) - 1.0).abs() < 0.01);
        }

        #[test]
        fn a_monitor_half_the_physical_size_gets_twice_the_scale() {
            let mm_width = (2560.0_f32 * 25.4 / 192.0).round() as u32;
            let mm_height = (1600.0_f32 * 25.4 / 192.0).round() as u32;
            assert!((randr_scaling(2560, 1600, mm_width, mm_height) - 2.0).abs() < 0.01);
        }

        #[test]
        fn clipping_uses_only_the_shared_area() {
            let monitor = WindowRect { x: 1920.0, y: 0.0, width: 1920.0, height: 1080.0 };
            // EWMH publishes the area left by the panel, not the panel itself.
            let work = WindowRect { x: 0.0, y: 48.0, width: 3840.0, height: 1032.0 };
            assert_eq!(
                clip(monitor, work),
                Some(WindowRect { x: 1920.0, y: 48.0, width: 1920.0, height: 1032.0 })
            );
            let elsewhere = WindowRect { x: 0.0, y: 0.0, width: 800.0, height: 600.0 };
            assert_eq!(clip(monitor, elsewhere), None);
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::Pointer;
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

    /// The cursor in physical pixels, converted to points with the scale of
    /// the display it is on. The process is per-monitor DPI aware, so a mixed
    /// DPI wall needs that per-display answer rather than the primary one.
    pub(super) fn pointer() -> Option<Pointer> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

        let mut point = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return None;
        }
        let physical = egui::pos2(point.x as f32, point.y as f32);
        let scale = super::screens()
            .iter()
            .find(|screen| {
                let work = screen.work;
                physical.x >= work.x
                    && physical.x <= work.x + work.width
                    && physical.y >= work.y
                    && physical.y <= work.y + work.height
            })
            .map(|screen| screen.scale)
            .filter(|scale| *scale > 0.0)
            .unwrap_or(1.0);
        let down = unsafe { GetAsyncKeyState(VK_LBUTTON as i32) as u16 } & 0x8000 != 0;
        Some(Pointer { pos: physical / scale, scale, primary_down: down })
    }
}
