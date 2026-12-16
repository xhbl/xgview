//! What the wall remembers about its other windows.
//!
//! The windows themselves are a runtime thing - each has a viewport, and egui
//! keeps its geometry for as long as the program runs. This is the part that
//! has to survive a restart: how many windows there were, where each one stood,
//! whether it was full screen, and which page the viewer left it on in each
//! group.
//!
//! It lives beside the configuration rather than inside it, and for two
//! reasons. A configuration is an asset people copy between machines; where a
//! window stood on *this* desk says nothing about another one, and a document
//! carrying it would open windows in strange places on the machine it was
//! imported to. And the file changes on its own while the wall is being used -
//! a window moved, a page turned - so it is written on its own clock, coalesced,
//! rather than with every configuration save.
//!
//! Every write is atomic: a cut in the middle of one must not leave a file the
//! next start cannot read, because the machine this runs on is usually switched
//! off at the plug and nobody is there to fix it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{config_dir, MAX_PAGES};
use crate::error::Result;

/// The file's name, beside the configuration it belongs with.
pub const WINDOWS_FILE_NAME: &str = "xgvconfig.windows.json";

/// The layout of this file. Bumped when the meaning of the numbers changes;
/// unknown fields are kept, so adding one does not need a bump.
///
/// Version 2 is the first written in desktop points. Version 1 held egui
/// points - physical pixels divided by both the display scale and the
/// interface scale - so a window saved at an interface scale other than 100%
/// would come back at the wrong size once the reading side stopped dividing by
/// it. [`WindowsFile::migrate_legacy_units`] carries those files over on load.
pub const WINDOWS_VERSION: u32 = 2;

/// The most windows the wall may open, mirrored from the interface.
///
/// Core knows the number because the file has to be validated against it: a
/// hand-edited document asking for nine screens is a document this machine
/// cannot honour.
pub const MAX_WINDOWS: usize = 4;

/// A rectangle on the desktop, in desktop points: physical pixels divided by
/// the display's scaling. This is the unit a window builder takes, and the unit
/// a window's size and place mean on the desk - independent of the interface
/// scale, which only changes how large the interface inside the window is.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WindowRect {
    pub fn is_sane(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width >= 1.0
            && self.height >= 1.0
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn center(self) -> (f32, f32) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    /// How much of `other` this rectangle covers, in square points.
    pub fn overlap(self, other: Self) -> f32 {
        let w = (self.right().min(other.right()) - self.x.max(other.x)).max(0.0);
        let h = (self.bottom().min(other.bottom()) - self.y.max(other.y)).max(0.0);
        w * h
    }

    /// The same rectangle at another scale.
    pub fn scaled(self, factor: f32) -> Self {
        Self {
            x: self.x * factor,
            y: self.y * factor,
            width: self.width * factor,
            height: self.height * factor,
        }
    }

    /// This rectangle with its size held between `min` and `max`, keeping its
    /// top left corner where it was.
    fn with_size_clamped(self, min: (f32, f32), max: (f32, f32)) -> Self {
        let width = self.width.clamp(min.0.min(max.0), min.0.max(max.0));
        let height = self.height.clamp(min.1.min(max.1), min.1.max(max.1));
        Self { width, height, ..self }
    }
}

/// The smallest a window may be drawn at, in points.
///
/// The bar is one row of controls and needs this much before it would have to
/// wrap; a wrapped bar costs a row of the wall to say nothing more. Core knows
/// the number because a saved rectangle smaller than this is not one this
/// program drew, and because placing a window has to know what size it may be
/// squeezed to.
pub const MIN_WINDOW: (f32, f32) = (420.0, 270.0);

/// The size a window opens at when nothing is remembered.
pub const DEFAULT_WINDOW: (f32, f32) = (960.0, 540.0);

/// The main window's own floors and default, kept beside the secondary
/// windows' so the placement rules and the settings panel read one source.
pub const MAIN_MIN_WINDOW: (f32, f32) = crate::config::WINDOW_SIZE_MIN;
pub const MAIN_DEFAULT_WINDOW: (f32, f32) = crate::config::WINDOW_SIZE_DEFAULT;

/// One display, as the platform describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    /// The part of the display a window may use, in physical pixels: the screen
    /// without the task bar, the dock or the panel along an edge. Windows calls
    /// this the work area, and it is the rectangle everything here is measured
    /// against - a window placed on the whole screen would open under the task
    /// bar.
    pub work: WindowRect,
    /// The name the platform gave it, `\\.\DISPLAY1` on Windows. Numbered in
    /// enumeration order, so it drifts when a cable, a driver or a dock
    /// changes: the second thing to match a window on, after the identity.
    pub name: Option<String>,
    /// The display's own identity - on Windows the `DeviceID` that
    /// `EnumDisplayDevicesW` reports, `MONITOR\DEL4098\{...}\0003`. The same
    /// monitor keeps it when it is plugged into another port, which is what
    /// makes it the first thing to match on.
    pub id: Option<String>,
    /// Whether the platform calls it the primary display.
    pub primary: bool,
    /// Physical pixels per point, as the display is set up right now.
    pub scale: f32,
}

impl Screen {
    /// The work area in desktop points: physical pixels divided by the
    /// display's scaling. Placement and remembered window geometry are both in
    /// this unit.
    pub fn work_in_points(&self) -> WindowRect {
        self.work.scaled(1.0 / self.points_per_physical())
    }

    fn points_per_physical(&self) -> f32 {
        if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        }
    }

    /// How much of `rect` (in desktop points) this screen shows.
    pub fn overlap(&self, rect: WindowRect) -> f32 {
        self.work_in_points().overlap(rect)
    }
}

/// What the platform this build is running on lets a window do.
///
/// Read at run time rather than decided by `cfg`: X11 and Wayland are the same
/// target and behave in opposite ways, and a compositor that places windows
/// itself makes a position request a no-op. Promising a memory that can never
/// come true is worse than not having it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// Whether a window can be told where to stand.
    pub can_position: bool,
    /// Whether the displays can be listed, and so whether a window can be
    /// remembered as belonging to one.
    pub can_enumerate: bool,
    /// Whether a drag can follow the pointer out of one viewport into another.
    /// A native Wayland client cannot ask for a global pointer position, so a
    /// drag there ends at the window it started in.
    pub can_drag_across_windows: bool,
}

impl Caps {
    /// Whether a window's place is worth remembering at all.
    pub fn remembers_place(self) -> bool {
        self.can_position
    }
}

/// What this build can do on the session it is running in.
pub fn caps() -> Caps {
    #[cfg(windows)]
    {
        return Caps { can_position: true, can_enumerate: true, can_drag_across_windows: true };
    }
    #[cfg(target_os = "macos")]
    {
        // CoreGraphics names the displays the same way winit does, so a window
        // can be remembered as belonging to one. A full screen window still
        // gets its own Space; the display match happens before that request.
        return Caps { can_position: true, can_enumerate: true, can_drag_across_windows: true };
    }
    #[cfg(target_os = "android")]
    {
        return Caps { can_position: false, can_enumerate: false, can_drag_across_windows: false };
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    {
        // This has to follow the backend winit actually picks, not the kind of
        // session the desktop says it is running. winit looks only at
        // `WAYLAND_DISPLAY` / `WAYLAND_SOCKET` (empty counts as unset) and then
        // at `DISPLAY`; `XDG_SESSION_TYPE` never enters its choice. An X11
        // client is given a position even when it is an XWayland client inside
        // a Wayland session, so treating every Wayland session as unpositioned
        // denied a memory the platform would have kept.
        let present = |key: &str| {
            std::env::var_os(key).is_some_and(|value| !value.is_empty())
        };
        if present("WAYLAND_DISPLAY") || present("WAYLAND_SOCKET") {
            // A compositor places windows itself: winit has no set_position on
            // this backend and no way to ask for a particular output either.
            return Caps { can_position: false, can_enumerate: false, can_drag_across_windows: false };
        }
        let x11 = present("DISPLAY");
        // Only this target's build enumerates displays, through RandR. A
        // position can still be honoured elsewhere, but without a display
        // list there is no display to remember a window on. A server older
        // than RandR 1.5 likewise answers nothing, and placement falls back
        // without pretending otherwise.
        return Caps {
            can_position: x11,
            can_enumerate: x11 && cfg!(target_os = "linux"),
            can_drag_across_windows: x11 && cfg!(target_os = "linux"),
        };
    }
    #[allow(unreachable_code)]
    Caps { can_position: false, can_enumerate: false, can_drag_across_windows: false }
}

/// Where a window goes, and whether it went there because it belongs there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// In desktop points: where the window goes and how large its inside is.
    pub rect: WindowRect,
    /// Which of the screens it landed on.
    pub screen: usize,
    /// That screen's scaling, in physical pixels per point.
    ///
    /// Carried along because a window moved from another screen has to be told
    /// where to go in physical pixels: the platform converts what it is given
    /// with the scaling the window has *now*, which is the screen it is leaving.
    pub scale: f32,
    /// True when the screen the window was saved on is not among the ones the
    /// platform reports, so what is placed is a fallback.
    ///
    /// A fallback is not written back over the file (6.4.1 ⑥): the display may
    /// be switched off at the plug rather than gone, and the window has to find
    /// its way home when it comes back.
    pub degraded: bool,
}


/// One window, as it was left.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    /// Where the window stood, in desktop points (physical pixels divided by
    /// the display's scaling, independent of the interface scale). Absent for a
    /// window that has never been placed by the viewer - the platform decides,
    /// as it does for the first one.
    ///
    /// Not written while the window is full screen: the full-screen rectangle
    /// is the screen, and saving it would take the window's own size and place
    /// away for the day it leaves full screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<WindowRect>,
    /// Whether the window was full screen when the wall was left.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fullscreen: bool,
    /// Whether the window was maximized when the wall was left. Maximized is
    /// the window manager's state rather than the wall's own full screen: the
    /// normal geometry stays alongside it, so leaving the maximized state comes
    /// back to where the window stood, and the next start opens it maximized
    /// again.
    #[serde(default, skip_serializing_if = "is_false")]
    pub maximized: bool,
    /// The display it stood on, when the platform named one. Kept for the
    /// placement rules a later step adds: a window goes back to the screen it
    /// was on, not to whichever screen is first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
    /// The display's own identifier, the one that survives a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor_edid: Option<String>,
    /// The work area of that display when the window was left, in desktop
    /// points. Used when neither the identity nor the name can be matched:
    /// the display with the same size and the nearest centre is taken to be
    /// the same one, which is what a machine whose displays were renumbered
    /// needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor_rect: Option<[f32; 4]>,
    /// The window as a fraction of that work area - `[x, y, w, h]`, each in
    /// `0..=1`.
    ///
    /// This is what makes a window land in the same relative place after the
    /// display is set to another resolution, or the system's scaling is
    /// changed: the absolute rectangle is in desktop points and means
    /// something else once a point is a different number of pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fraction: Option<[f32; 4]>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Everything the wall remembers about its windows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowsFile {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub windows: Vec<WindowState>,
    /// The page each window was left on, per group: `group_pages[group][window]`.
    ///
    /// A group is a configuration rather than a window, so switching to another
    /// one and back has to find the pages where they were left - the windows do
    /// not close on a group switch, and without this they would all fall back to
    /// their first page.
    #[serde(default)]
    pub group_pages: Vec<Vec<usize>>,
    /// The window each page was last opened in, per group: `page_windows[group]`
    /// is a list of `(page, state)`. A side window belongs to one page, so a
    /// page that has had a window remembers where that window stood - including
    /// the display - and opening it again brings the whole window back. Closing
    /// a window does not forget the page: the snapshot carries these rows
    /// forward until the viewer clears the memory.
    #[serde(default)]
    pub page_windows: Vec<Vec<(usize, WindowState)>>,
    /// The main window's remembered size and place. Kept beside the secondary
    /// windows' memory in the same file, each writer preserving the other's
    /// fields. Absent until the viewer asks to remember it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main: Option<WindowState>,
}

fn default_version() -> u32 {
    WINDOWS_VERSION
}

/// Drops the parts of a remembered window that a hand-edited file cannot mean:
/// a rectangle that is not a sane size, a display rectangle that is not one,
/// and a fraction outside the screen it is a fraction of.
fn normalize_state(state: &mut WindowState) {
    if state.geometry.is_some_and(|geometry| !geometry.is_sane()) {
        state.geometry = None;
    }
    if state.monitor_rect.is_some_and(|rect| {
        !rect.iter().all(|value| value.is_finite()) || rect[2] < 1.0 || rect[3] < 1.0
    }) {
        state.monitor_rect = None;
    }
    // A fraction covers a screen, so every number is in `0..=1` and the size is
    // not zero: anything else is a hand-edited file that would place a window
    // nowhere, or inside out.
    if state.fraction.is_some_and(|fraction| {
        !fraction.iter().all(|value| value.is_finite() && (0.0..=1.0).contains(value))
            || fraction[2] <= 0.0
            || fraction[3] <= 0.0
    }) {
        state.fraction = None;
    }
}

impl WindowsFile {
    /// The pages the windows were left on in `group`, one per window.
    pub fn pages(&self, group: usize) -> &[usize] {
        self.group_pages.get(group).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Records where the windows stand, keeping the pages already known.
    pub fn set_windows(&mut self, windows: Vec<WindowState>) {
        self.windows = windows;
        for row in &mut self.group_pages {
            row.truncate(self.windows.len());
        }
    }

    /// The window state remembered for `page` in `group`, if one was ever
    /// opened there. A page that has never had a window has no entry.
    pub fn page_window(&self, group: usize, page: usize) -> Option<&WindowState> {
        self.page_windows
            .get(group)?
            .iter()
            .find(|(candidate, _)| *candidate == page)
            .map(|(_, state)| state)
    }

    /// Records the window that stood on `page` in `group`, for the next time
    /// that page is opened in its own window.
    pub fn set_page_window(&mut self, group: usize, page: usize, state: WindowState) {
        if self.page_windows.len() <= group {
            self.page_windows.resize(group + 1, Vec::new());
        }
        let row = &mut self.page_windows[group];
        match row.iter_mut().find(|(candidate, _)| *candidate == page) {
            Some((_, slot)) => *slot = state,
            None => row.push((page, state)),
        }
    }

    /// Records the page one window was left on, in one group.
    pub fn set_page(&mut self, group: usize, window: usize, page: usize) {
        if self.group_pages.len() <= group {
            self.group_pages.resize(group + 1, Vec::new());
        }
        let row = &mut self.group_pages[group];
        if row.len() <= window {
            row.resize(window + 1, 0);
        }
        row[window] = page;
    }

    /// Brings a hand-edited or half-written document back to something this
    /// machine can honour.
    ///
    /// Windows beyond the ceiling are dropped, pages beyond what a page number
    /// can name are clamped, rectangles that are not numbers are forgotten, and
    /// every group's row is made exactly as long as the window list - a row
    /// shorter than the list is how "the second window is on page 0" turns into
    /// "there is no second page to show".
    pub fn normalize(&mut self) {
        self.windows.truncate(MAX_WINDOWS);
        for window in &mut self.windows {
            normalize_state(window);
        }
        if let Some(main) = &mut self.main {
            normalize_state(main);
            // The main window's full-screen state belongs to `start_fullscreen`,
            // never to this record.
            main.fullscreen = false;
        }
        for row in &mut self.group_pages {
            row.truncate(MAX_PAGES);
            for page in row.iter_mut() {
                *page = (*page).min(MAX_PAGES - 1);
            }
            row.truncate(self.windows.len());
            if row.len() < self.windows.len() {
                row.resize(self.windows.len(), 0);
            }
        }
        if self.group_pages.len() > MAX_PAGES {
            self.group_pages.truncate(MAX_PAGES);
        }
        // Page memories are validated the same way as the standing windows:
        // they are the same kind of state, only kept after a window closes.
        for row in &mut self.page_windows {
            for (page, state) in row.iter_mut() {
                *page = (*page).min(MAX_PAGES - 1);
                normalize_state(state);
            }
        }
        if self.page_windows.len() > MAX_PAGES {
            self.page_windows.truncate(MAX_PAGES);
        }
    }

    /// Whether there is anything to remember at all.
    ///
    /// A wall that never opened a window has no rows and no pages, and its file
    /// is not written: the switch being off has to leave the disk as it was.
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
            && self.group_pages.iter().all(Vec::is_empty)
            && self.page_windows.iter().all(Vec::is_empty)
            && self.main.is_none()
    }

    /// Carries a version-1 file's window geometry into the unit version 2
    /// uses: desktop points, independent of the interface scale.
    ///
    /// Version 1 held egui points, so the real desktop rectangle was
    /// `geometry * ui_zoom`. The fraction and the display rectangle cannot be
    /// carried over faithfully - the fraction was taken against the same mixed
    /// units and the display rectangle was stored in physical pixels - so both
    /// are dropped and the next placement starts from the converted geometry.
    /// A file already at the current version is left alone.
    pub fn migrate_legacy_units(&mut self, ui_zoom: f32) {
        if self.version >= WINDOWS_VERSION {
            return;
        }
        let zoom = if ui_zoom.is_finite() && ui_zoom > 0.0 { ui_zoom } else { 1.0 };
        let migrate = |state: &mut WindowState| {
            if let Some(geometry) = state.geometry {
                state.geometry = Some(geometry.scaled(zoom));
            }
            state.fraction = None;
            state.monitor_rect = None;
        };
        for state in &mut self.windows {
            migrate(state);
        }
        for row in &mut self.page_windows {
            for (_, state) in row {
                migrate(state);
            }
        }
        if let Some(main) = &mut self.main {
            migrate(main);
        }
        self.version = WINDOWS_VERSION;
    }

    /// Where the window saved as `index` belongs, on the screens there are now.
    ///
    /// Pure: the same file and the same screens give the same answer, twice.
    /// The platform's screens are passed in rather than asked for, so that the
    /// rules can be exercised without a desk full of monitors.
    pub fn place(&self, index: usize, screens: &[Screen]) -> Option<Placement> {
        let state = self.windows.get(index)?;
        place_window(state, screens)
    }

    /// Where this file lives, beside the configuration at `config_path`.
    pub fn beside(config_path: &Path) -> PathBuf {
        match config_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(WINDOWS_FILE_NAME),
            _ => PathBuf::from(WINDOWS_FILE_NAME),
        }
    }

    /// The default location: the configuration directory.
    pub fn default_path() -> PathBuf {
        config_dir().join(WINDOWS_FILE_NAME)
    }

    /// Reads the file, or answers what an absent one means.
    ///
    /// A missing file is a wall that never had a window. An unreadable one is
    /// the same, said out loud: the wall must start - nobody is standing at it
    /// - and the next save replaces the file that could not be read.
    pub fn load(path: &Path) -> Option<Self> {
        Self::sweep(path);
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(err) => {
                tracing::warn!(
                    target: "xgview::workspace",
                    path = %path.display(),
                    %err,
                    "cannot read the window memory, starting without it"
                );
                return None;
            }
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(mut file) => {
                if file.version > WINDOWS_VERSION {
                    tracing::warn!(
                        target: "xgview::workspace",
                        version = file.version,
                        "the window memory was written by a newer version, ignoring it"
                    );
                    return None;
                }
                file.normalize();
                Some(file)
            }
            Err(err) => {
                tracing::warn!(
                    target: "xgview::workspace",
                    path = %path.display(),
                    %err,
                    "the window memory is unreadable, starting without it"
                );
                // A file that cannot be read is left as it was: it is the only
                // record of where the windows stood, and a later release may
                // still be able to read it.
                None
            }
        }
    }

    /// Removes a temporary file left by a write that never finished.
    fn sweep(path: &Path) {
        let temporary = path.with_extension("json.tmp");
        if temporary.exists() {
            let _ = std::fs::remove_file(&temporary);
        }
    }

    /// Writes the file, atomically and durably.
    pub fn save(&self, path: &Path) -> Result<()> {
        let mut copy = self.clone();
        copy.normalize();
        copy.version = WINDOWS_VERSION;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_vec_pretty(&copy)?;
        let temporary = path.with_extension("json.tmp");
        crate::config::write_private(&temporary, &json)?;
        // The copy kept before the rename is what makes a half-written file
        // recoverable: the next start reads the file, and a human can read the
        // `.prev` beside it.
        let previous = path.with_extension("json.prev");
        if path.exists() {
            let _ = std::fs::copy(path, &previous);
        }
        std::fs::rename(&temporary, path)?;
        crate::config::sync_directory_of(path)?;
        Ok(())
    }
}

/// The screen a rectangle sits on: the one showing most of it.
///
/// `None` when it is on none of them - a window remembered from a desk it is no
/// longer standing on, or one dragged wholly off the edge.
pub fn screen_at(rect: WindowRect, screens: &[Screen]) -> Option<usize> {
    screens
        .iter()
        .enumerate()
        .map(|(index, screen)| (index, screen.overlap(rect)))
        .filter(|(_, overlap)| *overlap > 0.0)
        .max_by(|left, right| left.1.total_cmp(&right.1))
        .map(|(index, _)| index)
}

/// Where a window saved as `state` belongs now.
///
/// The order is by how much each thing is to be trusted, from the display's own
/// identity down to "it was somewhere on this one":
///
/// 1. the identity string (the same monitor, whatever port it is in);
/// 2. the device name (`\\.\DISPLAY1`), which survives a driver restart but not
///    a cable being moved;
/// 3. a display of the same size whose centre is nearest - the identity is gone
///    but the desk is the same;
/// 4. whichever display the saved rectangle lands on;
/// 5. the primary display.
///
/// When none of the first two answers, what is placed is a fallback: the caller
/// must not write it back over the file.
pub fn place_window(state: &WindowState, screens: &[Screen]) -> Option<Placement> {
    place_with(state, screens, MIN_WINDOW, DEFAULT_WINDOW)
}

/// Where the main window saved as `state` belongs now. The same rules as
/// [`place_window`], with the main window's own floor and default size.
pub fn place_main_window(state: &WindowState, screens: &[Screen]) -> Option<Placement> {
    place_with(state, screens, MAIN_MIN_WINDOW, MAIN_DEFAULT_WINDOW)
}

fn place_with(
    state: &WindowState,
    screens: &[Screen],
    min: (f32, f32),
    default_size: (f32, f32),
) -> Option<Placement> {
    // No screens at all is a platform that places windows itself.
    screens.first()?;
    let (index, matched) = pick_screen(state, screens);
    let screen = &screens[index];
    let mut rect = landing(state, screen, matched, default_size);
    rect = fit(rect, screen, min);
    // A window that never named a display has nothing to miss: it came from a
    // file written before displays were remembered, or from a platform that
    // does not report them. Only a window whose own display is gone is a
    // fallback.
    let named_a_screen = state.monitor_edid.is_some() || state.monitor.is_some();
    let degraded = named_a_screen && !matched;
    Some(Placement { rect, screen: index, scale: screen.points_per_physical(), degraded })
}

/// Which screen the window belongs on, and whether that was decided on
/// evidence about the display itself.
fn pick_screen(state: &WindowState, screens: &[Screen]) -> (usize, bool) {
    // 1. The display's own identity. Two identical monitors share it, so a
    //    hit is disambiguated by the rectangle that was saved with it.
    if let Some(id) = state.monitor_edid.as_deref() {
        let hits: Vec<usize> = (0..screens.len())
            .filter(|index| screens[*index].id.as_deref() == Some(id))
            .collect();
        match hits.len() {
            0 => {}
            1 => return (hits[0], true),
            _ => {
                if let Some(index) = nearest_by_rect(&hits, screens, state.monitor_rect) {
                    return (index, true);
                }
                return (hits[0], true);
            }
        }
    }
    // 2. The name the platform gave it.
    if let Some(name) = state.monitor.as_deref() {
        if let Some(index) = screens.iter().position(|screen| screen.name.as_deref() == Some(name)) {
            return (index, true);
        }
    }
    // 3. A display of the same size, nearest centre.
    if let Some(saved) = state.monitor_rect {
        let same_size: Vec<usize> = (0..screens.len())
            .filter(|index| {
                let work = screens[*index].work_in_points();
                (work.width - saved[2]).abs() <= 1.0 && (work.height - saved[3]).abs() <= 1.0
            })
            .collect();
        if let Some(index) = nearest_by_rect(&same_size, screens, state.monitor_rect) {
            return (index, false);
        }
    }
    // 4. Where the saved rectangle falls.
    if let Some(geometry) = state.geometry {
        if let Some(index) = screen_at(geometry, screens) {
            return (index, false);
        }
    }
    // 5. Nothing to go on.
    let primary = screens.iter().position(|screen| screen.primary).unwrap_or(0);
    (primary, false)
}

/// Of `candidates`, the one whose centre is nearest the centre of `rect`.
fn nearest_by_rect(candidates: &[usize], screens: &[Screen], rect: Option<[f32; 4]>) -> Option<usize> {
    let Some(rect) = rect else {
        return candidates.first().copied();
    };
    let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    candidates
        .iter()
        .copied()
        .min_by(|left, right| {
            let distance = |index: usize| {
                let (cx, cy) = screens[index].work_in_points().center();
                (cx - x).powi(2) + (cy - y).powi(2)
            };
            distance(*left).total_cmp(&distance(*right))
        })
}

/// The rectangle a window takes on `screen`, in points, before it is fitted.
fn landing(
    state: &WindowState,
    screen: &Screen,
    matched: bool,
    default_size: (f32, f32),
) -> WindowRect {
    let work = screen.work_in_points();
    let default = WindowRect {
        x: work.x + (work.width - default_size.0) / 2.0,
        y: work.y + (work.height - default_size.1) / 2.0,
        width: default_size.0,
        height: default_size.1,
    };
    // A fraction is what survives a change of resolution or of the system's
    // scaling, so it is preferred whenever there is one.
    if let Some(fraction) = state.fraction {
        return WindowRect {
            x: work.x + fraction[0] * work.width,
            y: work.y + fraction[1] * work.height,
            width: fraction[2] * work.width,
            height: fraction[3] * work.height,
        };
    }
    match state.geometry {
        // Same screen, same scaling: the window goes back exactly where it was.
        Some(geometry) if matched => geometry,
        // The screen it was on is gone, or there was never one: keep the size
        // and sit it in the middle of the screen it landed on, rather than
        // reproducing coordinates that were measured against another desk.
        Some(geometry) => WindowRect {
            x: work.x + (work.width - geometry.width) / 2.0,
            y: work.y + (work.height - geometry.height) / 2.0,
            width: geometry.width,
            height: geometry.height,
        },
        None => default,
    }
}

/// Squeezes a rectangle into a screen's work area: a window that is not on any
/// screen is a window nobody can reach.
fn fit(rect: WindowRect, screen: &Screen, min: (f32, f32)) -> WindowRect {
    let work = screen.work_in_points();
    let rect = rect.with_size_clamped(min, (work.width, work.height));
    let x = rect.x.clamp(work.x, work.x + (work.width - rect.width).max(0.0));
    let y = rect.y.clamp(work.y, work.y + (work.height - rect.height).max(0.0));
    WindowRect { x, y, ..rect }
}

/// Where a window that has just been opened belongs.
///
/// `main` is the wall's own rectangle, and `open` the windows already up. The
/// new window stays beside the wall, on the same screen: opening a page is not
/// a request to send it to another display, and a window that appears on a
/// distant one is a window the viewer cannot see. Only a page remembered from
/// an earlier visit can send a window elsewhere - that is done by
/// [`place_window`], not here.
///
/// The window keeps the size it always starts at and is merely stepped aside
/// from the ones already there. It is not squeezed into the space beside the
/// wall: a window whose half-width the wall happens to occupy would open
/// narrower than every other window, and that is not what opening a page asks
/// for.
pub fn place_new_window(
    screens: &[Screen],
    main: Option<WindowRect>,
    open: &[WindowRect],
) -> Option<Placement> {
    // No screens at all is a platform that places windows itself.
    screens.first()?;
    // The wall's own screen. Before it has drawn a frame its rectangle is not
    // known, and the system will have put it on the primary display: that is
    // the one to stay on until there is a better answer.
    let index = main
        .and_then(|rect| screen_at(rect, screens))
        .or_else(|| screens.iter().position(|screen| screen.primary))
        .unwrap_or(0);
    let screen = &screens[index];
    // Everything already on this screen - the wall included - so that a new
    // window does not open exactly on top of it.
    let taken = open
        .iter()
        .chain(main.iter())
        .filter(|rect| screen.overlap(**rect) > 0.0)
        .count();
    Some(Placement {
        rect: fit(cascade(&screen.work_in_points(), taken), screen, MIN_WINDOW),
        screen: index,
        scale: screen.points_per_physical(),
        degraded: false,
    })
}

/// Steps down and across from a starting rectangle, so a window never opens
/// exactly on top of the one before it.
fn cascade(work: &WindowRect, taken: usize) -> WindowRect {
    let base = WindowRect {
        x: work.x + (work.width - DEFAULT_WINDOW.0) / 2.0,
        y: work.y + (work.height - DEFAULT_WINDOW.1) / 2.0,
        width: DEFAULT_WINDOW.0,
        height: DEFAULT_WINDOW.1,
    };
    cascade_from(base, taken)
}

fn cascade_from(base: WindowRect, taken: usize) -> WindowRect {
    let step = 32.0 * taken as f32;
    WindowRect { x: base.x + step, y: base.y + step, ..base }
}

/// A window as a fraction of its screen's work area.
///
/// Written with the window's place so that a change of resolution or scaling
/// still puts it back where it was, relative to the screen.
pub fn fraction_of(rect: WindowRect, screen: &Screen) -> [f32; 4] {
    let work = screen.work_in_points();
    let span = |value: f32, start: f32, length: f32| {
        if length > 0.0 {
            ((value - start) / length).clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    [
        span(rect.x, work.x, work.width),
        span(rect.y, work.y, work.height),
        span(rect.width, 0.0, work.width),
        span(rect.height, 0.0, work.height),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xgview-workspace-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_file_that_was_never_written_is_a_wall_with_no_windows() {
        let dir = temp_dir("missing");
        let path = dir.join(WINDOWS_FILE_NAME);
        assert!(WindowsFile::load(&path).is_none());
        assert!(WindowsFile::default().is_empty());
    }

    #[test]
    fn windows_and_pages_round_trip() {
        let dir = temp_dir("roundtrip");
        let path = dir.join(WINDOWS_FILE_NAME);
        let mut file = WindowsFile::default();
        file.set_windows(vec![
            WindowState {
                geometry: Some(WindowRect { x: 1920.0, y: 0.0, width: 960.0, height: 540.0 }),
                fullscreen: false,
                ..Default::default()
            },
            WindowState { fullscreen: true, ..Default::default() },
        ]);
        file.set_page(0, 0, 1);
        file.set_page(0, 1, 2);
        file.set_page(1, 1, 3);
        file.save(&path).unwrap();

        let read = WindowsFile::load(&path).unwrap();
        assert_eq!(read.windows.len(), 2);
        assert!(read.windows[1].fullscreen);
        assert_eq!(read.pages(0), &[1, 2]);
        assert_eq!(read.pages(1), &[0, 3], "a row is as long as the window list");
        assert_eq!(read.pages(2), &[] as &[usize]);
    }

    /// A maximized window is written as the flag beside its normal rectangle:
    /// the rectangle is what unmaximizing returns to, and a window that is not
    /// maximized does not carry the field at all.
    #[test]
    fn a_maximized_window_is_remembered_with_its_normal_rectangle() {
        let dir = temp_dir("maximized-window");
        let path = dir.join(WINDOWS_FILE_NAME);
        let rect = WindowRect { x: 100.0, y: 80.0, width: 1403.0, height: 898.0 };
        let file = WindowsFile {
            main: Some(WindowState {
                geometry: Some(rect),
                maximized: true,
                ..Default::default()
            }),
            ..Default::default()
        };

        let json = serde_json::to_string(&file).unwrap();
        assert!(json.contains("\"maximized\":true"));
        file.save(&path).unwrap();
        let read = WindowsFile::load(&path).unwrap();
        let main = read.main.expect("the main row survives");
        assert!(main.maximized);
        assert_eq!(main.geometry, Some(rect));

        let normal = WindowsFile {
            main: Some(WindowState { geometry: Some(rect), ..Default::default() }),
            ..Default::default()
        };
        assert!(!serde_json::to_string(&normal).unwrap().contains("maximized"));
    }

    /// A page's window is remembered after the window itself is gone, and the
    /// memory survives a save and a load. Opening that page again can then put
    /// the whole window back where it stood.
    #[test]
    fn a_pages_window_is_remembered_after_it_closes() {
        let dir = temp_dir("page-window");
        let path = dir.join(WINDOWS_FILE_NAME);
        let mut file = WindowsFile::default();
        let state = WindowState {
            geometry: Some(WindowRect { x: 2400.0, y: 100.0, width: 800.0, height: 500.0 }),
            monitor_edid: Some("right".into()),
            monitor: Some("\\\\.\\DISPLAY2".into()),
            monitor_rect: Some([1920.0, 0.0, 1920.0, 1040.0]),
            fraction: Some([0.25, 0.1, 800.0 / 1920.0, 500.0 / 1040.0]),
            fullscreen: false,
            maximized: false,
        };
        file.set_page_window(0, 3, state.clone());
        assert_eq!(file.page_window(0, 3), Some(&state));
        assert!(file.page_window(0, 2).is_none());
        assert!(file.page_window(1, 3).is_none());
        assert!(!file.is_empty(), "a remembered page is something to write");

        file.save(&path).unwrap();
        let read = WindowsFile::load(&path).unwrap();
        let screens = two_screens();
        let placed = place_window(read.page_window(0, 3).unwrap(), &screens).unwrap();
        assert_eq!(placed.screen, 1, "and it goes back to the display it was on");
        assert!(!placed.degraded);
    }

    #[test]
    fn a_hand_edited_file_is_brought_back_inside_the_wall() {
        let mut file: WindowsFile = serde_json::from_str(
            r#"{
                "version": 1,
                "windows": [
                    {"geometry": {"x": 0, "y": 0, "width": 0, "height": 10}},
                    {"geometry": {"x": 10, "y": 10, "width": 960, "height": 540}},
                    {}, {}, {}, {}
                ],
                "group_pages": [[1, 2, 3, 4, 5, 6], [900]]
            }"#,
        )
        .unwrap();
        file.normalize();
        assert_eq!(file.windows.len(), MAX_WINDOWS, "no more than the wall can open");
        assert!(file.windows[0].geometry.is_none(), "a rectangle of no width is not one");
        assert!(file.windows[1].geometry.is_some());
        assert_eq!(file.pages(0), &[1, 2, 3, 4]);
        assert_eq!(file.pages(1), &[MAX_PAGES - 1, 0, 0, 0], "clamped, then made as long as the list");
    }

    #[test]
    fn an_unreadable_file_starts_the_wall_and_is_left_alone() {
        let dir = temp_dir("corrupt");
        let path = dir.join(WINDOWS_FILE_NAME);
        std::fs::write(&path, b"{ this is not json").unwrap();
        assert!(WindowsFile::load(&path).is_none());
        assert!(path.exists(), "the only record of where the windows stood is kept");
    }

    /// A write that never finished leaves its temporary behind; the next start
    /// sweeps it rather than reading it as the file.
    #[test]
    fn a_leftover_temporary_is_swept() {
        let dir = temp_dir("sweep");
        let path = dir.join(WINDOWS_FILE_NAME);
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, b"half").unwrap();
        let _ = WindowsFile::load(&path);
        assert!(!temporary.exists());
    }

    fn screen(x: f32, y: f32, width: f32, height: f32, scale: f32, id: &str) -> Screen {
        Screen {
            work: WindowRect { x, y, width, height },
            name: Some(format!("\\\\.\\DISPLAY{}", id)),
            id: Some(id.to_string()),
            primary: false,
            scale,
        }
    }

    fn two_screens() -> Vec<Screen> {
        vec![
            Screen { primary: true, ..screen(0.0, 0.0, 1920.0, 1040.0, 1.0, "left") },
            screen(1920.0, 0.0, 1920.0, 1040.0, 1.0, "right"),
        ]
    }

    /// The display's own identity wins over everything else: a window saved on
    /// the second screen goes back to it even though the first screen is the
    /// one a fresh window would take.
    #[test]
    fn a_window_goes_back_to_the_display_it_belongs_to() {
        let screens = two_screens();
        let state = WindowState {
            geometry: Some(WindowRect { x: 2400.0, y: 100.0, width: 800.0, height: 500.0 }),
            monitor_edid: Some("right".into()),
            monitor_rect: Some([1920.0, 0.0, 1920.0, 1040.0]),
            fraction: Some([0.25, 0.1, 800.0 / 1920.0, 500.0 / 1040.0]),
            ..Default::default()
        };
        let placed = place_window(&state, &screens).unwrap();
        assert_eq!(placed.screen, 1);
        assert!(!placed.degraded);
        assert!((placed.rect.x - 2400.0).abs() < 0.5);
        assert!((placed.rect.y - 104.0).abs() < 0.5);
    }

    /// Two monitors of the same model report the same identity; the rectangle
    /// saved beside it says which of them the window was on.
    #[test]
    fn identical_monitors_are_told_apart_by_where_the_window_was() {
        let screens = vec![
            Screen { primary: true, ..screen(0.0, 0.0, 1920.0, 1040.0, 1.0, "same") },
            screen(1920.0, 0.0, 1920.0, 1040.0, 1.0, "same"),
        ];
        let mut state = WindowState {
            monitor_edid: Some("same".into()),
            monitor_rect: Some([1920.0, 0.0, 1920.0, 1040.0]),
            fraction: Some([0.0, 0.0, 0.5, 0.5]),
            ..Default::default()
        };
        assert_eq!(place_window(&state, &screens).unwrap().screen, 1);
        state.monitor_rect = Some([0.0, 0.0, 1920.0, 1040.0]);
        assert_eq!(place_window(&state, &screens).unwrap().screen, 0);
    }

    /// The screen being switched off at the plug is not the screen being gone
    /// for good: the window lands somewhere usable, and says the placement was
    /// a fallback so it is not written back over where it belongs.
    #[test]
    fn a_display_that_is_not_there_gives_a_fallback_that_is_not_written_back() {
        let screens = vec![Screen { primary: true, ..screen(0.0, 0.0, 1920.0, 1040.0, 1.0, "only") }];
        let mut state = WindowState {
            geometry: Some(WindowRect { x: 2400.0, y: 100.0, width: 800.0, height: 500.0 }),
            monitor_edid: Some("gone".into()),
            monitor: Some("\\\\.\\DISPLAY9".into()),
            monitor_rect: Some([1920.0, 0.0, 1920.0, 1040.0]),
            ..Default::default()
        };
        // Nobody measured a fraction for it: the size is kept and the window is
        // sat in the middle, rather than reproducing coordinates that were
        // measured against another desk.
        let placed = place_window(&state, &screens).unwrap();
        assert!(placed.degraded, "the display it was saved on is not here");
        assert_eq!(placed.screen, 0);
        assert!((placed.rect.width - 800.0).abs() < 0.5);
        assert!((placed.rect.x - 560.0).abs() < 0.5);

        // With a fraction, the fallback is the same relative place on the
        // screen that is left - which is the most of the arrangement that can
        // be honoured, and is still not written back.
        state.fraction = Some([0.25, 0.1, 0.5, 0.5]);
        let placed = place_window(&state, &screens).unwrap();
        assert!(placed.degraded);
        assert!((placed.rect.x - 480.0).abs() < 0.5);
        assert!((placed.rect.width - 960.0).abs() < 0.5);
    }

    /// A fraction is what survives a change of resolution: the same relative
    /// place on a screen that is now twice as wide.
    #[test]
    fn a_fraction_lands_in_the_same_relative_place_after_a_resolution_change() {
        let before = vec![Screen { primary: true, ..screen(0.0, 0.0, 1920.0, 1040.0, 1.0, "left") }];
        let after = vec![Screen { primary: true, ..screen(0.0, 0.0, 3840.0, 2080.0, 1.0, "left") }];
        let state = WindowState {
            monitor_edid: Some("left".into()),
            fraction: Some([0.25, 0.25, 0.5, 0.5]),
            ..Default::default()
        };
        let one = place_window(&state, &before).unwrap();
        let two = place_window(&state, &after).unwrap();
        assert!((one.rect.x - 480.0).abs() < 0.5);
        assert!((two.rect.x - 960.0).abs() < 0.5);
        assert!((one.rect.x / 1920.0 - two.rect.x / 3840.0).abs() < 0.001);
        // And written back, it is the same fraction it was read from.
        let again = fraction_of(two.rect, &after[0]);
        for (left, right) in again.iter().zip(state.fraction.unwrap().iter()) {
            assert!((left - right).abs() < 0.001, "{again:?}");
        }
    }

    /// The promise that matters on a machine nobody stands at: whatever the
    /// saved numbers say, every window comes back somewhere it can be seen.
    #[test]
    fn every_window_lands_where_it_can_be_seen() {
        let layouts: Vec<Vec<Screen>> = vec![
            vec![Screen { primary: true, ..screen(0.0, 0.0, 1920.0, 1040.0, 1.0, "a") }],
            vec![
                Screen { primary: true, ..screen(0.0, 0.0, 1920.0, 1040.0, 1.0, "a") },
                screen(1920.0, 0.0, 2560.0, 1400.0, 1.5, "b"),
            ],
            vec![
                screen(-1280.0, 0.0, 1280.0, 984.0, 1.0, "left"),
                Screen { primary: true, ..screen(0.0, 0.0, 3840.0, 2120.0, 2.0, "middle") },
                screen(3840.0, 200.0, 1280.0, 1024.0, 1.0, "right"),
            ],
            vec![Screen { primary: true, ..screen(0.0, 0.0, 800.0, 600.0, 1.0, "tiny") }],
        ];
        let states = [
            WindowState::default(),
            WindowState {
                geometry: Some(WindowRect { x: -9000.0, y: -9000.0, width: 900.0, height: 700.0 }),
                ..Default::default()
            },
            WindowState {
                geometry: Some(WindowRect { x: 100.0, y: 100.0, width: 40.0, height: 30.0 }),
                fraction: Some([0.9, 0.9, 0.9, 0.9]),
                ..Default::default()
            },
            WindowState {
                monitor_edid: Some("nowhere".into()),
                monitor: Some("\\\\.\\DISPLAY7".into()),
                monitor_rect: Some([0.0, 0.0, 1920.0, 1040.0]),
                fraction: Some([0.0, 0.0, 1.0, 1.0]),
                ..Default::default()
            },
        ];
        for screens in &layouts {
            for state in &states {
                let placed = place_window(state, screens).expect("a screen is there");
                let screen = &screens[placed.screen];
                let work = screen.work_in_points();
                let rect = placed.rect;
                assert!(rect.width >= MIN_WINDOW.0 - 0.5 && rect.height >= MIN_WINDOW.1 - 0.5);
                assert!(
                    rect.width <= work.width + 0.5 && rect.height <= work.height + 0.5,
                    "{rect:?} does not fit {work:?}"
                );
                assert!(
                    rect.x >= work.x - 0.5
                        && rect.y >= work.y - 0.5
                        && rect.right() <= work.right() + 0.5
                        && rect.bottom() <= work.bottom() + 0.5,
                    "{rect:?} is not inside {work:?}"
                );
            }
        }
    }

    /// Asking twice answers the same thing: recovery is not a lottery, and a
    /// wall restarted by a watchdog has to land where the start before it did.
    #[test]
    fn placing_the_same_window_twice_answers_the_same_thing() {
        let screens = two_screens();
        let mut file = WindowsFile::default();
        file.set_windows(vec![
            WindowState {
                monitor_edid: Some("right".into()),
                fraction: Some([0.1, 0.2, 0.6, 0.5]),
                ..Default::default()
            },
            WindowState::default(),
        ]);
        for index in 0..2 {
            assert_eq!(file.place(index, &screens), file.place(index, &screens));
        }
        assert_eq!(file.place(9, &screens), None, "no window, no place");
        assert_eq!(place_window(&WindowState::default(), &[]), None, "no screen, no place");
    }

    /// One screen: the new window opens at the size every window starts at,
    /// not squeezed into the space beside the wall, and the next one steps
    /// aside so the two are not exactly on top of each other.
    #[test]
    fn a_new_window_keeps_its_starting_size() {
        let screens = vec![Screen { primary: true, ..screen(0.0, 0.0, 1920.0, 1040.0, 1.0, "a") }];
        let main = Some(WindowRect { x: 0.0, y: 0.0, width: 1920.0, height: 1040.0 });
        let placed = place_new_window(&screens, main, &[]).unwrap();
        assert_eq!(placed.rect.width, DEFAULT_WINDOW.0);
        assert_eq!(placed.rect.height, DEFAULT_WINDOW.1);

        // The shape does not depend on how much of the screen the wall covers:
        // even a wall that fills it leaves the window its own size.
        let full = Some(WindowRect { x: 0.0, y: 0.0, width: 1920.0, height: 1040.0 });
        let beside_a_full_wall = place_new_window(&screens, full, &[]).unwrap();
        assert_eq!(beside_a_full_wall.rect, placed.rect);
    }

    /// Several screens: a new window stays beside the wall, on the wall's own
    /// screen, rather than being sent to a display nobody asked for.
    #[test]
    fn a_new_window_stays_on_the_walls_screen() {
        let screens = two_screens();
        let main = WindowRect { x: 0.0, y: 0.0, width: 1920.0, height: 1040.0 };
        let first = place_new_window(&screens, Some(main), &[]).unwrap();
        assert_eq!(first.screen, 0, "the wall is on the first screen");
        let second = place_new_window(&screens, Some(main), &[first.rect]).unwrap();
        assert_eq!(second.screen, 0, "so is the next window");

        // A wall on the other screen keeps its windows there too.
        let moved = WindowRect { x: 1920.0, y: 0.0, width: 1920.0, height: 1040.0 };
        let on_other = place_new_window(&screens, Some(moved), &[]).unwrap();
        assert_eq!(on_other.screen, 1);

        // Before the wall has drawn a frame its rectangle is not known, and the
        // system will have put it on the primary display: stay there.
        let blind = place_new_window(&screens, None, &[]).unwrap();
        assert_eq!(blind.screen, 0);
    }

    /// The main window's memory travels in the same file as the secondary
    /// windows', is validated the same way, and counts as something to keep.
    #[test]
    fn the_main_window_memory_round_trips_and_is_normalised() {
        let mut file = WindowsFile {
            main: Some(WindowState {
                geometry: Some(WindowRect { x: 120.0, y: 80.0, width: 1600.0, height: 900.0 }),
                fullscreen: true,
                monitor: Some("\\\\.\\DISPLAY1".into()),
                fraction: Some([0.06, 0.08, 0.83, 0.88]),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(!file.is_empty());
        file.normalize();
        assert!(!file.main.as_ref().unwrap().fullscreen, "full screen belongs to the switch");
        let text = serde_json::to_string(&file).unwrap();
        assert!(text.contains("\"main\""));
        let back: WindowsFile = serde_json::from_str(&text).unwrap();
        assert_eq!(back, file);

        // A hand-edited file with a nonsense rectangle loses it.
        let mut broken = WindowsFile {
            main: Some(WindowState {
                geometry: Some(WindowRect { x: 0.0, y: 0.0, width: 0.0, height: -1.0 }),
                fraction: Some([1.5, 0.0, 0.5, 0.5]),
                ..Default::default()
            }),
            ..Default::default()
        };
        broken.normalize();
        let main = broken.main.as_ref().unwrap();
        assert!(main.geometry.is_none());
        assert!(main.fraction.is_none());
    }

    /// The main window's placement uses the main window's own default and
    /// floor, not the secondary windows'.
    #[test]
    fn the_main_window_lands_at_the_main_windows_size() {
        let screens = vec![Screen { primary: true, ..screen(0.0, 0.0, 1920.0, 1040.0, 1.0, "a") }];
        let placed = place_main_window(&WindowState::default(), &screens).unwrap();
        assert_eq!(placed.rect.width, 1280.0);
        assert_eq!(placed.rect.height, 720.0);
        assert_eq!((placed.rect.x, placed.rect.y), (320.0, 160.0));
        assert!(!placed.degraded);

        let tiny = vec![Screen { primary: true, ..screen(0.0, 0.0, 900.0, 600.0, 1.0, "tiny") }];
        let fitted = place_main_window(&WindowState::default(), &tiny).unwrap();
        assert_eq!(fitted.rect.width, 900.0, "squeezed into the work area");
        assert!(fitted.rect.height >= MAIN_MIN_WINDOW.1);
        assert_eq!(place_main_window(&WindowState::default(), &[]), None);
    }

    /// Version-1 files held egui points; reading them at the interface scale
    /// they were saved with brings the desktop rectangle back, and a second
    /// migration must not scale it again.
    #[test]
    fn a_legacy_file_is_migrated_from_egui_points_to_desktop_points() {
        let mut file = WindowsFile {
            version: 1,
            windows: vec![WindowState {
                geometry: Some(WindowRect { x: 100.0, y: 80.0, width: 1280.0, height: 720.0 }),
                monitor_rect: Some([0.0, 0.0, 1920.0, 1080.0]),
                fraction: Some([0.1, 0.1, 0.5, 0.5]),
                ..Default::default()
            }],
            main: Some(WindowState {
                geometry: Some(WindowRect { x: 20.0, y: 30.0, width: 800.0, height: 600.0 }),
                ..Default::default()
            }),
            ..Default::default()
        };
        file.set_page_window(
            0,
            2,
            WindowState {
                geometry: Some(WindowRect { x: 40.0, y: 50.0, width: 400.0, height: 300.0 }),
                ..Default::default()
            },
        );
        file.migrate_legacy_units(1.25);
        assert_eq!(file.version, WINDOWS_VERSION);
        let window = &file.windows[0];
        let window_geometry = window.geometry.unwrap();
        assert_eq!(window_geometry.width, 1600.0);
        assert_eq!(window_geometry.height, 900.0);
        assert_eq!((window_geometry.x, window_geometry.y), (125.0, 100.0));
        assert!(window.fraction.is_none());
        assert!(window.monitor_rect.is_none());
        let main_geometry = file.main.as_ref().unwrap().geometry.unwrap();
        assert_eq!((main_geometry.width, main_geometry.height), (1000.0, 750.0));
        let page_geometry = file.page_window(0, 2).unwrap().geometry.unwrap();
        assert_eq!((page_geometry.width, page_geometry.height), (500.0, 375.0));

        file.migrate_legacy_units(1.25);
        assert_eq!(file.windows[0].geometry.unwrap().width, 1600.0, "migrated once");
    }

    /// Screen matching and placement work in desktop points, not in the
    /// physical pixels a scaled display reports.
    #[test]
    fn screen_matching_and_placement_use_desktop_points() {
        let screens = vec![
            Screen { primary: true, ..screen(0.0, 0.0, 3840.0, 2160.0, 2.0, "hi") },
        ];
        assert_eq!(
            screen_at(WindowRect { x: 100.0, y: 100.0, width: 800.0, height: 600.0 }, &screens),
            Some(0)
        );
        // 2500 is inside the 3840 physical pixels but outside the 1920 points
        // the display actually offers.
        assert_eq!(
            screen_at(WindowRect { x: 2500.0, y: 100.0, width: 400.0, height: 300.0 }, &screens),
            None
        );
        let state = WindowState {
            monitor_edid: Some("hi".into()),
            geometry: Some(WindowRect { x: 1500.0, y: 500.0, width: 800.0, height: 600.0 }),
            ..Default::default()
        };
        let placed = place_window(&state, &screens).unwrap();
        assert_eq!(placed.screen, 0);
        assert!(placed.rect.x + placed.rect.width <= 1920.0 + 0.5);
        assert!(placed.rect.y + placed.rect.height <= 1080.0 + 0.5);
    }

}
