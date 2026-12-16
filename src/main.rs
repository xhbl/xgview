//! XGView entry point.
//!
//! A plain `cargo run` starts the viewer with the configuration found in the
//! platform configuration directory. Deployment helpers are exposed as
//! command line switches so that the Windows / Android install scripts can
//! register the start-on-boot entry without any UI interaction.

// A Windows GUI application: the loader creates no console window for the
// process, so a double-click, a shortcut or the start-on-boot entry shows
// nothing at all before the viewer's own window. The command line still
// prints - see `setup_console`.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::Result;
use monitor_core::autostart;
use monitor_core::config::AppConfig;
use monitor_core::layout::GridLayout;
use monitor_core::scheduler::{Scheduler, ViewDemand};
use monitor_core::supervise;
use monitor_core::APP_DISPLAY_NAME;
use monitor_gui::RunOptions;

const HELP: &str = "\
XGView - a grid viewer for surveillance cameras

Usage: xgview [OPTIONS]

Options:
  --config <PATH>      Use an explicit configuration file
  --fullscreen         Start in full screen (TV / kiosk deployment)
  --windowed           Start in a window even if the configuration asks for full screen
  --size WxH           Open the main window at this size for this run only (desktop)
  --autostart          Marker used by the start-on-boot registration
  --install-autostart  Register XGView for start-on-boot and exit
  --remove-autostart   Remove the start-on-boot registration and exit
  --print-schedule     Print the resolved grid / channel schedule and exit
  --workspace-doctor   Print the displays, the window memory and the placement
                       the wall would give each window, then exit
  --supervise          Keep the viewer running: start it again if it dies
  --console            Open a console window for log output (Windows only)
  -h, --help           Print this help
  -V, --version        Print the version
";

#[cfg(windows)]
#[link(name = "winmm")]
extern "system" {
    #[link_name = "timeBeginPeriod"]
    fn time_begin_period(period: u32) -> u32;
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    setup_console(&args);
    init_logging();

    // A live picture's pace is placed on this machine's timers, and Windows
    // gives a process a timer period of 15.6 ms by default: a sleep asked for
    // fifty milliseconds comes back at sixty-two. Measured on the doorbell's
    // main stream, the interval between two handovers ran 36 to 63 ms around a
    // mean of 50; asked for at one millisecond it ran 48 to 51. Without this the
    // lead has nothing steady to place a picture against, whatever its depth.
    #[cfg(windows)]
    unsafe {
        time_begin_period(1);
    }

    // Per-monitor scaling, declared before anything asks the system about a
    // display. The windowing library sets this too, but only once it starts -
    // and the switches that print and exit never get that far, so their
    // rectangles would be the virtualised ones: a 200% display reported as
    // 100%, which reads as a different desk entirely. Asking for exactly what
    // the windowing library asks for keeps the two answers the same.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        cli_print(HELP);
        return Ok(());
    }
    if args.iter().any(|arg| arg == "-V" || arg == "--version") {
        // Authors and version come from the manifest, the same source the about
        // panel reads. `(c)` rather than `©`: a redirected log or a terminal
        // without the glyph should still read.
        cli_print(&format!(
            "{APP_DISPLAY_NAME} v{} by {} (c) {}\n",
            env!("CARGO_PKG_VERSION"),
            env!("CARGO_PKG_AUTHORS"),
            monitor_core::copyright_years()
        ));
        return Ok(());
    }

    if args.iter().any(|arg| arg == "--install-autostart") {
        monitor_i18n::init("en", &[]);
        autostart::set_enabled(true)?;
        cli_print(&format!(
            "start-on-boot registered ({})\n",
            monitor_i18n::tr(autostart::mechanism())
        ));
        return Ok(());
    }
    if args.iter().any(|arg| arg == "--remove-autostart") {
        autostart::set_enabled(false)?;
        cli_print("start-on-boot registration removed\n");
        return Ok(());
    }

    let config_path = flag_value(&args, "--config").map(PathBuf::from);
    let config_path = config_path.unwrap_or_else(AppConfig::default_path);
    let config = AppConfig::load_or_default(&config_path);

    if args.iter().any(|arg| arg == "--print-schedule") {
        print_schedule(&config, &config_path);
        return Ok(());
    }
    if args.iter().any(|arg| arg == "--workspace-doctor") {
        print_workspace(&config, &config_path);
        return Ok(());
    }

    // A supervisor opens nothing itself: it starts the viewer - this same program
    // without this switch - and watches it. Placed after the switches that print
    // and exit, so that a help or a schedule asked for on a supervised line is
    // still just that.
    if args.iter().any(|arg| arg == supervise::SWITCH) {
        supervise_viewer(&args);
    }

    let fullscreen = if args.iter().any(|arg| arg == "--windowed") {
        false
    } else {
        args.iter().any(|arg| arg == "--fullscreen") || config.start_fullscreen
    };
    let window_size = match flag_value(&args, "--size") {
        Some(text) => Some(parse_size(&text)?),
        None if args.iter().any(|arg| arg == "--size") => {
            anyhow::bail!("--size needs a value, as WxH (for example --size 1600x900)");
        }
        None => None,
    };

    tracing::info!(
        target: "xgview",
        path = %config_path.display(),
        cameras = config.group_camera_count(config.active_group),
        group = config.active_group + 1,
        layout = config.group().layout.label(),
        "starting {APP_DISPLAY_NAME} {}",
        env!("CARGO_PKG_VERSION")
    );

    match monitor_gui::run(RunOptions {
        config,
        config_path: Some(config_path),
        fullscreen,
        // Launched by the start-on-boot entry: the window is not focused.
        from_autostart: args.iter().any(|arg| arg == "--autostart"),
        // A supervisor leaves its mark on the child so the viewer knows to keep
        // the wall from being left by accident; see `monitor_core::supervise`.
        supervised: std::env::var(supervise::ENV).is_ok(),
        // Language packs live under the configuration directory here; only
        // Android names a second place a file transfer can reach.
        extra_lang_dir: None,
        window_size,
    }) {
        Ok(()) => Ok(()),
        // No renderer to be had on this machine, which is one answer a restart
        // cannot change. Saying so in the exit code is what lets a supervisor
        // stop asking; see `monitor_core::supervise` and `monitor_gui::CannotDraw`.
        Err(err) if err.downcast_ref::<monitor_gui::CannotDraw>().is_some() => {
            tracing::error!(target: "xgview", %err, "cannot draw here, and starting again would not change that");
            std::process::exit(supervise::CANNOT_RUN);
        }
        Err(err) => Err(err),
    }
}

/// Keeps the viewer running: starts it, waits, and starts it again when it dies
/// without having been asked to stop.
///
/// The viewer is this program without `--supervise`, so that switch is the whole
/// difference between the two roles - and it is not handed down, or the child
/// would be a supervisor of itself, one process deeper, for ever.
///
/// Windows note: this process is the GUI subsystem one, so it has no console and
/// ctrl-c never reaches it. A viewer watched from a command line is watched by
/// `xgview.com` instead, which does have one; see the `xgview-cli` binary.
fn supervise_viewer(args: &[String]) -> ! {
    let viewer = match std::env::current_exe() {
        Ok(viewer) => viewer,
        Err(err) => {
            tracing::error!(target: "xgview", %err, "cannot find the viewer to supervise");
            std::process::exit(1);
        }
    };
    let passed: Vec<&String> = args
        .iter()
        .filter(|arg| arg.as_str() != supervise::SWITCH)
        .collect();

    let mut record = supervise::Record::new();
    loop {
        let status = match Command::new(&viewer)
            .args(&passed)
            .env(supervise::ENV, "1")
            .status()
        {
            Ok(status) => status,
            // The viewer is not there to be started at all, which is not
            // something waiting would fix.
            Err(err) => {
                tracing::error!(target: "xgview", %err, "cannot start the viewer");
                std::process::exit(1);
            }
        };
        match record.watch(status, Instant::now()) {
            // The viewer's own code, so that whoever started the supervisor -
            // a start-on-boot entry, a shell, systemd - sees what happened.
            supervise::Next::LeaveItDown => std::process::exit(status.code().unwrap_or(1)),
            supervise::Next::Again(delay) => std::thread::sleep(delay),
        }
    }
}

/// Prints the decoding plan of every page of every group, which is handy to
/// validate a configuration on a headless deployment.
fn print_schedule(config: &AppConfig, path: &Path) {
    cli_print(&format!("configuration : {}\n", path.display()));
    cli_print(&format!(
        "backend       : {} (hardware: {})\n",
        monitor_codec::capabilities().backend,
        monitor_codec::capabilities().hardware
    ));

    for (index, group) in config.groups.iter().enumerate() {
        let held: Vec<_> = config
            .cameras
            .iter()
            .filter(|camera| usize::from(camera.group) == index)
            .cloned()
            .collect();
        let cameras: Vec<_> = held.iter().filter(|camera| camera.enabled).cloned().collect();
        let title = if group.name.trim().is_empty() {
            format!("group {}", index + 1)
        } else {
            format!("group {} ({})", index + 1, group.name.trim())
        };
        let on_the_wall = if index == config.active_group { ", on the wall" } else { "" };
        cli_print(&format!(
            "\n{title}{on_the_wall}: {} enabled / {} total, grid {}\n",
            cameras.len(),
            held.len(),
            group.layout.label()
        ));

        for layout in GridLayout::ALL {
            let mut scheduler = Scheduler::new(layout, 0, None, cameras.len());
            let pages = scheduler.page_count();
            for page in 0..pages {
                let _ = scheduler.set_page(page);
                let demand = [ViewDemand { page: scheduler.page(), single: scheduler.zoom() }];
                let schedule = scheduler.schedule(&cameras, &demand);
                let live = schedule
                    .plans
                    .iter()
                    .filter(|plan| !plan.mode.is_suspended())
                    .map(|plan| {
                        let name = cameras.get(plan.index).map(|camera| camera.name.as_str()).unwrap_or("?");
                        format!("{name} ({})", plan.mode.label())
                    })
                    .collect::<Vec<_>>();
                cli_print(&format!(
                    "  {:<4} page {}/{}: {} live channel(s) [{}]\n",
                    layout.label(),
                    page + 1,
                    pages,
                    live.len(),
                    live.join(", ")
                ));
            }
        }

        // The wall the group was left on, when each page keeps a grid of its
        // own: the blocks above describe one grid across every page, which is
        // no longer the whole story once pages can differ.
        if config.per_page_layouts(false) && !group.page_layouts.is_empty() {
            let mut scheduler = Scheduler::new(group.layout, group.page, group.focus, cameras.len());
            scheduler.set_page_layouts_enabled(true);
            scheduler.restore_layouts(group.page_layouts.clone());
            let pages = scheduler.page_count();
            cli_print(&format!(
                "  saved wall, standing on page {} of {pages}:\n",
                scheduler.page().min(pages - 1) + 1
            ));
            for page in 0..pages {
                let _ = scheduler.set_page(page);
                let demand = [ViewDemand { page: scheduler.page(), single: scheduler.zoom() }];
                let schedule = scheduler.schedule(&cameras, &demand);
                let live = schedule
                    .plans
                    .iter()
                    .filter(|plan| !plan.mode.is_suspended())
                    .map(|plan| {
                        let name = cameras.get(plan.index).map(|camera| camera.name.as_str()).unwrap_or("?");
                        format!("{name} ({})", plan.mode.label())
                    })
                    .collect::<Vec<_>>();
                cli_print(&format!(
                    "    {:<4} page {}/{}: {} live channel(s) [{}]\n",
                    scheduler.layout_at(page).label(),
                    page + 1,
                    pages,
                    live.len(),
                    live.join(", ")
                ));
            }
        }
    }
}

/// Prints the displays this machine reports, the windows the wall remembers and
/// where each of them would go, then exits.
///
/// The wall's placement rules are hard to check on a machine that cannot be
/// lifted onto another desk: a display switched off at the plug, a resolution
/// changed, a monitor moved to another port. This asks the same questions the
/// start does, and says the answers, so a deployment that landed on the wrong
/// screen can be diagnosed without reading a log.
fn print_workspace(config: &AppConfig, path: &Path) {
    use monitor_core::workspace::{self, WindowsFile};

    // The diagnostic answers what a start would see, including the viewer's
    // XWayland choice on a Wayland desktop.
    #[cfg(target_os = "linux")]
    let backend_choice = monitor_gui::xwayland::apply_choice(config.use_xwayland);
    cli_print(&format!("configuration : {}\n", path.display()));
    #[cfg(target_os = "linux")]
    {
        use monitor_gui::xwayland::{self, Choice};
        let backend = match backend_choice {
            Choice::Switched => "xwayland (X11, requested by the configuration)",
            Choice::Unavailable => "wayland (native; XWayland was requested but is not reachable)",
            Choice::Native if xwayland::wayland_desktop() && xwayland::active() => {
                "xwayland (X11, started by the desktop)"
            }
            Choice::Native if xwayland::wayland_desktop() => "wayland (native)",
            Choice::Native => "x11",
        };
        cli_print(&format!("backend       : {backend}\n"));
    }
    let caps = workspace::caps();
    cli_print(&format!(
        "capabilities  : position {}, enumerate {}, drag across windows {}\n",
        yes_no(caps.can_position),
        yes_no(caps.can_enumerate),
        yes_no(caps.can_drag_across_windows)
    ));

    let screens = monitor_gui::displays::screens();
    cli_print(&format!("displays      : {}\n", screens.len()));
    for (index, screen) in screens.iter().enumerate() {
        let work = screen.work_in_points();
        cli_print(&format!(
            "  #{index}  {:<14} {}{}\n",
            screen.name.as_deref().unwrap_or("-"),
            if screen.primary { "primary " } else { "" },
            format_args!(
                "{}x{} at ({}, {})  {:.0}%  work {}x{} pt",
                screen.work.width,
                screen.work.height,
                screen.work.x,
                screen.work.y,
                screen.scale * 100.0,
                work.width,
                work.height
            )
        ));
        if let Some(id) = &screen.id {
            cli_print(&format!("      id {id}\n"));
        }
    }
    for (name, description) in monitor_gui::displays::adapters() {
        cli_print(&format!("  adapter {name}  {description}\n"));
    }

    let sidecar = WindowsFile::beside(path);
    cli_print(&format!("\nwindow memory : {}\n", sidecar.display()));
    let remember = config.remember_window_geometry;
    if !config.multi_window && !remember {
        cli_print("  additional windows and remembered geometry are off; saved positions are kept but unused\n");
        return;
    }
    let Some(mut file) = WindowsFile::load(&sidecar) else {
        cli_print("  nothing remembered\n");
        return;
    };
    file.migrate_legacy_units(config.ui_zoom);
    if remember {
        match &file.main {
            Some(state) => {
                let placement = if caps.remembers_place() {
                    workspace::place_main_window(state, &screens)
                } else {
                    None
                };
                match placement {
                    Some(placement) => cli_print(&format!(
                        "  main window: screen #{} at ({}, {}) {}x{} pt{}\n",
                        placement.screen,
                        placement.rect.x.round(),
                        placement.rect.y.round(),
                        placement.rect.width.round(),
                        placement.rect.height.round(),
                        if placement.degraded { "  [fallback: its display is not here]" } else { "" }
                    )),
                    None => match state.geometry {
                        Some(geometry) => cli_print(&format!(
                            "  main window: {}x{} pt; the platform places it\n",
                            geometry.width.round(),
                            geometry.height.round()
                        )),
                        None => cli_print("  main window: nothing remembered\n"),
                    },
                }
            }
            None => cli_print("  main window: nothing remembered\n"),
        }
    } else if file.main.is_some() {
        cli_print("  main window: remembering geometry is off; a saved record is kept but unused\n");
    } else {
        cli_print("  main window: remembering geometry is off\n");
    }
    if !config.multi_window {
        cli_print("  additional windows are off; their saved positions are kept but unused\n");
        return;
    }
    cli_print(&format!("  {} window(s)\n", file.windows.len()));
    for index in 0..file.windows.len() {
        let state = &file.windows[index];
        let page = file.pages(config.active_group).get(index).copied().unwrap_or(0);
        match file.place(index, &screens) {
            Some(placement) => {
                cli_print(&format!(
                    "  #{index} page {}: screen #{} at ({}, {}) {}x{} pt{}\n",
                    page + 1,
                    placement.screen,
                    placement.rect.x.round(),
                    placement.rect.y.round(),
                    placement.rect.width.round(),
                    placement.rect.height.round(),
                    if placement.degraded { "  [fallback: its display is not here]" } else { "" }
                ));
            }
            None => cli_print(&format!(
                "  #{index} page {}: the platform places windows itself{}\n",
                page + 1,
                if state.geometry.is_some() { "" } else { ", nothing remembered" }
            )),
        }
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// Parses `--size WxH` (either `x` or `X`) into whole desktop points: physical
/// pixels divided by the display's scaling, independent of the interface
/// scale. A bad value is an error, not a silent fallback: a kiosk script that
/// mistyped its size should say so; a value outside the accepted range is
/// clamped.
fn parse_size(text: &str) -> Result<[f32; 2]> {
    let (width, height) = text
        .split_once(['x', 'X'])
        .ok_or_else(|| anyhow::anyhow!("--size expects WxH, got {text:?}"))?;
    let parse = |part: &str| -> Result<f32> {
        let value: f32 = part
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("--size expects WxH with numbers, got {text:?}"))?;
        if !value.is_finite() || value <= 0.0 {
            anyhow::bail!("--size wants a width and height above zero, got {text:?}");
        }
        Ok(value)
    };
    let size = [parse(width)?, parse(height)?];
    let min = monitor_core::config::WINDOW_SIZE_MIN;
    let max = monitor_core::config::WINDOW_SIZE_MAX;
    let clamped = [
        size[0].round().clamp(min.0, max.0),
        size[1].round().clamp(min.1, max.1),
    ];
    if clamped != [size[0].round(), size[1].round()] {
        tracing::warn!(
            target: "xgview",
            ?size,
            ?clamped,
            "--size is outside the accepted range; clamping"
        );
    }
    Ok(clamped)
}

/// Reads `--flag value` from the command line.
fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

/// Write to stdout and flush. `\n` alone is handed over: a console ends its own
/// lines, and a redirected file is written as the bytes were given.
fn cli_print(text: &str) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// Opens the console window `--console` asks for, on a Windows build that has
/// none of its own.
///
/// The executable is linked as a GUI application (the `windows_subsystem`
/// attribute at the top of this file), so nothing is on screen before the
/// viewer's own window: a console subsystem binary gets its console window from
/// the loader, before `main` runs, and closing it from here only ever closes a
/// window that has already been seen - which is the flash this avoids.
///
/// It is also why nothing is done here for the switches that print: a GUI
/// process is not given the console of the shell it was launched from, so their
/// output would have nowhere to go. The command line is served by `xgview.com`
/// beside the viewer, which a shell finds before `xgview.exe` and waits for -
/// see the `xgview-cli` binary. A standard output that is already a file or a
/// pipe is written to as it always was.
///
/// `--console` is the one case left: it asks for a console window to watch the
/// log in, so one is attached to - the shell's, if the shell has one - or made,
/// for a double-click. A standard output that already has somewhere to go is
/// left alone, which is what keeps `xgview --console > log.txt` a file.
#[cfg(windows)]
fn setup_console(args: &[String]) {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        AllocConsole, AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS,
        STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };

    if !args.iter().any(|a| a == "--console") {
        return;
    }

    // Redirected to a file or a pipe: that handle is the one to write to.
    let stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if stdout != 0 && stdout != INVALID_HANDLE_VALUE {
        return;
    }

    unsafe {
        // The console of the shell that ran us, which needs no window of its
        // own. With nothing to attach to there is a console window to make.
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 && AllocConsole() == 0 {
            return;
        }
        // Neither call hands over handles of its own: the console is opened by
        // name instead, and the standard handles are pointed at it.
        let conout: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
        let handle = CreateFileW(
            conout.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            0,
        );
        if handle == INVALID_HANDLE_VALUE {
            return;
        }
        SetStdHandle(STD_OUTPUT_HANDLE, handle);
        SetStdHandle(STD_ERROR_HANDLE, handle);
    }
}

#[cfg(not(windows))]
fn setup_console(_args: &[String]) {}

fn init_logging() {
    use std::io::IsTerminal;
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("xgview=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        // Colour is for a terminal. Redirected to a file the escape sequences
        // are not decoration but content: they land in the middle of every field
        // and make the log unsearchable, so a log meant to be read back gets
        // none of them.
        .with_ansi(std::io::stdout().is_terminal())
        .init();
}

#[cfg(test)]
mod tests {
    use super::parse_size;

    #[test]
    fn the_size_switch_takes_wxh_and_refuses_nonsense() {
        assert_eq!(parse_size("1600x900").unwrap(), [1600.0, 900.0]);
        assert_eq!(parse_size("1600X900").unwrap(), [1600.0, 900.0]);
        assert_eq!(parse_size("1600 x 900").unwrap(), [1600.0, 900.0]);
        assert_eq!(parse_size("1600.4x900.6").unwrap(), [1600.0, 901.0]);
        // Out of range is clamped, not refused; nonsense is refused.
        assert_eq!(parse_size("100x99999").unwrap(), [560.0, 4320.0]);
        assert!(parse_size("1600").is_err());
        assert!(parse_size("widexhigh").is_err());
        assert!(parse_size("0x900").is_err());
        assert!(parse_size("-10x900").is_err());
        assert!(parse_size("infx900").is_err());
    }
}
