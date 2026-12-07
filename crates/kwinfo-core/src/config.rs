//! The user's settings, kept in `config.toml` in the XDG configuration directory:
//! `~/.config/kwinfo/config.toml` on Linux (and
//! `~/Library/Application Support/io.github.kywa92.kwinfo/config.toml` when developing
//! on macOS).
//!
//! Per-sensor settings are keyed by [`ChannelId`] and per-device settings by [`DeviceId`].
//! Both stay the same across reboots, so the settings follow the hardware. Every field
//! has a default, unknown keys are ignored, and entries that only hold defaults are left
//! out of the file, which keeps it short and readable by older and newer KWinfo versions:
//!
//! ```toml
//! [general]
//! temperature_unit = "Celsius"
//! show_hidden = false
//!
//! [theme]
//! mode = "auto"
//!
//! [polling]
//! interval_ms = 1000
//!
//! [columns.average]
//! visible = false
//!
//! [window]
//! width = 780.0
//! height = 720.0
//!
//! [graphs]
//! mode = "auto"
//! history_minutes = 60
//!
//! [[graphs.open]]
//! channel = "cpu:0/temp.package"
//! span_s = 600
//! autofit = false
//! width = 520.0
//! height = 190.0
//!
//! [devices."cpu:0"]
//! collapsed_groups = ["Thread Usage"]
//!
//! [logging]
//! interval_ms = 2000
//! sensors = "marked"
//!
//! [services]
//! pinned = ["system:jellyfin.service", "app:1000:firefox_firefox"]
//!
//! [channels."cpu:0/clock.core0"]
//! label = "P-core 0"
//! color = "#ff8c00"
//! hidden = true
//! log = true
//! tray = true
//!
//! [channels."cpu:0/clock.core0".alert]
//! above = 4900.0
//! notify = true
//! ```

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::Context as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::format::TemperatureUnit;
use crate::model::{Channel, ChannelId, DeviceId};

/// The polling period when the user has not chosen one.
pub const DEFAULT_INTERVAL_MS: u64 = 1000;

/// The file name inside the configuration directory.
pub const FILE_NAME: &str = "config.toml";

/// Everything KWinfo remembers between runs. See the module documentation for the file
/// layout.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: General,
    pub theme: ThemeSettings,
    pub polling: Polling,
    #[serde(skip_serializing_if = "Columns::is_default")]
    pub columns: Columns,
    #[serde(skip_serializing_if = "WindowSettings::is_default")]
    pub window: WindowSettings,
    #[serde(skip_serializing_if = "Graphs::is_default")]
    pub graphs: Graphs,
    #[serde(skip_serializing_if = "LoggingSettings::is_default")]
    pub logging: LoggingSettings,
    #[serde(skip_serializing_if = "ServicesSettings::is_default")]
    pub services: ServicesSettings,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub devices: BTreeMap<DeviceId, DeviceSettings>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub channels: BTreeMap<ChannelId, ChannelSettings>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub temperature_unit: TemperatureUnit,
    /// Lists hidden sensors anyway, greyed out, so that they can be un-hidden.
    pub show_hidden: bool,
}

/// The theme setting. `Auto` follows the desktop's dark/light preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Auto,
    Dark,
    Light,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 3] = [ThemeMode::Auto, ThemeMode::Dark, ThemeMode::Light];

    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::Auto => "Follow system",
            ThemeMode::Dark => "Dark",
            ThemeMode::Light => "Light",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeSettings {
    pub mode: ThemeMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Polling {
    /// Time between two sampling ticks.
    pub interval_ms: u64,
}

impl Default for Polling {
    fn default() -> Self {
        Self {
            interval_ms: DEFAULT_INTERVAL_MS,
        }
    }
}

/// The columns of the Sensor Status table, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Column {
    Sensor,
    Current,
    Minimum,
    Maximum,
    Average,
}

impl Column {
    pub const ALL: [Column; 5] = [
        Column::Sensor,
        Column::Current,
        Column::Minimum,
        Column::Maximum,
        Column::Average,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Column::Sensor => "Sensor",
            Column::Current => "Current",
            Column::Minimum => "Minimum",
            Column::Maximum => "Maximum",
            Column::Average => "Average",
        }
    }

    /// The value columns can be hidden; the Sensor column is always shown.
    pub fn can_hide(self) -> bool {
        self != Column::Sensor
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnSettings {
    #[serde(skip_serializing_if = "is_true")]
    pub visible: bool,
    /// Width in points; `None` means the built-in default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
}

impl Default for ColumnSettings {
    fn default() -> Self {
        Self {
            visible: true,
            width: None,
        }
    }
}

impl ColumnSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Columns {
    #[serde(skip_serializing_if = "ColumnSettings::is_default")]
    pub sensor: ColumnSettings,
    #[serde(skip_serializing_if = "ColumnSettings::is_default")]
    pub current: ColumnSettings,
    #[serde(skip_serializing_if = "ColumnSettings::is_default")]
    pub minimum: ColumnSettings,
    #[serde(skip_serializing_if = "ColumnSettings::is_default")]
    pub maximum: ColumnSettings,
    #[serde(skip_serializing_if = "ColumnSettings::is_default")]
    pub average: ColumnSettings,
}

impl Columns {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn get(&self, column: Column) -> &ColumnSettings {
        match column {
            Column::Sensor => &self.sensor,
            Column::Current => &self.current,
            Column::Minimum => &self.minimum,
            Column::Maximum => &self.maximum,
            Column::Average => &self.average,
        }
    }

    pub fn get_mut(&mut self, column: Column) -> &mut ColumnSettings {
        match column {
            Column::Sensor => &mut self.sensor,
            Column::Current => &mut self.current,
            Column::Minimum => &mut self.minimum,
            Column::Maximum => &mut self.maximum,
            Column::Average => &mut self.average,
        }
    }

    pub fn is_visible(&self, column: Column) -> bool {
        !column.can_hide() || self.get(column).visible
    }

    /// The columns to show, in display order. Always starts with [`Column::Sensor`].
    pub fn visible(&self) -> impl Iterator<Item = Column> + '_ {
        Column::ALL.into_iter().filter(|&c| self.is_visible(c))
    }

    /// Forgets every width the user dragged, keeping visibility.
    pub fn reset_widths(&mut self) {
        for column in Column::ALL {
            self.get_mut(column).width = None;
        }
    }
}

/// The main window's last size, in points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
}

impl WindowSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn size(&self) -> Option<[f32; 2]> {
        Some([self.width?, self.height?])
    }
}

/// How graphs are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphMode {
    /// Separate windows, except on Wayland: there the desktop, not the application,
    /// decides where windows go, so graphs are shown inside the main window instead.
    #[default]
    Auto,
    /// Every graph in its own window.
    Windows,
    /// All graphs in a panel on the right of the main window.
    Panel,
}

impl GraphMode {
    pub const ALL: [GraphMode; 3] = [GraphMode::Auto, GraphMode::Windows, GraphMode::Panel];

    pub fn label(self) -> &'static str {
        match self {
            GraphMode::Auto => "Automatic",
            GraphMode::Windows => "Separate windows",
            GraphMode::Panel => "Inside the main window",
        }
    }
}

/// The history lengths offered in the settings, in minutes.
pub const HISTORY_MINUTES_CHOICES: [u32; 4] = [10, 30, 60, 120];
/// How much history each sensor keeps until the user chooses otherwise.
pub const DEFAULT_HISTORY_MINUTES: u32 = 60;
/// The most readings kept per sensor whatever the history length and polling period
/// (four hours at one reading a second), which bounds memory use.
pub const MAX_HISTORY_POINTS: usize = 14_400;
/// The time spans a graph can show, in seconds.
pub const SPAN_CHOICES_S: [u32; 6] = [60, 300, 600, 1800, 3600, 7200];
/// The time span of a new graph.
pub const DEFAULT_SPAN_S: u32 = 600;

/// Graph settings and the graphs that are open.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Graphs {
    pub mode: GraphMode,
    /// How much history every sensor keeps for its graph, in minutes.
    pub history_minutes: u32,
    /// Width of the graph panel inside the main window, in points; `None` is the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_width: Option<f32>,
    /// The open graphs, in the order they were opened.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub open: Vec<GraphEntry>,
}

impl Default for Graphs {
    fn default() -> Self {
        Self {
            mode: GraphMode::Auto,
            history_minutes: DEFAULT_HISTORY_MINUTES,
            panel_width: None,
            open: Vec::new(),
        }
    }
}

impl Graphs {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The history length in seconds.
    pub fn history_s(&self) -> u32 {
        self.history_minutes.clamp(1, 24 * 60) * 60
    }

    /// The points each sensor keeps at polling period `interval_ms`: the history length,
    /// bounded by [`MAX_HISTORY_POINTS`].
    pub fn history_points(&self, interval_ms: u64) -> usize {
        let points = u64::from(self.history_s()) * 1000 / interval_ms.max(1);
        (points as usize).clamp(2, MAX_HISTORY_POINTS)
    }

    pub fn entry(&self, id: &ChannelId) -> Option<&GraphEntry> {
        self.open.iter().find(|g| &g.channel == id)
    }

    /// Drops entries without a sensor and repeated ones (a hand-edited file may have them).
    fn prune(&mut self) {
        let mut seen = HashSet::new();
        self.open
            .retain(|g| !g.channel.as_str().is_empty() && seen.insert(g.channel.clone()));
    }
}

/// One open graph.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphEntry {
    pub channel: ChannelId,
    /// How much time the graph shows, in seconds.
    pub span_s: u32,
    /// The y range follows the readings ("Auto Fit"); otherwise it is fixed.
    pub autofit: bool,
    /// The fixed y range, in the channel's base unit (°C, V, W, bytes, ...). `None` uses
    /// the default for the kind of reading, or the range shown when Auto Fit went off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y_max: Option<f64>,
    /// The graph window's inner size, in points.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    /// The graph window's position, in points, on desktops that let applications place
    /// their windows (not on Wayland).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
}

impl Default for GraphEntry {
    fn default() -> Self {
        Self::new(ChannelId::from_raw(""))
    }
}

impl GraphEntry {
    /// A graph of `channel` with the default time span, following its readings.
    pub fn new(channel: ChannelId) -> Self {
        Self {
            channel,
            span_s: DEFAULT_SPAN_S,
            autofit: true,
            y_min: None,
            y_max: None,
            width: None,
            height: None,
            x: None,
            y: None,
        }
    }

    pub fn size(&self) -> Option<[f32; 2]> {
        Some([self.width?, self.height?])
    }

    pub fn position(&self) -> Option<[f32; 2]> {
        Some([self.x?, self.y?])
    }
}

/// Settings of one device (a group row of the table).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceSettings {
    #[serde(skip_serializing_if = "is_false")]
    pub collapsed: bool,
    /// Sub-groups ([`Channel::group`]) the user collapsed, by name.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub collapsed_groups: BTreeSet<String>,
    /// "Disable monitoring" for the whole device: none of its channels is polled.
    #[serde(skip_serializing_if = "is_false")]
    pub disabled: bool,
}

impl DeviceSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The CSV log intervals offered, in milliseconds; 0 means every reading.
pub const LOG_INTERVAL_CHOICES_MS: [u64; 7] = [0, 1000, 2000, 5000, 10_000, 30_000, 60_000];

/// Which sensors the CSV log covers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogSensors {
    /// Every sensor the table lists: not hidden, not disabled.
    #[default]
    Visible,
    /// The sensors marked with "Log this sensor".
    Marked,
}

impl LogSensors {
    pub const ALL: [LogSensors; 2] = [LogSensors::Visible, LogSensors::Marked];

    pub fn label(self) -> &'static str {
        match self {
            LogSensors::Visible => "Every listed sensor",
            LogSensors::Marked => "Marked sensors only",
        }
    }
}

/// CSV logging (PLAN.md section 2, item 9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingSettings {
    /// Where the CSV files go; `None` is [`default_log_folder`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
    /// Time between rows; 0 means every reading. Never shorter than the polling period.
    pub interval_ms: u64,
    pub sensors: LogSensors,
    /// Start a new file every day (UTC).
    pub rotate_daily: bool,
    /// Start logging whenever KWinfo starts.
    pub autostart: bool,
}

impl Default for LoggingSettings {
    fn default() -> Self {
        Self {
            folder: None,
            interval_ms: 1000,
            sensors: LogSensors::Visible,
            rotate_daily: false,
            autostart: false,
        }
    }
}

impl LoggingSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The folder in effect.
    pub fn folder(&self) -> PathBuf {
        self.folder
            .clone()
            .or_else(default_log_folder)
            .unwrap_or_else(|| PathBuf::from("kwinfo-logs"))
    }
}

/// The Services view (PLAN.md section 4.5).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServicesSettings {
    /// The services shown as groups of the sensor table, by service key
    /// (`system:nginx.service`, `app:1000:org.gnome.Nautilus`), in the order pinned.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<String>,
}

impl ServicesSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn is_pinned(&self, key: &str) -> bool {
        self.pinned.iter().any(|k| k == key)
    }

    /// Pins or unpins a service. Returns whether that changed anything.
    pub fn set_pinned(&mut self, key: &str, pinned: bool) -> bool {
        match (pinned, self.is_pinned(key)) {
            (true, false) => self.pinned.push(key.to_string()),
            (false, true) => self.pinned.retain(|k| k != key),
            _ => return false,
        }
        true
    }
}

/// `logs` in KWinfo's data directory: `~/.local/share/kwinfo/logs` on Linux.
pub fn default_log_folder() -> Option<PathBuf> {
    directories::ProjectDirs::from("io.github", "kywa92", "kwinfo")
        .map(|dirs| dirs.data_dir().join("logs"))
}

/// A sensor's alert thresholds, in its base unit (°C, V, W, ...).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertSettings {
    /// Alert while the reading is above this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub above: Option<f64>,
    /// Alert while the reading is below this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub below: Option<f64>,
    /// Show a desktop notification when the alert starts.
    pub notify: bool,
}

impl Default for AlertSettings {
    fn default() -> Self {
        Self {
            above: None,
            below: None,
            notify: true,
        }
    }
}

impl AlertSettings {
    /// At least one threshold is set.
    pub fn is_set(&self) -> bool {
        self.above.is_some() || self.below.is_some()
    }
}

/// Settings of one sensor (a row of the table).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelSettings {
    /// The user's name for the row, replacing the backend's label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The user's colour for the row (and later its graph), stored once for both themes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<Rgb>,
    /// Not listed, and counted in the window title's "[N value(s) hidden]".
    #[serde(skip_serializing_if = "is_false")]
    pub hidden: bool,
    /// "Disable monitoring": the channel is not polled.
    #[serde(skip_serializing_if = "is_false")]
    pub disabled: bool,
    /// "Log this sensor": in the CSV log when it covers marked sensors only.
    #[serde(skip_serializing_if = "is_false")]
    pub log: bool,
    /// "Add to tray": its value is an icon in the system tray.
    #[serde(skip_serializing_if = "is_false")]
    pub tray: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alert: Option<AlertSettings>,
}

impl ChannelSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Config {
    /// Parses a configuration file's contents.
    pub fn from_toml(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    /// The file contents for this configuration, without default-only entries.
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        let mut pruned = self.clone();
        pruned.prune();
        toml::to_string(&pruned)
    }

    pub fn channel(&self, id: &ChannelId) -> Option<&ChannelSettings> {
        self.channels.get(id)
    }

    pub fn device(&self, id: &DeviceId) -> Option<&DeviceSettings> {
        self.devices.get(id)
    }

    /// Changes a channel's settings through `f`. An entry left with only defaults is
    /// removed, so the configuration never grows from toggling a setting back and forth.
    pub fn update_channel<R>(
        &mut self,
        id: &ChannelId,
        f: impl FnOnce(&mut ChannelSettings) -> R,
    ) -> R {
        let entry = self.channels.entry(id.clone()).or_default();
        let result = f(entry);
        if entry.is_default() {
            self.channels.remove(id);
        }
        result
    }

    /// Changes a device's settings through `f`; see [`Config::update_channel`].
    pub fn update_device<R>(
        &mut self,
        id: &DeviceId,
        f: impl FnOnce(&mut DeviceSettings) -> R,
    ) -> R {
        let entry = self.devices.entry(id.clone()).or_default();
        let result = f(entry);
        if entry.is_default() {
            self.devices.remove(id);
        }
        result
    }

    /// The row label: the user's name if they gave one, else the backend's.
    pub fn label_of<'a>(&'a self, channel: &'a Channel) -> &'a str {
        self.channel(&channel.id)
            .and_then(|c| c.label.as_deref())
            .unwrap_or(&channel.label)
    }

    pub fn color_of(&self, id: &ChannelId) -> Option<Rgb> {
        self.channel(id).and_then(|c| c.color)
    }

    pub fn is_hidden(&self, id: &ChannelId) -> bool {
        self.channel(id).is_some_and(|c| c.hidden)
    }

    /// Whether the channel is switched off itself.
    pub fn is_channel_disabled(&self, id: &ChannelId) -> bool {
        self.channel(id).is_some_and(|c| c.disabled)
    }

    pub fn is_device_disabled(&self, id: &DeviceId) -> bool {
        self.device(id).is_some_and(|d| d.disabled)
    }

    /// Whether the channel is not polled, because it or its device is switched off.
    pub fn is_disabled(&self, channel: &Channel) -> bool {
        self.is_channel_disabled(&channel.id) || self.is_device_disabled(&channel.device)
    }

    pub fn is_collapsed(&self, id: &DeviceId) -> bool {
        self.device(id).is_some_and(|d| d.collapsed)
    }

    pub fn is_group_collapsed(&self, id: &DeviceId, group: &str) -> bool {
        self.device(id)
            .is_some_and(|d| d.collapsed_groups.contains(group))
    }

    pub fn set_collapsed(&mut self, id: &DeviceId, collapsed: bool) {
        self.update_device(id, |d| d.collapsed = collapsed);
    }

    pub fn set_group_collapsed(&mut self, id: &DeviceId, group: &str, collapsed: bool) {
        self.update_device(id, |d| {
            if collapsed {
                d.collapsed_groups.insert(group.to_string());
            } else {
                d.collapsed_groups.remove(group);
            }
        });
    }

    /// Channels switched off one by one (not counting those of disabled devices).
    pub fn disabled_channels(&self) -> HashSet<ChannelId> {
        self.channels
            .iter()
            .filter(|(_, c)| c.disabled)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Sensors hidden from the table.
    pub fn hidden_channels(&self) -> HashSet<ChannelId> {
        self.channels
            .iter()
            .filter(|(_, c)| c.hidden)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Sensors marked "Log this sensor".
    pub fn logged_channels(&self) -> HashSet<ChannelId> {
        self.channels
            .iter()
            .filter(|(_, c)| c.log)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Sensors shown in the tray, in id order.
    pub fn tray_channels(&self) -> Vec<ChannelId> {
        self.channels
            .iter()
            .filter(|(_, c)| c.tray)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Sensors with an alert.
    pub fn alerts(&self) -> impl Iterator<Item = (&ChannelId, &AlertSettings)> {
        self.channels
            .iter()
            .filter_map(|(id, c)| Some((id, c.alert.as_ref().filter(|a| a.is_set())?)))
    }

    pub fn alert_of(&self, id: &ChannelId) -> Option<&AlertSettings> {
        self.channel(id)?.alert.as_ref().filter(|a| a.is_set())
    }

    pub fn disabled_devices(&self) -> HashSet<DeviceId> {
        self.devices
            .iter()
            .filter(|(_, d)| d.disabled)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Removes entries that only hold defaults, and graph entries that name no sensor
    /// or repeat one.
    pub fn prune(&mut self) {
        self.channels.retain(|_, c| !c.is_default());
        self.devices.retain(|_, d| !d.is_default());
        self.graphs.prune();
    }
}

/// A colour as the user picked it, written as `"#rrggbb"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

impl fmt::Display for Rgb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// Why a string is not an `#rrggbb` colour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseRgbError(String);

impl fmt::Display for ParseRgbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not a colour of the form #rrggbb", self.0)
    }
}

impl std::error::Error for ParseRgbError {}

impl FromStr for Rgb {
    type Err = ParseRgbError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let error = || ParseRgbError(s.to_string());
        let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(error());
        }
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| error());
        Ok(Self::new(byte(0)?, byte(2)?, byte(4)?))
    }
}

impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// The location of `config.toml`, and reading and writing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigFile {
    path: PathBuf,
}

impl ConfigFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// `config.toml` in KWinfo's directory under the platform's configuration directory
    /// (`$XDG_CONFIG_HOME/kwinfo`, by default `~/.config/kwinfo`, on Linux). `None` when
    /// the home directory is unknown.
    pub fn default_location() -> Option<Self> {
        directories::ProjectDirs::from("io.github", "kywa92", "kwinfo")
            .map(|dirs| Self::new(dirs.config_dir().join(FILE_NAME)))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the file. A file that does not exist yet is the default configuration.
    pub fn load(&self) -> anyhow::Result<Config> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(err) => {
                return Err(err).with_context(|| format!("reading {}", self.path.display()));
            }
        };
        Config::from_toml(&text).with_context(|| format!("parsing {}", self.path.display()))
    }

    /// Like [`ConfigFile::load`], but never fails. A file that cannot be read or parsed
    /// is renamed to `config.toml.bad`, so that the next save does not destroy what the
    /// user wrote, and the defaults are used. The second value explains what happened.
    pub fn load_or_default(&self) -> (Config, Option<String>) {
        match self.load() {
            Ok(config) => (config, None),
            Err(err) => {
                let aside = self.path.with_extension("toml.bad");
                let note = match fs::rename(&self.path, &aside) {
                    Ok(()) => format!(
                        "The settings file could not be used ({err:#}); it was kept as {} \
                         and the defaults are in effect.",
                        aside.display()
                    ),
                    Err(rename) => format!(
                        "The settings file could not be used ({err:#}) nor moved aside \
                         ({rename}); the defaults are in effect."
                    ),
                };
                tracing::warn!("{note}");
                (Config::default(), Some(note))
            }
        }
    }

    /// Writes `config` to the file, creating its directory. The new contents go to a
    /// temporary file that then replaces the old one, so a crash never leaves half a file.
    pub fn save(&self, config: &Config) -> anyhow::Result<()> {
        let text = config.to_toml().context("serialising the settings")?;
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let temporary = self.path.with_extension("toml.tmp");
        let write = || -> io::Result<()> {
            let mut file = fs::File::create(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temporary, &self.path)
        };
        write().with_context(|| format!("writing {}", self.path.display()))
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_true(value: &bool) -> bool {
    *value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;

    fn channel(key: &str) -> Channel {
        Channel::new(&DeviceId::new("cpu:0"), key, "Core #0 Clock", Kind::Clock)
    }

    #[test]
    fn the_default_configuration_writes_only_the_main_sections() {
        let text = Config::default().to_toml().unwrap();
        assert!(text.contains("[general]"), "{text}");
        assert!(text.contains("interval_ms = 1000"), "{text}");
        assert!(text.contains("mode = \"auto\""), "{text}");
        for absent in ["[columns", "[window", "[devices", "[channels"] {
            assert!(!text.contains(absent), "{absent} in {text}");
        }
        assert_eq!(Config::from_toml(&text).unwrap(), Config::default());
        assert_eq!(Config::from_toml("").unwrap(), Config::default());
    }

    #[test]
    fn per_sensor_settings_round_trip() {
        let mut config = Config::default();
        let clock = channel("clock.core0");
        config.update_channel(&clock.id, |c| {
            c.label = Some("P-core 0".into());
            c.color = Some(Rgb::new(0xff, 0x8c, 0x00));
            c.hidden = true;
        });
        config.update_channel(&ChannelId::from_raw("cpu:0/usage.cpu3"), |c| {
            c.disabled = true;
        });
        config.update_device(&DeviceId::new("hwmon:nct6793:nct6775.656"), |d| {
            d.collapsed = true;
            d.disabled = true;
        });
        config.set_group_collapsed(&DeviceId::new("cpu:0"), "Thread Usage", true);
        config.general.temperature_unit = TemperatureUnit::Fahrenheit;
        config.general.show_hidden = true;
        config.theme.mode = ThemeMode::Light;
        config.polling.interval_ms = 2000;
        config.columns.average.visible = false;
        config.columns.sensor.width = Some(280.0);
        config.window = WindowSettings {
            width: Some(900.0),
            height: Some(640.0),
        };

        let text = config.to_toml().unwrap();
        assert!(
            text.contains("[channels.\"cpu:0/clock.core0\"]"),
            "ids are quoted keys: {text}"
        );
        assert!(text.contains("color = \"#ff8c00\""), "{text}");
        assert!(text.contains("[columns.average]"), "{text}");
        assert!(!text.contains("[columns.current]"), "{text}");
        let back = Config::from_toml(&text).unwrap();
        assert_eq!(back, config);
        assert_eq!(back.label_of(&clock), "P-core 0");
        assert!(back.is_hidden(&clock.id));
        assert!(back.is_group_collapsed(&DeviceId::new("cpu:0"), "Thread Usage"));
        assert_eq!(
            back.disabled_channels(),
            HashSet::from([ChannelId::from_raw("cpu:0/usage.cpu3")])
        );
        assert_eq!(
            back.disabled_devices(),
            HashSet::from([DeviceId::new("hwmon:nct6793:nct6775.656")])
        );
        assert_eq!(back.window.size(), Some([900.0, 640.0]));
    }

    #[test]
    fn pinned_services_round_trip_in_order() {
        let mut config = Config::default();
        assert!(config.services.set_pinned("system:jellyfin.service", true));
        assert!(config.services.set_pinned("app:1000:firefox_firefox", true));
        assert!(!config.services.set_pinned("app:1000:firefox_firefox", true));
        let text = config.to_toml().unwrap();
        assert!(text.contains("[services]"), "{text}");
        let back = Config::from_toml(&text).unwrap();
        assert_eq!(
            back.services.pinned,
            ["system:jellyfin.service", "app:1000:firefox_firefox"]
        );
        assert!(back.services.is_pinned("system:jellyfin.service"));

        config.services.set_pinned("system:jellyfin.service", false);
        config
            .services
            .set_pinned("app:1000:firefox_firefox", false);
        assert!(!config.to_toml().unwrap().contains("[services]"));
    }

    #[test]
    fn unknown_keys_are_ignored_and_missing_ones_default() {
        let text = r#"
            future_section = { anything = 1 }

            [general]
            show_hidden = true
            start_minimised = true

            [channels."cpu:0/clock.core0"]
            hidden = true
            tray = true
        "#;
        let config = Config::from_toml(text).unwrap();
        assert!(config.general.show_hidden);
        assert_eq!(config.general.temperature_unit, TemperatureUnit::Celsius);
        assert_eq!(config.polling.interval_ms, DEFAULT_INTERVAL_MS);
        assert!(config.is_hidden(&ChannelId::from_raw("cpu:0/clock.core0")));
    }

    #[test]
    fn entries_back_at_their_defaults_disappear() {
        let mut config = Config::default();
        let id = ChannelId::from_raw("cpu:0/clock.core0");
        config.update_channel(&id, |c| c.hidden = true);
        assert!(config.channel(&id).is_some());
        config.update_channel(&id, |c| c.hidden = false);
        assert!(config.channel(&id).is_none());

        let device = DeviceId::new("cpu:0");
        config.set_group_collapsed(&device, "Core Clocks", true);
        config.set_collapsed(&device, true);
        config.set_group_collapsed(&device, "Core Clocks", false);
        assert!(config.is_collapsed(&device));
        config.set_collapsed(&device, false);
        assert!(config.devices.is_empty());

        config
            .channels
            .insert(id.clone(), ChannelSettings::default());
        config.prune();
        assert!(config.channels.is_empty());
    }

    #[test]
    fn device_switches_disable_their_channels() {
        let mut config = Config::default();
        let clock = channel("clock.core0");
        assert!(!config.is_disabled(&clock));
        config.update_device(&clock.device, |d| d.disabled = true);
        assert!(config.is_disabled(&clock));
        assert!(!config.is_channel_disabled(&clock.id));
    }

    #[test]
    fn colours_parse_and_print_as_hex() {
        assert_eq!("#FF8c00".parse(), Ok(Rgb::new(255, 140, 0)));
        assert_eq!(" 0a64c2 ".parse(), Ok(Rgb::new(10, 100, 194)));
        assert_eq!(Rgb::new(1, 2, 3).to_string(), "#010203");
        for bad in ["", "#fff", "#gg0000", "#ff00001", "#ff 000"] {
            assert!(bad.parse::<Rgb>().is_err(), "{bad:?}");
        }
        let error = Config::from_toml("[channels.\"a/b\"]\ncolor = \"red\"\n").unwrap_err();
        assert!(error.to_string().contains("#rrggbb"), "{error}");
    }

    #[test]
    fn columns_keep_the_sensor_column_and_the_display_order() {
        let mut columns = Columns::default();
        columns.sensor.visible = false;
        columns.minimum.visible = false;
        columns.average.width = Some(120.0);
        let visible: Vec<Column> = columns.visible().collect();
        assert_eq!(
            visible,
            vec![
                Column::Sensor,
                Column::Current,
                Column::Maximum,
                Column::Average
            ]
        );
        columns.reset_widths();
        assert_eq!(columns.average.width, None);
        assert!(
            !columns.minimum.visible,
            "visibility survives a width reset"
        );
    }

    #[test]
    fn files_save_atomically_and_load_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = ConfigFile::new(dir.path().join("nested/kwinfo/config.toml"));
        assert_eq!(
            file.load().unwrap(),
            Config::default(),
            "missing is default"
        );

        let mut config = Config::default();
        config.polling.interval_ms = 500;
        config.update_channel(&ChannelId::from_raw("cpu:0/temp"), |c| c.hidden = true);
        file.save(&config).unwrap();
        assert_eq!(file.load().unwrap(), config);
        assert!(!file.path().with_extension("toml.tmp").exists());
    }

    #[test]
    fn broken_files_are_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let file = ConfigFile::new(dir.path().join("config.toml"));
        fs::write(file.path(), "[general\nshow_hidden = maybe").unwrap();
        let (config, note) = file.load_or_default();
        assert_eq!(config, Config::default());
        let note = note.expect("the user is told");
        assert!(note.contains("config.toml.bad"), "{note}");
        assert!(dir.path().join("config.toml.bad").exists());
        assert!(!file.path().exists());

        let (_, note) = file.load_or_default();
        assert!(note.is_none(), "a missing file is not an error");
    }

    #[test]
    fn graphs_round_trip_and_stay_out_of_the_file_when_default() {
        assert!(!Config::default().to_toml().unwrap().contains("graphs"));

        let mut config = Config::default();
        config.graphs.mode = GraphMode::Panel;
        config.graphs.history_minutes = 30;
        config.graphs.panel_width = Some(420.0);
        let mut entry = GraphEntry::new(ChannelId::from_raw("cpu:0/temp.package"));
        entry.autofit = false;
        entry.y_min = Some(20.0);
        entry.y_max = Some(90.0);
        entry.width = Some(520.0);
        entry.height = Some(190.0);
        entry.x = Some(800.0);
        entry.y = Some(40.0);
        config.graphs.open.push(entry.clone());
        config
            .graphs
            .open
            .push(GraphEntry::new(ChannelId::from_raw("cpu:0/usage.total")));

        let text = config.to_toml().unwrap();
        assert!(text.contains("[[graphs.open]]"), "{text}");
        assert!(text.contains("mode = \"panel\""), "{text}");
        let back = Config::from_toml(&text).unwrap();
        assert_eq!(back.graphs, config.graphs);
        assert_eq!(back.graphs.entry(&entry.channel), Some(&entry));
        assert_eq!(entry.size(), Some([520.0, 190.0]));
        assert_eq!(entry.position(), Some([800.0, 40.0]));
    }

    #[test]
    fn hand_edited_graph_entries_are_cleaned_up() {
        let config = Config::from_toml(
            r#"
            [graphs]
            history_minutes = 10

            [[graphs.open]]
            channel = "cpu:0/temp1"

            [[graphs.open]]
            span_s = 60

            [[graphs.open]]
            channel = "cpu:0/temp1"
            span_s = 60
            "#,
        )
        .unwrap();
        assert_eq!(config.graphs.open.len(), 3, "parsing keeps everything");
        assert_eq!(config.graphs.open[0].span_s, DEFAULT_SPAN_S);
        assert!(config.graphs.open[0].autofit);
        let mut pruned = config.clone();
        pruned.prune();
        assert_eq!(pruned.graphs.open.len(), 1);
        assert_eq!(pruned.graphs.open[0].channel.as_str(), "cpu:0/temp1");
        assert_eq!(
            pruned.graphs.open[0].span_s, DEFAULT_SPAN_S,
            "the first entry wins"
        );
    }

    #[test]
    fn history_points_follow_the_polling_period_within_bounds() {
        let graphs = Graphs::default();
        assert_eq!(graphs.history_s(), 3600);
        assert_eq!(graphs.history_points(1000), 3600);
        assert_eq!(graphs.history_points(2000), 1800);
        assert_eq!(graphs.history_points(250), MAX_HISTORY_POINTS);
        let short = Graphs {
            history_minutes: 10,
            ..Graphs::default()
        };
        assert_eq!(short.history_points(5000), 120);
        let silly = Graphs {
            history_minutes: 0,
            ..Graphs::default()
        };
        assert_eq!(silly.history_s(), 60);
    }

    #[test]
    fn logging_tray_and_alerts_round_trip() {
        assert!(!Config::default().to_toml().unwrap().contains("logging"));
        let mut config = Config::default();
        config.logging.interval_ms = 2000;
        config.logging.sensors = LogSensors::Marked;
        config.logging.rotate_daily = true;
        let id = ChannelId::from_raw("cpu:0/temp.package");
        config.update_channel(&id, |c| {
            c.log = true;
            c.tray = true;
            c.alert = Some(AlertSettings {
                above: Some(90.0),
                below: None,
                notify: false,
            });
        });
        let text = config.to_toml().unwrap();
        assert!(text.contains("[logging]"), "{text}");
        assert!(text.contains("sensors = \"marked\""), "{text}");
        assert!(text.contains(".alert]"), "{text}");
        let back = Config::from_toml(&text).unwrap();
        assert_eq!(back, config);
        assert_eq!(back.logged_channels(), HashSet::from([id.clone()]));
        assert_eq!(back.tray_channels(), vec![id.clone()]);
        assert_eq!(back.alert_of(&id).and_then(|a| a.above), Some(90.0));
        assert_eq!(back.alerts().count(), 1);

        // An alert without thresholds is no alert, and clearing everything removes the entry.
        config.update_channel(&id, |c| {
            c.alert = Some(AlertSettings::default());
            c.log = false;
            c.tray = false;
        });
        assert_eq!(config.alerts().count(), 0);
        config.update_channel(&id, |c| c.alert = None);
        assert!(config.channels.is_empty());
    }

    #[test]
    fn the_log_folder_has_a_default() {
        let settings = LoggingSettings::default();
        assert_eq!(settings.interval_ms, 1000);
        assert!(settings.folder().ends_with("logs"));
        let custom = LoggingSettings {
            folder: Some(PathBuf::from("/tmp/kw")),
            ..LoggingSettings::default()
        };
        assert_eq!(custom.folder(), PathBuf::from("/tmp/kw"));
    }
}
