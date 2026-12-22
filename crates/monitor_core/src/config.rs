use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::layout::{self, CustomGrid, GridLayout};
use crate::model::{new_id, CameraSource, ConnectionMode, CombinedInfo, Osd, OsdItem};
use crate::{APP_NAME, CONFIG_FILE_NAME};

/// Version of the configuration schema written to disk.
pub const CONFIG_VERSION: u32 = 1;

/// Interface zoom limits, shared by the settings slider, the stored value and
/// the clamp applied to egui's Ctrl/+/-/0 shortcuts. One definition keeps the
/// three from drifting apart: egui's own range is wider (20-500%), so a
/// shortcut is brought back here before it can disagree with the slider.
pub const UI_ZOOM_MIN: f32 = 0.5;
pub const UI_ZOOM_MAX: f32 = 2.0;

/// The main window's geometry: the fixed size it opens at when nothing is
/// remembered, the smallest size the placement rules accept, and the largest a
/// `--size` value may ask for. Shared by the placement rules, the window
/// builder and the command line so the three cannot drift apart.
pub const WINDOW_SIZE_DEFAULT: (f32, f32) = (1280.0, 720.0);
pub const WINDOW_SIZE_MIN: (f32, f32) = (560.0, 360.0);
pub const WINDOW_SIZE_MAX: (f32, f32) = (7680.0, 4320.0);

/// Exponential backoff parameters used when a stream has to be reconnected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReconnectPolicy {
    /// Delay before the first retry.
    pub initial_delay_ms: u64,
    /// Delay before the first retry when no picture has ever been produced.
    /// A slow link needs longer than the running backoff before it is asked to
    /// reconnect, because the handshake itself is what is slow.
    pub first_frame_delay_ms: u64,
    /// Upper bound of the delay.
    pub max_delay_ms: u64,
    /// Growth factor applied on every attempt.
    pub multiplier: f64,
    /// Randomisation ratio applied to the delay (0.0 … 1.0).
    pub jitter: f64,
    /// Per channel offset added to the delay so that simultaneous failures do
    /// not all reconnect at once. Only applied to the first two attempts,
    /// where the clustering is worst; later attempts are spread by the
    /// exponential growth already.
    pub spread_ms: u64,
    /// Maximum number of attempts, `0` meaning "retry forever".
    pub max_attempts: u32,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_delay_ms: 1_000,
            first_frame_delay_ms: 5_000,
            max_delay_ms: 30_000,
            multiplier: 1.8,
            jitter: 0.2,
            spread_ms: 100,
            max_attempts: 0,
        }
    }
}

impl ReconnectPolicy {
    /// Delay to wait before the given attempt (1 based). `first_frame` selects
    /// the longer initial delay used when no picture has ever been produced,
    /// and `index` adds a per channel offset so simultaneous failures do not
    /// all reconnect at once.
    pub fn delay_for(&self, attempt: u32, first_frame: bool, index: u32) -> Duration {
        let base = if first_frame {
            self.first_frame_delay_ms
        } else {
            self.initial_delay_ms
        };
        let exponent = attempt.max(1).saturating_sub(1).min(16) as i32;
        let raw = base as f64 * self.multiplier.powi(exponent);
        let capped = raw.min(self.max_delay_ms.max(base) as f64);
        let jitter = self.jitter.clamp(0.0, 1.0);
        let factor = if jitter > 0.0 {
            1.0 - jitter + 2.0 * jitter * pseudo_random()
        } else {
            1.0
        };
        let offset = if attempt <= 2 {
            (index as u64).saturating_mul(self.spread_ms)
        } else {
            0
        };
        Duration::from_millis((capped * factor).max(1.0) as u64 + offset)
    }

    /// `false` when the retry budget is exhausted.
    pub fn should_retry(&self, attempt: u32) -> bool {
        self.max_attempts == 0 || attempt <= self.max_attempts
    }
}

/// Cheap deterministic-enough randomness used for the backoff jitter.
fn pseudo_random() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos() as u64 + duration.as_secs())
        .unwrap_or(0);
    let mixed = nanos.wrapping_mul(6_364_136_223_846_793_005).rotate_left(17);
    (mixed >> 11) as f64 / (1u64 << 53) as f64
}

/// Camera discovery settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscoveryConfig {
    /// Send a WS-Discovery probe to the multicast group 239.255.255.250:3702.
    pub broadcast: bool,
    /// Probe every address of [`DiscoveryConfig::ip_ranges`] with a unicast
    /// WS-Discovery probe (needed across VLANs / subnets).
    pub subnet_scan: bool,
    /// IP ranges, e.g. `192.168.1.1-254` or `10.0.0.0/24`.
    pub ip_ranges: Vec<String>,
    /// Fall back to a TCP port scan for devices that never answer WS-Discovery.
    pub tcp_probe: bool,
    /// TCP ports probed by the fallback scan.
    pub tcp_ports: Vec<u16>,
    /// Time to wait for unicast answers.
    pub probe_timeout_ms: u64,
    /// Maximum number of concurrent probes / connection attempts.
    pub concurrency: usize,
    /// Credentials used for the ONVIF GetProfiles / GetStreamUri calls.
    pub onvif_username: Option<String>,
    pub onvif_password: Option<String>,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            broadcast: true,
            subnet_scan: false,
            ip_ranges: Vec::new(),
            tcp_probe: true,
            tcp_ports: vec![554, 80, 8000],
            probe_timeout_ms: 1_500,
            concurrency: 64,
            onvif_username: Some("admin".to_string()),
            onvif_password: None,
        }
    }
}

/// Synology Surveillance Station connection settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SynologyConfig {
    /// NAS host name or IP address.
    pub host: String,
    pub port: u16,
    pub https: bool,
    pub username: String,
    pub password: String,
    /// DSM account used for Surveillance Station when different from `username`.
    pub account: Option<String>,
}

impl Default for SynologyConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 5000,
            https: false,
            username: String::new(),
            password: String::new(),
            account: None,
        }
    }
}

impl SynologyConfig {
    pub fn base_url(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        format!("{scheme}://{}:{}", self.host, self.port)
    }

    pub fn is_configured(&self) -> bool {
        !self.host.trim().is_empty() && !self.username.trim().is_empty()
    }
}

/// Which protocol a server import prefers for the cameras it brings in.
///
/// A Frigate or go2rtc import captures both the RTSP restream and the MSE
/// (WebSocket) address of every camera, so this only chooses what the imported
/// cameras start out preferring. It may be overridden per camera afterwards.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamProtocol {
    /// Capture both, prefer RTSP, fall back to MSE. The default.
    #[default]
    Auto,
    /// RTSP only.
    Rtsp,
    /// MSE (go2rtc WebSocket) only.
    Mse,
}

impl StreamProtocol {
    /// The connection mode an imported camera starts on.
    pub fn connection_mode(self) -> ConnectionMode {
        match self {
            StreamProtocol::Auto => ConnectionMode::Auto,
            StreamProtocol::Rtsp => ConnectionMode::Rtsp,
            StreamProtocol::Mse => ConnectionMode::Mse,
        }
    }
}

/// Frigate NVR connection settings.
///
/// Read through Frigate's own API alone: the built-in go2rtc's management port
/// is normally not published, so a standalone go2rtc is a separate thing - see
/// [`Go2rtcConfig`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FrigateConfig {
    /// Frigate host name or IP address.
    pub host: String,
    /// 8971 is the authenticated UI / API port; 5000 is the unauthenticated
    /// internal one.
    pub port: u16,
    pub https: bool,
    /// Login used for `POST /api/login`. Left empty, the unauthenticated
    /// internal port is used instead, which needs no login.
    pub username: String,
    pub password: String,
    /// Credentials for the `:8554` restream. Left empty, they are read from
    /// `go2rtc.rtsp` in the configuration Frigate serves.
    pub rtsp_username: String,
    pub rtsp_password: String,
    /// The restream port. Left unset, it is read from Frigate's own
    /// configuration - the port a go2rtc input path names, or
    /// `go2rtc.rtsp.listen` - and only then falls back to 8554.
    pub rtsp_port: Option<u16>,
    /// Which protocol the imported cameras start out preferring. Both addresses
    /// are always captured; this only picks what is tried first. See
    /// [`StreamProtocol`].
    #[serde(default)]
    pub protocol: StreamProtocol,
}

/// The port Frigate answers on when an address does not name one: the
/// authenticated UI port over TLS, the internal one without.
fn default_frigate_port(https: bool) -> u16 {
    if https { 8971 } else { 5000 }
}

impl Default for FrigateConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 8971,
            https: true,
            username: String::new(),
            password: String::new(),
            rtsp_username: String::new(),
            rtsp_password: String::new(),
            rtsp_port: None,
            protocol: StreamProtocol::default(),
        }
    }
}

impl FrigateConfig {
    pub fn base_url(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        format!("{scheme}://{}:{}", self.host, self.port)
    }

    /// The configuration a camera's own address describes.
    ///
    /// A camera that came from an import carries where its recordings answer -
    /// scheme, host and port - and its own login. A client for it can be built
    /// from those alone, which matters because the import's configuration is
    /// not the same thing: it may have been edited, or the camera may belong to
    /// a server this machine no longer has in its list.
    pub fn at(base_url: &str, username: &str, password: &str) -> Self {
        let (scheme, rest) = base_url.split_once("://").unwrap_or(("http", base_url));
        let https = scheme.eq_ignore_ascii_case("https");
        let authority = rest.split('/').next().unwrap_or(rest);
        // A bracketed address ends at its closing bracket: what follows that is
        // a port, and a bracket with nothing after it is the whole host.
        let fallback = default_frigate_port(https);
        let (host, port) = if authority.ends_with(']') {
            (authority.to_string(), fallback)
        } else {
            match authority.rsplit_once(':') {
                Some((host, port)) => (host.to_string(), port.parse().unwrap_or(fallback)),
                None => (authority.to_string(), fallback),
            }
        };
        Self {
            host,
            port,
            https,
            username: username.to_string(),
            password: password.to_string(),
            ..Self::default()
        }
    }

    /// A host is all Frigate needs: with no login, the unauthenticated internal
    /// API port is used.
    pub fn is_configured(&self) -> bool {
        !self.host.trim().is_empty()
    }

    /// Whether a login has to be performed before the API can be read.
    pub fn needs_login(&self) -> bool {
        !self.username.trim().is_empty()
    }
}

/// Standalone go2rtc connection settings.
///
/// go2rtc has two accounts that are not the same one: the HTTP API's (`api:`
/// in `go2rtc.yaml`, HTTP Basic) and the `:8554` RTSP restream's (`rtsp:`). Its
/// `/api` hides the latter, but `/api/config` serves the configuration file, so
/// the restream account can be read from there when one is left empty here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Go2rtcConfig {
    pub host: String,
    /// The HTTP API port (go2rtc's default is 1984).
    pub port: u16,
    pub https: bool,
    /// Credentials for the API, when go2rtc's `api:` section sets them.
    pub api_username: String,
    pub api_password: String,
    /// Credentials for the `:8554` restream, when go2rtc's `rtsp:` section sets
    /// them. Left empty, they are read from `/api/config`.
    pub rtsp_username: String,
    pub rtsp_password: String,
    /// The restream port. Left unset, `rtsp.listen` is read from go2rtc's
    /// `/api`, and only then does it fall back to 8554.
    pub rtsp_port: Option<u16>,
    /// Which protocol the imported cameras start out preferring. Both addresses
    /// are always captured; this only picks what is tried first. See
    /// [`StreamProtocol`].
    #[serde(default)]
    pub protocol: StreamProtocol,
}

impl Default for Go2rtcConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 1984,
            https: false,
            api_username: String::new(),
            api_password: String::new(),
            rtsp_username: String::new(),
            rtsp_password: String::new(),
            rtsp_port: None,
            protocol: StreamProtocol::default(),
        }
    }
}

impl Go2rtcConfig {
    pub fn api_url(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        format!("{scheme}://{}:{}", self.host, self.port)
    }

    pub fn is_configured(&self) -> bool {
        !self.host.trim().is_empty()
    }
}

/// Minutes in a week: the span a blackout window is measured against.
pub const MINUTES_PER_WEEK: u32 = 7 * 24 * 60;

/// Every day of the week, bit 0 = Monday.
pub const EVERY_DAY: u8 = 0b0111_1111;

/// One period during which the wall blacks itself out.
///
/// The times are minutes from midnight, and an end that is **not after** its
/// start runs past midnight into the next day - 22:00 to 07:00 is the ordinary
/// case of a night and has to be expressible. An end equal to the start lasts a
/// full day from that start time, which is the only reading that leaves no
/// window unusable.
///
/// Blacking out is not a sleep. The process stays up and keeps its window on
/// screen showing nothing, so the display is never asked to power down and come
/// back; what stops is the work - every camera socket is closed, no decoder is
/// left running. See [`crate::blackout`] for the clock and the evaluation, and
/// [`crate::scheduler`] for what parks a channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BlackoutWindow {
    /// Whether the period is in force. An unchecked entry is kept rather than
    /// deleted, so one that is only unwanted for now can be turned back on.
    pub enabled: bool,
    /// Days the period starts on, bit 0 = Monday … bit 6 = Sunday.
    pub days: u8,
    /// Start, minutes from midnight.
    pub start: u16,
    /// End, minutes from midnight.
    pub end: u16,
}

impl Default for BlackoutWindow {
    /// Every day, 22:00 to 07:00: what "at night" means to most people, so a
    /// new entry is useful before it has been edited.
    fn default() -> Self {
        Self { enabled: true, days: EVERY_DAY, start: 22 * 60, end: 7 * 60 }
    }
}

impl BlackoutWindow {
    /// How long the period lasts, in minutes. Never zero: an end equal to the
    /// start lasts a full day from the start time.
    pub fn duration(&self) -> u32 {
        let start = self.start.min(24 * 60 - 1) as u32;
        let end = self.end.min(24 * 60 - 1) as u32;
        match end.cmp(&start) {
            std::cmp::Ordering::Greater => end - start,
            std::cmp::Ordering::Equal => 24 * 60,
            std::cmp::Ordering::Less => 24 * 60 - start + end,
        }
    }

    /// Whether `minute_of_week` (0 = Monday 00:00) falls inside the period.
    pub fn covers(&self, minute_of_week: u32) -> bool {
        self.minutes_left(minute_of_week).is_some()
    }

    /// Minutes from `minute_of_week` until the period ends, or `None` when it
    /// does not cover that moment.
    ///
    /// The same arithmetic as [`Self::covers`] used to repeat, kept in one place
    /// because the answer it gives is what says which of several periods a
    /// viewer is actually inside.
    fn minutes_left(&self, minute_of_week: u32) -> Option<u32> {
        if !self.enabled || self.days == 0 {
            return None;
        }
        let duration = self.duration();
        // The longest a period can be is a whole day, so at most one of its
        // windows is running at any moment; the largest is taken anyway, so
        // that a change to that limit cannot quietly shorten the answer.
        (0..7u32)
            .filter_map(|day| {
                if self.days & (1 << day) == 0 {
                    return None;
                }
                let start = day * 24 * 60 + self.start as u32;
                let elapsed = (minute_of_week + MINUTES_PER_WEEK - start) % MINUTES_PER_WEEK;
                (elapsed < duration).then(|| duration - elapsed)
            })
            .max()
    }
}

/// The periods during which the wall blacks itself out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Blackout {
    /// Whether the schedule is in force at all. The periods below are kept
    /// while this is off, so it is a switch rather than a way to delete them.
    pub enabled: bool,
    /// Minutes to wait after an interruption before blanking again. An
    /// interruption is any input at all, so this is what keeps the wall visible
    /// while somebody is using the machine. `0` means the interruption lasts
    /// the rest of the period.
    pub resume_after_minutes: u16,
    /// Whether a blank really powers the display off, where the machine can.
    ///
    /// A request, not a promise: the settings panel hides this on platforms
    /// that cannot turn a display off, and a refused command is reported at
    /// the switch. The field is kept on those platforms so a configuration
    /// written on a capable machine survives being moved to one that cannot.
    #[serde(default)]
    pub power_off_display: bool,
    pub entries: Vec<BlackoutWindow>,
}

impl Default for Blackout {
    /// Off, one minute, no periods.
    ///
    /// Off, because this switch is the one that stops the wall showing anything
    /// at all: a setting nobody has touched should not be able to blank a
    /// viewer's screen, and a configuration written before this existed keeps
    /// behaving the way it did. Adding a period is then a second, deliberate
    /// step - and the switch has to be turned on for either to matter.
    fn default() -> Self {
        Self { enabled: false, resume_after_minutes: 1, power_off_display: false, entries: Vec::new() }
    }
}

impl Blackout {
    /// Whether any period is in force at `minute_of_week`.
    pub fn covers(&self, minute_of_week: u32) -> bool {
        self.entries.iter().any(|entry| entry.covers(minute_of_week))
    }

    /// The period in force at `minute_of_week` that lasts longest.
    ///
    /// With several periods in force at once - they are a union, so any one of
    /// them is enough - what a viewer wants to know is when the last of them
    /// lets go, not which one happened to be written first. The wall stays black
    /// until that one ends.
    pub fn covering(&self, minute_of_week: u32) -> Option<&BlackoutWindow> {
        self.entries
            .iter()
            .filter_map(|entry| entry.minutes_left(minute_of_week).map(|left| (left, entry)))
            .max_by_key(|(left, _)| *left)
            .map(|(_, entry)| entry)
    }

    /// `true` when no period could ever come into force, so the caller can say
    /// so rather than leave the list looking like it does something.
    pub fn is_empty(&self) -> bool {
        !self.entries.iter().any(|entry| entry.enabled && entry.days != 0)
    }

    /// Whether the schedule is switched on.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
}

/// Which way the window stands. Persisted so the wall comes back the way it was
/// left, and used to pick between the landscape grid and the portrait one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Orientation {
    #[default]
    Landscape,
    Portrait,
}

impl Orientation {
    /// Whether the wall stands upright.
    pub fn is_portrait(self) -> bool {
        matches!(self, Orientation::Portrait)
    }
}

/// One camera group: the name it goes by, and how the wall is gridded while it
/// is the active one.
///
/// The groups are separate camera sets that are *not* deduplicated against one
/// another - the same camera may be an entry in more than one - and each keeps
/// its own layout and paging, so switching between a two-camera view and a
/// nine-camera one does not have to be re-arranged every time.
///
/// There is always at least one, and the first is the built-in one: it is never
/// removed, so there is always a group for a camera to be added to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    /// The viewer's own name for it. Empty is the default, drawn as "Group N".
    pub name: String,
    /// The grid this group is shown in, while the window is landscape.
    pub layout: GridLayout,
    /// The grid this group is shown in, while the window is portrait. Kept
    /// apart from `layout` so turning the device does not overwrite the grid
    /// chosen for the other orientation. One column, one to four rows.
    pub portrait_layout: GridLayout,
    /// The page the wall stands on in landscape. `portrait_page` is its
    /// upright counterpart: the two grids rarely hold the same number of
    /// channels, so a page the viewer reached in one orientation has no
    /// meaning in the other. Keeping one per side means turning the device
    /// cannot clamp away the place it was left, and turning it back finds it.
    pub page: usize,
    pub focus: Option<usize>,
    /// The page and focus the wall stands on in portrait. See [`Self::page`]
    /// and [`Self::focus`]. A group written before these existed inherits the
    /// landscape pair, which was the only view there was then; see
    /// [`AppConfig::adopt_portrait_view`].
    pub portrait_page: usize,
    pub portrait_focus: Option<usize>,
    /// The viewer's four custom grids, in the order the picker shows them.
    /// `None` is an empty slot, drawn as "+" and ready to be edited. Kept per
    /// group so two groups can keep different walls without colliding.
    #[serde(default)]
    pub custom_layouts: [Option<CustomGrid>; 4],
    /// One grid per page, once the viewer has given a page its own. `None` is a
    /// page nobody has given one and which draws the group's `layout`.
    ///
    /// Empty is what every configuration written before this existed says, and
    /// the key is only written while somebody has actually set a page apart, so
    /// a wall that never opens the advanced layout mode keeps its file
    /// byte-for-byte.
    ///
    /// `Option` rather than a bare grid: a page added by growing the list would
    /// otherwise have to be filled with whatever `layout` happened to be at
    /// that moment, freezing a grid the viewer never chose.
    ///
    /// **Landscape only.** The upright wall keeps its single
    /// `portrait_layout`; the two are never merged or derived from one another.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub page_layouts: Vec<Option<GridLayout>>,
    /// Camera ids in the one order the wall draws and the settings list
    /// shows. A tile swap and a list rearrangement both write here; there is
    /// no second, hidden order. Empty means file order, and is never written:
    /// a configuration nobody rearranged stays byte-for-byte what it was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
}

impl Group {
    /// The grid, page and cursor of one orientation. Every place that parks or
    /// loads a group's view goes through here, so a new direction can never
    /// read the other one's page by accident.
    pub fn view(&self, portrait: bool) -> (GridLayout, usize, Option<usize>) {
        if portrait {
            (self.portrait_layout, self.portrait_page, self.portrait_focus)
        } else {
            (self.layout, self.page, self.focus)
        }
    }

    /// Parks a grid, page and cursor into one orientation of the group.
    pub fn set_view(&mut self, portrait: bool, layout: GridLayout, page: usize, focus: Option<usize>) {
        if portrait {
            self.portrait_layout = layout;
            self.portrait_page = page;
            self.portrait_focus = focus;
        } else {
            self.layout = layout;
            self.page = page;
            self.focus = focus;
        }
    }
}

impl Default for Group {
    fn default() -> Self {
        Self {
            name: String::new(),
            layout: GridLayout::default(),
            portrait_layout: GridLayout::P3,
            page: 0,
            focus: None,
            portrait_page: 0,
            portrait_focus: None,
            custom_layouts: [None, None, None, None],
            page_layouts: Vec::new(),
            order: Vec::new(),
        }
    }
}

/// Which pages a layout button applies to while the advanced layout mode is on.
///
/// The mode lets each page keep its own grid, which raises a question every
/// layout press has to answer: this page only, or every page at once. The
/// answer lives in the settings rather than on the toolbar: the toolbar is
/// walked with a remote, and a remote has no second button to say "every page".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutScope {
    /// The page on screen keeps the grid; other pages keep theirs.
    #[default]
    ThisPage,
    /// Every page follows the group's grid for now. Grids saved per page are
    /// kept aside and come back when this page scope is chosen again.
    AllPages,
}

/// A ceiling on the per-page grids a hand-edited file can ask for. Pages are
/// derived from cameras and capacity, so nobody reaches this by using the
/// application; it is here so a document cannot make the configuration grow
/// without bound.
pub const MAX_PAGES: usize = 64;

/// The session modes an older configuration file may still carry.
///
/// The gate now has one number instead of three choices: a minutes-long idle
/// timeout, where zero means the verification lasts for the whole run. The old
/// file format is still read so an upgrade keeps what the viewer chose - and
/// so the old `remembered` choice, which let anyone at the machine in after a
/// restart, is deliberately not carried forward. It is never written back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum LegacySessionMode {
    Session,
    Timeout,
    Remembered,
}

/// A PIN as stored on disk: salt and hash, never the digits themselves.
///
/// The round count travels with the record so a PIN set by a build using a
/// higher default stays checkable when the default is later changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PinRecord {
    pub salt: String,
    pub hash: String,
    pub rounds: u32,
    /// How many digits the PIN had. A pad that submits as soon as enough
    /// digits are in needs to know how many is enough; a record written by an
    /// older build has zero and falls back to the minimum length.
    pub len: usize,
}

impl Default for PinRecord {
    fn default() -> Self {
        Self {
            salt: String::new(),
            hash: String::new(),
            rounds: crate::access::DEFAULT_ROUNDS,
            len: 0,
        }
    }
}

/// The PIN gate, as much of it as survives a restart.
///
/// `pin: None` is both the switch being off and the state of every machine
/// before this gate existed: `require_access` then returns immediately and
/// nothing in the viewer changes. The settings checkbox reads the same field,
/// so the switch and the PIN cannot disagree.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccessConfig {
    pub pin: Option<PinRecord>,
    /// Minutes of idle time before the gate relocks. Zero is the default and
    /// means the verification lasts for the whole run - the old `session`
    /// choice. A read of an older file folds its mode into this number.
    pub timeout_minutes: u32,
    /// Ask for the PIN before the wall is drawn at start-up. With this on the
    /// viewer meets only the verification keypad until the PIN checks out;
    /// after that the gate behaves exactly as it does during a run. A machine
    /// without a PIN never reads it, and an older file defaults to off.
    pub lock_at_startup: bool,
    /// Only read from a configuration written before the three modes were
    /// merged. Never written back: after `normalize` it is always `None`.
    #[serde(rename = "mode", skip_serializing)]
    legacy_mode: Option<LegacySessionMode>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn default_chrome_idle_secs() -> f32 {
    3.5
}

/// Full screen is the mode the old auto-hide already worked in, so it stays on
/// when an older configuration is read.
fn default_clean_view_fullscreen() -> bool {
    true
}

fn default_combined_info() -> CombinedInfo {
    [
        vec![OsdItem::Codec, OsdItem::Fps, OsdItem::Format],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    ]
}

/// Persisted application configuration (`xgvconfig.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub version: u32,
    /// The camera groups, and which of them the wall is showing.
    pub groups: Vec<Group>,
    pub active_group: usize,
    /// Mirror of the start-on-boot registration.
    pub autostart: bool,
    /// Open the window in full screen (TV / kiosk deployment).
    pub start_fullscreen: bool,
    /// Remember the main window's size and place while windowed as it was
    /// last closed, in `xgvconfig.windows.json`, and come back there on the
    /// next start. Off by default: the window opens at the fixed 1280x720 with
    /// the window manager's placement, as before.
    #[serde(default, skip_serializing_if = "is_false")]
    pub remember_window_geometry: bool,
    /// Linux on a Wayland desktop: start as an X11 client through XWayland so a
    /// window can be positioned and its place remembered - only an X11 window
    /// can be given a position there, a native Wayland one only keeps its size.
    /// Ignored where there is no Wayland session to leave or no XWayland to
    /// connect to; off by default, so the desktop's native backend stays the
    /// default. See `monitor_gui::xwayland`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub use_xwayland: bool,
    /// Disconnect the cameras while every window is minimized, and connect them
    /// again when one is restored. Off by default: a minimized viewer keeps its
    /// streams, as before. See `monitor_gui::minimized`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pause_when_minimized: bool,
    /// Keep the window above the others while it is full screen, so nothing the
    /// machine puts up - a panel, a notification, another window - covers the
    /// wall. A preference the desktop may ignore, and one only the platforms
    /// that can do it for us offer; see `monitor_gui::window`.
    pub always_on_top_fullscreen: bool,
    /// One window per configuration: a second launch of the same configuration
    /// asks the window already up to come forward and ends, rather than opening
    /// a second wall over the first. The lock follows the configuration file, so
    /// another `--config` is another wall. See `monitor_gui::instance`.
    pub single_instance: bool,
    /// Android: leave the navigation bar in place and keep its strip free of the
    /// wall, instead of hiding it and drawing under it. Ignored on the other
    /// platforms, which have no such bar.
    pub reserve_navigation_bar: bool,
    /// Which way the wall stands on Android, remembered across restarts. Ignored
    /// on a device that cannot stand upright (a television), and on the other
    /// platforms, which have no orientation to ask for.
    pub android_orientation: Orientation,
    /// Android: keep the wall's own toolbar and status bar up rather than let
    /// them hide when idle, the way the viewer last left it.
    ///
    /// The window is full screen either way. The system's bars - the status bar
    /// with the clock and the signal, the navigation bar - are never shown on
    /// this platform, so this decides nothing about the window and everything
    /// about the wall's own two bars. Written by the full screen switch in the
    /// settings panel and by the toolbar's own button; the wall lets its bars
    /// hide until one of them is used, which is what a television and a kiosk
    /// want. Ignored on the other platforms, which remember the same choice
    /// with `start_fullscreen`.
    pub android_pin_bars: bool,
    /// Keep the machine awake while the wall is up, so a system that sleeps
    /// does not cut the streams. See [`crate::power`] for what each platform
    /// does with it, and for the platforms where it is not available.
    pub prevent_sleep: bool,
    /// Keep the display on while the wall is up.
    ///
    /// Asking for this also asks the system not to sleep: a screen that stays
    /// lit while the system suspends underneath it is not a state worth being
    /// able to ask for, and [`crate::power`] normalises the two.
    pub keep_screen_on: bool,
    /// Interface language: a BCP-47 tag such as `zh-CN`, `auto` to follow the
    /// operating system, or `en` for English. A language that is not installed
    /// (no matching `.ftl` pack) falls back to English.
    pub language: String,
    /// Interface zoom, between [`UI_ZOOM_MIN`] and [`UI_ZOOM_MAX`], `1.0`
    /// being the native size.
    ///
    /// The same request egui's Ctrl/+/-/0 shortcuts make of
    /// `Context::set_zoom_factor`, kept here so a wall comes back up at the
    /// size its viewer chose. A shortcut changes the live value, and that
    /// change is written back here so the two never disagree.
    pub ui_zoom: f32,
    /// Decode on the GPU where the machine offers a decoder for it. It is only
    /// a preference: a device that cannot be opened, or a stream the hardware
    /// decoder will not take, is decoded on the CPU.
    pub prefer_hardware_decode: bool,
    /// Whether the magnified view plays its camera's sound. Global, not per
    /// camera, and off by default: a wall that starts talking on its own is a
    /// surprise, so the switch is the user's to turn on.
    pub sound_on: bool,
    /// Whether the sound is muted while the microphone is open.
    ///
    /// Off by default: a call is full duplex, and on Android the platform's echo
    /// canceller is what makes that hold at the top of the volume scale. It is
    /// the machine with the microphone beside its speaker that needs the other
    /// arrangement - half duplex, the way a walkie-talkie is - and this is the
    /// switch that gives it. See `XgViewApp::call_mutes_speaker`.
    pub talk_mute: bool,
    /// Whether the magnified picture is turned a quarter turn on an upright
    /// wall.
    ///
    /// Global, like the sound switch, and off by default: upright, the picture is
    /// drawn as the camera sends it - a landscape stream keeps the letterbox it
    /// has - until the viewer asks for the turn on the magnified bar. The control
    /// is only on that bar upright, where there is a screen to fill; a landscape
    /// wall never turns a picture.
    pub zoom_rotate: bool,
    /// Playback volume, `0.0..=1.0`, global like the switch. The magnified bar's
    /// switch decides whether anything plays, this decides how loud.
    pub volume: f32,
    /// The output device to play through, named the way the platform names it.
    ///
    /// `None` is the system's default, which is what a configuration written
    /// before this existed means, and what a machine with one sound card wants.
    /// A machine with two - a kiosk with a USB dongle and a television on HDMI -
    /// needs to say which one, because the system's choice is card 0 and that is
    /// not always the one with a speaker behind it. The name can go stale (a
    /// device unplugged, a driver renamed), so a name that no longer opens falls
    /// back to the default rather than leaving the viewer silent.
    pub audio_output: Option<String>,
    /// The capture device talk-back listens to, named the same way.
    ///
    /// `None` is the system's default microphone. Android has no such thing to
    /// name - its capture runs on the voice-communication path, which is what
    /// the platform's echo canceller needs - so the setting is not offered
    /// there and this stays `None`.
    pub audio_input: Option<String>,
    pub reconnect: ReconnectPolicy,
    /// How long a session has to establish itself before the attempt is written
    /// off and retried: the `OPTIONS` / `DESCRIBE` / `SETUP` / `PLAY` exchange,
    /// or the response headers of an HTTP stream. It is a budget for the whole
    /// handshake, not per request, and it is what bounds a peer that accepts
    /// the connection and then stops answering. Longer for a link that is slow
    /// to answer, which a camera reached over the internet can be.
    pub handshake_timeout_ms: u64,
    pub discovery: DiscoveryConfig,
    pub synology: SynologyConfig,
    pub frigate: FrigateConfig,
    pub go2rtc: Go2rtcConfig,
    /// Periods during which the wall blanks itself and lets the streams go.
    pub blackout: Blackout,
    /// What each corner of a tile shows. It is a property of the wall rather
    /// than of a camera: a viewer reads the same thing in the same corner
    /// wherever they look.
    #[serde(default)]
    pub osd: Osd,
    /// The four combined-info slots: each is an ordered list of atomic
    /// [`OsdItem`]s stacked in one corner when a corner is set to
    /// `Combined1` … `Combined4`.
    #[serde(default = "default_combined_info")]
    pub combined_info: CombinedInfo,
    /// How long the interface shell — toolbar, status bar — stays visible after
    /// the last input, in seconds. Zero means it never hides. Which modes this
    /// applies to is decided by the `clean_view_*` switches below.
    #[serde(default = "default_chrome_idle_secs")]
    pub chrome_idle_secs: f32,
    /// Whether the idle hide above runs while full screen. On by default so an
    /// upgrade changes nothing: this used to be the only mode that hid.
    #[serde(default = "default_clean_view_fullscreen")]
    pub clean_view_fullscreen: bool,
    /// Whether the idle hide runs while windowed as well. Off by default.
    #[serde(default)]
    pub clean_view_windowed: bool,
    /// Whether the idle hide also takes the four corner OSD blocks with it.
    /// The centre status panel is feedback, not OSD, and is never hidden.
    #[serde(default)]
    pub clean_view_osd: bool,
    /// Desktop: let the pages after the first keep a grid of their own.
    ///
    /// The first page's grid is the group's own `layout`; this switch only
    /// decides whether the other pages may differ from it. Off by default, and
    /// off leaves the toolbar, the layout persistence and the configuration
    /// file exactly as they were before this existed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub per_page_layouts: bool,
    /// Desktop: show each page in its own native window, one per display.
    /// Independent of `per_page_layouts`: with that off the windows still show
    /// their own pages, all of them in the one grid. Off leaves only the main
    /// window and no window memory.
    #[serde(default, skip_serializing_if = "is_false")]
    pub multi_window: bool,
    /// The PIN gate. `pin: None` leaves the viewer exactly as it was before
    /// the gate existed; see [`AccessConfig`].
    #[serde(default)]
    pub access: AccessConfig,
    pub cameras: Vec<CameraSource>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            groups: vec![Group::default()],
            active_group: 0,
            autostart: false,
            start_fullscreen: false,
            remember_window_geometry: false,
            use_xwayland: false,
            pause_when_minimized: false,
            always_on_top_fullscreen: false,
            single_instance: true,
            reserve_navigation_bar: false,
            android_orientation: Orientation::default(),
            android_pin_bars: false,
            prevent_sleep: true,
            keep_screen_on: true,
            language: "auto".to_string(),
            ui_zoom: 1.0,
            prefer_hardware_decode: true,
            sound_on: false,
            talk_mute: false,
            zoom_rotate: false,
            volume: 1.0,
            audio_output: None,
            audio_input: None,
            reconnect: ReconnectPolicy::default(),
            handshake_timeout_ms: 15_000,
            discovery: DiscoveryConfig::default(),
            synology: SynologyConfig::default(),
            frigate: FrigateConfig::default(),
            go2rtc: Go2rtcConfig::default(),
            blackout: Blackout::default(),
            osd: Osd::default(),
            combined_info: default_combined_info(),
            chrome_idle_secs: default_chrome_idle_secs(),
            clean_view_fullscreen: default_clean_view_fullscreen(),
            clean_view_windowed: false,
            clean_view_osd: false,
            per_page_layouts: false,
            multi_window: false,
            access: AccessConfig::default(),
            cameras: Vec::new(),
        }
    }
}

impl AppConfig {
    /// Whether pages read their own saved grids.
    ///
    /// Turning the checkbox off does not throw the saved grids away: it only
    /// stops using them, so every page follows the group's grid for now and
    /// checking the box again finds the grids just as they were left. Upright
    /// never has a landscape wall's grids, whether the box is ticked or not.
    pub fn per_page_layouts(&self, portrait: bool) -> bool {
        self.per_page_layouts && !portrait
    }

    /// Loads the configuration from an explicit path.
    ///
    /// A missing file yields the default configuration so that a fresh install
    /// starts without any manual setup.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            tracing::info!(target: "xgview::config", path = %path.display(), "no configuration file, using defaults");
            return Ok(Self::default());
        }
        let data = std::fs::read_to_string(path)?;
        Self::from_json(&data)
    }

    /// Parses configuration JSON, normalized the way [`Self::load`] normalizes
    /// it.
    ///
    /// An import reads the text through whatever the platform offers - a file
    /// on the desktop, a document the viewer picked on Android - so the parsing
    /// cannot live inside `load`.
    pub fn from_json(data: &str) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_str(data)?;
        if !looks_like_a_configuration(&value) {
            return Err(CoreError::config("this is not an XGView configuration"));
        }
        let mut config: AppConfig = serde_json::from_value(value.clone())?;
        config.adopt_flat_view(&value);
        config.adopt_portrait_view(&value);
        config.normalize();
        Ok(config)
    }

    /// Gives a configuration written before the portrait view had its own page
    /// and focus the one view it had then: the landscape pair.
    ///
    /// Read from the raw JSON, not from a field default. A zero in the parsed
    /// struct cannot say whether the file put it there or whether the key was
    /// simply missing, and a viewer who really stopped on the first page would
    /// be indistinguishable from one whose file predates the key. The raw key
    /// is the only honest answer, and it also has to be checked after
    /// [`Self::adopt_flat_view`], which folds the old top-level `page` and
    /// `focus` into the first group before this runs.
    fn adopt_portrait_view(&mut self, value: &serde_json::Value) {
        let Some(object) = value.as_object() else { return };
        if let Some(groups) = object.get("groups").and_then(|v| v.as_array()) {
            for (index, group) in self.groups.iter_mut().enumerate() {
                let raw = groups.get(index).and_then(|v| v.as_object());
                if !raw.is_some_and(|r| r.contains_key("portrait_page")) {
                    group.portrait_page = group.page;
                }
                if !raw.is_some_and(|r| r.contains_key("portrait_focus")) {
                    group.portrait_focus = group.focus;
                }
            }
        } else if let Some(group) = self.groups.first_mut() {
            // No groups key: `adopt_flat_view` has just folded the top-level
            // view into the first one, so that is the pair to inherit.
            if !object.contains_key("portrait_page") {
                group.portrait_page = group.page;
            }
            if !object.contains_key("portrait_focus") {
                group.portrait_focus = group.focus;
            }
        }
    }

    /// Folds the `layout` / `page` / `focus` keys a configuration written before
    /// groups carried at the top level into the first group.
    ///
    /// Read from the raw JSON rather than through a field, because those keys
    /// are no longer part of the shape: the point is that an upgrade keeps the
    /// grid someone chose, instead of resetting every group to the default.
    fn adopt_flat_view(&mut self, value: &serde_json::Value) {
        if value.get("groups").is_some() {
            return;
        }
        let Some(object) = value.as_object() else { return };
        if let Some(layout) = object.get("layout") {
            if let Ok(layout) = serde_json::from_value::<GridLayout>(layout.clone()) {
                self.groups[0].layout = layout;
            }
        }
        if let Some(page) = object.get("page").and_then(serde_json::Value::as_u64) {
            self.groups[0].page = page as usize;
        }
        if let Some(focus) = object.get("focus").and_then(serde_json::Value::as_u64) {
            self.groups[0].focus = Some(focus as usize);
        }
    }

    /// Loads the configuration from [`AppConfig::default_path`], ignoring read
    /// errors so that a corrupt file never prevents the app from starting.
    ///
    /// A file that is not there is written back as the defaults, so the first
    /// run of a fresh install leaves one behind: the settings on screen then
    /// have a file behind them, ready to be backed up, edited, or carried to the
    /// next machine. A file that is there but unreadable is left as it is - it
    /// is the user's, and whatever it still holds is not the defaults' to
    /// overwrite - and the copy of the version it replaced is used instead, when
    /// the last save kept one.
    pub fn load_or_default(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref();
        let missing = !path.exists();
        match Self::load(path) {
            Ok(config) => {
                if missing {
                    if let Err(err) = config.save(path) {
                        tracing::warn!(target: "xgview::config", path = %path.display(), %err, "cannot write the default configuration");
                    } else {
                        tracing::debug!(target: "xgview::config", path = %path.display(), "wrote the default configuration");
                    }
                }
                config
            }
            Err(err) => {
                // Unreadable: a cut while it was being written, a half-copied
                // drive, an edit that broke the JSON. The copy of the version it
                // replaced is one save out of date and worth trying, and the
                // broken file itself is only read, never written - it may be the
                // user's own edit, and not ours to throw away.
                if let Some(previous) = Self::load_previous(path) {
                    tracing::warn!(
                        target: "xgview::config",
                        path = %path.display(),
                        %err,
                        "cannot read the configuration, using the version it replaced"
                    );
                    return previous;
                }
                tracing::warn!(target: "xgview::config", %err, "falling back to default configuration");
                Self::default()
            }
        }
    }

    /// The configuration saved before the current one, when a copy was kept.
    ///
    /// Two copies can be there: the version the last save replaced, and the one
    /// an import replaced - the interface keeps the second before it adopts a
    /// document. The save's copy is the newer of the two, so it is tried first.
    /// `None` on a fresh install, and `None` when neither copy can be read: the
    /// caller decides what a wall with no configuration at all looks like.
    fn load_previous(path: &Path) -> Option<Self> {
        for candidate in [previous_path(path), backup_path(path)] {
            let Ok(data) = std::fs::read_to_string(&candidate) else { continue };
            match Self::from_json(&data) {
                Ok(config) => {
                    tracing::info!(
                        target: "xgview::config",
                        path = %candidate.display(),
                        "recovered the configuration from the copy beside it"
                    );
                    return Some(config);
                }
                Err(err) => tracing::warn!(
                    target: "xgview::config",
                    path = %candidate.display(),
                    %err,
                    "the copy beside the configuration cannot be read either"
                ),
            }
        }
        None
    }

    /// The configuration as the JSON an export carries.
    ///
    /// Android hands this text to `MediaStore` rather than writing a path
    /// itself, so the serialization cannot live inside `save`.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Writes the configuration atomically (temporary file + rename).
    ///
    /// The file is created readable by its owner alone: it holds the cameras'
    /// credentials in clear, and the mode a plain write would take - the process
    /// umask, 0644 on a stock system - leaves them open to every account on the
    /// machine.
    ///
    /// What is written is also made durable before this returns. A wall is a box
    /// that is switched off at the mains rather than shut down, and a rename
    /// that reaches the disk without the bytes behind it leaves an empty
    /// configuration - the one outcome that loses the cameras, because an empty
    /// file parses as nothing, the viewer starts on the defaults, and the next
    /// save writes those over it.
    ///
    /// The version being replaced is kept beside it, as the same name with a
    /// `.prev` extension; see [`AppConfig::load_or_default`] for what reads it.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        // Before the replacement, while the old bytes still exist: one save of
        // history is what turns an unreadable configuration from a wall with no
        // cameras on it into a wall one setting out of date.
        if let Err(err) = keep_previous(path) {
            tracing::warn!(
                target: "xgview::config",
                path = %path.display(),
                %err,
                "cannot keep a copy of the previous configuration"
            );
        }
        self.write(path)
    }

    /// Writes the configuration to `path` without keeping a copy of the version
    /// already there.
    ///
    /// The copy [`AppConfig::save`] keeps is what makes a corrupt configuration
    /// recoverable, so this is for a file that is itself a copy: the interface
    /// keeps the configuration an import replaces, and a copy of that copy would
    /// only be litter beside the configuration.
    pub fn save_copy(&self, path: impl AsRef<Path>) -> Result<()> {
        self.write(path.as_ref())
    }

    /// The write itself: temporary file, sync, rename, sync the directory.
    fn write(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json = self.to_json()?;
        let temporary = path.with_extension("json.tmp");
        write_private(&temporary, json.as_bytes())?;
        std::fs::rename(&temporary, path).map_err(|err| {
            CoreError::config(format!("cannot replace {}: {err}", path.display()))
        })?;
        // The rename is atomic, which is not the same as durable: the new name
        // lives in the directory's own data, and a cut before that reaches the
        // disk takes the whole save back to the file it replaced.
        sync_directory_of(path).map_err(|err| {
            CoreError::config(format!("cannot make {} durable: {err}", path.display()))
        })?;
        tracing::debug!(target: "xgview::config", path = %path.display(), "configuration saved");
        Ok(())
    }

    /// Saves to [`AppConfig::default_path`].
    pub fn save_default(&self) -> Result<()> {
        self.save(Self::default_path())
    }

    /// Platform specific configuration file path.
    pub fn default_path() -> PathBuf {
        config_dir().join(CONFIG_FILE_NAME)
    }

    /// The index of the group the wall is showing, held inside the list.
    pub fn active_index(&self) -> usize {
        self.active_group.min(self.groups.len().saturating_sub(1))
    }

    /// The group the wall is showing.
    pub fn group(&self) -> &Group {
        &self.groups[self.active_index()]
    }

    pub fn group_mut(&mut self) -> &mut Group {
        let index = self.active_index();
        &mut self.groups[index]
    }

    /// Whether an entry belongs to the group the wall is showing.
    pub fn in_active_group(&self, camera: &CameraSource) -> bool {
        usize::from(camera.group) == self.active_index()
    }

    /// Cameras of the active group that are enabled, in file order.
    pub fn enabled_cameras(&self) -> Vec<&CameraSource> {
        self.cameras
            .iter()
            .filter(|camera| camera.enabled && self.in_active_group(camera))
            .collect()
    }

    /// Owned clone of those, in file order. The channel index used by the
    /// scheduler refers to a position inside this list.
    pub fn active_cameras(&self) -> Vec<CameraSource> {
        self.cameras
            .iter()
            .filter(|camera| camera.enabled && self.in_active_group(camera))
            .cloned()
            .collect()
    }

    /// Where the cameras of [`AppConfig::active_cameras`] sit in the file, in
    /// the same order. A channel index is a position in that list and not in
    /// the file: the two agree only while the wall is on the first group and
    /// every camera before the one meant is enabled, so anything that turns a
    /// channel index back into an entry reads it through here.
    pub fn active_slots(&self) -> Vec<usize> {
        self.cameras
            .iter()
            .enumerate()
            .filter(|(_, camera)| camera.enabled && self.in_active_group(camera))
            .map(|(slot, _)| slot)
            .collect()
    }

    /// The active group's camera ids in the order the wall draws them, as
    /// channel indices into [`Self::active_cameras`]. Empty means identity:
    /// the file order, with no swap ever made.
    ///
    /// A hand-written `order` can repeat an id, name a camera from another
    /// group, or omit one that was added later. Only the first occurrence of
    /// an id in this group counts, and anything missing is appended in file
    /// order so every channel has a slot.
    pub fn active_order(&self) -> Vec<usize> {
        let cameras = self.active_cameras();
        let group = match self.groups.get(self.active_index()) {
            Some(group) if !group.order.is_empty() => group,
            _ => return Vec::new(),
        };
        let mut order = Vec::with_capacity(cameras.len());
        for id in &group.order {
            if let Some(index) = cameras.iter().position(|camera| &camera.id == id) {
                if !order.contains(&index) {
                    order.push(index);
                }
            }
        }
        for index in 0..cameras.len() {
            if !order.contains(&index) {
                order.push(index);
            }
        }
        order
    }

    /// The active group's order as camera ids, cleaned by id rather than by
    /// channel index. A camera removed and another added in the same frame
    /// keeps `enabled_count()` unchanged, so an index-based cleanup would
    /// silently keep an order that now points at different cameras.
    pub fn active_order_ids(&self) -> Vec<String> {
        let cameras = self.active_cameras();
        let group = match self.groups.get(self.active_index()) {
            Some(group) if !group.order.is_empty() => group,
            _ => return Vec::new(),
        };
        let mut order = Vec::with_capacity(cameras.len());
        for id in &group.order {
            if cameras.iter().any(|camera| &camera.id == id) && !order.contains(id) {
                order.push(id.clone());
            }
        }
        for camera in &cameras {
            if !order.contains(&camera.id) {
                order.push(camera.id.clone());
            }
        }
        order
    }

    /// Turns a scheduler order (channel indices) back into camera ids for
    /// `Group.order`. Only the writing side needs this; reading maps ids to
    /// indices once in [`Self::active_order`].
    pub fn ids_for_order(&self, order: &[usize]) -> Vec<String> {
        let cameras = self.active_cameras();
        order
            .iter()
            .filter_map(|index| cameras.get(*index).map(|camera| camera.id.clone()))
            .collect()
    }

    /// Slots of one group in the order the viewer actually sees: the ids the
    /// group chose first, then whatever is left in file order. A drag writes
    /// only the enabled ids, so a disabled camera or an entry added later may
    /// be absent from `order`; those are appended in file order instead of
    /// vanishing from the settings list.
    pub fn group_slots_in_display_order(&self, group: usize) -> Vec<usize> {
        let slots: Vec<usize> = self
            .cameras
            .iter()
            .enumerate()
            .filter(|(_, camera)| usize::from(camera.group) == group)
            .map(|(slot, _)| slot)
            .collect();
        let ids: Vec<String> = self
            .groups
            .get(group)
            .map(|group| group.order.clone())
            .unwrap_or_default();
        let mut ordered = Vec::with_capacity(slots.len());
        for id in ids {
            if let Some(slot) = slots.iter().copied().find(|slot| self.cameras[*slot].id == id) {
                if !ordered.contains(&slot) {
                    ordered.push(slot);
                }
            }
        }
        for slot in slots {
            if !ordered.contains(&slot) {
                ordered.push(slot);
            }
        }
        ordered
    }

    /// Writes the one order both the wall and the settings list read. Ids that
    /// name no camera in the group are skipped and ones the list forgot are
    /// appended in file order, so a camera added while the panel was open
    /// cannot disappear. An identity order clears the key again, keeping a
    /// configuration nobody rearranged byte-for-byte.
    pub fn set_group_order(&mut self, order: &[String]) -> bool {
        let active = self.active_index();
        let valid: Vec<String> = self
            .cameras
            .iter()
            .filter(|camera| usize::from(camera.group) == active)
            .map(|camera| camera.id.clone())
            .collect();
        let mut clean = Vec::with_capacity(valid.len());
        for id in order {
            if valid.contains(id) && !clean.contains(id) {
                clean.push(id.clone());
            }
        }
        for id in &valid {
            if !clean.contains(id) {
                clean.push(id.clone());
            }
        }
        let final_order = if clean == valid { Vec::new() } else { clean };
        if self.groups[active].order == final_order {
            return false;
        }
        self.groups[active].order = final_order;
        true
    }

    /// Commits a wall drag. A swap only involves enabled cameras, so their ids
    /// take the enabled places of the current order while disabled entries
    /// keep where they stood in the list.
    pub fn apply_wall_order(&mut self, wall: &[String]) -> bool {
        let active = self.active_index();
        let current = self.groups[active].order.clone();
        let base: Vec<String> = if current.is_empty() {
            self.cameras
                .iter()
                .filter(|camera| usize::from(camera.group) == active)
                .map(|camera| camera.id.clone())
                .collect()
        } else {
            current
        };
        let mut next = wall.iter();
        let mut order = Vec::with_capacity(base.len());
        for id in base {
            let enabled = self
                .cameras
                .iter()
                .find(|camera| camera.id == id && usize::from(camera.group) == active)
                .map(|camera| camera.enabled)
                .unwrap_or(false);
            if enabled {
                if let Some(id) = next.next() {
                    order.push(id.clone());
                }
            } else {
                order.push(id);
            }
        }
        for id in next {
            if !order.contains(id) {
                order.push(id.clone());
            }
        }
        self.set_group_order(&order)
    }

    pub fn enabled_count(&self) -> usize {
        self.cameras
            .iter()
            .filter(|camera| camera.enabled && self.in_active_group(camera))
            .count()
    }

    /// How many cameras a group holds, enabled or not.
    pub fn group_camera_count(&self, group: usize) -> usize {
        self.cameras.iter().filter(|camera| usize::from(camera.group) == group).count()
    }

    /// Finds the first entry with this identifier, in file order.
    ///
    /// Test-only: an identifier is not unique across the groups, so this answers
    /// with whichever group comes first in the file. Everything that edits,
    /// removes or labels a camera in production works from the entry's slot, or
    /// through [`Self::find_camera_in_group`].
    #[cfg(test)]
    pub fn find_camera(&self, id: &str) -> Option<&CameraSource> {
        self.cameras.iter().find(|camera| camera.id == id)
    }

    /// Finds the entry with this identifier in one particular group.
    ///
    /// The entry-level identifier is not unique across the groups: a camera may
    /// sit in more than one as an entry of its own, and configurations written
    /// before entries got identifiers of their own can hold two entries sharing
    /// one. An identifier-only lookup returns the first in file order, which is
    /// why anything that edits, removes or labels a camera through the settings
    /// page works from the entry's slot, or narrows the lookup to the group the
    /// list is showing.
    pub fn find_camera_in_group(&self, id: &str, group: usize) -> Option<&CameraSource> {
        self.cameras
            .iter()
            .find(|camera| camera.id == id && usize::from(camera.group) == group)
    }

    /// Finds the first entry with this identifier, in file order, to change.
    ///
    /// Test-only, for the reason [`Self::find_camera`] gives: the group an entry
    /// belongs to is part of what names it.
    #[cfg(test)]
    pub fn find_camera_mut(&mut self, id: &str) -> Option<&mut CameraSource> {
        self.cameras.iter_mut().find(|camera| camera.id == id)
    }

    /// Adds a camera, or refreshes the streams of an already imported one.
    /// Returns the identifier of the stored entry.
    ///
    /// A refresh takes what the device reported - the urls, the credentials, the
    /// vendor, the ONVIF profile tokens - and keeps what the user chose in this
    /// application. The transport was already kept, because a camera switched to
    /// UDP is a decision about a misbehaving relay and not something a re-import
    /// knows better than the person who made it; the display mode and the tags
    /// are the same kind of thing, and an import carries neither, so leaving
    /// them to the incoming entry is what silently resets them to their
    /// defaults. Enabled and the origin are kept for the same reason.
    pub fn upsert_camera(&mut self, mut camera: CameraSource) -> String {
        // The entry belongs to the group the wall is on: the same camera may sit
        // in another group as well, as an entry of its own, and neither is
        // touched by the other.
        let active = self.active_index();
        camera.group = active as u8;
        let identity = camera.identity();
        if let Some(existing) = self
            .cameras
            .iter_mut()
            .find(|existing| {
                usize::from(existing.group) == active
                    && (existing.id == camera.id || existing.identity() == identity)
            })
        {
            let id = existing.id.clone();
            let origin = existing.origin;
            let enabled = existing.enabled;
            let transport = existing.transport;
            let aspect = existing.aspect;
            let tags = existing.tags.clone();
            *existing = CameraSource { id: id.clone(), origin, enabled, transport, aspect, tags, ..camera };
            return id;
        }
        // A fresh entry needs an identifier of its own. The same camera may
        // already sit in another group as an entry of its own, and an import
        // carries the identifier it had there: storing it again would leave two
        // entries that only the group can tell apart, which the identifier-only
        // lookups elsewhere cannot.
        if self.cameras.iter().any(|existing| existing.id == camera.id) {
            camera.id = new_id();
        }
        let id = camera.id.clone();
        self.cameras.push(camera);
        id
    }

    /// Adds a group at the end, and returns the index it landed on.
    ///
    /// `name` is what the settings page pre-fills for it; the viewer renames it.
    /// The group starts empty, on the default grid.
    pub fn add_group(&mut self, name: String) -> usize {
        self.groups.push(Group { name, ..Group::default() });
        self.groups.len() - 1
    }

    /// Removes a group and the cameras that belong to it.
    ///
    /// The built-in group - the first - is never removed: there is always one to
    /// add a camera to. The cameras of the group go with it, since a camera
    /// belongs to exactly one group and there is nowhere else to put it, and the
    /// cameras of the groups after it are renumbered onto their new index.
    /// Returns whether anything was removed.
    pub fn remove_group(&mut self, index: usize) -> bool {
        if index == 0 || index >= self.groups.len() {
            return false;
        }
        self.groups.remove(index);
        self.cameras.retain(|camera| usize::from(camera.group) != index);
        for camera in &mut self.cameras {
            if usize::from(camera.group) > index {
                camera.group -= 1;
            }
        }
        if self.active_group == index {
            self.active_group = 0;
        } else if self.active_group > index {
            self.active_group -= 1;
        }
        true
    }

    /// Makes a group the default one, by swapping it with the built-in slot.
    ///
    /// The group moves to the front - the slot that is never removed - and the
    /// group that held it moves to where the other one was, so nothing is lost
    /// and the number of groups does not change. The cameras move with their
    /// groups, and the wall stays on the group being made the default, which is
    /// now the first one. The built-in slot itself has nothing to swap with.
    /// Returns whether anything changed.
    pub fn set_default_group(&mut self, index: usize) -> bool {
        if index == 0 || index >= self.groups.len() {
            return false;
        }
        self.groups.swap(0, index);
        for camera in &mut self.cameras {
            camera.group = match usize::from(camera.group) {
                0 => index as u8,
                group if group == index => 0,
                group => group as u8,
            };
        }
        self.active_group = 0;
        true
    }

    /// Clamps each group's `page` / `focus` once the camera list changed.
    pub fn normalize(&mut self) {
        if self.version == 0 {
            self.version = CONFIG_VERSION;
        }
        // Three session choices became one number. Fold what an older file
        // said into the minutes value before clamping, then drop the mode so
        // the next save writes only the number: `session` and `remembered`
        // both mean "no idle timeout" (zero), `timeout` keeps its minutes.
        // `remembered` is deliberately not preserved - it let anyone at the
        // machine in after a restart, and turning the gate off is now the way
        // to get that behaviour.
        if let Some(mode) = self.access.legacy_mode.take() {
            if mode != LegacySessionMode::Timeout {
                self.access.timeout_minutes = 0;
            }
        }
        // The idle window is a number of minutes on a slider. Zero is a real
        // choice - no timeout at all - and 240 is its top; a hand-edited file
        // asking for years is brought back to what the settings can show. No
        // PIN means the value is never read, but normalising it here keeps a
        // later switch from inheriting nonsense.
        self.access.timeout_minutes = self.access.timeout_minutes.clamp(0, 240);
        // A start-up lock with no PIN would put the viewer behind a keypad
        // that can never be answered. The setting is meaningless until a PIN
        // exists, so a file asking for it is brought back to the safe state.
        if self.access.pin.is_none() {
            self.access.lock_at_startup = false;
        }
        // A phone has no second window and no switch to ask for one, so a
        // configuration brought over from a desktop must not carry the window
        // flag into a platform with nowhere to put a second viewport. Per-page
        // layouts are different: they need no window, only the pages the wall
        // already has. They are kept, and the landscape wall reads them; the
        // upright wall still follows its own single portrait grid, because
        // `per_page_layouts(portrait)` stays false there.
        #[cfg(target_os = "android")]
        {
            self.multi_window = false;
        }
        // The shell's idle time has a slider and a document behind it, and a
        // document is only text: a value that cannot be a duration - infinite,
        // or far beyond the slider - would stop the interface from ever being
        // able to make one. Kept inside a range the clock can hold, and said so
        // in the log when a hand-written value is the one being changed.
        self.chrome_idle_secs = if self.chrome_idle_secs.is_finite() {
            let before = self.chrome_idle_secs;
            let after = before.clamp(0.0, 600.0);
            if after != before {
                tracing::warn!(
                    target: "xgview::config",
                    before,
                    after,
                    "the shell's idle time is outside the range the interface can use"
                );
            }
            after
        } else {
            tracing::warn!(
                target: "xgview::config",
                value = %self.chrome_idle_secs,
                "the shell's idle time is not a number; the shell will not hide itself"
            );
            0.0
        };
        // The interface zoom is written by a slider limited to UI_ZOOM_MIN..=MAX,
        // and a shortcut is clamped to the same span before it is stored. A
        // hand-edited document can still ask for something outside it - zero
        // would divide the pointer mapping, a huge one would draw nothing but
        // one tile - so bring it back to the one range the interface can show.
        self.ui_zoom = if self.ui_zoom.is_finite() {
            let before = self.ui_zoom;
            let after = before.clamp(UI_ZOOM_MIN, UI_ZOOM_MAX);
            if after != before {
                tracing::warn!(
                    target: "xgview::config",
                    before,
                    after,
                    "the interface zoom is outside the range the interface can use"
                );
            }
            after
        } else {
            tracing::warn!(
                target: "xgview::config",
                "the interface zoom is not a number; using the native size"
            );
            1.0
        };
        // There is always a group to add to: the built-in one is never removed,
        // and a configuration that somehow lost every group gets it back.
        if self.groups.is_empty() {
            self.groups.push(Group::default());
        }
        // A hand-edited document can name a group that is not there; such an
        // entry would never be drawn, so it lands on the built-in group rather
        // than disappearing. Nothing this application writes gets here: the
        // groups a camera belongs to are renumbered when one is removed.
        let last = self.groups.len() - 1;
        for camera in &mut self.cameras {
            if usize::from(camera.group) > last {
                camera.group = 0;
            }
        }
        self.active_group = self.active_index();
        for index in 0..self.groups.len() {
            let count = self
                .cameras
                .iter()
                .filter(|camera| usize::from(camera.group) == index && camera.enabled)
                .count();
            // The one order is a user asset, but a hand-edited one can name
            // cameras that are not here or repeat one. It covers every entry
            // of the group, enabled or not: only the wall skips disabled ones,
            // the list still shows them. Only touch a non-empty list: filling
            // an empty one would make a file nobody rearranged grow an
            // "order" key on the next save.
            let ids: Vec<String> = self
                .cameras
                .iter()
                .filter(|camera| usize::from(camera.group) == index)
                .map(|camera| camera.id.clone())
                .collect();
            if !self.groups[index].order.is_empty() {
                let mut clean: Vec<String> = Vec::with_capacity(ids.len());
                for id in self.groups[index].order.iter() {
                    if ids.contains(id) && !clean.contains(id) {
                        clean.push(id.clone());
                    }
                }
                for id in &ids {
                    if !clean.contains(id) {
                        clean.push(id.clone());
                    }
                }
                self.groups[index].order = clean;
            }
            // A custom grid can arrive from a hand-edited file with bad
            // dimensions or a hole in it. Drop any such slot, and if the wall
            // is currently showing one, send it back to the default grid
            // before its capacity is used to clamp the page below. The
            // portrait grid is never custom, so only the landscape side needs
            // this.
            let group = &mut self.groups[index];
            for slot in &mut group.custom_layouts {
                if slot.as_ref().is_some_and(|grid| !grid.is_valid()) {
                    *slot = None;
                }
            }
            if let GridLayout::Custom(grid) = group.layout {
                if !grid.is_valid() {
                    group.layout = GridLayout::default();
                }
            }
            // Per-page grids can arrive from a hand-edited file with a custom
            // layout that no longer tiles. Drop the entries that cannot be
            // drawn, cap the list at the ceiling pages are allowed, and trim the
            // empty tail so "nothing set apart" stays "the key is not written".
            // Clamping against the real page count belongs to the scheduler: it
            // is the only place that knows the cameras and the grid together.
            group.page_layouts.truncate(MAX_PAGES);
            for slot in &mut group.page_layouts {
                if slot.is_some_and(|grid| !grid.is_valid()) {
                    *slot = None;
                }
            }
            // The first page is the group's own layout and never an override.
            // A file written before that was spelled out can still hold one;
            // drop it so it cannot be written back on the next sync.
            if !group.page_layouts.is_empty() {
                group.page_layouts[0] = None;
            }
            while matches!(group.page_layouts.last(), Some(None)) {
                group.page_layouts.pop();
            }
            // Each orientation gets its own pages and its own cursor: ten
            // cameras fill one landscape 4x4 and three portrait columns of
            // four, so the page the wall was left on in one says nothing about
            // the other. Each pair is clamped only by the grids drawn on that
            // side. The scheduler clamps once more against the grids it is
            // actually drawing; this pass is about not losing a value the
            // other orientation cannot interpret.
            //
            // The landscape count is walked through the per-page grids while
            // they are in force: a page of 2x2 beside a page of 4x4 makes more
            // pages than the base grid alone would, and clamping against the
            // base would pull a wall left on the last page back to the first.
            let group = &self.groups[index];
            let base = group.layout;
            let per_page = |page: usize| {
                group.page_layouts.get(page).copied().flatten().unwrap_or(base)
            };
            let pages = if self.per_page_layouts(false) {
                layout::page_count_with(count, per_page)
            } else {
                layout::page_count(count, base.capacity())
            };
            let page = group.page.min(pages - 1);
            let start = if self.per_page_layouts(false) {
                layout::page_start_with(page, per_page)
            } else {
                page * base.capacity()
            };
            let focus = Self::clamp_focus(group.focus, count, start);
            let portrait_pages = layout::page_count(count, group.portrait_layout.capacity());
            let portrait_page = group.portrait_page.min(portrait_pages - 1);
            let portrait_focus = Self::clamp_focus(
                group.portrait_focus,
                count,
                portrait_page * group.portrait_layout.capacity(),
            );
            let group = &mut self.groups[index];
            group.page = page;
            group.focus = focus;
            group.portrait_page = portrait_page;
            group.portrait_focus = portrait_focus;
        }
    }

    /// Brings one orientation's focus back inside the wall it draws. A focus
    /// with no page yet starts on the first cell of the page it is on, which
    /// the caller has already walked to.
    fn clamp_focus(focus: Option<usize>, count: usize, page_start: usize) -> Option<usize> {
        match focus {
            _ if count == 0 => None,
            Some(at) => Some(at.min(count - 1)),
            None => Some(page_start),
        }
    }
}

/// Root directory holding the configuration.
///
/// `XGVIEW_CONFIG_DIR` always wins, which is what a portable deployment uses;
/// the Android entry point hands its own over with [`set_config_home`], because
/// the platform has no directory of its own to ask for.
pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XGVIEW_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    match platform_config_dir() {
        Some(base) => base.join(APP_NAME),
        None => PathBuf::from(".").join(APP_NAME),
    }
}

#[cfg(windows)]
fn platform_config_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

#[cfg(all(unix, not(target_os = "android")))]
fn platform_config_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(xdg));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"))
}

/// The base directory the entry point handed over, if it did. See
/// [`set_config_home`].
#[cfg(target_os = "android")]
static CONFIG_HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Hands the base directory of the configuration over, in place of the one the
/// platform would be asked for.
///
/// The Android entry point calls this with the app's private storage - the only
/// writable place guaranteed to exist on every Android version - before
/// anything reads the configuration. It is an argument rather than an
/// environment variable because setting one (`std::env::set_var`) is not
/// something the standard library promises is safe once a process has threads,
/// and the entry point has started its runtime by the time the path is known.
/// The first call wins; later ones are ignored.
#[cfg(target_os = "android")]
pub fn set_config_home(dir: impl Into<PathBuf>) {
    let _ = CONFIG_HOME.set(dir.into());
}

#[cfg(target_os = "android")]
fn platform_config_dir() -> Option<PathBuf> {
    if let Some(home) = CONFIG_HOME.get() {
        return Some(home.clone());
    }
    // What is left when the entry point never handed a directory over: writable
    // on most builds, and never where a viewer with a working entry point keeps
    // its configuration.
    Some(PathBuf::from("/data/local/tmp"))
}

#[cfg(not(any(windows, unix)))]
fn platform_config_dir() -> Option<PathBuf> {
    None
}

/// Whether a parsed document is one of ours at all.
///
/// Every configuration ever written carries `cameras`, and one written since the
/// groups do also carries `groups`. A JSON document with none of them is some
/// other tool's - a file the user picked by mistake - and reading it would
/// quietly produce a configuration with no cameras in it, taking the wall down
/// with it. Text that is not JSON at all has already failed by the time this is
/// asked.
fn looks_like_a_configuration(value: &serde_json::Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    ["cameras", "groups", "active_group"]
        .iter()
        .any(|key| object.contains_key(*key))
}

/// Writes a file only its owner can read.
///
/// Windows has no such mode, and needs none: the configuration lives under
/// `%APPDATA%`, whose access control already keeps the other accounts out. The
/// permissions are set on the handle rather than at creation, so a leftover
/// temporary file from a run that died cannot hand its own mode on to the file
/// that replaces it.
#[cfg(unix)]
pub(crate) fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(data)?;
    // The rename that follows is only worth anything if the bytes are already
    // on the disk: without this the name can be committed first, and a cut in
    // between leaves an empty file behind it.
    file.sync_all()
}

#[cfg(not(unix))]
pub(crate) fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.write_all(data)?;
    file.sync_all()
}

/// Flushes the directory a rename happened in, so the new name survives a cut.
///
/// `fsync` on the file itself says nothing about the directory entry that
/// points at it: the two are separate writes, and a rename is only durable once
/// the directory holding the name has been flushed too.
#[cfg(unix)]
pub(crate) fn sync_directory_of(path: &Path) -> std::io::Result<()> {
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    match std::fs::File::open(dir).and_then(|dir| dir.sync_all()) {
        Ok(()) => Ok(()),
        // A filesystem with no directory to flush - a FAT stick, which
        // `XGVIEW_CONFIG_DIR` allows a portable deployment to point at - answers
        // `EINVAL`. The file itself was synced, so the save is as durable as
        // that filesystem can make it.
        Err(err) if err.raw_os_error() == Some(libc::EINVAL) => Ok(()),
        Err(err) => Err(err),
    }
}

/// Windows cannot open a directory as a file, so the renamed file is flushed
/// instead: NTFS keeps a file's name in its own record, and flushing that is
/// the durability the platform offers.
///
/// It has to be reopened for writing. `File::open` is a read-only handle and
/// `FlushFileBuffers` refuses one - `os error 5`, access denied - so the
/// obvious `File::open(path)?.sync_all()` fails every save on this platform
/// rather than doing nothing quietly. The rename has already happened, so the
/// file this flushes is the new one.
#[cfg(not(unix))]
pub(crate) fn sync_directory_of(path: &Path) -> std::io::Result<()> {
    let file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.sync_all()
}

/// Where the version replaced by the last save is kept.
fn previous_path(path: &Path) -> PathBuf {
    path.with_extension("json.prev")
}

/// Where the interface keeps the configuration an import replaces.
///
/// Written by the interface, not here - this only names it, so that a
/// configuration that cannot be read can still be recovered from the copy that
/// import left behind.
fn backup_path(path: &Path) -> PathBuf {
    path.with_extension("json.bak")
}

/// Keeps a copy of the configuration at `path` under [`previous_path`].
///
/// A no-op when there is nothing there yet - the first save of a fresh install
/// has no version to keep. The copy is written the way the configuration is,
/// private and synced, and put in place by a rename, so a cut while it is being
/// kept cannot leave a half-written copy for the next load to prefer over a good
/// file.
fn keep_previous(path: &Path) -> std::io::Result<()> {
    let previous = match std::fs::read(path) {
        Ok(previous) => previous,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    let staging = path.with_extension("json.prev.tmp");
    write_private(&staging, &previous)?;
    std::fs::rename(&staging, previous_path(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A configuration written before the PIN gate existed has no `access`
    /// key. It must come back with the gate off - not with a PIN, and not with
    /// a changed session - so an upgrade changes nothing for the viewer.
    #[test]
    fn access_defaults_to_off_for_old_configurations() {
        let legacy = AppConfig::from_json(r#"{"version":1,"groups":[],"cameras":[]}"#).unwrap();
        assert!(legacy.access.pin.is_none());
        assert_eq!(legacy.access.timeout_minutes, 0);
        assert!(!legacy.access.lock_at_startup);
    }

    /// A start-up lock is never read without a PIN: a file grown by hand, or
    /// one left behind after the PIN was removed, must not trap the viewer
    /// behind a keypad that has no answer.
    #[test]
    fn a_startup_lock_without_a_pin_is_cleared() {
        let legacy = AppConfig::from_json(
            r#"{"version":1,"groups":[],"cameras":[],"access":{"lock_at_startup":true}}"#,
        )
        .unwrap();
        assert!(!legacy.access.lock_at_startup);

        let mut config = AppConfig::default();
        config.access.pin = Some(crate::access::set_pin("4821").unwrap());
        config.access.lock_at_startup = true;
        config.normalize();
        assert!(config.access.lock_at_startup, "with a PIN the lock is kept");
    }

    /// The three old modes fold into one number on load: a session that never
    /// expired and a remembered one both become zero, while a chosen timeout
    /// keeps its minutes. The mode is dropped so the next save writes only the
    /// number - in particular the weak `remembered` mode never comes back.
    #[test]
    fn legacy_session_modes_fold_into_the_timeout_number() {
        for (mode, minutes, expected) in [
            ("session", 15, 0),
            ("remembered", 15, 0),
            ("timeout", 45, 45),
        ] {
            let data = format!(
                r#"{{"version":1,"groups":[],"cameras":[],"access":{{"mode":"{mode}","timeout_minutes":{minutes}}}}}"#
            );
            let config = AppConfig::from_json(&data).unwrap();
            assert_eq!(config.access.timeout_minutes, expected, "mode {mode}");
            assert!(config.access.legacy_mode.is_none(), "mode {mode} must not be written back");
            let json = config.to_json().unwrap();
            assert!(!json.contains("\"mode\""), "mode {mode} must not be written back");
        }
    }

    #[test]
    fn an_access_record_survives_a_save_and_load() {
        let mut config = AppConfig::default();
        config.access.pin = Some(crate::access::set_pin("4821").unwrap());
        config.access.timeout_minutes = 30;
        let path = std::env::temp_dir().join(format!("xgview-access-{}.json", crate::model::new_id()));
        config.save(&path).unwrap();
        let restored = AppConfig::load(&path).unwrap();
        let record = restored.access.pin.as_ref().expect("the PIN comes back");
        assert!(crate::access::verify_pin("4821", record));
        assert!(!crate::access::verify_pin("4822", record));
        assert_eq!(restored.access.timeout_minutes, 30);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(previous_path(&path));
    }

    #[test]
    fn a_wild_timeout_is_brought_back_to_the_slider_range() {
        let mut config = AppConfig::default();
        // Zero is the default and means "no timeout", so it must survive.
        assert_eq!(config.access.timeout_minutes, 0);
        config.normalize();
        assert_eq!(config.access.timeout_minutes, 0);
        config.access.timeout_minutes = u32::MAX;
        config.normalize();
        assert_eq!(config.access.timeout_minutes, 240);
    }

    /// A configuration written before custom grids existed has no slots; it
    /// must come back with four empty ones and keep the preset it had.
    #[test]
    fn custom_layout_slots_default_empty_for_old_configurations() {
        let legacy = AppConfig::from_json(r#"{"version":1,"groups":[{"layout":"3x3"}],"cameras":[]}"#).unwrap();
        assert_eq!(legacy.groups[0].custom_layouts, [None, None, None, None]);
        assert_eq!(legacy.groups[0].layout, GridLayout::G3x3);
    }

    #[test]
    fn custom_layout_slots_survive_a_save_and_load() {
        let grid = CustomGrid::uniform(3, 2);
        let mut config = AppConfig::default();
        config.group_mut().custom_layouts[1] = Some(grid);
        let path = std::env::temp_dir().join(format!("xgview-custom-layouts-{}.json", crate::model::new_id()));
        config.save(&path).unwrap();
        let restored = AppConfig::load(&path).unwrap();
        assert_eq!(restored.groups[0].custom_layouts[1], Some(grid));
        assert!(restored.groups[0].custom_layouts[0].is_none());
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(previous_path(&path));
    }

    #[test]
    fn a_broken_custom_grid_is_dropped_on_load() {
        // A count larger than the grid can hold is not a valid layout. Built
        // in code here because a bad hand-edited file would fail to parse
        // before normalize ever sees it.
        let mut bad = CustomGrid::uniform(3, 2);
        bad.count = 40;
        let mut config = AppConfig::default();
        config.group_mut().layout = GridLayout::Custom(bad);
        config.group_mut().custom_layouts[0] = Some(bad);
        config.normalize();
        assert_eq!(config.groups[0].layout, GridLayout::G2x2);
        assert!(config.groups[0].custom_layouts[0].is_none());
    }

    /// Clean View is three switches, not the pull request's single one. A
    /// configuration written before they existed must behave exactly as it did
    /// on the old build: only full screen hides the bars, and no corner label
    /// is touched.
    #[test]
    fn clean_view_defaults_keep_the_old_fullscreen_only_behaviour() {
        let fresh = AppConfig::default();
        assert!(fresh.clean_view_fullscreen);
        assert!(!fresh.clean_view_windowed);
        assert!(!fresh.clean_view_osd);

        let legacy = AppConfig::from_json(r#"{"version":1,"groups":[{}]}"#).unwrap();
        assert!(legacy.clean_view_fullscreen);
        assert!(!legacy.clean_view_windowed);
        assert!(!legacy.clean_view_osd);

        let path = std::env::temp_dir().join(format!("xgview-clean-view-{}.json", crate::model::new_id()));
        let mut config = AppConfig {
            clean_view_fullscreen: false,
            clean_view_windowed: true,
            clean_view_osd: true,
            ..Default::default()
        };
        config.group_mut().layout = GridLayout::G3x3;
        config.save(&path).unwrap();
        let restored = AppConfig::load(&path).unwrap();
        assert!(!restored.clean_view_fullscreen);
        assert!(restored.clean_view_windowed);
        assert!(restored.clean_view_osd);
        assert_eq!(restored.group().layout, config.group().layout);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(previous_path(&path));
    }

    /// A camera carries the address its recordings answer on, and a client for
    /// it is built from that alone - the import's configuration may have been
    /// edited since, or the server may not be in it at all.
    #[test]
    fn a_camera_address_becomes_a_server_configuration() {
        let tls = FrigateConfig::at("https://192.168.17.88:8971", "admin", "secret");
        assert!(tls.https);
        assert_eq!(tls.host, "192.168.17.88");
        assert_eq!(tls.port, 8971);
        assert_eq!(tls.base_url(), "https://192.168.17.88:8971");
        assert_eq!(tls.username, "admin");

        let plain = FrigateConfig::at("http://box.local:8500", "", "");
        assert!(!plain.https);
        assert_eq!(plain.host, "box.local");
        assert_eq!(plain.port, 8500);

        // No port named: the authenticated one over TLS, the internal one
        // without, which are the two Frigate listens on.
        assert_eq!(FrigateConfig::at("https://box", "", "").port, 8971);
        assert_eq!(FrigateConfig::at("http://box", "", "").port, 5000);
        assert_eq!(FrigateConfig::at("box", "", "").port, 5000);

        // A bracketed address ends at its closing bracket.
        let v6 = FrigateConfig::at("http://[::1]:5000", "", "");
        assert_eq!(v6.host, "[::1]");
        assert_eq!(v6.port, 5000);
        assert_eq!(v6.base_url(), "http://[::1]:5000");
        assert_eq!(FrigateConfig::at("http://[::1]", "", "").port, 5000);
    }

    #[test]
    fn missing_file_yields_defaults() {
        let config = AppConfig::load("does-not-exist/config.json").unwrap();
        assert_eq!(config.version, CONFIG_VERSION);
        assert!(config.cameras.is_empty());
    }

    /// Ten enabled cameras on one landscape grid and a portrait column of four.
    /// The two views are deliberately different, so a mix-up cannot hide.
    fn ten_cameras_on_both_walls(landscape: GridLayout) -> AppConfig {
        let mut config = AppConfig {
            cameras: (0..10)
                .map(|index| {
                    CameraSource::new(
                        format!("camera {index}"),
                        format!("rtsp://10.0.0.{index}/live"),
                    )
                })
                .collect(),
            ..Default::default()
        };
        let group = &mut config.groups[0];
        group.layout = landscape;
        group.portrait_layout = GridLayout::P4;
        group.page = 0;
        group.focus = Some(2);
        group.portrait_page = 2;
        group.portrait_focus = Some(8);
        config
    }

    /// Turning the wall keeps each orientation's own page and cursor.
    ///
    /// Ten cameras fill one landscape 4x4, two 3x3 pages, and three portrait
    /// columns of four. A page and a focus remembered on the third portrait
    /// page used to be clamped by the landscape count when the file was read,
    /// so the wall came back on the first page (or the second on a narrower
    /// grid). Now the two views are separate, and one cannot cut the other
    /// short - including when the two grids disagree about how many pages the
    /// same channels make.
    #[test]
    fn each_orientation_keeps_its_own_page_and_cursor() {
        for landscape in [GridLayout::G4x4, GridLayout::G3x3] {
            let config = ten_cameras_on_both_walls(landscape);
            let written = config.to_json().unwrap();
            let read = AppConfig::from_json(&written).unwrap();
            assert_eq!(read.group().page, 0, "{landscape:?} landscape page");
            assert_eq!(read.group().focus, Some(2), "{landscape:?} landscape cursor");
            assert_eq!(read.group().portrait_page, 2, "{landscape:?} portrait page");
            assert_eq!(read.group().portrait_focus, Some(8), "{landscape:?} portrait cursor");
        }
    }

    /// A page past even the finer grid is still put back on the last page, on
    /// both sides, and the cursor follows that side's own grid.
    #[test]
    fn a_page_past_both_grids_is_still_clamped() {
        let mut config = ten_cameras_on_both_walls(GridLayout::G4x4);
        config.groups[0].page = 99;
        config.groups[0].portrait_page = 99;
        let read = AppConfig::from_json(&config.to_json().unwrap()).unwrap();
        assert_eq!(read.group().page, 0, "one landscape 4x4 page");
        assert_eq!(read.group().portrait_page, 2, "three portrait pages, so the last is two");
        assert_eq!(read.group().portrait_focus, Some(8));
    }

    /// A file written before the portrait view existed has only one page and
    /// one cursor: both sides inherit them, which was the view the viewer
    /// actually left. The raw keys decide, because a zero in the parsed struct
    /// could just be the field's default.
    #[test]
    fn an_old_configuration_inherits_its_only_view() {
        let config = ten_cameras_on_both_walls(GridLayout::G3x3);
        let mut raw: serde_json::Value = serde_json::from_str(&config.to_json().unwrap()).unwrap();
        let group = &mut raw["groups"][0];
        let object = group.as_object_mut().unwrap();
        object.insert("page".into(), serde_json::json!(1));
        object.insert("focus".into(), serde_json::json!(5));
        object.remove("portrait_page");
        object.remove("portrait_focus");
        let read = AppConfig::from_json(&raw.to_string()).unwrap();
        assert_eq!(read.group().page, 1, "landscape page is read as written");
        assert_eq!(read.group().focus, Some(5));
        assert_eq!(read.group().portrait_page, 1, "and the old view is inherited");
        assert_eq!(read.group().portrait_focus, Some(5));
    }

    /// A file that does name the portrait keys keeps them even when both are
    /// zero - a first page is a real page, not a missing field.
    #[test]
    fn an_explicit_first_page_is_not_overwritten_by_migration() {
        let mut config = ten_cameras_on_both_walls(GridLayout::G4x4);
        config.groups[0].page = 0;
        config.groups[0].portrait_page = 0;
        let read = AppConfig::from_json(&config.to_json().unwrap()).unwrap();
        assert_eq!(read.group().portrait_page, 0);
    }

    /// The oldest shape had no groups at all: its top-level page and focus are
    /// folded into the first group before the portrait view inherits them.
    #[test]
    fn a_flat_configuration_inherits_the_folded_view() {
        let config = ten_cameras_on_both_walls(GridLayout::G3x3);
        let mut raw: serde_json::Value = serde_json::from_str(&config.to_json().unwrap()).unwrap();
        let view = raw["groups"][0].clone();
        let object = raw.as_object_mut().unwrap();
        object.remove("groups");
        object.insert("layout".into(), view["layout"].clone());
        object.insert("page".into(), serde_json::json!(1));
        object.insert("focus".into(), serde_json::json!(5));
        let read = AppConfig::from_json(&raw.to_string()).unwrap();
        assert_eq!(read.group().page, 1);
        assert_eq!(read.group().portrait_page, 1, "the folded view is inherited");
        assert_eq!(read.group().portrait_focus, Some(5));
    }

    /// The first run of a fresh install starts on the defaults and leaves them
    /// on disk, so the settings on screen have a file behind them.
    #[test]
    fn a_first_run_leaves_a_configuration_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        assert!(!path.exists());

        let config = AppConfig::load_or_default(&path);

        assert_eq!(config.version, CONFIG_VERSION);
        assert!(path.exists(), "the run writes the file it started from");
        assert_eq!(AppConfig::load(&path).unwrap(), config);
    }

    /// A file that is there but unreadable is the user's: the viewer starts on
    /// the defaults, and the file is not overwritten with them.
    #[test]
    fn a_broken_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "{ not json").unwrap();

        let config = AppConfig::load_or_default(&path);

        assert_eq!(config, AppConfig::default());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{ not json",
            "the file is the user's, not the defaults' to replace"
        );

        // An empty file is the shape a crash between the rename and the bytes
        // reaching the disk leaves behind, and it is the one worth being afraid
        // of: it parses as nothing, so the wall comes up with no cameras on it.
        // `save` syncs the bytes before the rename for that reason; reading one
        // is still not the defaults' business to overwrite.
        std::fs::write(&path, "").unwrap();
        assert_eq!(AppConfig::load_or_default(&path), AppConfig::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "", "left as it was");
    }

    /// The shell's idle time is turned into a `Duration` where it is read, and
    /// that conversion panics on a value a clock cannot hold. A document is only
    /// text, so the value is brought into range when it is normalised rather
    /// than trusted.
    #[test]
    fn the_idle_time_is_kept_where_a_clock_can_hold_it() {
        let mut config = AppConfig {
            chrome_idle_secs: f32::INFINITY,
            ..Default::default()
        };
        config.normalize();
        assert_eq!(config.chrome_idle_secs, 0.0, "an infinity is no idle time");

        config.chrome_idle_secs = -3.0;
        config.normalize();
        assert_eq!(config.chrome_idle_secs, 0.0);

        config.chrome_idle_secs = 1.0e30;
        config.normalize();
        assert_eq!(config.chrome_idle_secs, 600.0);

        config.chrome_idle_secs = 2.5;
        config.normalize();
        assert_eq!(config.chrome_idle_secs, 2.5, "a value in range is left alone");
    }

    /// The configuration carries the cameras' credentials in clear, so it is
    /// written where only the account that wrote it can read it - not the 0644 a
    /// plain write takes from the umask.
    #[cfg(unix)]
    #[test]
    fn the_configuration_is_readable_by_its_owner_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        AppConfig::default().save(&path).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // The copy of the version it replaced holds the same credentials, so it
        // is written the same way.
        AppConfig::default().save(&path).unwrap();
        let previous = dir.path().join("config.json.prev");
        let mode = std::fs::metadata(&previous).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the copy is private too");
    }

    /// The version a save replaces is kept: an unreadable configuration then
    /// costs one save of history instead of the cameras.
    #[test]
    fn a_save_keeps_the_version_it_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let previous = dir.path().join("config.json.prev");

        let first = AppConfig {
            chrome_idle_secs: 5.0,
            ..Default::default()
        };
        first.save(&path).unwrap();
        assert!(!previous.exists(), "the first save has no version to keep");

        let mut second = first.clone();
        second.chrome_idle_secs = 9.0;
        second.save(&path).unwrap();

        assert_eq!(AppConfig::load(&path).unwrap().chrome_idle_secs, 9.0);
        assert_eq!(
            AppConfig::load(&previous).unwrap().chrome_idle_secs,
            5.0,
            "the version the save replaced"
        );
    }

    /// A configuration that cannot be read is answered with the copy of the
    /// version it replaced, and the broken file is left where it is.
    #[test]
    fn an_unreadable_configuration_falls_back_to_the_version_it_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");

        let first = AppConfig {
            chrome_idle_secs: 5.0,
            ..Default::default()
        };
        first.save(&path).unwrap();
        let mut second = first.clone();
        second.chrome_idle_secs = 9.0;
        second.save(&path).unwrap();

        std::fs::write(&path, "").unwrap();
        let recovered = AppConfig::load_or_default(&path);

        assert_eq!(recovered.chrome_idle_secs, 5.0, "the version before the last save");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "",
            "the broken file is the user's, and the recovery does not write over it"
        );
    }

    /// The copy an import leaves behind is the last resort: older than the one
    /// the last save kept, and still better than a wall with no cameras on it.
    #[test]
    fn an_import_copy_is_the_last_resort() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");

        let before_import = AppConfig {
            chrome_idle_secs: 3.0,
            ..Default::default()
        };
        // What `App::back_up_configuration` writes before it adopts a document.
        before_import.save_copy(dir.path().join("config.json.bak")).unwrap();

        let mut imported = before_import.clone();
        imported.chrome_idle_secs = 7.0;
        imported.save(&path).unwrap();
        std::fs::write(&path, "{ half a document").unwrap();

        assert_eq!(
            AppConfig::load_or_default(&path).chrome_idle_secs,
            3.0,
            "the import copy, with no save of its own to prefer"
        );
    }

    /// Once a save has kept a copy of its own, that copy is the newer of the two
    /// and the one a broken configuration comes back to.
    #[test]
    fn the_copy_the_last_save_kept_wins_over_the_import_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");

        let before_import = AppConfig {
            chrome_idle_secs: 3.0,
            ..Default::default()
        };
        before_import.save_copy(dir.path().join("config.json.bak")).unwrap();

        let mut imported = before_import.clone();
        imported.chrome_idle_secs = 7.0;
        imported.save(&path).unwrap();

        let mut later = imported.clone();
        later.chrome_idle_secs = 11.0;
        later.save(&path).unwrap();
        std::fs::write(&path, "{ half a document").unwrap();

        assert_eq!(
            AppConfig::load_or_default(&path).chrome_idle_secs,
            7.0,
            "the version the last save replaced, not the import's copy"
        );
    }

    /// A JSON document that is not a configuration - the user picked the wrong
    /// file, or picked an export this build cannot read - is refused, rather
    /// than read as a configuration with no cameras in it and take the wall
    /// down with it.
    #[test]
    fn a_json_document_that_is_not_a_configuration_is_refused() {
        assert!(AppConfig::from_json(r#"{"name":"thing","version":3}"#).is_err());
        assert!(AppConfig::from_json(r#"[1, 2, 3]"#).is_err());
        assert!(AppConfig::from_json(r#""config.json""#).is_err());
    }

    /// The two audio device names are the only place a machine's own hardware
    /// is written down, and a configuration from before they existed has
    /// neither: both must read back as "the system's default".
    #[test]
    fn the_audio_devices_default_to_the_system() {
        let config: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(config.audio_output, None);
        assert_eq!(config.audio_input, None);

        let config = AppConfig {
            audio_output: Some("plughw:CARD=PCH,DEV=3".to_string()),
            audio_input: Some("KT USB Audio".to_string()),
            ..Default::default()
        };
        let text = serde_json::to_string(&config).unwrap();
        let back: AppConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(back.audio_output.as_deref(), Some("plughw:CARD=PCH,DEV=3"));
        assert_eq!(back.audio_input.as_deref(), Some("KT USB Audio"));
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut config = AppConfig {
            groups: vec![Group { layout: GridLayout::G3x3, page: 1, ..Group::default() }],
            autostart: true,
            ..Default::default()
        };
        // Two pages of channels so that page 1 survives normalization.
        for index in 0..12 {
            config.upsert_camera(CameraSource::new(
                format!("cam {index}"),
                format!("rtsp://10.0.0.{index}/live"),
            ));
        }
        config.save(&path).unwrap();
        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.group().layout, GridLayout::G3x3);
        assert_eq!(loaded.group().page, 1);
        assert!(loaded.autostart);
        assert_eq!(loaded.cameras.len(), 12);
    }

    /// The wall only ever sees the active group's cameras.
    #[test]
    fn the_wall_shows_the_active_group_only() {
        let mut config = AppConfig::default();
        config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));
        let second = config.add_group(String::new());
        config.active_group = second;
        config.upsert_camera(CameraSource::new("gate", "rtsp://10.0.0.2/live"));

        assert_eq!(config.group_camera_count(0), 1);
        assert_eq!(config.group_camera_count(second), 1);
        assert_eq!(config.active_cameras().len(), 1);
        assert_eq!(config.active_cameras()[0].name, "gate");

        config.active_group = 0;
        assert_eq!(config.active_cameras()[0].name, "door");
    }

    /// A place on the wall is a place in the active group's enabled cameras,
    /// not a place in the file, and the two agree only while the wall is on the
    /// first group and every camera before the one meant is enabled. Reading a
    /// cell index straight out of `cameras` is what once made the portrait
    /// aspect picker list the built-in group's cameras whatever wall was up;
    /// `active_slots` is the crossing that fixes it.
    #[test]
    fn a_place_on_the_wall_is_a_slot_in_the_file() {
        let mut config = AppConfig::default();
        config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));
        let mut shed = CameraSource::new("shed", "rtsp://10.0.0.2/live");
        shed.enabled = false;
        config.upsert_camera(shed);
        config.upsert_camera(CameraSource::new("gate", "rtsp://10.0.0.3/live"));
        let night = config.add_group("Night".to_string());
        config.active_group = night;
        config.upsert_camera(CameraSource::new("yard", "rtsp://10.0.0.4/live"));
        config.active_group = 0;

        // The wall is door then gate. Gate is the second place on it but the
        // third entry in the file: the disabled shed sits between them, and a
        // file index of 1 would name it instead.
        assert_eq!(config.active_cameras().iter().map(|camera| camera.name.as_str()).collect::<Vec<_>>(), vec!["door", "gate"]);
        assert_eq!(config.active_slots(), vec![0, 2]);
        assert_eq!(config.cameras[1].name, "shed");
        assert!(!config.cameras[1].enabled);

        // Another wall is its own list again: the only place on it is the
        // fourth entry in the file, and nothing ahead of it belongs there.
        config.active_group = night;
        assert_eq!(config.active_slots(), vec![3]);
        assert_eq!(config.active_cameras()[0].name, "yard");
    }

    /// The same camera may sit in two groups, one entry each: adding it to a
    /// second group does not rewrite the first, and an import into the group it
    /// is already in still updates that one.
    #[test]
    fn the_same_camera_can_be_in_two_groups() {
        let mut config = AppConfig::default();
        let first = config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));
        let group = config.add_group(String::new());
        config.active_group = group;
        let second = config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));

        assert_ne!(first, second);
        assert_eq!(config.cameras.len(), 2);
        assert_eq!(config.group_camera_count(0), 1);
        assert_eq!(config.group_camera_count(group), 1);

        let again = config.upsert_camera(CameraSource::new("door renamed", "rtsp://10.0.0.1/live"));
        assert_eq!(again, second);
        assert_eq!(config.cameras.len(), 2);
    }

    /// A configuration written before groups kept its layout at the top level.
    /// Loading one must fold it into the first group rather than reset the grid
    /// someone chose.
    #[test]
    fn a_flat_layout_folds_into_the_first_group() {
        let config = AppConfig::from_json(r#"{"version":1,"layout":"3x3","cameras":[]}"#).unwrap();
        assert_eq!(config.active_group, 0);
        assert_eq!(config.groups.len(), 1, "the built-in group stands");
        assert_eq!(config.groups[0].layout, GridLayout::G3x3);
    }

    /// A group's order is its own: reordering one leaves the other groups' work
    /// where it was. The camera entries themselves never move; only the order
    /// the wall and the list read changes.
    #[test]
    fn a_reorder_moves_only_the_active_group() {
        let mut config = AppConfig::default();
        let a = config.upsert_camera(CameraSource::new("a", "rtsp://10.0.0.1/live"));
        let b = config.upsert_camera(CameraSource::new("b", "rtsp://10.0.0.2/live"));
        let group = config.add_group(String::new());
        config.active_group = group;
        let x = config.upsert_camera(CameraSource::new("x", "rtsp://10.0.0.3/live"));
        let file_order = |config: &AppConfig| -> Vec<String> {
            config.cameras.iter().map(|camera| camera.id.clone()).collect()
        };

        // The second group's single camera cannot move; the first group's two
        // are untouched by it.
        assert!(!config.set_group_order(&[b.clone(), a.clone()]));
        assert_eq!(config.groups[group].order, Vec::<String>::new());
        assert_eq!(file_order(&config), vec![a.clone(), b.clone(), x.clone()]);

        // Swapping the first group's order changes that group alone.
        config.active_group = 0;
        assert!(config.set_group_order(&[b.clone(), a.clone()]));
        assert_eq!(config.groups[0].order, vec![b.clone(), a.clone()]);
        assert_eq!(config.groups[group].order, Vec::<String>::new());
        assert_eq!(file_order(&config), vec![a, b, x]);
    }

    /// The built-in group stands; removing another takes its cameras with it and
    /// renumbers the groups that followed.
    #[test]
    fn removing_a_group_takes_its_cameras_and_renumbers_the_rest() {
        let mut config = AppConfig::default();
        config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));
        let night = config.add_group("Night".to_string());
        config.active_group = night;
        config.upsert_camera(CameraSource::new("gate", "rtsp://10.0.0.2/live"));
        let yard = config.add_group("Yard".to_string());
        config.active_group = yard;
        config.upsert_camera(CameraSource::new("shed", "rtsp://10.0.0.3/live"));

        // The built-in group is never removed.
        assert!(!config.remove_group(0));
        assert_eq!(config.groups.len(), 3);

        // Removing a group before the one on the wall pulls the active index
        // down with it: the wall keeps showing the same group, and its cameras
        // followed it onto the new index.
        assert!(config.remove_group(night));
        assert_eq!(config.groups.len(), 2);
        assert_eq!(config.groups[1].name, "Yard");
        assert_eq!(config.active_group, 1);
        assert_eq!(config.active_cameras()[0].name, "shed");

        // The removed group's camera went with it.
        assert!(config.cameras.iter().all(|camera| camera.name != "gate"));
        assert_eq!(config.cameras.len(), 2);

        // Removing the group the wall is on falls back to the built-in one.
        assert!(config.remove_group(1));
        assert_eq!(config.groups.len(), 1);
        assert_eq!(config.active_group, 0);
        assert_eq!(config.cameras.len(), 1);
        assert_eq!(config.active_cameras()[0].name, "door");
    }

    /// Making a group the default swaps it into the built-in slot: it is the
    /// first group and stays on the wall, the old first takes its place, and
    /// the cameras move with their groups.
    #[test]
    fn a_group_can_be_made_the_default() {
        let mut config = AppConfig::default();
        config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));
        let night = config.add_group("Night".to_string());
        config.active_group = night;
        config.upsert_camera(CameraSource::new("gate", "rtsp://10.0.0.2/live"));

        // The built-in slot has nothing to swap with.
        assert!(!config.set_default_group(0));
        assert!(config.set_default_group(night));

        assert_eq!(config.groups[0].name, "Night");
        assert_eq!(config.groups[night].name, "");
        assert_eq!(config.active_group, 0, "the wall stays on the group made the default");
        assert_eq!(config.active_cameras()[0].name, "gate");

        // The cameras moved with their groups.
        assert_eq!(config.group_camera_count(0), 1);
        assert_eq!(config.group_camera_count(night), 1);
        config.active_group = night;
        assert_eq!(config.active_cameras()[0].name, "door");
    }

    /// A camera that names a group which is not there lands on the built-in one
    /// rather than disappearing: nothing draws a group that does not exist.
    #[test]
    fn a_camera_in_a_group_that_is_not_there_lands_on_the_built_in_one() {
        let data = r#"{"cameras":[{"id":"a","name":"a","host":"10.0.0.1",
            "rtsp_main":"rtsp://10.0.0.1/live","group":5}]}"#;
        let mut config: AppConfig = serde_json::from_str(data).unwrap();
        config.normalize();

        assert_eq!(config.groups.len(), 1);
        assert_eq!(config.cameras[0].group, 0);
        assert_eq!(config.active_cameras().len(), 1);
    }

    /// An older config file written before the language field existed must
    /// still load, and the interface must default to auto-detection rather
    /// than a language named by an empty string.
    #[test]
    fn a_configuration_without_a_language_defaults_to_auto() {
        let config: AppConfig = serde_json::from_str(r#"{"version":1}"#).unwrap();
        assert_eq!(config.language, "auto");
    }

    #[test]
    fn backoff_grows_and_is_capped() {
        let policy = ReconnectPolicy { jitter: 0.0, ..Default::default() };
        assert_eq!(policy.delay_for(1, false, 0), Duration::from_millis(1_000));
        assert!(policy.delay_for(3, false, 0) > policy.delay_for(2, false, 0));
        assert!(policy.delay_for(30, false, 0) <= Duration::from_millis(30_000));
    }

    #[test]
    fn retry_budget_is_respected() {
        let policy = ReconnectPolicy { max_attempts: 3, ..Default::default() };
        assert!(policy.should_retry(3));
        assert!(!policy.should_retry(4));
    }

    #[test]
    fn upsert_replaces_same_url() {
        let mut config = AppConfig::default();
        let first = config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));
        let second = config.upsert_camera(CameraSource::new("door renamed", "rtsp://10.0.0.1/live"));
        assert_eq!(first, second);
        assert_eq!(config.cameras.len(), 1);
        assert_eq!(config.cameras[0].name, "door renamed");
    }

    /// The same camera reached with its credentials in the URL, a default port
    /// spelled out and a trailing slash is still the same camera.
    #[test]
    fn upsert_matches_the_same_stream_written_differently() {
        let mut config = AppConfig::default();
        let first = config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));
        let second =
            config.upsert_camera(CameraSource::new("door renamed", "rtsp://admin:secret@10.0.0.1:554/live/"));

        assert_eq!(first, second);
        assert_eq!(config.cameras.len(), 1);
        assert_eq!(config.cameras[0].name, "door renamed");
    }

    /// Two streams of one device are two cameras: the normalisation must not
    /// collapse them onto the device's address.
    #[test]
    fn upsert_keeps_two_streams_of_one_host_apart() {
        let mut config = AppConfig::default();
        let main = config.upsert_camera(CameraSource::new("main", "rtsp://10.0.0.1/Streaming/Channels/101"));
        let sub = config.upsert_camera(CameraSource::new("sub", "rtsp://10.0.0.1/Streaming/Channels/102"));

        assert_ne!(main, sub);
        assert_eq!(config.cameras.len(), 2);
    }

    /// A re-import refreshes what the device reported and keeps what the user
    /// chose here. The display mode and the tags are the ones an import carries
    /// no value for, so they are the ones a wholesale replace reset.
    #[test]
    fn upsert_keeps_the_choices_an_import_cannot_make() {
        use crate::model::{RtspTransport, TileAspect};

        let mut config = AppConfig::default();
        let id = config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));
        let camera = config.find_camera_mut(&id).unwrap();
        camera.aspect = TileAspect::Ratio16x9;
        camera.transport = RtspTransport::Udp;
        camera.tags = vec!["gate".to_string()];
        camera.enabled = false;

        // What a discovery refresh hands in: the same device, its fields filled
        // from the answer, and every choice above at its default.
        let again = config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));

        assert_eq!(again, id);
        assert_eq!(config.cameras.len(), 1);
        let camera = config.find_camera(&id).unwrap();
        assert_eq!(camera.aspect, TileAspect::Ratio16x9, "the display mode survives");
        assert_eq!(camera.transport, RtspTransport::Udp, "the transport survives");
        assert_eq!(camera.tags, vec!["gate".to_string()], "the tags survive");
        assert!(!camera.enabled, "a camera switched off stays off");
    }

    /// The same camera in a second group is an entry of its own: an import
    /// carries the identifier the entry in the first group already holds, so the
    /// new entry is given one of its own. Two entries sharing an id would only
    /// be distinguishable by their group, which an id-only lookup does not see.
    #[test]
    fn a_camera_added_to_a_second_group_gets_its_own_identifier() {
        let mut config = AppConfig::default();
        let mut first = CameraSource::new("door", "rtsp://10.0.0.1/live");
        first.id = "shared".to_string();
        let first_id = config.upsert_camera(first);
        assert_eq!(first_id, "shared");

        let group = config.add_group(String::new());
        config.active_group = group;
        let mut again = CameraSource::new("door", "rtsp://10.0.0.1/live");
        again.id = "shared".to_string();
        let second_id = config.upsert_camera(again);

        assert_ne!(second_id, first_id, "the second entry cannot reuse the first's id");
        assert_eq!(config.cameras.len(), 2);
        assert_eq!(usize::from(config.find_camera(&first_id).unwrap().group), 0);
        assert_eq!(usize::from(config.find_camera(&second_id).unwrap().group), group);
    }

    /// A configuration written before entries got identifiers of their own can
    /// hold two entries sharing one, one per group; the group-scoped lookup
    /// tells them apart, which the identifier-only one cannot.
    #[test]
    fn a_group_scoped_lookup_tells_apart_entries_sharing_an_identifier() {
        let mut config = AppConfig::default();
        let group = config.add_group(String::new());
        let mut first = CameraSource::new("door", "rtsp://10.0.0.1/live");
        first.id = "shared".to_string();
        let mut second = first.clone();
        second.group = group as u8;
        config.cameras.push(first);
        config.cameras.push(second);

        assert_eq!(usize::from(config.find_camera("shared").unwrap().group), 0);
        assert_eq!(
            usize::from(config.find_camera_in_group("shared", group).unwrap().group),
            group
        );
        assert!(config.find_camera_in_group("shared", group + 1).is_none());
    }

    /// The same camera imported into a second group is a new entry there, and
    /// the one the first group holds keeps its own name, address and settings:
    /// the refresh `upsert_camera` offers is scoped to the group the wall is on.
    #[test]
    fn importing_into_a_second_group_leaves_the_first_groups_entry_alone() {
        let mut config = AppConfig::default();
        let first_id = config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));

        let group = config.add_group(String::new());
        config.active_group = group;
        // An import carries the identifier and the stream name it read from the
        // first group; both are already taken there.
        let mut again = CameraSource::new("door renamed", "rtsp://10.0.0.1/live");
        again.id = first_id.clone();
        let second_id = config.upsert_camera(again);

        assert_ne!(second_id, first_id, "the second group's entry is its own");
        let first = config.find_camera(&first_id).unwrap();
        assert_eq!(first.name, "door", "the first group's entry keeps its name");
        assert_eq!(usize::from(first.group), 0);
        let second = config.find_camera(&second_id).unwrap();
        assert_eq!(second.name, "door renamed");
        assert_eq!(usize::from(second.group), group);
    }

    /// Two groups holding the same camera are two entries; removing one group
    /// takes only the entry that belongs to it.
    #[test]
    fn removing_a_group_keeps_the_same_camera_in_another_one() {
        let mut config = AppConfig::default();
        let first_id = config.upsert_camera(CameraSource::new("door", "rtsp://10.0.0.1/live"));
        let group = config.add_group(String::new());
        config.active_group = group;
        let mut again = CameraSource::new("door", "rtsp://10.0.0.1/live");
        again.id = first_id.clone();
        let second_id = config.upsert_camera(again);
        assert_ne!(second_id, first_id);

        assert!(config.remove_group(group));
        assert!(config.find_camera(&first_id).is_some(), "the built-in group keeps its entry");
        assert!(config.find_camera(&second_id).is_none());
        assert_eq!(config.cameras.len(), 1);
    }

    /// The one order a rearranged list is written back as. An identifier that
    /// names no camera is skipped, an entry the list forgets keeps its place
    /// at the end, and the camera entries themselves never move.
    #[test]
    fn set_group_order_keeps_the_entries_it_was_not_given() {
        let mut config = AppConfig::default();
        let a = config.upsert_camera(CameraSource::new("a", "rtsp://10.0.0.1/live"));
        let b = config.upsert_camera(CameraSource::new("b", "rtsp://10.0.0.2/live"));
        let c = config.upsert_camera(CameraSource::new("c", "rtsp://10.0.0.3/live"));
        let file_ids = |config: &AppConfig| -> Vec<String> {
            config.cameras.iter().map(|camera| camera.id.clone()).collect()
        };

        assert!(config.set_group_order(&[c.clone(), a.clone(), b.clone()]));
        assert_eq!(config.group().order, vec![c.clone(), a.clone(), b.clone()]);
        assert_eq!(config.active_order(), vec![2, 0, 1]);
        assert_eq!(file_ids(&config), vec![a.clone(), b.clone(), c.clone()]);

        // The order that is already in place changes nothing.
        assert!(!config.set_group_order(&[c.clone(), a.clone(), b.clone()]));

        // A list that forgets an entry, and one that names a stranger: the
        // forgotten camera stays, at the end of the order.
        assert!(config.set_group_order(&[b.clone(), "nobody".to_string(), c.clone()]));
        assert_eq!(config.group().order, vec![b.clone(), c.clone(), a.clone()]);
        assert_eq!(config.active_order(), vec![1, 2, 0]);
        assert_eq!(file_ids(&config), vec![a.clone(), b.clone(), c.clone()]);

        // Rearranging back to the file order drops the key again.
        assert!(config.set_group_order(&[a.clone(), b.clone(), c.clone()]));
        assert!(config.group().order.is_empty());
    }

    /// The settings list shows the same order as the wall, disabled entries
    /// included; a wall drag only changes the enabled places of it.
    #[test]
    fn one_display_order_covers_the_wall_and_the_list() {
        let mut config = AppConfig::default();
        let a = config.upsert_camera(CameraSource::new("a", "rtsp://10.0.0.1/live"));
        let b = config.upsert_camera(CameraSource::new("b", "rtsp://10.0.0.2/live"));
        let c = config.upsert_camera(CameraSource::new("c", "rtsp://10.0.0.3/live"));
        let d = config.upsert_camera(CameraSource::new("d", "rtsp://10.0.0.4/live"));
        config.cameras[3].enabled = false;

        assert!(config.set_group_order(&[c.clone(), d.clone(), b.clone(), a.clone()]));
        assert_eq!(config.group_slots_in_display_order(0), vec![2, 3, 1, 0]);
        assert_eq!(config.active_order(), vec![2, 1, 0]);

        assert!(config.apply_wall_order(&[a.clone(), b.clone(), c.clone()]));
        assert_eq!(config.group().order, vec![a, d, b, c]);
        assert_eq!(config.group_slots_in_display_order(0), vec![0, 3, 1, 2]);
        assert_eq!(config.active_order(), vec![0, 1, 2]);
    }

    /// The settings list starts from what the wall shows, so moving a row
    /// afterwards edits that order instead of wiping it out.
    #[test]
    fn a_list_reorder_after_a_wall_drag_keeps_the_drag_order() {
        let mut config = AppConfig::default();
        let a = config.upsert_camera(CameraSource::new("a", "rtsp://10.0.0.1/live"));
        let b = config.upsert_camera(CameraSource::new("b", "rtsp://10.0.0.2/live"));
        let c = config.upsert_camera(CameraSource::new("c", "rtsp://10.0.0.3/live"));
        let d = config.upsert_camera(CameraSource::new("d", "rtsp://10.0.0.4/live"));
        let shown = |config: &AppConfig| -> Vec<String> {
            config
                .group_slots_in_display_order(0)
                .into_iter()
                .map(|slot| config.cameras[slot].id.clone())
                .collect()
        };

        assert!(config.apply_wall_order(&[b.clone(), a.clone(), c.clone()]));
        assert_eq!(shown(&config), vec![b.clone(), a.clone(), c.clone(), d.clone()]);

        let mut moved = shown(&config);
        moved.swap(0, 2);
        assert!(config.set_group_order(&moved));
        assert_eq!(shown(&config), vec![c, a, b, d.clone()]);
        assert_eq!(config.active_order(), vec![2, 0, 1, 3]);
    }

    #[test]
    fn a_swap_order_is_kept_only_when_somebody_swapped() {
        let fresh = AppConfig::default();
        assert!(!fresh.to_json().unwrap().contains("\"order\""));

        let mut config = AppConfig::default();
        let a = config.upsert_camera(CameraSource::new("a", "rtsp://10.0.0.1/live"));
        let b = config.upsert_camera(CameraSource::new("b", "rtsp://10.0.0.2/live"));
        let c = config.upsert_camera(CameraSource::new("c", "rtsp://10.0.0.3/live"));
        assert!(config.active_order().is_empty(), "never swapped is identity");

        // A hand-edited order repeats one and names a stranger; normalising
        // keeps the first occurrence of each real id and appends what is left.
        config.group_mut().order = vec![c.clone(), a.clone(), "nobody".to_owned(), c.clone()];
        config.normalize();
        assert_eq!(config.group().order, vec![c.clone(), a.clone(), b.clone()]);
        assert_eq!(config.active_order(), vec![2, 0, 1]);
        assert_eq!(config.active_order_ids(), vec![c.clone(), a.clone(), b.clone()]);
        assert_eq!(config.ids_for_order(&config.active_order()), vec![c.clone(), a.clone(), b.clone()]);

        // Clearing it really clears: normalise must not refill an empty list.
        config.group_mut().order.clear();
        config.normalize();
        assert!(config.group().order.is_empty());
        assert!(!config.to_json().unwrap().contains("\"order\""));

        // A list rearrangement writes the same order a wall drag would.
        config.group_mut().order = vec![c.clone(), a.clone(), b.clone()];
        assert!(config.set_group_order(&[b.clone(), c.clone(), a.clone()]));
        assert_eq!(config.group().order, vec![b.clone(), c.clone(), a.clone()]);
    }

    /// The two switches are invisible until someone turns them on: a wall
    /// that never did keeps the configuration file it had, with none of the new
    /// keys in it, and a document that does name them is read back.
    #[test]
    fn the_layout_keys_stay_out_of_a_configuration_that_never_used_them() {
        let fresh = AppConfig::default();
        let json = fresh.to_json().unwrap();
        assert!(!json.contains("\"per_page_layouts\""), "the switch must not be written while off");
        assert!(!json.contains("\"multi_window\""), "the window switch must not be written while off");
        assert!(!json.contains("\"page_layouts\""), "no page was set apart");

        let legacy = AppConfig::from_json(r#"{"version":1,"cameras":[]}"#).unwrap();
        assert!(!legacy.per_page_layouts);
        assert!(!legacy.multi_window);

        let turned_on = AppConfig::from_json(r#"{"version":1,"cameras":[],"per_page_layouts":true}"#).unwrap();
        // A phone keeps per-page layouts: they are pages the one wall already
        // has, no window needed. Only the window switch is parked there.
        assert!(turned_on.per_page_layouts);
        assert!(!turned_on.multi_window);

        // The two switches are independent: a hand written file asking for
        // windows with one grid for every page is honoured as written.
        let windows_only = AppConfig::from_json(r#"{"version":1,"cameras":[],"multi_window":true}"#).unwrap();
        #[cfg(not(target_os = "android"))]
        {
            assert!(windows_only.multi_window);
            assert!(!windows_only.per_page_layouts);
        }
        #[cfg(target_os = "android")]
        assert!(!windows_only.multi_window);
    }

    /// Per-page grids are an asset: they survive a save and a load, the empty
    /// tail that means "nothing was ever set apart" is trimmed away, and a grid
    /// that no longer tiles is dropped instead of being drawn.
    #[test]
    fn per_page_grids_round_trip_are_capped_and_drop_the_broken_ones() {
        let mut config = AppConfig { per_page_layouts: true, ..Default::default() };
        // The first page is the group's base, never an override; a stray index
        // zero is dropped on load rather than written back.
        config.group_mut().page_layouts = vec![Some(GridLayout::G1x1), Some(GridLayout::G3x3), None, Some(GridLayout::N10)];
        let json = config.to_json().unwrap();
        assert!(json.contains("page_layouts"));
        let restored = AppConfig::from_json(&json).unwrap();
        assert_eq!(
            restored.group().page_layouts,
            vec![None, Some(GridLayout::G3x3), None, Some(GridLayout::N10)]
        );

        let mut plain = AppConfig::default();
        plain.group_mut().page_layouts = vec![Some(GridLayout::G1x1), None, None];
        plain.normalize();
        // Index zero is never an override, and the empty tail is trimmed.
        assert_eq!(plain.group().page_layouts, vec![]);

        // A hand-edited file: a custom grid that no longer tiles becomes `None`,
        // and a list longer than pages can be is capped.
        let broken: GridLayout = serde_json::from_str(
            r#"{"custom":{"cols":2,"rows":2,"count":1,"cells":[{"col":0,"row":0,"col_span":1,"row_span":1}]}}"#,
        )
        .unwrap();
        assert!(!broken.is_valid());
        let mut hand_edited = AppConfig::default();
        hand_edited.group_mut().page_layouts = vec![Some(broken), Some(GridLayout::G2x2)];
        hand_edited.group_mut().page_layouts.extend(
            std::iter::repeat(Some(GridLayout::G1x1)).take(MAX_PAGES + 8),
        );
        hand_edited.normalize();
        let layouts = &hand_edited.group().page_layouts;
        assert!(layouts.len() <= MAX_PAGES);
        assert_eq!(layouts[0], None);
        assert_eq!(layouts[1], Some(GridLayout::G2x2));
    }

    /// A page kept by the per-page grids survives a load: the count it is
    /// clamped against is walked through those grids, not divided by the base
    /// one - which would pull a wall left on the last page back to the first.
    /// Only a desk can hold these pages: a phone has no second window to put
    /// them in, and normalising its document turns the mode off.
    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_page_kept_by_the_per_page_grids_is_clamped_against_them() {
        let mut config = AppConfig { per_page_layouts: true, ..Default::default() };
        for index in 0..10 {
            let id = format!("cam{index}");
            config.upsert_camera(CameraSource::new(id.clone(), format!("rtsp://10.0.0.{index}/live")));
        }
        // The base is the first page's grid (2x2); a second 2x2 page makes
        // three pages in all, the last holding the two cameras left over.
        config.group_mut().layout = GridLayout::G2x2;
        config.group_mut().page_layouts = vec![None, Some(GridLayout::G2x2)];
        config.group_mut().page = 2;
        config.group_mut().focus = None;
        config.normalize();
        assert_eq!(config.group().page, 2, "the third page exists through the 2x2 pages");
        assert_eq!(config.group().focus, Some(8), "a cursor with no cell starts the page");

        // A page with an entry of its own changes the count: four cameras on
        // the first page and sixteen on the second hold all ten in two pages.
        config.group_mut().layout = GridLayout::G2x2;
        config.group_mut().page_layouts = vec![None, Some(GridLayout::G4x4)];
        config.group_mut().page = 9;
        config.group_mut().focus = None;
        config.normalize();
        assert_eq!(config.group().page, 1, "two pages, so the last one");
        assert_eq!(config.group().focus, Some(4), "and it starts after the 2x2");

        // Off: only the base grid counts, so a 2x2 base still has three pages
        // and the second one stays. The per-page grids themselves are kept.
        config.per_page_layouts = false;
        config.normalize();
        assert_eq!(config.group().page, 1);
    }

    /// The remember switch for the main window's geometry: absent keys mean
    /// off, and the switch survives a write and a read while off stays out of
    /// the file.
    #[test]
    fn remember_window_geometry_round_trips() {
        let fresh = AppConfig::default();
        assert!(!fresh.remember_window_geometry);
        let json = fresh.to_json().unwrap();
        assert!(!json.contains("\"remember_window_geometry\""), "the switch is not written while off");
        let legacy = AppConfig::from_json(r#"{"version":1,"cameras":[]}"#).unwrap();
        assert!(!legacy.remember_window_geometry);
        let set = AppConfig::from_json(
            r#"{"version":1,"cameras":[],"remember_window_geometry":true}"#,
        )
        .unwrap();
        assert!(set.remember_window_geometry);
        let back = AppConfig::from_json(&set.to_json().unwrap()).unwrap();
        assert!(back.remember_window_geometry);
    }

    /// The XWayland switch: off by default and left out of the file while off,
    /// read back when the viewer turned it on, and absent from older files.
    #[test]
    fn use_xwayland_round_trips() {
        let fresh = AppConfig::default();
        assert!(!fresh.use_xwayland);
        let json = fresh.to_json().unwrap();
        assert!(!json.contains("\"use_xwayland\""), "the switch is not written while off");
        let legacy = AppConfig::from_json(r#"{"version":1,"cameras":[]}"#).unwrap();
        assert!(!legacy.use_xwayland);
        let set = AppConfig::from_json(r#"{"version":1,"cameras":[],"use_xwayland":true}"#).unwrap();
        assert!(set.use_xwayland);
        let back = AppConfig::from_json(&set.to_json().unwrap()).unwrap();
        assert!(back.use_xwayland);
    }

    /// The pause while minimized: off by default and left out of the file while
    /// off, read back when the viewer turned it on, absent from older files.
    #[test]
    fn pause_when_minimized_round_trips() {
        let fresh = AppConfig::default();
        assert!(!fresh.pause_when_minimized);
        let json = fresh.to_json().unwrap();
        assert!(!json.contains("\"pause_when_minimized\""), "the switch is not written while off");
        let legacy = AppConfig::from_json(r#"{"version":1,"cameras":[]}"#).unwrap();
        assert!(!legacy.pause_when_minimized);
        let set = AppConfig::from_json(r#"{"version":1,"cameras":[],"pause_when_minimized":true}"#).unwrap();
        assert!(set.pause_when_minimized);
        let back = AppConfig::from_json(&set.to_json().unwrap()).unwrap();
        assert!(back.pause_when_minimized);
    }
}
