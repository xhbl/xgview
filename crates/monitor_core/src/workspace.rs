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

/// The layout of this file. Bumped if a later release cannot read the old one;
/// unknown fields are kept, so adding one does not need a bump.
pub const WINDOWS_VERSION: u32 = 1;

/// The most windows the wall may open, mirrored from the interface.
///
/// Core knows the number because the file has to be validated against it: a
/// hand-edited document asking for nine screens is a document this machine
/// cannot honour.
pub const MAX_WINDOWS: usize = 4;

/// A rectangle on the desktop, in points.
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
}

/// One window, as it was left.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    /// Where the window stood, in desktop points. Absent for a window that has
    /// never been placed by the viewer - the platform decides, as it does for
    /// the first one.
    ///
    /// Not written while the window is full screen: the full-screen rectangle
    /// is the screen, and saving it would take the window's own size and place
    /// away for the day it leaves full screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<WindowRect>,
    /// Whether the window was full screen when the wall was left.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fullscreen: bool,
    /// The display it stood on, when the platform named one. Kept for the
    /// placement rules a later step adds: a window goes back to the screen it
    /// was on, not to whichever screen is first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
    /// The display's own identifier, the one that survives a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor_edid: Option<String>,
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
}

fn default_version() -> u32 {
    WINDOWS_VERSION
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
            if window.geometry.is_some_and(|geometry| !geometry.is_sane()) {
                window.geometry = None;
            }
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
    }

    /// Whether there is anything to remember at all.
    ///
    /// A wall that never opened a window has no rows and no pages, and its file
    /// is not written: the switch being off has to leave the disk as it was.
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty() && self.group_pages.iter().all(Vec::is_empty)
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
}
