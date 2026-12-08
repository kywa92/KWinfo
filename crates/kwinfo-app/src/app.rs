//! The main window: the Sensor Status table, the quick filter, the bottom toolbar, the
//! settings dialog, and the glue to the sampler and the configuration file.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Frame, Key, KeyboardShortcut, Margin, Modifiers, RichText, TextEdit, ViewportCommand};
use kwinfo_core::services::{GpuClientSource, ServicesHandle};
use kwinfo_core::{
    BackendChoice, BackendSet, ChannelId, Config, ConfigFile, DeviceId, Sampler, SamplerConfig,
    Snapshot, ThemeMode,
};

use kwinfo_diag::action;

use crate::diagnostics::{self, ReportJob};
use crate::dialogs::{AlertDialog, ColorDialog, Outcome, RenameDialog};
use crate::graphs::{self, GraphHub};
use crate::helper::HelperJob;
use crate::icons::{self, Icon};
use crate::persist::Persistence;
use crate::self_usage::SelfUsage;
use crate::services::{self, ServiceAction, ServicesState, ServicesView};
use crate::settings::{SettingsState, SettingsTab};
use crate::system_theme::SystemTheme;
use crate::table::{self, TableAction, TableState, TableView};
use crate::theme::{self, Palette, ThemeTokens};
use crate::video::{self, VideoAction, VideoState, VideoView};

pub const TITLE: &str = "KWinfo – Sensor Status";
pub const APP_ID: &str = "io.github.kywa92.KWinfo";

/// The polling periods offered in the toolbar and the settings.
pub const POLLING_CHOICES_MS: [u64; 6] = [250, 500, 1000, 2000, 3000, 5000];
/// The window size until the user resizes it.
pub const DEFAULT_WINDOW_SIZE: [f32; 2] = [780.0, 720.0];
/// Opens the quick filter: Ctrl+F (Cmd+F on macOS).
pub const FILTER_SHORTCUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::F);
/// How long a confirmation such as "Copied 48.0 °C" stays in the toolbar.
const FLASH_FOR: Duration = Duration::from_secs(3);

/// What the main window shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MainView {
    /// The Sensor Status table.
    #[default]
    Sensors,
    /// Every service with the CPU, memory and GPU it uses.
    Services,
    /// The GPUs' engines and the processes decoding, encoding or transcoding video.
    Video,
}

impl MainView {
    pub fn label(self) -> &'static str {
        match self {
            MainView::Sensors => "Sensors",
            MainView::Services => "Services",
            MainView::Video => "Video",
        }
    }
}

/// How the application starts.
pub struct Startup {
    pub backend: BackendChoice,
    /// The settings in effect at start, usually loaded from `config_file`.
    pub config: Config,
    /// Where settings are saved; `None` keeps them in memory (tests, previews).
    pub config_file: Option<ConfigFile>,
    /// Problems to show the user, e.g. why the settings file could not be used.
    pub warnings: Vec<String>,
    /// Command line override of the polling period, for this run only.
    pub interval_ms: Option<u64>,
    /// Command line override of the theme, for this run only.
    pub theme: Option<ThemeMode>,
    /// Where "Save diagnostic report…" writes; `None` puts the report next to the log
    /// files, as `kwinfo-cli report` does.
    pub report_out: Option<PathBuf>,
    /// Replaces the helper (tests, previews): its handle and the helper program.
    pub helper: Option<(kwinfo_ipc::client::HelperHandle, Option<PathBuf>)>,
}

impl Startup {
    /// Default settings, kept in memory only.
    pub fn in_memory(backend: BackendChoice) -> Self {
        Self {
            backend,
            config: Config::default(),
            config_file: None,
            warnings: Vec::new(),
            interval_ms: None,
            theme: None,
            report_out: None,
            helper: None,
        }
    }
}

pub struct KwinfoApp {
    /// Shared with the graph windows, which egui draws in passes of their own.
    pub(crate) sampler: Arc<Sampler>,
    /// The open graphs, likewise shared.
    pub(crate) graphs: GraphHub,
    /// The panel scrolls to this graph next frame (just opened, or asked for again).
    pub(crate) graph_scroll_to: Option<ChannelId>,
    /// The session is Wayland: no window positions (see [`graphs::is_wayland`]).
    pub(crate) wayland: bool,
    /// The privileged helper's state, and the way to start or stop it.
    pub(crate) helper: kwinfo_ipc::client::HelperHandle,
    /// `kwinfo-helper` next to this executable, or installed (for Install and Run).
    pub(crate) helper_binary: Option<PathBuf>,
    pub(crate) helper_job: Option<HelperJob>,
    /// The last install or uninstall: what, and its output or error.
    pub(crate) helper_result: Option<(&'static str, Result<String, String>)>,
    /// Notes from the backends, shown when there is nothing else to show.
    notes: Vec<String>,
    /// Problems the user should know about (settings file); dismissable.
    warnings: Vec<String>,
    pub(crate) config: Config,
    pub(crate) persistence: Persistence,
    /// The theme in effect: the command line's choice until the user picks one.
    pub(crate) theme_mode: ThemeMode,
    /// The polling period in effect, likewise.
    pub(crate) interval_ms: u64,
    applied: Option<Palette>,
    system_theme: SystemTheme,
    pub(crate) table: TableState,
    pub(crate) settings: SettingsState,
    rename: Option<RenameDialog>,
    color: Option<ColorDialog>,
    sent_disabled: Option<(HashSet<ChannelId>, HashSet<DeviceId>)>,
    title: String,
    self_usage: SelfUsage,
    pub(crate) flash: Option<(String, Instant)>,
    pub(crate) snapshot: Arc<Snapshot>,
    report_out: Option<PathBuf>,
    report_job: Option<ReportJob>,
    /// The last diagnostic report's file, or why it could not be written.
    pub(crate) report_result: Option<Result<PathBuf, String>>,
    /// The user wants a CSV log; the sampler writes it.
    pub(crate) logging_on: bool,
    /// The log last asked of the sampler, to notice changes.
    pub(crate) sent_log_spec: Option<kwinfo_core::logging::LogSpec>,
    /// The Logging tab's folder field, as typed.
    pub(crate) log_folder_text: String,
    /// The alerts in progress.
    pub(crate) alerts: kwinfo_core::alerts::AlertTracker,
    /// The snapshot tick the alerts were last checked at.
    pub(crate) alert_tick: u64,
    pub(crate) alert_dialog: Option<AlertDialog>,
    /// Sensor values in the system tray.
    pub(crate) tray: crate::tray::TrayManager,
    /// The main window is hidden in the tray.
    pub(crate) window_hidden: bool,
    /// The tray problem last shown, so that it is shown once.
    pub(crate) tray_problem: Option<String>,
    /// Quit was asked for: closing the window must not hide it in the tray.
    pub(crate) quitting: bool,
    /// The per-service usage, and the way to pin services into the sensor table.
    pub(crate) services: ServicesHandle,
    /// What the main window shows.
    pub(crate) view: MainView,
    pub(crate) services_state: ServicesState,
    pub(crate) video_state: VideoState,
    /// The pinned services last told to the services backend, to notice changes.
    sent_pinned: Vec<String>,
    /// Whether the services backend was last told that the Services view, and the
    /// Video view, are on screen.
    sent_view_open: Option<(bool, bool)>,
}

impl KwinfoApp {
    pub fn new(cc: &eframe::CreationContext<'_>, startup: Startup) -> Self {
        let Startup {
            backend,
            config,
            config_file,
            warnings,
            interval_ms,
            theme,
            report_out,
            helper: helper_override,
        } = startup;
        let mut set = BackendSet::build(backend.clone());
        for note in &set.notes {
            tracing::info!("{note}");
        }
        let (helper, helper_binary) = match helper_override {
            Some(fixed) => fixed,
            None => (
                helper_for(&backend, &mut set),
                kwinfo_ipc::client::find_helper(),
            ),
        };
        // After the helper's backend, which fetches the GPU clients the services use.
        let services = services_for(&backend, &helper, &mut set);
        // Before the first tick, so that pinned services are in the first enumeration.
        services.set_pinned(&config.services.pinned);
        let sent_pinned = config.services.pinned.clone();
        let interval_ms = interval_ms.unwrap_or(config.polling.interval_ms);
        let sampler = Arc::new(Sampler::start(
            set.backends,
            SamplerConfig {
                interval: Duration::from_millis(interval_ms),
                history_capacity: config.graphs.history_points(interval_ms),
            },
        ));
        let graphs = GraphHub::new(&config.graphs.open);
        let ctx = cc.egui_ctx.clone();
        let repaint = graphs.clone();
        // The main window and every graph window show the new readings.
        sampler.set_on_tick(move || repaint.request_repaints(&ctx));
        theme::install(&cc.egui_ctx);
        let system_theme = SystemTheme::start(cc.egui_ctx.clone());
        let snapshot = sampler.snapshot();
        let config_autostart = config.logging.autostart;
        let log_folder_text = config
            .logging
            .folder
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let mut app = Self {
            sampler,
            graphs,
            graph_scroll_to: None,
            wayland: graphs::is_wayland(),
            helper,
            helper_binary,
            helper_job: None,
            helper_result: None,
            notes: set.notes,
            warnings,
            persistence: Persistence::new(config_file, &config),
            theme_mode: theme.unwrap_or(config.theme.mode),
            interval_ms,
            config,
            applied: None,
            system_theme,
            table: TableState::default(),
            settings: SettingsState::default(),
            rename: None,
            color: None,
            sent_disabled: None,
            title: TITLE.to_string(),
            self_usage: SelfUsage::new(),
            flash: None,
            snapshot,
            report_out,
            report_job: None,
            report_result: None,
            logging_on: config_autostart,
            sent_log_spec: None,
            log_folder_text,
            alerts: kwinfo_core::alerts::AlertTracker::new(),
            alert_tick: 0,
            alert_dialog: None,
            tray: crate::tray::TrayManager::new(cc.egui_ctx.clone()),
            window_hidden: false,
            tray_problem: None,
            quitting: false,
            services,
            view: MainView::default(),
            services_state: ServicesState::default(),
            video_state: VideoState::default(),
            sent_pinned,
            sent_view_open: None,
        };
        // Before the sampler's first tick, so disabled sensors are never read.
        app.sync_disabled();
        app
    }

    /// The settings as they are now (saved shortly after every change).
    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut Config {
        &mut self.config
    }

    pub fn table_state(&self) -> &TableState {
        &self.table
    }

    pub fn table_state_mut(&mut self) -> &mut TableState {
        &mut self.table
    }

    /// The sampler's latest snapshot.
    pub fn latest_snapshot(&self) -> Arc<Snapshot> {
        self.sampler.snapshot()
    }

    /// Opens or closes the settings window.
    pub fn set_settings_open(&mut self, open: bool) {
        if open != self.settings.open {
            if open {
                action!("settings.open", tab = self.settings.tab.label());
            } else {
                action!("settings.close");
            }
        }
        self.settings.open = open;
    }

    /// Opens or closes the quick filter; `via` says how, for the log.
    pub(crate) fn set_filter_open(&mut self, open: bool, via: &str) {
        if open == self.table.filter_open {
            if open {
                self.table.focus_filter = true;
            }
            return;
        }
        if open {
            action!("filter.open", via);
            self.table.open_filter();
        } else {
            action!("filter.close", via, filter = %self.table.filter);
            self.table.close_filter();
        }
    }

    /// The diagnostic report being written, or the outcome of the last one.
    pub fn report_result(&self) -> Option<&Result<PathBuf, String>> {
        self.report_result.as_ref()
    }

    /// Whether a diagnostic report is being written.
    pub fn report_running(&self) -> bool {
        self.report_job.is_some()
    }

    /// Starts writing a diagnostic report whose inventory is the current snapshot.
    pub(crate) fn save_report(&mut self, ctx: &egui::Context) {
        if self.report_job.is_some() {
            return;
        }
        action!("diagnostics.report");
        let mut inventory = diagnostics::inventory_text(&self.snapshot, &self.config);
        inventory.push_str(&diagnostics::helper_text(&self.helper.state()));
        self.report_result = None;
        self.report_job = Some(ReportJob::start(
            inventory,
            self.report_out.clone(),
            self.persistence.path().map(PathBuf::from),
            ctx.clone(),
        ));
    }

    fn poll_report(&mut self) {
        let Some(result) = self.report_job.as_ref().and_then(ReportJob::poll) else {
            return;
        };
        match &result {
            Ok(path) => action!("diagnostics.report_saved", path = %path.display()),
            Err(err) => tracing::warn!("the diagnostic report could not be written: {err}"),
        }
        self.report_job = None;
        self.report_result = Some(result);
    }

    pub fn set_settings_tab(&mut self, tab: SettingsTab) {
        self.settings.tab = tab;
    }

    /// What the main window shows.
    pub fn view(&self) -> MainView {
        self.view
    }

    /// Switches between the sensor table, the Services view and the Video view.
    pub fn set_view(&mut self, view: MainView) {
        if view != self.view {
            action!("view.switch", view = view.label());
            self.view = view;
        }
    }

    /// The per-service usage, as the services backend last collected it.
    pub fn services(&self) -> &ServicesHandle {
        &self.services
    }

    /// The Video view's sort order, selection and process trends.
    pub fn video_state(&self) -> &VideoState {
        &self.video_state
    }

    /// Adds a service to the sensor table or takes it out; `via` says how, for the log.
    pub(crate) fn set_service_pinned(&mut self, key: &str, on: bool, via: &str) {
        if !self.config.services.set_pinned(key, on) {
            return;
        }
        action!("service.pin", service = key, on, via);
        if !on {
            self.close_graphs_of(&kwinfo_core::services::device_id(key));
        }
        self.sync_pinned();
    }

    /// Tells the services backend which services are pinned, when that changed. The
    /// sampler then polls at once, so that the group comes or goes without waiting for
    /// the next poll.
    fn sync_pinned(&mut self) {
        if self.sent_pinned != self.config.services.pinned {
            self.services.set_pinned(&self.config.services.pinned);
            self.sent_pinned = self.config.services.pinned.clone();
            self.sampler.tick_now();
        }
    }

    /// Tells the services backend whether the Services or the Video view is on screen:
    /// only then does it read every service, or look for video work while nothing else
    /// asks for it. A view just opened is filled at once.
    fn sync_services_view(&mut self) {
        let shown = |view| self.view == view && !self.window_hidden;
        let open = (shown(MainView::Services), shown(MainView::Video));
        if self.sent_view_open != Some(open) {
            self.services.set_view_open(open.0);
            self.services.set_video_view_open(open.1);
            let opened = self
                .sent_view_open
                .is_none_or(|(services, video)| (open.0 && !services) || (open.1 && !video));
            if opened && (open.0 || open.1) {
                self.sampler.tick_now();
            }
            self.sent_view_open = Some(open);
        }
    }

    fn apply_service(&mut self, ctx: &egui::Context, action: ServiceAction) {
        match action {
            ServiceAction::Pin { key, on } => self.set_service_pinned(&key, on, "services view"),
            ServiceAction::ShowGraph { key, metric } => {
                self.set_service_pinned(&key, true, "graph");
                let id = kwinfo_core::services::channel_id(&key, metric);
                action!("service.show_graph", channel = %id);
                self.open_graph(ctx, &id);
                ctx.request_repaint();
            }
            ServiceAction::Copied(text) => self.flash(format!("Copied {text}")),
        }
    }

    fn apply_video(&mut self, ctx: &egui::Context, action: VideoAction) {
        match action {
            VideoAction::Service(action) => self.apply_service(ctx, action),
            VideoAction::OpenGraph(id) => {
                self.open_graph(ctx, &id);
                ctx.request_repaint();
            }
        }
    }

    /// The Sensors | Services switch at the top of the window.
    fn view_switch(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for (view, hint) in [
                (MainView::Sensors, "The hardware sensors"),
                (
                    MainView::Services,
                    "Every service and app with the CPU, memory and GPU it uses",
                ),
                (
                    MainView::Video,
                    "The GPUs' video engines, and which apps decode, encode or transcode \
                     video, how, and what it costs",
                ),
            ] {
                if ui
                    .selectable_label(self.view == view, view.label())
                    .on_hover_text(hint)
                    .clicked()
                {
                    self.set_view(view);
                }
            }
        });
    }

    /// The window title: hidden-value count, and on Linux KWinfo's own CPU use.
    pub fn window_title(&self) -> String {
        let mut title = TITLE.to_string();
        let hidden = table::hidden_count(&self.snapshot, &self.config);
        if hidden > 0 {
            title.push_str(&format!(" [{hidden} value(s) hidden]"));
        }
        if let Some(percent) = self.self_usage.percent() {
            title.push_str(&format!(" ({percent:.1}%)"));
        }
        title
    }

    pub(crate) fn tokens(&self) -> &'static ThemeTokens {
        ThemeTokens::for_palette(self.applied.unwrap_or(Palette::Dark))
    }

    fn effective_palette(&self, ctx: &egui::Context) -> Palette {
        match self.theme_mode {
            ThemeMode::Dark => Palette::Dark,
            ThemeMode::Light => Palette::Light,
            ThemeMode::Auto => self
                .system_theme
                .current()
                .or_else(|| ctx.system_theme().map(Palette::from_theme))
                .unwrap_or(Palette::Dark),
        }
    }

    /// The user picked a theme: it applies now and is saved.
    pub(crate) fn set_theme_mode(&mut self, mode: ThemeMode) {
        action!("settings.theme", mode = ?mode);
        self.theme_mode = mode;
        self.config.theme.mode = mode;
    }

    /// The user picked a polling period: it applies now and is saved.
    pub(crate) fn set_interval(&mut self, ms: u64) {
        action!("settings.polling", interval_ms = ms);
        self.interval_ms = ms;
        self.config.polling.interval_ms = ms;
        self.sampler.set_interval(Duration::from_millis(ms));
        self.sync_history_capacity();
    }

    /// Shows `text` in the toolbar for a few seconds.
    pub(crate) fn flash(&mut self, text: impl Into<String>) {
        self.flash = Some((text.into(), Instant::now()));
    }

    /// Saves and closes the window.
    pub(crate) fn quit(&mut self, ctx: &egui::Context) {
        action!("app.quit");
        self.quitting = true;
        self.persistence.flush(&self.config);
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    /// Tells the sampler which sensors not to poll, when that changed.
    fn sync_disabled(&mut self) {
        let wanted = (
            self.config.disabled_channels(),
            self.config.disabled_devices(),
        );
        if self.sent_disabled.as_ref() != Some(&wanted) {
            self.sampler
                .set_disabled(wanted.0.clone(), wanted.1.clone());
            self.sent_disabled = Some(wanted);
        }
    }

    fn remember_window_size(&mut self, ctx: &egui::Context) {
        let (rect, maximized, fullscreen) = ctx.input(|i| {
            let viewport = i.viewport();
            (viewport.inner_rect, viewport.maximized, viewport.fullscreen)
        });
        if maximized == Some(true) || fullscreen == Some(true) {
            return;
        }
        if let Some(rect) = rect.filter(|r| r.is_positive()) {
            let size = rect.size().round();
            if self.config.window.size() != Some([size.x, size.y]) {
                self.config.window.width = Some(size.x);
                self.config.window.height = Some(size.y);
            }
        }
    }

    /// Shows or hides the main window (from the tray). Wayland cannot hide windows, so
    /// there the window is minimised instead.
    pub(crate) fn show_window(&mut self, ctx: &egui::Context, show: bool) {
        action!("window.tray", visible = show);
        if self.wayland {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(!show));
        } else {
            ctx.send_viewport_cmd(ViewportCommand::Visible(show));
        }
        if show {
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        self.window_hidden = !show;
    }

    /// Handles what the user did in the tray, then brings the tray items up to date.
    fn sync_tray(&mut self, ctx: &egui::Context, snapshot: &Snapshot) {
        for event in self.tray.events() {
            match event {
                crate::tray::TrayEvent::Toggle => self.show_window(ctx, self.window_hidden),
                crate::tray::TrayEvent::Show => self.show_window(ctx, true),
                crate::tray::TrayEvent::Hide => self.show_window(ctx, false),
                crate::tray::TrayEvent::Remove(id) => {
                    action!("sensor.tray", channel = %id, on = false, via = "tray");
                    self.config.update_channel(&id, |c| c.tray = false);
                }
                crate::tray::TrayEvent::Quit => self.quit(ctx),
            }
        }
        let temperature = self.config.general.temperature_unit;
        let wanted: Vec<crate::tray::TrayView> = self
            .config
            .tray_channels()
            .into_iter()
            .filter_map(|id| {
                let (device, entry) = snapshot.devices.iter().find_map(|d| {
                    d.channels
                        .iter()
                        .find(|c| c.channel.id == id)
                        .map(|c| (d, c))
                })?;
                let c = &entry.channel;
                let value = entry.stats.current();
                let title = self.config.label_of(c).to_string();
                Some(crate::tray::TrayView {
                    tooltip: format!(
                        "{} · {}",
                        kwinfo_core::format_value(value, c.unit, c.decimals, temperature),
                        device.device.label
                    ),
                    text: crate::tray::tray_text(value, c.unit, temperature),
                    color: self.config.color_of(&id).map_or_else(
                        || crate::theme::DARK.graph_color(c.kind),
                        |rgb| egui::Color32::from_rgb(rgb.r, rgb.g, rgb.b),
                    ),
                    title,
                    channel: id,
                })
            })
            .collect();
        let any = !wanted.is_empty();
        self.tray.sync(wanted, self.window_hidden);
        // Say once why tray items are missing (no tray host on GNOME, not Linux).
        let problem = self.tray.problem().filter(|_| any).map(str::to_string);
        if problem != self.tray_problem {
            if let Some(problem) = &problem {
                self.flash(problem.clone());
            }
            self.tray_problem = problem;
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let dialog_open = self.rename.is_some() || self.color.is_some();
        if !dialog_open && ctx.input_mut(|i| i.consume_shortcut(&FILTER_SHORTCUT)) {
            self.set_filter_open(true, "shortcut");
        }
        if self.table.filter_open && !dialog_open && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.set_filter_open(false, "escape");
        }
    }

    fn apply(&mut self, ctx: &egui::Context, action: TableAction, snapshot: &Snapshot) {
        match action {
            TableAction::ShowGraph(id) => {
                action!("sensor.show_graph", channel = %id);
                self.open_graph(ctx, &id);
                ctx.request_repaint();
            }
            TableAction::Rename(id) => {
                if let Some(entry) = snapshot.find(&id) {
                    let current = self.config.label_of(&entry.channel).to_string();
                    self.rename = Some(RenameDialog::new(id, &entry.channel.label, &current));
                }
            }
            TableAction::PickColor(id) => {
                if let Some(entry) = snapshot.find(&id) {
                    let tokens = self.tokens();
                    let start = self.config.color_of(&id).map_or_else(
                        || tokens.icon_color(entry.channel.kind),
                        |rgb| egui::Color32::from_rgb(rgb.r, rgb.g, rgb.b),
                    );
                    let label = self.config.label_of(&entry.channel).to_string();
                    self.color = Some(ColorDialog::new(id, &label, start));
                }
            }
            TableAction::Reset(ids) => {
                action!("sensor.reset", count = ids.len());
                self.sampler.reset_channels(ids);
            }
            TableAction::Copied(text) => self.flash(format!("Copied {text}")),
            TableAction::ResetWidths => {}
            TableAction::EditAlert(id) => self.open_alert_dialog(&id),
            TableAction::Unpin(key) => self.set_service_pinned(&key, false, "sensor table"),
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let tokens = self.tokens();
        if let Some(dialog) = &mut self.rename
            && let Some(outcome) = dialog.show(ctx, tokens)
        {
            if let Outcome::Apply(label) = outcome {
                action!("sensor.rename", channel = %dialog.channel, label = ?label);
                self.config
                    .update_channel(&dialog.channel, |c| c.label = label);
            }
            self.rename = None;
        }
        if let Some(dialog) = &mut self.color
            && let Some(outcome) = dialog.show(ctx, tokens)
        {
            if let Outcome::Apply(color) = outcome {
                let shown = color.map_or_else(|| "default".to_string(), |c| c.to_string());
                action!("sensor.colour", channel = %dialog.channel, colour = %shown);
                self.config
                    .update_channel(&dialog.channel, |c| c.color = color);
            }
            self.color = None;
        }
    }

    fn filter_bar(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        let tokens = self.tokens();
        let view = self.view;
        ui.horizontal(|ui| {
            icons::icon(ui, Icon::Search, tokens.text_secondary);
            let label = ui.label("Filter");
            let edit = ui
                .add(
                    TextEdit::singleline(&mut self.table.filter)
                        .hint_text(match view {
                            MainView::Services => "Service, unit, type or user",
                            MainView::Video => "Process, app, method or codec",
                            MainView::Sensors => "Sensor, group or device name",
                        })
                        .desired_width(260.0),
                )
                .labelled_by(label.id);
            if std::mem::take(&mut self.table.focus_filter) {
                edit.request_focus();
            }
            let filter = self.table.active_filter();
            if !filter.is_empty() {
                let (shown, none, one, many) = match view {
                    MainView::Services => {
                        let table = self.services.table();
                        let shown =
                            services::visible_rows(&table, filter, &self.services_state).len();
                        (shown, "No service matches", "service", "services")
                    }
                    MainView::Video => {
                        let table = self.services.video_table();
                        let shown = video::visible_rows(&table, filter, &self.video_state).len();
                        (shown, "No process matches", "process", "processes")
                    }
                    MainView::Sensors => {
                        let shown = table::layout(snapshot, &self.config, filter).shown;
                        (shown, "No sensor matches", "sensor", "sensors")
                    }
                };
                let text = match shown {
                    0 => none.to_string(),
                    1 => format!("1 {one}"),
                    n => format!("{n} {many}"),
                };
                ui.label(RichText::new(text).color(tokens.text_secondary));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icons::button(ui, Icon::Close, None, "Close filter")
                    .on_hover_text("Close the filter (Esc)")
                    .clicked()
                {
                    self.set_filter_open(false, "close button");
                }
            });
        });
    }

    fn warnings_bar(&mut self, ui: &mut egui::Ui) {
        let tokens = self.tokens();
        let mut dismissed = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Note:").strong().color(tokens.text_primary));
            ui.vertical(|ui| {
                for warning in &self.warnings {
                    ui.label(warning);
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                dismissed = ui.button("Dismiss").clicked();
            });
        });
        if dismissed {
            self.warnings.clear();
        }
    }

    fn empty_state(&self, ui: &mut egui::Ui) {
        let tokens = self.tokens();
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.3);
            ui.label(RichText::new("No sensors to show").size(18.0));
            ui.add_space(6.0);
            for note in &self.notes {
                ui.label(RichText::new(note).color(tokens.text_secondary));
            }
            if self.notes.is_empty() {
                ui.label(
                    RichText::new("Waiting for the first sampling tick…")
                        .color(tokens.text_secondary),
                );
            }
        });
    }
}

impl eframe::App for KwinfoApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let palette = self.effective_palette(ctx);
        if self.applied != Some(palette) {
            ctx.set_theme(palette.preference());
            self.applied = Some(palette);
        }
        self.remember_window_size(ctx);
        // Also while the window is hidden in the tray, when `ui` does not run.
        let snapshot = self.sampler.snapshot();
        self.check_alerts(&snapshot);
        self.sync_logging();
        self.sync_tray(ctx, &snapshot);
        self.sync_services_view();
        if ctx.input(|i| i.viewport().close_requested()) {
            if !self.quitting && self.tray.active() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.show_window(ctx, false);
            } else {
                self.persistence.flush(&self.config);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let tokens = self.tokens();
        let snapshot = self.sampler.snapshot();
        self.snapshot = Arc::clone(&snapshot);
        self.shortcuts(&ctx);
        self.poll_report();
        self.poll_helper_job();

        egui::Panel::bottom("toolbar")
            .frame(
                Frame::new()
                    .fill(tokens.window_bg)
                    .inner_margin(Margin::symmetric(8, 6)),
            )
            .show(ui, |ui| self.toolbar(ui, &snapshot));
        egui::Panel::top("view-switch")
            .frame(
                Frame::new()
                    .fill(tokens.window_bg)
                    .inner_margin(Margin::symmetric(8, 5)),
            )
            .show(ui, |ui| self.view_switch(ui));
        if let Some(error) = self.persistence.error() {
            let note = format!("The settings could not be saved: {error}");
            if !self.warnings.contains(&note) {
                self.warnings.push(note);
            }
        }
        if !self.warnings.is_empty() {
            egui::Panel::top("warnings")
                .frame(
                    Frame::new()
                        .fill(tokens.group_row)
                        .inner_margin(Margin::symmetric(8, 6)),
                )
                .show(ui, |ui| self.warnings_bar(ui));
        }
        if self.table.filter_open {
            egui::Panel::top("filter")
                .frame(
                    Frame::new()
                        .fill(tokens.window_bg)
                        .inner_margin(Margin::symmetric(8, 5)),
                )
                .show(ui, |ui| self.filter_bar(ui, &snapshot));
        }
        // The graph panel (when graphs are inside the main window) takes its room before
        // the table does; graph windows are shown from here too.
        self.graphs_frame(ui, &snapshot);
        let graphed = self.graphed();
        let alerting = self.alerting();
        let mut actions = Vec::new();
        let mut service_actions = Vec::new();
        let mut video_actions = Vec::new();
        let temperature = self.config.general.temperature_unit;
        egui::CentralPanel::default()
            .frame(Frame::new().fill(tokens.table_bg))
            .show(ui, |ui| match self.view {
                MainView::Sensors if snapshot.devices.is_empty() => self.empty_state(ui),
                MainView::Sensors => {
                    let view = TableView {
                        snapshot: &snapshot,
                        config: &mut self.config,
                        tokens,
                        graphed: &graphed,
                        alerting: &alerting,
                    };
                    actions = table::show(ui, view, &mut self.table);
                }
                MainView::Services => {
                    let table = self.services.table();
                    let view = ServicesView {
                        table: &table,
                        tokens,
                        pinned: &self.config.services.pinned,
                        filter: self.table.active_filter(),
                    };
                    service_actions = services::show(ui, view, &mut self.services_state);
                }
                MainView::Video => {
                    let table = self.services.video_table();
                    let view = VideoView {
                        table: &table,
                        snapshot: &snapshot,
                        sampler: &self.sampler,
                        tokens,
                        pinned: &self.config.services.pinned,
                        filter: self.table.active_filter(),
                        temperature,
                    };
                    video_actions = video::show(ui, view, &mut self.video_state);
                }
            });
        self.settings_window(&ctx, &snapshot);
        self.dialogs(&ctx);
        self.alert_dialog_frame(&ctx);
        for action in actions {
            self.apply(&ctx, action, &snapshot);
        }
        for action in service_actions {
            self.apply_service(&ctx, action);
        }
        for action in video_actions {
            self.apply_video(&ctx, action);
        }
        self.sync_disabled();
        self.sync_pinned();
        // Now rather than at the next frame's `logic`, so that a view just switched to
        // is collected at once.
        self.sync_services_view();

        self.self_usage.update(Instant::now());
        let title = self.window_title();
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        if let Some(wait) = self.persistence.update(&self.config, Instant::now()) {
            ctx.request_repaint_after(wait);
        }
        if let Some((_, since)) = &self.flash {
            match FLASH_FOR.checked_sub(since.elapsed()) {
                Some(left) => ctx.request_repaint_after(left),
                None => self.flash = None,
            }
        }
    }
}

impl Drop for KwinfoApp {
    /// Last chance to save changes made just before quitting.
    fn drop(&mut self) {
        if self.persistence.is_dirty(&self.config) {
            self.persistence.flush(&self.config);
        }
    }
}

/// The helper for the data source: the system service, looked for in the background,
/// for live Linux data; none for mock and replayed data, or on other systems.
fn helper_for(backend: &BackendChoice, set: &mut BackendSet) -> kwinfo_ipc::client::HelperHandle {
    use kwinfo_ipc::client::{self, ClientOptions};
    match backend {
        BackendChoice::Auto if cfg!(target_os = "linux") => {
            let (helper, handle) = client::start(ClientOptions {
                service: true,
                session: None,
            });
            set.backends.push(Box::new(helper));
            handle
        }
        BackendChoice::Auto => client::unavailable("The privileged helper only runs on Linux."),
        BackendChoice::Mock => client::unavailable(
            "The mock backend simulates the helper's rows; the real helper is not used.",
        ),
        BackendChoice::Replay(_) => {
            client::unavailable("Replayed data comes from files; the helper is not used.")
        }
    }
}

/// The services backend for the data source, added to `set` after the helper's backend:
/// the helper reads the GPU clients of every user's processes, when it runs.
fn services_for(
    backend: &BackendChoice,
    helper: &kwinfo_ipc::client::HelperHandle,
    set: &mut BackendSet,
) -> ServicesHandle {
    let privileged: Box<dyn GpuClientSource> = Box::new(helper.gpu_clients());
    let (services, handle) = kwinfo_core::services::backend_for(backend, Some(privileged));
    set.backends.push(Box::new(services));
    handle
}

/// `H:MM:SS`, like HWiNFO's elapsed-time display.
pub fn format_elapsed(elapsed: Duration) -> String {
    let total = elapsed.as_secs();
    format!(
        "{}:{:02}:{:02}",
        total / 3600,
        (total / 60) % 60,
        total % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_is_h_mm_ss() {
        assert_eq!(format_elapsed(Duration::from_secs(0)), "0:00:00");
        assert_eq!(format_elapsed(Duration::from_secs(570)), "0:09:30");
        assert_eq!(
            format_elapsed(Duration::from_secs(3600 * 25 + 61)),
            "25:01:01"
        );
    }
}
