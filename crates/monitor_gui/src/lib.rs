//! XGView GUI: egui + wgpu grid viewer.
//!
//! * [`app`]     – application state, navigation, render loop.
//! * [`controls`] – value controls that adjust with the sideways keys.
//! * [`dialogs`] – device discovery and camera import dialogs.
//! * [`displays`] – the screens a window may stand on (Windows).
//! * [`fonts`]   – system font fallback for the characters egui does not ship.
//! * [`grid`]    – grid geometry and tile painting.
//! * [`icons`]   – the shapes the controls carry.
//! * [`instance`] – one window per configuration.
//! * [`keyboard`] – the soft keyboard on Android (Android only).
//! * [`minimized`] – parks the streams while every window is minimized.
//! * [`nav`]     – explicit directional navigation for a remote control.
//! * [`theme`]   – colour palette and typography.
//! * [`tilebar`] – the floating bar of the magnified viewport.
//! * [`video`]   – uploads the decoded planes and turns them into pictures.
//! * [`window`]  – the window's place among the others.
//!
//! The renderer is driven by the [`monitor_core::scheduler::Scheduler`], which
//! decides which channel is decoded with which stream, and by the
//! [`monitor_core::pipeline::ChannelManager`], which owns the streaming tasks.
//! Neither socket nor decoder ever runs on the UI thread.

pub mod app;
pub mod audio;
#[cfg(any(target_os = "android", test))]
pub(crate) mod backend;
pub mod blackout;
pub mod controls;
pub mod dialogs;
pub mod displays;
#[cfg(juanz)]
#[path = "../../../priv/juanz/mod.rs"]
pub mod juanz;
pub mod fonts;
pub mod frame;
pub mod grid;
pub mod icons;
pub mod instance;
#[cfg(target_os = "android")]
pub mod android;
#[cfg(target_os = "android")]
pub mod android_surface;
pub mod keymap;
#[cfg(target_os = "android")]
pub mod keyboard;
pub mod media;
#[cfg(target_os = "linux")]
pub mod media_evdev;
#[cfg(any(windows, target_os = "macos"))]
pub mod media_souvlaki;
pub mod mic;
pub mod minimized;
pub mod nav;
pub mod theme;
pub mod tilebar;
pub mod video;
pub mod window;
pub mod xwayland;

pub use app::XgViewApp;

/// Effective points-to-pixels ratio in milli-units, from the display's native
/// density in milli-units and the viewer's interface zoom.
///
/// egui's ratio is `zoom_factor * native_pixels_per_point`. The Android
/// surface path keeps the native ratio in the density's integer milli-units
/// and publishes the product for the JNI input callbacks, which have no
/// `egui::Context` to ask. At zoom 1.0 the answer is exactly `density_milli`:
/// deriving it from the integer avoids a float round trip that could clip a
/// milli-unit and shift touch coordinates by a fraction of a point.
// Only the Android surface path consumes this, but keeping it - and its
// tests - on every host lets the unit tests run on a desktop.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn effective_ppp_milli(density_milli: u32, zoom: f32) -> u32 {
    (density_milli as f32 * zoom).round() as u32
}

#[cfg(test)]
mod unit_tests {
    use super::{clamp_size_to_monitor, effective_ppp_milli, native_options, StartGeometry};

    #[test]
    fn a_hundred_percent_keeps_the_density_exactly() {
        // The common case on every device: the effective ratio must be the
        // density handed over by the activity, bit for bit, or a touch used
        // before the first frame lands a fraction of a point away.
        for density in [1000, 1500, 2000, 2812, 3550] {
            assert_eq!(effective_ppp_milli(density, 1.0), density);
        }
    }

    #[test]
    fn a_zoom_scales_the_density_by_the_same_factor() {
        assert_eq!(effective_ppp_milli(2000, 1.5), 3000);
        assert_eq!(effective_ppp_milli(2812, 0.5), 1406);
        assert_eq!(effective_ppp_milli(2000, 2.0), 4000);
    }

    /// On Linux the clamp belongs to X11 and the other desktops only; a native
    /// Wayland desktop would have it cut a fitting window to half the monitor.
    #[test]
    fn native_wayland_drops_eframes_monitor_size_clamp() {
        assert!(clamp_size_to_monitor(false));
        if cfg!(target_os = "linux") {
            assert!(!clamp_size_to_monitor(true));
        }
    }

    /// The root window is born before the interface zoom reaches egui, so its
    /// builder is in desktop points already: `--size 1600x900`, the fixed
    /// 1280x720 and the remembered geometry are all passed through unchanged
    /// and the interface scale never changes what size a window means.
    #[test]
    fn the_root_window_builder_uses_desktop_points() {
        let start = StartGeometry {
            size: [1600.0, 900.0],
            position: Some([120.0, 80.0]),
            maximized: false,
        };
        let options = native_options(false, Some(start));
        let viewport = &options.viewport;
        assert_eq!(viewport.inner_size, Some(egui::vec2(1600.0, 900.0)));
        assert_eq!(viewport.position, Some(egui::pos2(120.0, 80.0)));
        assert_eq!(viewport.maximized, None);
        let min = monitor_core::config::WINDOW_SIZE_MIN;
        assert_eq!(viewport.min_inner_size, Some(egui::vec2(min.0, min.1)));

        // A maximized start keeps the normal size underneath, so leaving the
        // maximized state returns to the remembered rectangle.
        let maximized = StartGeometry {
            size: [1403.0, 898.0],
            position: Some([100.0, 80.0]),
            maximized: true,
        };
        let options = native_options(false, Some(maximized));
        let viewport = &options.viewport;
        assert_eq!(viewport.maximized, Some(true));
        assert_eq!(viewport.inner_size, Some(egui::vec2(1403.0, 898.0)));
        assert_eq!(viewport.position, Some(egui::pos2(100.0, 80.0)));

        // The fixed 1280x720 is in the same desktop points.
        let fixed = native_options(false, None);
        assert_eq!(fixed.viewport.inner_size, Some(egui::vec2(1280.0, 720.0)));

        // A full-screen start still gets no size on the builder.
        let full = native_options(true, Some(start));
        if super::FULLSCREEN_ON_THE_BUILDER {
            assert_eq!(full.viewport.fullscreen, Some(true));
        }
        assert_eq!(full.viewport.inner_size, None);

        // Android passes no geometry: the builder keeps its old values.
        let android = native_options(false, None);
        assert_eq!(android.viewport.inner_size, Some(egui::vec2(1280.0, 720.0)));
        assert_eq!(android.viewport.min_inner_size, Some(egui::vec2(min.0, min.1)));
    }
}

use std::path::PathBuf;

use monitor_core::config::AppConfig;

/// Options handed over by the `xgview` binary.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Configuration already loaded by the entry point.
    pub config: AppConfig,
    /// Path the configuration is read from / written to.
    pub config_path: Option<PathBuf>,
    /// Start in full screen (TV / kiosk deployment).
    pub fullscreen: bool,
    /// The process was started by the start-on-boot registration.
    pub from_autostart: bool,
    /// The process is a viewer a supervisor is watching, which keeps the wall
    /// from being left by accident: Back cannot end the program, only the exit
    /// button in the settings can. Set from `XGVIEW_SUPERVISED` by the entry
    /// point; Android supervises itself and passes `false`.
    pub supervised: bool,
    /// A directory language packs are looked for in, beside the one in the
    /// configuration directory. Android names its own external data directory
    /// there, which a file transfer can reach; the desktop has none of its own
    /// and passes `None`.
    pub extra_lang_dir: Option<PathBuf>,
    /// `--size WxH`: the inner window size for this run only, in desktop
    /// points (physical pixels divided by the display's scaling, independent
    /// of the interface scale). Overrides the fixed 1280x720 and the
    /// remembered one for this start. Never written back directly; when the
    /// remember switch is on, the window's actual geometry (this size
    /// included) is sampled into the memory as usual. Desktop only; Android
    /// passes `None`.
    pub window_size: Option<[f32; 2]>,
}

impl RunOptions {
    /// Effective configuration file path.
    pub fn config_path(&self) -> PathBuf {
        self.config_path.clone().unwrap_or_else(AppConfig::default_path)
    }
}

/// Worker threads of the streaming runtime.
///
/// Every channel reads its socket and decodes on whichever worker it is
/// scheduled to, and decoding is a blocking call: while a worker is inside
/// `decode` it cannot read any other channel's socket. Two workers were enough
/// to keep up on average and still left a socket unread long enough for the
/// kernel to drop the tail of a burst, which is what a high bitrate UDP stream
/// arrives as. The pool therefore follows the CPU count, bounded so that a
/// machine with many cores does not spawn threads the decoding load cannot use.
fn worker_threads() -> usize {
    // Twice the cores, not the cores.
    //
    // A channel's session spends part of every frame inside `AMediaCodec`, which
    // blocks the thread it runs on - and a thread that is blocked is not reading
    // its socket or checking its stall deadline. Nine sessions on a four-core box
    // meant nine blocking calls competing for four threads, and when eight of
    // them opened at once - a page turn, a magnification being left - the whole
    // wall went quiet for as long as it took, with channels giving up on their
    // stall deadlines for want of being scheduled at all. Blocked threads cost no
    // CPU, so there is nothing to lose by having more of them than cores.
    std::thread::available_parallelism()
        .map(|parallelism| parallelism.get() * 2)
        .unwrap_or(4)
        .clamp(4, 16)
}

/// Builds the tokio runtime used by every background job.
fn build_runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads())
        .thread_name("xgview-io")
        .enable_all()
        .build()?)
}

/// The size the window is asked to open at when the viewer does not start full
/// screen - and the size it is given back when full screen is left, if it was
/// created full screen and so never had one.
pub(crate) const WINDOWED_SIZE: [f32; 2] =
    [monitor_core::config::WINDOW_SIZE_DEFAULT.0, monitor_core::config::WINDOW_SIZE_DEFAULT.1];

/// Where the main window is asked to open, in desktop points, when it is not
/// starting full screen: the size, and a position when the platform can be
/// told one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StartGeometry {
    pub size: [f32; 2],
    pub position: Option<[f32; 2]>,
    /// Start maximized, keeping `size` and `position` as the normal rectangle
    /// underneath so leaving the maximized state returns there.
    pub maximized: bool,
}

/// A usable interface zoom factor: finite and positive, else 1.0.
pub(crate) fn zoom_or_one(zoom: f32) -> f32 {
    if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    }
}

/// Brings a window size into the range the configuration and the settings
/// panel offer: whole desktop points, with a non-finite axis falling back to
/// the default.
pub(crate) fn clamp_window_size(size: [f32; 2]) -> [f32; 2] {
    let default = monitor_core::config::WINDOW_SIZE_DEFAULT;
    let min = monitor_core::config::WINDOW_SIZE_MIN;
    let max = monitor_core::config::WINDOW_SIZE_MAX;
    [
        if size[0].is_finite() {
            size[0].round().clamp(min.0, max.0)
        } else {
            default.0
        },
        if size[1].is_finite() {
            size[1].round().clamp(min.1, max.1)
        } else {
            default.1
        },
    ]
}

/// Where the desktop window opens, from the command line, the remembered
/// geometry and the fixed size, in that order.
#[cfg(not(target_os = "android"))]
fn start_geometry(options: &RunOptions) -> StartGeometry {
    let fixed = StartGeometry { size: WINDOWED_SIZE, position: None, maximized: false };
    if let Some(size) = options.window_size {
        return StartGeometry {
            size: clamp_window_size(size),
            position: None,
            maximized: false,
        };
    }
    if !options.config.remember_window_geometry {
        return fixed;
    }
    let path = options.config_path();
    let Some(mut file) = monitor_core::workspace::WindowsFile::load(
        &monitor_core::workspace::WindowsFile::beside(&path),
    ) else {
        return fixed;
    };
    file.migrate_legacy_units(options.config.ui_zoom);
    let Some(state) = file.main else {
        return fixed;
    };
    let maximized = state.maximized;
    let caps = monitor_core::workspace::caps();
    if caps.remembers_place() {
        let screens = if caps.can_enumerate { crate::displays::screens() } else { Vec::new() };
        if let Some(placement) = monitor_core::workspace::place_main_window(&state, &screens) {
            return StartGeometry {
                size: [placement.rect.width, placement.rect.height],
                position: Some([placement.rect.x, placement.rect.y]),
                maximized,
            };
        }
    }
    // No screen to place it on (a compositor that places windows itself, or a
    // display list that is not available): remember the size alone.
    if let Some(geometry) = state.geometry {
        return StartGeometry {
            size: clamp_window_size([geometry.width, geometry.height]),
            position: None,
            maximized,
        };
    }
    StartGeometry { size: WINDOWED_SIZE, position: None, maximized }
}

/// Whether a full-screen start is arranged on the viewport builder rather than
/// from the app's first frame. Every desktop, and not Android: there the window
/// is the activity's, and its size is not this program's to set.
pub(crate) const FULLSCREEN_ON_THE_BUILDER: bool = !cfg!(target_os = "android");

/// The adapter the renderer draws with on Windows, chosen here rather than
/// left to wgpu's own request.
///
/// wgpu asks for an adapter it can present with and gives up when it finds
/// none; a Windows machine whose display adapter offers no Direct3D 12 driver
/// at all - a virtual machine's SVGA adapter, which stops at Direct3D 11 - is
/// one such machine, and a viewer that would otherwise run was left unable to
/// start. The selector below takes the best adapter that can present to the
/// window, and WARP when every real adapter has been passed over. That is
/// slow, but it draws, and the app says so in a toast.
///
/// The other platforms keep eframe's own choice: Android has its fallback in
/// `run_android`, macOS has Metal alone, and Linux reaches a working software
/// Vulkan without being told to.
#[cfg(windows)]
fn wgpu_options() -> egui_wgpu::WgpuConfiguration {
    let setup = egui_wgpu::WgpuSetupCreateNew {
        native_adapter_selector: Some(std::sync::Arc::new(select_adapter)),
        ..Default::default()
    };
    egui_wgpu::WgpuConfiguration {
        wgpu_setup: egui_wgpu::WgpuSetup::CreateNew(setup),
        ..Default::default()
    }
}

/// Picks the adapter to draw with: the best one that can present to the window,
/// and WARP when nothing else can. See [`wgpu_options`].
#[cfg(windows)]
fn select_adapter(
    adapters: &[wgpu::Adapter],
    surface: Option<&wgpu::Surface<'_>>,
) -> Result<wgpu::Adapter, String> {
    /// Whether a GL adapter is a machine's emulated one rather than a real
    /// GPU's driver.
    ///
    /// OpenGL cannot report a device type, so wgpu infers one from the renderer
    /// string - and lands on `Other` both for a discrete card and for a virtual
    /// machine's adapter. The names below are the emulated ones: the adapters
    /// of VMware, VirtualBox and Parallels, Windows' basic renderers, and the
    /// software rasterisers. Any other GL renderer is taken for a real GPU.
    fn gl_is_emulated(info: &wgpu::AdapterInfo) -> bool {
        const EMULATED: [&str; 8] = [
            "svga",
            "vbox",
            "virtualbox",
            "parallels",
            "microsoft basic",
            "llvmpipe",
            "swiftshader",
            "mesa offscreen",
        ];
        if info.device_type == wgpu::DeviceType::Cpu {
            return true;
        }
        let name = info.name.to_ascii_lowercase();
        EMULATED.iter().any(|marker| name.contains(marker))
    }

    /// Higher wins. An emulated GL adapter sits below a software adapter on a
    /// native backend: on Windows, a virtual machine's GL adapter created and
    /// drew nothing at all, where WARP on Direct3D 12 showed the wall. A real
    /// GPU's GL adapter keeps the place its device type earns it, so a machine
    /// that only has Direct3D 11 still draws on its GPU rather than on WARP.
    fn rank(info: &wgpu::AdapterInfo) -> u8 {
        if info.backend == wgpu::Backend::Gl && gl_is_emulated(info) {
            return 0;
        }
        match info.device_type {
            wgpu::DeviceType::DiscreteGpu => 5,
            wgpu::DeviceType::IntegratedGpu => 4,
            wgpu::DeviceType::VirtualGpu => 3,
            wgpu::DeviceType::Other => 2,
            wgpu::DeviceType::Cpu => 1,
        }
    }

    /// A native backend outranks GL when the rest of the key is even, GL being
    /// a translation layer on Windows rather than the driver's own API.
    fn backend_rank(backend: wgpu::Backend) -> u8 {
        match backend {
            wgpu::Backend::Gl => 0,
            _ => 1,
        }
    }

    let chosen = adapters
        .iter()
        .filter(|adapter| surface.map_or(true, |surface| adapter.is_surface_supported(surface)))
        .max_by_key(|adapter| {
            let info = adapter.get_info();
            (rank(&info), backend_rank(info.backend))
        })
        .ok_or_else(|| "no adapter can present to this window".to_owned())?
        .clone();

    let info = chosen.get_info();
    if info.device_type == wgpu::DeviceType::Cpu {
        tracing::warn!(
            target: "xgview",
            adapter = %info.name,
            backend = ?info.backend,
            "no hardware renderer to be had; drawing on a software adapter"
        );
    } else {
        tracing::info!(
            target: "xgview",
            adapter = %info.name,
            backend = ?info.backend,
            "drawing"
        );
    }
    Ok(chosen)
}

/// Whether eframe's clamp of the opening size to the largest monitor stays on.
///
/// On a native Wayland desktop with fractional scaling, winit reports the
/// monitor's integer scale factor (2 for a 133% desktop), so eframe divides a
/// 2560x1600 monitor by 2 and shrinks a remembered 1403x898 window to
/// 1280x800 - even though it fits the real 1920x1200 logical desktop. The
/// compositor already bounds the window with `configure_bounds`, so the clamp
/// is dropped there; Windows and macOS keep it (a window larger than the
/// screen there may not appear at all).
fn clamp_size_to_monitor(native_wayland: bool) -> bool {
    !(cfg!(target_os = "linux") && native_wayland)
}

/// Window options for the targets that run eframe: the desktop and Android.
///
/// Full screen is asked for on the `ViewportBuilder`, and the windowed size is
/// asked for only when the viewer does not start full screen. Both are on the
/// builder because that is what makes the window the screen before it is seen:
/// eframe does not show the window until the first frame has been painted, while
/// the full-screen command the app sends from that frame is answered by a resize
/// that arrives after it - from the command alone the window is shown at its
/// window size and opens out a moment later, the jump from a window to the
/// screen.
///
/// An inner size asked for on the builder *and* a full screen are not compatible
/// in this version of egui: `egui-winit` gives the window its size once it has
/// been created, by which time the full-screen request has been carried out, and
/// a window that is resized drops back out of full screen. Given no size to
/// apply, nothing drops it back - which is why the windowed size is left out
/// rather than corrected afterwards. Leaving full screen hands it one; see
/// `set_fullscreen` on `XgViewApp`.
///
/// Asking the builder for full screen on its own is not enough either: answered
/// before the window knows which monitor it is on, it leaves the window covering
/// a window-sized area on Windows - the geometry that toggling F11 twice repairs
/// by hand. The command the app sends from its first frame, once the monitor is
/// known, is still the one that gets that right, and the builder's request is
/// what keeps the window from being seen as a window first.
fn native_options(
    starts_fullscreen: bool,
    start: Option<StartGeometry>,
) -> eframe::NativeOptions {
    let fullscreen = starts_fullscreen && FULLSCREEN_ON_THE_BUILDER;
    // Every size here is in desktop points: physical pixels divided by the
    // display's scaling, independent of the interface scale. The root window
    // is created by eframe *before* `XgViewApp::new` hands the saved interface
    // zoom to egui, and egui-winit multiplies a builder's position and size by
    // the live zoom when it creates a window - 1.0 at that moment - so the
    // builder's desktop points reach the platform unchanged. A secondary
    // window is created after the saved zoom is in force and converts its
    // desktop geometry to egui points before handing it to its builder; the
    // two end up on the desk the same size. Android passes no geometry: its
    // window is the activity's and the builder does not size it.
    let min = monitor_core::config::WINDOW_SIZE_MIN;
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(monitor_core::APP_DISPLAY_NAME)
        .with_min_inner_size([min.0, min.1]);
    let native_wayland =
        cfg!(target_os = "linux") && !monitor_core::workspace::caps().remembers_place();
    if !clamp_size_to_monitor(native_wayland) {
        viewport = viewport.with_clamp_size_to_monitor_size(false);
    }
    viewport = if fullscreen {
        viewport.with_fullscreen(true)
    } else {
        let size = start.map(|geometry| geometry.size).unwrap_or(WINDOWED_SIZE);
        let viewport = viewport.with_inner_size([size[0], size[1]]);
        let viewport = match start.and_then(|geometry| geometry.position) {
            Some([x, y]) => viewport.with_position([x, y]),
            None => viewport,
        };
        if start.is_some_and(|geometry| geometry.maximized) {
            viewport.with_maximized(true)
        } else {
            viewport
        }
    };

    // The desktop window carries the same artwork the executable and the app
    // bundle do. Android takes its launcher icon from the APK resources
    // instead, and a `ViewportBuilder` icon means nothing to it.
    #[cfg(not(target_os = "android"))]
    let viewport = viewport.with_icon(std::sync::Arc::new(window_icon()));

    eframe::NativeOptions {
        viewport,
        vsync: true,
        #[cfg(windows)]
        wgpu_options: wgpu_options(),
        ..Default::default()
    }
}

/// The window / taskbar icon of the desktop builds, decoded at startup from the
/// PNG the Linux package installs by the same name (see `assets/icons/`). The
/// Windows executable carries the `.ico` over this, so the two stay the same
/// picture by construction rather than by being kept in sync by hand.
#[cfg(not(target_os = "android"))]
fn window_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!(
        "../../../assets/icons/linux/hicolor/256x256/apps/xgview.png"
    ))
    .expect("window icon: assets/icons/linux/hicolor/256x256/apps/xgview.png is not a valid PNG")
}

/// Starts the viewer on the desktop targets (Windows / Linux / macOS).
pub fn run(options: RunOptions) -> anyhow::Result<()> {
    // Before anything asks what this session can do or creates a window: the
    // viewer's choice of XWayland on a Wayland desktop. Only the two Wayland
    // variables are touched, and only when an X server answers; a session
    // without one keeps the native backend.
    xwayland::apply_choice(options.config.use_xwayland);
    let runtime = build_runtime()?;
    let handle = runtime.handle().clone();
    let config_path = options.config_path();

    // One window per configuration, when the configuration asks for it: a second
    // launch finds the first, asks it to come forward, and ends here - before a
    // window of its own exists. Android takes no lock: the activity is
    // `singleTask`, so a second launch never becomes a second process. See
    // `instance`.
    #[cfg(not(target_os = "android"))]
    if options.config.single_instance {
        match instance::claim(&config_path) {
            instance::Claim::First => {}
            instance::Claim::Running => {
                tracing::info!(target: "xgview", "another instance is up; asked it to come forward");
                return Ok(());
            }
            instance::Claim::Unusable(reason) => {
                tracing::warn!(target: "xgview", %reason, "cannot take the single-instance lock; starting anyway");
            }
        }
    }

    // Where the window opens: the command-line size for this run, else the
    // remembered geometry when the configuration asks to remember it, else the
    // configured fixed size. A full-screen start has no size on the builder;
    // the geometry is used when full screen is first left.
    #[cfg(not(target_os = "android"))]
    let start = if options.fullscreen { None } else { Some(start_geometry(&options)) };
    #[cfg(target_os = "android")]
    let start: Option<StartGeometry> = None;

    let result = eframe::run_native(
        monitor_core::APP_DISPLAY_NAME,
        native_options(options.fullscreen, start),
        Box::new(move |cc| {
            Ok(Box::new(XgViewApp::new(
                &cc.egui_ctx,
                cc.wgpu_render_state
                    .as_ref()
                    .expect("eframe is built with the wgpu backend"),
                options,
                config_path,
                handle,
            )) as Box<dyn eframe::App>)
        }),
    )
    .map_err(|err| {
        if draws_nowhere(&err) {
            anyhow::Error::new(CannotDraw(err.to_string()))
        } else {
            anyhow::anyhow!("cannot start the viewer: {err}")
        }
    });

    // Backstop for the paths that do return (a failure to start, and
    // `run_and_return` builds). The ordinary desktop close does *not* get here:
    // with the default `run_and_return = false`, eframe calls
    // `std::process::exit(0)` from its event loop. That is why the close path
    // lets the devices go from `XgViewApp::pump_background`, and why the parked
    // streams carry a `QuietDrop` guard. See `audio::shutdown`.
    #[cfg(not(target_os = "android"))]
    audio::shutdown();
    #[cfg(not(target_os = "android"))]
    mic::shutdown();

    result
}

/// The viewer has no renderer to be had on this machine.
///
/// Carried out of [`run`] as a type of its own so that the process can say so in
/// its exit code, where a supervisor reads it and stops asking: this machine will
/// not answer any other way. A failure that is *not* one of these - a desktop
/// that is not up yet, say - is worth starting again for, and in a kiosk that is
/// the ordinary case. See `monitor_core::supervise`.
#[derive(Debug)]
pub struct CannotDraw(String);

impl std::fmt::Display for CannotDraw {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot start the viewer: {}", self.0)
    }
}

impl std::error::Error for CannotDraw {}

/// Whether an eframe failure is one this machine will never serve, as against a
/// desktop that is not there yet.
#[cfg(not(target_os = "android"))]
fn draws_nowhere(err: &eframe::Error) -> bool {
    match err {
        // The window system. A session that has not come up yet - the start-on-
        // boot entry runs long before a display is ready - and the next launch
        // may well find it.
        eframe::Error::Winit(_) | eframe::Error::WinitEventLoop(_) => false,
        // Building the app, which is before any renderer is asked for.
        eframe::Error::AppCreation(_) => false,
        // The renderer itself: no adapter, no context, no config for one, or a
        // driver missing what the GL backend asks for. Nothing here is a matter
        // of waiting.
        eframe::Error::Glutin(_)
        | eframe::Error::NoGlutinConfigs(..)
        | eframe::Error::OpenGL(_)
        | eframe::Error::Wgpu(_) => true,
    }
}

/// The same question where there is nothing to ask it of: Android builds eframe
/// without the renderer features, so most of the variants above do not exist
/// there - and nothing here would read the answer anyway, the android entry point
/// being `run_android` with the activity's own restarts behind it.
#[cfg(target_os = "android")]
fn draws_nowhere(_err: &eframe::Error) -> bool {
    false
}

#[cfg(target_os = "android")]
#[link(name = "log")]
extern "C" {
    fn __android_log_print(
        priority: std::ffi::c_int,
        tag: *const std::ffi::c_char,
        format: *const std::ffi::c_char,
        ...
    ) -> std::ffi::c_int;
}

/// Sends the viewer's own `tracing` output to logcat.
///
/// Rust's logging goes to stdout, which a `NativeActivity` throws away, so
/// without this every line the viewer emits on Android - the codec diagnostics,
/// the session windows, the errors - is lost. `adb logcat -s xgview` reads it
/// instead, and nothing else is needed to debug a start that goes wrong.
#[cfg(target_os = "android")]
fn init_android_logging() {
    use std::ffi::CString;
    use std::io::Write;

    // `ANDROID_LOG_DEBUG`
    const ANDROID_LOG_DEBUG: std::ffi::c_int = 3;

    struct Logcat;

    impl Write for Logcat {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            for line in buf.split(|byte| *byte == b'\n') {
                if line.is_empty() {
                    continue;
                }
                let Ok(text) = CString::new(line) else {
                    continue;
                };
                // Safety: a NUL terminated format string with no conversions,
                // fed one `char *` for its single `%s`.
                unsafe {
                    __android_log_print(
                        ANDROID_LOG_DEBUG,
                        c"xgview".as_ptr(),
                        c"%s".as_ptr(),
                        text.as_ptr(),
                    );
                }
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logcat {
        type Writer = Logcat;

        fn make_writer(&'a self) -> Self::Writer {
            Logcat
        }
    }

    // An already installed subscriber is left alone: failing to install only
    // means the process was started twice, which is not worth an error.
    let _ = tracing_subscriber::fmt()
        .with_writer(Logcat)
        .with_max_level(tracing::Level::DEBUG)
        .with_target(true)
        .try_init();
}

/// Whether a codec session is really rendering a picture into the activity's
/// surface, under this window.
///
/// Not whether the window exists: it is there on a grid too, and a decoder that
/// refused it, or a stream too narrow to be offered it, still hands its pictures
/// back as frames. The wall asks `XgViewApp::picture_on_layer` before leaving an
/// area unpainted, and `android_surface` shows the picture's view by the same
/// answer. See `SurfaceActivity` and `android_surface`.
pub fn picture_on_its_own_surface() -> bool {
    #[cfg(target_os = "android")]
    {
        monitor_codec::amediacodec::surface_presenting()
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// The message a panic payload carries, or a stand-in when it carries none.
#[cfg(target_os = "android")]
pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic without a message".to_string())
}

/// Sends a Rust panic to logcat.
///
/// A panic that leaves `android_main` cannot unwind - it is an `extern "C"`
/// entry point, and Rust aborts at such a boundary rather than unwinding out of
/// it - so the process dies with a `SIGABRT` and nothing in the log but a
/// backtrace ending inside the library. The hook is what turns that into the
/// message and the source location.
///
/// The hook itself neither aborts nor exits: it logs and lets the panic carry
/// on unwinding, which is what leaves the `catch_unwind` in [`run_android`] a
/// chance to intercept it.
#[cfg(target_os = "android")]
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|panic| {
        let message = panic_message(panic.payload());
        let location = panic
            .location()
            .map(|at| format!("{}:{}:{}", at.file(), at.line(), at.column()))
            .unwrap_or_else(|| "unknown location".to_string());
        tracing::error!(target: "xgview", %message, %location, "panicked");
    }));
}

/// Whether the renderer - and with it the pipeline whose creation the old
/// Vulkan drivers fail - has come up in this process.
///
/// Set at the top of the app-creator closure, which eframe calls after
/// `Painter::set_window` has built that pipeline and before the first frame. It
/// is what separates a launch that could not draw - where the GL fallback is the
/// answer - from a panic hours into a run, where the backend has plainly worked
/// and the markers must be left alone. Without it, one panic on the main thread
/// at any time would write the attempt marker and leave a healthy device on GL
/// for good.
#[cfg(target_os = "android")]
static RENDERER_CAME_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Leaves the process at once, without unwinding, flushing or `atexit`.
///
/// `std::process::exit` is the wrong tool on the way out of a process whose
/// graphics driver has already failed: it runs the libc exit path, and a thread
/// still inside a driver call can block there or crash a second time. `_exit` is
/// the syscall itself.
#[cfg(target_os = "android")]
pub(crate) fn exit_now() -> ! {
    extern "C" {
        fn _exit(status: std::ffi::c_int) -> !;
    }
    // Safety: `_exit` takes a plain int and does not return.
    unsafe { _exit(0) }
}

/// Whether a viewer has already been started in this process.
///
/// A process gets one event loop: winit builds it per process and refuses a
/// second - `EventLoop can't be recreated` - so a second `android_main` in the
/// same process has nothing to hand a window. It is not a rare shape: the
/// activity is destroyed and created again in a process the system has kept,
/// and the boot retry is the case that was measured, since its alarm relaunches
/// into whatever process is still cached rather than into a new one.
///
/// What that used to leave behind was worse than a failure to start: the
/// activity was created, the native side gave up, and the window neither drew
/// nor closed. Nothing short of killing the process could recover it - not even
/// `am start` from the shell, which found the same dead process each time.
#[cfg(target_os = "android")]
static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Starts the viewer from the Android `android_main` entry point.
#[cfg(target_os = "android")]
pub fn run_android(app: android_activity::AndroidApp) -> anyhow::Result<()> {
    init_android_logging();
    install_panic_hook();
    // `android-activity` installed the process-wide Android context before this
    // ran, and it can only be installed once: the `SurfaceView` front end may
    // still be started in this process, and its own install would abort it.
    android::native_activity_installed_context();

    // Checked before anything is built, because what is missing is the event
    // loop itself and every step below would be wasted work on a process that
    // can no longer draw. The launch is handed to a fresh process - the alarm
    // `restartSoon` sets is held by the system, so it survives this one - and
    // this process exits either way: one that has spent its event loop cannot
    // serve a viewer however often it is asked, and leaving it alive is what
    // made the failure permanent.
    if STARTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::error!(
            target: "xgview",
            "the viewer has already been started in this process; it cannot be started again"
        );
        if !android::restart_soon() {
            tracing::warn!(
                target: "xgview",
                "no restart was scheduled; the next launch gets a process of its own"
            );
        }
        exit_now();
    }

    let runtime = build_runtime()?;
    let handle = runtime.handle().clone();

    // Application private storage is the only writable location guaranteed to
    // exist on every Android version. Handed to the configuration rather than
    // put in the environment: `std::env::set_var` is not something the standard
    // library promises is safe once a process has threads, and the runtime
    // started just above has some.
    if let Some(dir) = app.internal_data_path() {
        monitor_core::config::set_config_home(dir);
    }
    // The same folder on the shared volume, kept for the file window an import
    // opens: it is the one place a transfer can put a configuration and the app
    // can still read it back, and it names the volume the public Download folder
    // is derived from.
    if let Some(dir) = app.external_data_path() {
        crate::android::set_external_files(dir.clone());
        // A decoder that cannot make sense of the geometry it is given writes
        // one picture out here; see `monitor_codec::dump`.
        monitor_codec::dump::set_dir(dir);
    }
    // The activity copies the language packs out of the APK assets before it
    // starts the native thread, so the catalogue built here discovers them
    // alongside the embedded English fallback. Both front ends call the same
    // `SurfaceActivity.copyLanguagePacks`; on the NativeActivity path it has
    // to run before `super.onCreate`, which is where that thread starts.
    // A pack dropped into the app's external data directory is found too,
    // which is the one place on Android a file transfer can put one.
    let extra_lang_dir = app.external_data_path().map(|dir| dir.join("langs"));
    let config_path = AppConfig::default_path();
    let config = AppConfig::load_or_default(&config_path);
    // Full screen unless the viewer asked for the wall's own bars to stay up
    // the last time; see `AppConfig::android_pin_bars`. The window is the
    // activity's and stays full screen either way, so this decides only whether
    // the wall's bars may hide when idle.
    let fullscreen = !config.android_pin_bars;
    let options = RunOptions {
        config,
        config_path: Some(config_path.clone()),
        fullscreen,
        // Placeholder: on Android the launch intent - not this flag - says
        // whether the boot receiver started us, so `App::new` asks the activity.
        from_autostart: false,
        // Android supervises itself through the activity, not through this
        // binary, so the viewer is never a supervisor's child here.
        supervised: false,
        extra_lang_dir,
        window_size: None,
    };

    // Pick the backend before the event loop - and with it the renderer - is
    // built, because neither can be replaced afterwards. Three markers say what
    // to pick, and [`backend::decide`] is the whole of what they mean:
    //
    // * the gate marker, which `MainActivity` writes before the native thread is
    //   even started when the device's Vulkan driver is older than 1.1 - the
    //   family whose drivers lose the device while the first pipeline is built;
    //   see [`vulkan_gate_marker`].
    // * the attempt marker, written just below before Vulkan is tried and left
    //   behind by a launch that did not reach the renderer; see
    //   [`vulkan_attempt_marker`].
    // * a `force-vulkan` file, which overrides the gate so the fallback can be
    //   exercised on the very device the gate keeps off Vulkan; see
    //   [`force_vulkan_requested`].
    //
    // The table the three make lives in `backend` with the tests that read every
    // cell of it, because the shapes that were wrong here were cells rather than
    // devices, and only a device could run the code when it was inline.
    let marker = vulkan_attempt_marker();
    let decision = backend::decide(
        marker.as_deref().is_some_and(|path| path.exists()),
        vulkan_gate_marker()
            .as_deref()
            .is_some_and(|path| path.exists()),
        force_vulkan_requested(&app),
    );
    let tries_vulkan = decision.backend.tries_vulkan();

    // The gate is a reason of its own, and one that does not go away, so an
    // attempt marker sitting under it says nothing true: the launch before this
    // one did not fail on Vulkan, it never tried. Dropping the marker keeps the
    // log honest and leaves a forced run repeatable - the next launch without
    // `force-vulkan` clears it and returns to the gate.
    if decision.clear_attempt_marker {
        if let Some(path) = &marker {
            let _ = std::fs::remove_file(path);
            tracing::info!(
                target: "xgview",
                "the version gate supersedes the previous attempt; its marker is cleared"
            );
        }
    }
    if decision.forced_past_gate {
        tracing::warn!(
            target: "xgview",
            "force-vulkan is present; trying Vulkan although this device has no Vulkan 1.1"
        );
    }

    match decision.backend {
        backend::Backend::Gl(reason) => {
            match reason {
                backend::GlReason::Gate => tracing::warn!(
                    target: "xgview",
                    "this device has no Vulkan 1.1; using the GL backend"
                ),
                backend::GlReason::PreviousAttempt => tracing::warn!(
                    target: "xgview",
                    "the previous launch did not reach its first frame; using the GL backend"
                ),
            }
        }
        backend::Backend::Vulkan => {
            if let Some(path) = &marker {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(path, b"");
                tracing::info!(
                    target: "xgview",
                    "marked this launch as a Vulkan attempt; the mark is cleared once the renderer is up"
                );
            }
        }
    }

    // Android's window is the activity's, and full screen there is the activity
    // being full screen: it is never created hidden, so the "show it again after
    // the full-screen command" half of `HIDE_UNTIL_FULLSCREEN` never applies.
    let mut native = native_options(false, None);
    // The GL backend is asked for in the wgpu setup rather than through the
    // `WGPU_BACKEND` variable: setting that means `std::env::set_var`, which the
    // standard library does not promise is safe once the process has threads -
    // and this one started its runtime, and android-activity its own, well
    // before here. Only `backends` is overridden, so the rest of egui-wgpu's
    // default descriptor stands: the instance flags, and `BackendOptions::
    // from_env_or_default` with the `WGPU_GLES_MINOR_VERSION` knob it carries.
    if !tries_vulkan {
        let mut setup = egui_wgpu::WgpuSetupCreateNew::default();
        setup.instance_descriptor.backends = wgpu::Backends::GL;
        native.wgpu_options.wgpu_setup = egui_wgpu::WgpuSetup::CreateNew(setup);
    }
    // Kept for the activity's own use: a turn handled in place leaves the
    // window's buffer geometry at the old size on Android 8.x, and the geometry
    // has to move before winit reads a size. See `android::set_window_geometry`.
    android::set_native_app(app.clone());
    native.android_app = Some(app);

    // The renderer is built inside this call, and on the drivers this whole
    // dance exists for the device is lost while the first pipeline is made:
    // wgpu's uncaptured error handler panics. Left alone the panic runs to the
    // `extern "C" android_main` entry point, which cannot unwind - Rust aborts
    // there and the process dies with a `SIGABRT` whose only readable trace is
    // the hook's line. Catching it here keeps the payload, records the marker
    // and hands the launch to a fresh process, which comes up on the GL
    // backend; see [`restart_soon`].
    //
    // This is the fallback, not the main path: the gate above is meant to keep
    // a known-old driver off Vulkan in the first place.
    let marker_for_run = marker.clone();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        eframe::run_native(
            monitor_core::APP_DISPLAY_NAME,
            native,
            Box::new(move |cc| {
                // eframe calls this after `Painter::set_window` has built the
                // render pipeline - the very `create_render_pipeline` the
                // drivers above fail - and before the first frame, so from here
                // on a panic is a run-time one rather than a launch that could
                // not draw; see the `match` below.
                RENDERER_CAME_UP.store(true, std::sync::atomic::Ordering::Relaxed);
                // Reaching this point also means an attempt that got here did
                // not fail and may clear its marker. A GL launch never had one:
                // the marker belongs to a Vulkan attempt and is what stops the
                // next launch from trying Vulkan all over again.
                if tries_vulkan {
                    if let Some(path) = &marker_for_run {
                        let _ = std::fs::remove_file(path);
                        tracing::info!(
                            target: "xgview",
                            "the renderer came up on Vulkan; its attempt marker is cleared"
                        );
                    }
                }
                Ok(Box::new(XgViewApp::new(
                &cc.egui_ctx,
                cc.wgpu_render_state
                    .as_ref()
                    .expect("eframe is built with the wgpu backend"),
                options,
                config_path,
                handle,
            ))
                    as Box<dyn eframe::App>)
            }),
        )
    }));

    match outcome {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => {
            // A start that failed leaves the attempt marker where it was, which
            // is right for a failed Vulkan attempt: the next launch falls back
            // to GL. It is wrong for a failed *GL* attempt, because the marker
            // is what chose GL - see `backend::failed_start_clears_marker`,
            // which is where that rule and its measurements live.
            if backend::failed_start_clears_marker(decision.backend) {
                if let Some(path) = marker.as_deref().filter(|path| path.exists()) {
                    let _ = std::fs::remove_file(path);
                    tracing::warn!(
                        target: "xgview",
                        "the GL fallback could not start either; the next launch tries Vulkan again"
                    );
                }
            }
            Err(anyhow::anyhow!("cannot start the viewer: {err}"))
        }
        Err(payload) => {
            let message = panic_message(payload.as_ref());
            // The catch covers the whole life of the process, so how far the
            // launch got decides what is left to do - a table in `backend`,
            // because the choice is the same one the markers above feed.
            match backend::panic_action(
                RENDERER_CAME_UP.load(std::sync::atomic::Ordering::Relaxed),
                !tries_vulkan,
            ) {
                backend::PanicAction::Restart => {
                    // The wall was up, so the backend is not what broke.
                    // Restart the process and leave the markers alone: writing
                    // them here is exactly what would pin a healthy device to
                    // GL for good.
                    tracing::error!(
                        target: "xgview",
                        %message,
                        "the renderer panicked while running; restarting the viewer"
                    );
                }
                backend::PanicAction::GiveUp => {
                    // GL is the fallback, so there is nothing left to come back
                    // on and a restart would only replay it - a device whose
                    // driver can do neither backend (§12's PowerVR, whose GLES
                    // 3.1 has no `GL_KHR_debug`) would loop forever. Leave it
                    // down and report the panic as the error it is.
                    tracing::error!(
                        target: "xgview",
                        %message,
                        "the renderer panicked before it came up, on the GL backend; there is nothing left to fall back to"
                    );
                    return Err(anyhow::anyhow!("the renderer panicked: {message}"));
                }
                backend::PanicAction::MarkAndRestart => {
                    tracing::error!(
                        target: "xgview",
                        %message,
                        "the renderer panicked before it came up; the next launch uses the GL backend"
                    );
                    // Belt to the marker's braces: it was written before Vulkan
                    // was tried, but a launch forced past that marker still has
                    // to leave one behind.
                    if let Some(path) = &marker {
                        if let Some(dir) = path.parent() {
                            let _ = std::fs::create_dir_all(dir);
                        }
                        let _ = std::fs::write(path, b"");
                    }
                }
            }
            // The two cases that have a backend to come back on ask for a fresh
            // process. The activity declines when its own accounting says the
            // app is in a crash loop, in which case this one is left down too.
            if android::restart_soon() {
                exit_now();
            }
            Err(anyhow::anyhow!("the renderer panicked: {message}"))
        }
    }
}

/// The file whose presence says the Vulkan backend aborted a launch before it
/// could draw, so the next one should use the GL backend instead.
///
/// Some old Android Vulkan drivers - Adreno on Android 8.x, Vulkan 1.0 -
/// enumerate an adapter and hand out a device, then lose that device while the
/// first pipeline is built, which aborts the process before anything is drawn.
/// Nothing can be asked about that in advance, so the attempt is the test: the
/// marker is written before Vulkan is used and survives such an abort, and the
/// next launch reads it and falls back to GL, which those drivers serve. A
/// machine with a working Vulkan never notices it, because the launch that
/// draws clears it again.
///
/// It sits beside the configuration and is only ever a marker; its contents are
/// not read.
#[cfg(target_os = "android")]
pub(crate) fn vulkan_attempt_marker() -> Option<PathBuf> {
    AppConfig::default_path().parent().map(|dir| dir.join("wgpu-no-vulkan"))
}

/// The file whose presence says the device's Vulkan driver is older than 1.1,
/// so Vulkan should not be tried at all.
///
/// The attempt marker below is the only way to find *some* old drivers out, and
/// it costs a launch: the first one aborts. The version, unlike the behaviour,
/// can be asked about in advance - `PackageManager` reports what the device
/// declares - so the launch that would abort is skipped altogether. That is a
/// Java question, and `MainActivity.onCreate` answers it before the native
/// thread is started, writing this marker when the answer is "no Vulkan 1.1"
/// and deleting a stale one when it is not. See `MainActivity.applyVulkanGate`.
///
/// It sits beside the configuration and is only ever a marker; its contents are
/// not read.
#[cfg(target_os = "android")]
pub(crate) fn vulkan_gate_marker() -> Option<PathBuf> {
    AppConfig::default_path()
        .parent()
        .map(|dir| dir.join("wgpu-vulkan-unsupported"))
}

/// Whether Vulkan is to be tried even where the *version gate* says not to.
///
/// The switch is a `force-vulkan` file in the application's external data
/// directory - the one place on Android a file transfer can put one - so the
/// `catch_unwind` fallback can still be exercised on the very device the gate
/// keeps off Vulkan (`adb push` an empty file there, or `adb shell touch
/// /sdcard/Android/data/com.xhbl.xgview/files/force-vulkan`). It exists for
/// nothing else, and a launch that finds it says so in the log.
///
/// The attempt marker is not overridden, only the gate: see the note on
/// `use_gl` in [`run_android`]. Deleting the attempt marker alongside this file
/// is what makes the fallback run again.
#[cfg(target_os = "android")]
fn force_vulkan_requested(app: &android_activity::AndroidApp) -> bool {
    app.external_data_path()
        .is_some_and(|dir| force_vulkan_in(&dir))
}

/// The switch itself, asked of a directory: `force-vulkan` beside the
/// configuration's shared volume.
///
/// Shared with the surfaces front end (`android_surface`), which has no
/// `AndroidApp` to ask and is handed the same directory by the activity. See
/// [`force_vulkan_requested`].
#[cfg(target_os = "android")]
pub(crate) fn force_vulkan_in(dir: &std::path::Path) -> bool {
    dir.join("force-vulkan").exists()
}

