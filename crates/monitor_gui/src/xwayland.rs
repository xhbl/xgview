//! Running the Linux build as an X11 client inside a Wayland session.
//!
//! A native Wayland client cannot be told where to stand: the protocol has no
//! request for it. The same desktop's XWayland server accepts an X11 window's
//! position, so an X11 client started there keeps the window memory every other
//! desktop keeps. The choice belongs to the viewer (`use_xwayland` in Display
//! settings), because XWayland has a cost of its own - fractional scaling can
//! look softer and text entry goes through X11 - and changing the backend is a
//! decision for a start, not something to do behind their back.
//!
//! winit picks its backend from the environment: `WAYLAND_DISPLAY` or
//! `WAYLAND_SOCKET` means Wayland, otherwise `DISPLAY` means X11. Clearing the
//! two Wayland variables before the event loop is created is therefore the whole
//! switch. `XDG_SESSION_TYPE` is deliberately left as the desktop set it: the
//! display-blanking path and the media-key ownership read it to know whether a
//! Wayland desktop owns the screen and the volume keys, and an XWayland client
//! is still sitting on that desktop.

#[cfg(target_os = "linux")]
use std::path::PathBuf;

/// What the start-up backend decision did to the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// The environment is left as the desktop gave it: native Wayland stays
    /// native, X11 stays X11.
    Native,
    /// The viewer asked for XWayland and it was reachable; the Wayland
    /// variables were cleared so winit picks the X11 backend.
    Switched,
    /// The viewer asked for XWayland, but this session has no X server to
    /// connect to; the native Wayland backend stays.
    Unavailable,
}

/// Whether this is a Wayland desktop, even when the program is already running
/// as an X11 client through XWayland.
///
/// `XDG_SESSION_TYPE` is what survives the switch; the Wayland variables are
/// what a native start sees before the switch. Either names a Wayland desktop.
pub fn wayland_desktop() -> bool {
    #[cfg(target_os = "linux")]
    {
        session_type_wayland() || wayland_vars_present()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Whether the program is an X11 client running on a Wayland desktop.
pub fn active() -> bool {
    #[cfg(target_os = "linux")]
    {
        session_type_wayland() && !wayland_vars_present() && env_present("DISPLAY")
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Whether the viewer's choice should switch this start to X11.
///
/// Kept apart from the environment so the rules can be tested without mutating
/// process-wide variables.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn decide(prefer: bool, wayland_session: bool, has_display: bool, reachable: bool) -> Choice {
    if !prefer || !wayland_session {
        Choice::Native
    } else if !has_display || !reachable {
        Choice::Unavailable
    } else {
        Choice::Switched
    }
}

/// Applies the viewer's XWayland choice to this process, before anything reads
/// the session's capabilities or creates a window.
///
/// Does nothing when the switch is off or the session is not Wayland. When it
/// is on, the X server is tried first: an unreachable XWayland must leave the
/// native Wayland path working rather than end the start with no display at
/// all. `XDG_SESSION_TYPE` and the desktop's own variables are left alone.
pub fn apply_choice(prefer: bool) -> Choice {
    #[cfg(target_os = "linux")]
    {
        let wayland = wayland_vars_present();
        let has_display = env_present("DISPLAY");
        if !prefer || !wayland {
            return Choice::Native;
        }
        if has_display && !env_present("XAUTHORITY") {
            if let Some(auth) = find_xwayland_auth() {
                std::env::set_var("XAUTHORITY", auth);
            }
        }
        let reachable = has_display && x11_reachable();
        let choice = decide(prefer, wayland, has_display, reachable);
        match choice {
            Choice::Switched => {
                for key in ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"] {
                    std::env::remove_var(key);
                }
                tracing::info!(
                    target: "xgview::xwayland",
                    "starting as an X11 client through XWayland"
                );
            }
            Choice::Unavailable => {
                tracing::warn!(
                    target: "xgview::xwayland",
                    "XWayland was requested but no X server is reachable; staying on native Wayland"
                );
            }
            Choice::Native => {}
        }
        choice
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = prefer;
        Choice::Native
    }
}

#[cfg(target_os = "linux")]
fn env_present(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|value| !value.is_empty())
}

#[cfg(target_os = "linux")]
fn session_type_wayland() -> bool {
    std::env::var("XDG_SESSION_TYPE").is_ok_and(|value| value.eq_ignore_ascii_case("wayland"))
}

#[cfg(target_os = "linux")]
fn wayland_vars_present() -> bool {
    ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"].iter().any(|key| env_present(key))
}

/// Whether an X server answers on `DISPLAY` with the current `XAUTHORITY`.
#[cfg(target_os = "linux")]
fn x11_reachable() -> bool {
    x11rb::connect(None).is_ok()
}

/// The cookie Mutter starts its XWayland with. A desktop session exports
/// `XAUTHORITY` to the programs it starts; one launched from outside that
/// session (a service, a cron line) may not, and the file sits in the runtime
/// directory under the compositor's name.
#[cfg(target_os = "linux")]
fn find_xwayland_auth() -> Option<PathBuf> {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let entries = std::fs::read_dir(runtime).ok()?;
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".mutter-Xwaylandauth."))
        })
        .collect();
    found.sort();
    found.into_iter().find(|path| std::fs::File::open(path).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_choice_switches_only_when_asked_and_possible() {
        assert_eq!(decide(false, true, true, true), Choice::Native);
        assert_eq!(decide(true, false, true, true), Choice::Native);
        assert_eq!(decide(true, true, false, true), Choice::Unavailable);
        assert_eq!(decide(true, true, true, false), Choice::Unavailable);
        assert_eq!(decide(true, true, true, true), Choice::Switched);
    }
}
