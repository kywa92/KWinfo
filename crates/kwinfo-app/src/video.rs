//! The Video view (PLAN.md section 3.9): each GPU's engines as small live graphs; the
//! processes decoding, encoding or transcoding video, with how they do it (Quick Sync,
//! VA-API, the CPU, ...), the codecs, the GPU engines they keep busy and how much GPU
//! and CPU they use, each with a trend of its last two minutes; and the sessions that
//! ended, with their averages and peaks. A process's service can be pinned into the
//! sensor table, where graphs, logging, alerts and the tray work for it.

use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Align, Button, Color32, CornerRadius, FontId, Layout as EguiLayout, Margin, Mesh, Painter,
    Pos2, Rect, RichText, Role, Sense, Shape, Stroke, StrokeKind, Ui, WidgetInfo, pos2, vec2,
};
use egui_extras::{Column as TableColumn, TableBuilder, TableRow};
use kwinfo_core::services::GpuScope;
use kwinfo_core::video::{self, FinishedSession, Operation, VideoRow, VideoTable};
use kwinfo_core::{
    Category, ChannelId, ChannelSnapshot, Kind, Sampler, Snapshot, TemperatureUnit, Unit,
    format_value,
};
use kwinfo_diag::action;

use crate::graph;
use crate::icons::{self, Icon};
use crate::services::{ServiceAction, sort_marker};
use crate::table::{HEADER_HEIGHT, ROW_HEIGHT};
use crate::theme::ThemeTokens;

/// How far back the engine tiles and the process trends reach, in seconds.
pub const TREND_S: f64 = 120.0;
/// Readings kept per process for its trend: two minutes at the fastest polling.
const TREND_POINTS: usize = 600;
/// An engine tile: the narrowest it gets before a row wraps, its height, and the gap
/// between tiles.
const TILE_MIN_WIDTH: f32 = 176.0;
const TILE_HEIGHT: f32 = 80.0;
const TILE_GAP: f32 = 8.0;
/// The longest command line a tooltip shows, in characters.
const COMMAND_SHOWN: usize = 320;
/// Opacity of the area under a trend line, as in the graphs.
const FILL_OPACITY: f32 = 0.45;

/// A column of the process table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoColumn {
    Process,
    Work,
    Method,
    Engines,
    Video,
    Cpu,
    Active,
    Trend,
}

impl VideoColumn {
    pub const ALL: [VideoColumn; 8] = [
        VideoColumn::Process,
        VideoColumn::Work,
        VideoColumn::Method,
        VideoColumn::Engines,
        VideoColumn::Video,
        VideoColumn::Cpu,
        VideoColumn::Active,
        VideoColumn::Trend,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VideoColumn::Process => "Process",
            VideoColumn::Work => "Work",
            VideoColumn::Method => "Method",
            VideoColumn::Engines => "GPU Engines",
            VideoColumn::Video => "Video",
            VideoColumn::Cpu => "CPU",
            VideoColumn::Active => "Active",
            VideoColumn::Trend => "Last 2 min",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            VideoColumn::Process => "The process, and the app or service it belongs to",
            VideoColumn::Work => {
                "Decode, encode, transcode (both) or processing only, and the codecs read and \
                 written. In italics: what the app usually does, as nothing else tells"
            }
            VideoColumn::Method => {
                "How: Quick Sync, VA-API, Vulkan Video, VDPAU, NVENC/NVDEC, OpenCL filters, \
                 or Software on the CPU"
            }
            VideoColumn::Engines => "The GPU engines the process keeps busy, and how busy",
            VideoColumn::Video => "Load of the busiest video engine the process uses",
            VideoColumn::Cpu => "Share of all CPUs during the last poll",
            VideoColumn::Active => "How long the process has been working on video",
            VideoColumn::Trend => "Video engine load (filled) and CPU share (line)",
        }
    }

    fn sortable(self) -> bool {
        !matches!(self, VideoColumn::Engines | VideoColumn::Trend)
    }

    /// Figures: aligned right, sorted largest first.
    fn numeric(self) -> bool {
        matches!(
            self,
            VideoColumn::Video | VideoColumn::Cpu | VideoColumn::Active
        )
    }

    /// Widths that fit the default window; the trend takes what is left.
    fn width(self) -> f32 {
        match self {
            VideoColumn::Process => 160.0,
            VideoColumn::Work => 150.0,
            VideoColumn::Method => 80.0,
            VideoColumn::Engines => 112.0,
            VideoColumn::Video | VideoColumn::Cpu => 52.0,
            VideoColumn::Active => 50.0,
            VideoColumn::Trend => 64.0,
        }
    }
}

/// A process's video engine load and CPU share at one table.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TrendPoint {
    /// Seconds since the view's first table.
    t: f64,
    video: f32,
    cpu: f32,
}

/// What the view keeps between frames.
#[derive(Debug)]
pub struct VideoState {
    pub sort: VideoColumn,
    pub descending: bool,
    pub selected: Option<u32>,
    /// Each process's trend, by process id, while it has a row.
    trends: HashMap<u32, VecDeque<TrendPoint>>,
    /// When the first table and the latest were collected.
    epoch: Option<Instant>,
    latest: Option<Instant>,
}

impl Default for VideoState {
    /// The busiest video engines first.
    fn default() -> Self {
        Self {
            sort: VideoColumn::Video,
            descending: true,
            selected: None,
            trends: HashMap::new(),
            epoch: None,
            latest: None,
        }
    }
}

impl VideoState {
    /// Sorts by `column`: figures largest first, names A to Z. Sorting by the same
    /// column again reverses the order.
    pub fn sort_by(&mut self, column: VideoColumn) {
        if !column.sortable() {
            return;
        }
        if self.sort == column {
            self.descending = !self.descending;
        } else {
            self.sort = column;
            self.descending = column.numeric();
        }
        action!(
            "video.sort",
            column = column.label(),
            descending = self.descending
        );
    }

    /// Adds a table's readings to the processes' trends, once per table.
    pub fn update(&mut self, table: &VideoTable) {
        let Some(taken) = table.taken_at else {
            return;
        };
        if self.latest == Some(taken) {
            return;
        }
        self.latest = Some(taken);
        let epoch = *self.epoch.get_or_insert(taken);
        let t = taken.saturating_duration_since(epoch).as_secs_f64();
        self.trends
            .retain(|pid, _| table.rows.iter().any(|r| r.pid == *pid));
        let figure = |value: Option<f64>| value.map_or(f32::NAN, |v| v as f32);
        for row in &table.rows {
            let trend = self.trends.entry(row.pid).or_default();
            trend.push_back(TrendPoint {
                t,
                video: figure(row.video_load),
                cpu: figure(row.cpu),
            });
            while trend.len() > TREND_POINTS {
                trend.pop_front();
            }
        }
    }

    /// The time of the latest table, in the trends' seconds.
    fn now(&self) -> f64 {
        match (self.epoch, self.latest) {
            (Some(epoch), Some(latest)) => latest.saturating_duration_since(epoch).as_secs_f64(),
            _ => 0.0,
        }
    }

    /// How many readings a process's trend has.
    pub fn trend_len(&self, pid: u32) -> usize {
        self.trends.get(&pid).map_or(0, VecDeque::len)
    }
}

/// Something only the application can do, asked for by the view.
#[derive(Clone, Debug, PartialEq)]
pub enum VideoAction {
    /// Pin a process's service, show one of its graphs, or confirm a copy, as the
    /// Services view asks.
    Service(ServiceAction),
    /// Open the graph of an engine row.
    OpenGraph(ChannelId),
}

/// What the view reads in one frame.
pub struct VideoView<'a> {
    pub table: &'a VideoTable,
    /// For the GPUs' engine rows.
    pub snapshot: &'a Snapshot,
    /// For the engine rows' recent readings.
    pub sampler: &'a Sampler,
    pub tokens: &'a ThemeTokens,
    /// The keys of the pinned services.
    pub pinned: &'a [String],
    /// The quick filter in effect.
    pub filter: &'a str,
    pub temperature: TemperatureUnit,
}

/// Whether a row matches the quick filter: its process, app, user, operation, method or
/// codecs.
fn matches(row: &VideoRow, needle: &str) -> bool {
    [
        row.process.as_str(),
        row.app.as_str(),
        row.user.as_deref().unwrap_or(""),
        row.operation.label(),
        &row.method_text(),
        row.codecs.as_str(),
    ]
    .iter()
    .any(|text| text.to_lowercase().contains(needle))
}

fn session_matches(session: &FinishedSession, needle: &str) -> bool {
    [
        session.process.as_str(),
        session.app.as_str(),
        session.user.as_deref().unwrap_or(""),
        session.operation.label(),
        session.method.as_str(),
        session.codecs.as_str(),
    ]
    .iter()
    .any(|text| text.to_lowercase().contains(needle))
}

/// A figure in the sort order: missing figures last, whichever way it goes.
fn by_figure(a: Option<f64>, b: Option<f64>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => {
            let order = a.total_cmp(&b);
            if descending { order.reverse() } else { order }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare(column: VideoColumn, descending: bool, a: &VideoRow, b: &VideoRow) -> Ordering {
    let directed = |order: Ordering| if descending { order.reverse() } else { order };
    match column {
        VideoColumn::Process => directed(
            a.display_name()
                .to_lowercase()
                .cmp(&b.display_name().to_lowercase()),
        ),
        VideoColumn::Work => directed(work_text(a).cmp(&work_text(b))),
        VideoColumn::Method => directed(a.method_text().cmp(&b.method_text())),
        VideoColumn::Video => by_figure(a.video_load, b.video_load, descending),
        VideoColumn::Cpu => by_figure(a.cpu, b.cpu, descending),
        VideoColumn::Active => directed(a.active_for.cmp(&b.active_for)),
        VideoColumn::Engines | VideoColumn::Trend => Ordering::Equal,
    }
}

/// The rows the filter keeps: working processes first, in the chosen order, then the
/// idle ones.
pub fn visible_rows<'a>(
    table: &'a VideoTable,
    filter: &str,
    state: &VideoState,
) -> Vec<&'a VideoRow> {
    let needle = filter.trim().to_lowercase();
    let mut rows: Vec<&VideoRow> = table
        .rows
        .iter()
        .filter(|row| needle.is_empty() || matches(row, &needle))
        .collect();
    rows.sort_by(|a, b| {
        a.idle
            .cmp(&b.idle)
            .then_with(|| compare(state.sort, state.descending, a, b))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    rows
}

/// The ended sessions the filter keeps, latest first.
pub fn visible_sessions<'a>(table: &'a VideoTable, filter: &str) -> Vec<&'a FinishedSession> {
    let needle = filter.trim().to_lowercase();
    table
        .sessions
        .iter()
        .filter(|s| needle.is_empty() || session_matches(s, &needle))
        .collect()
}

fn percent(value: Option<f64>) -> String {
    format_value(value, Unit::Percent, 1, TemperatureUnit::Celsius)
}

/// `12:34`, or `1:02:03` from an hour.
pub fn clock(duration: Duration) -> String {
    let s = duration.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// `just now`, `55 min ago`, `3 h ago`.
pub fn ago(then: SystemTime, now: SystemTime) -> String {
    let minutes = now.duration_since(then).unwrap_or_default().as_secs() / 60;
    match minutes {
        0 => "just now".to_string(),
        m if m < 120 => format!("{m} min ago"),
        m => format!("{} h ago", m / 60),
    }
}

/// The codecs as the view writes them: egui's font has no arrow, so "H.264 → HEVC" reads
/// "H.264 to HEVC" and an encoder's "→ HEVC" reads "to HEVC".
fn codecs_text(codecs: &str) -> String {
    codecs.replace('→', "to").trim().to_string()
}

/// What a process does, in words: "Transcode H.264 to HEVC", "Decode AV1", "Encode
/// H.264", "Decode or encode".
fn work_text(row: &VideoRow) -> String {
    work(row.operation, &row.codecs)
}

fn work(operation: Operation, codecs: &str) -> String {
    let codecs = match (operation, codecs.strip_prefix("→ ")) {
        // An encoder's "→ H.264" is what it writes.
        (Operation::Encode, Some(written)) => written.to_string(),
        _ => codecs_text(codecs),
    };
    if codecs.is_empty() {
        operation.label().to_string()
    } else {
        format!("{} {codecs}", operation.label())
    }
}

/// "Video 38% · Render 9%", or "idle".
fn engines_text(row: &VideoRow) -> String {
    if row.idle {
        return "idle".to_string();
    }
    row.engines
        .iter()
        .map(|(label, load)| format!("{label} {load:.0}%"))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// What an engine row is, for its tile's tooltip.
fn engine_hint(key: &str) -> String {
    let what = match key.rsplit('.').next().unwrap_or(key) {
        k if k.starts_with("render") || k == "gfx" || k == "busy" => {
            "3D and compute shaders: games, the desktop, and some video filters and encoders"
        }
        k if k.starts_with("video_enhance") || k == "video-enhance" => {
            "Scaling, colour conversion and deinterlacing (Intel's VEBOX)"
        }
        k if k.starts_with("video") => {
            "Decoding and encoding (Intel's VCS, AMD's VCN 4 and later count both together)"
        }
        "vcn" => "AMD's Video Core Next: decoding and encoding",
        "dec" => "Decoding (AMD's VCN 3 and earlier)",
        "enc" | "enc_1" => "Encoding (AMD's VCN 3 and earlier)",
        "jpeg" => "JPEG decoding, also used for MJPEG webcams",
        "vpe" => "AMD's Video Processing Engine: scaling and colour conversion",
        k if k.starts_with("copy") || k == "dma" => "Copying memory",
        k if k.starts_with("compute") => "Compute work",
        k if k.starts_with("rc6") => "Time the GPU sleeps in its power-saving state (RC6)",
        "vclk" => "The clock of AMD's video engines",
        "dclk" => "The clock of AMD's video decoders",
        _ => "The clock the GPU runs at",
    };
    let source = if key.starts_with("pmu.") {
        "Read by the helper from the GPU's counters: every process's work."
    } else if key.starts_with(kwinfo_core::services::ENGINE_KEY_PREFIX) {
        "Summed over every process's GPU clients."
    } else if key.starts_with("amdgpu.") && !key.ends_with("_input") {
        "Reported by the GPU's firmware: every process's work."
    } else {
        "From the GPU's driver."
    };
    format!("{what}. {source}")
}

/// A small graph: readings as an area under a line (or a line alone) over `start..end`
/// in `lo..hi`, as the sensor graphs draw them.
#[allow(clippy::too_many_arguments)]
fn sparkline(
    painter: &Painter,
    rect: Rect,
    points: &[(f64, f32)],
    (start, end): (f64, f64),
    (lo, hi): (f64, f64),
    color: Color32,
    filled: bool,
    tokens: &ThemeTokens,
) {
    let span = (end - start).max(1e-9);
    let height = (hi - lo).max(f64::MIN_POSITIVE);
    let x_of = |t: f64| rect.left() + ((t - start) / span) as f32 * rect.width();
    let y_of = |v: f32| {
        let y = rect.bottom() - ((f64::from(v) - lo) / height) as f32 * rect.height();
        y.clamp(rect.top(), rect.bottom())
    };
    let columns = rect.width().round().max(1.0) as usize;
    let points = graph::decimate(points, start, end, columns);
    if filled {
        let fill = color.gamma_multiply(FILL_OPACITY);
        let mut mesh = Mesh::default();
        for pair in points.windows(2) {
            let ((t0, v0), (t1, v1)) = (pair[0], pair[1]);
            if v0.is_finite() && v1.is_finite() {
                let i = mesh.vertices.len() as u32;
                mesh.colored_vertex(pos2(x_of(t0), y_of(v0)), fill);
                mesh.colored_vertex(pos2(x_of(t1), y_of(v1)), fill);
                mesh.colored_vertex(pos2(x_of(t1), rect.bottom()), fill);
                mesh.colored_vertex(pos2(x_of(t0), rect.bottom()), fill);
                mesh.add_triangle(i, i + 1, i + 2);
                mesh.add_triangle(i, i + 2, i + 3);
            }
        }
        painter.add(Shape::mesh(mesh));
    }
    let stroke = Stroke::new(1.25, tokens.graph_line(color));
    let mut segment: Vec<Pos2> = Vec::new();
    let flush = |segment: &mut Vec<Pos2>| match segment.len() {
        0 => {}
        1 => {
            painter.circle_filled(segment[0], 1.25, stroke.color);
            segment.clear();
        }
        _ => {
            painter.add(Shape::line(std::mem::take(segment), stroke));
        }
    };
    for &(t, v) in &points {
        if v.is_finite() {
            segment.push(pos2(x_of(t), y_of(v)));
        } else {
            flush(&mut segment);
        }
    }
    flush(&mut segment);
}

/// Shows the view and returns what the application should do.
pub fn show(ui: &mut Ui, view: VideoView<'_>, state: &mut VideoState) -> Vec<VideoAction> {
    state.update(view.table);
    let mut actions = Vec::new();
    egui::ScrollArea::vertical()
        .id_salt("video-view")
        .auto_shrink([false; 2])
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    engines(ui, &view, &mut actions);
                    summary(ui, view.table, view.tokens);
                    processes(ui, &view, state, &mut actions);
                    sessions(ui, &view, &mut actions);
                });
        });
    actions
}

/// Each GPU's engine rows as tiles: what the engine does, its load or clock now, the
/// last two minutes, and its average and peak.
fn engines(ui: &mut Ui, view: &VideoView<'_>, actions: &mut Vec<VideoAction>) {
    let tokens = view.tokens;
    let snapshot = view.snapshot;
    let now = snapshot
        .taken_at
        .saturating_duration_since(snapshot.started_at)
        .as_secs_f64();
    for device in snapshot
        .devices
        .iter()
        .filter(|d| d.device.category == Category::Gpu)
    {
        let channels: Vec<&ChannelSnapshot> = device
            .channels
            .iter()
            .filter(|c| !c.disabled && video::is_engine_channel(c.channel.id.key()))
            .collect();
        if channels.is_empty() {
            continue;
        }
        ui.horizontal(|ui| {
            icons::icon(ui, Icon::GraphicsCard, tokens.text_secondary);
            ui.label(
                RichText::new(&device.device.label)
                    .strong()
                    .color(tokens.text_primary),
            );
        });
        let (per_row, width) = tile_layout(channels.len(), ui.available_width());
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = vec2(TILE_GAP, TILE_GAP);
            for row in channels.chunks(per_row) {
                ui.horizontal(|ui| {
                    for channel in row {
                        engine_tile(ui, channel, width, view, now, actions);
                    }
                });
            }
        });
        ui.add_space(10.0);
    }
}

/// How many engine tiles go in a row and how wide they are: as many as fit, spread
/// evenly over as few rows as that takes, filling the width.
fn tile_layout(count: usize, width: f32) -> (usize, f32) {
    let count = count.max(1);
    let fit = ((width + TILE_GAP) / (TILE_MIN_WIDTH + TILE_GAP)).floor() as usize;
    let rows = count.div_ceil(fit.clamp(1, count));
    let per_row = count.div_ceil(rows);
    let gaps = TILE_GAP * (per_row - 1) as f32;
    let tile = ((width - gaps) / per_row as f32).floor();
    (per_row, tile.max(TILE_MIN_WIDTH.min(width)))
}

/// Text on one line, cut short with an ellipsis where it would pass `max_width`.
fn one_line(
    painter: &Painter,
    text: &str,
    size: f32,
    color: Color32,
    max_width: f32,
) -> Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_string(), FontId::proportional(size), color);
    job.wrap = TextWrapping::truncate_at_width(max_width.max(0.0));
    painter.layout_job(job)
}

fn engine_tile(
    ui: &mut Ui,
    entry: &ChannelSnapshot,
    width: f32,
    view: &VideoView<'_>,
    now: f64,
    actions: &mut Vec<VideoAction>,
) {
    let tokens = view.tokens;
    let channel = &entry.channel;
    let (rect, response) = ui.allocate_exact_size(vec2(width, TILE_HEIGHT), Sense::click());
    let name = format!("{} trend", channel.label);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &name));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter_at(rect);
        let fill = if response.hovered() {
            tokens.hover_row
        } else {
            tokens.table_bg
        };
        painter.rect_filled(rect, CornerRadius::same(4), fill);
        painter.rect_stroke(
            rect,
            CornerRadius::same(4),
            Stroke::new(1.0, tokens.grid),
            StrokeKind::Inside,
        );
        let fmt = |value| format_value(value, channel.unit, channel.decimals, view.temperature);
        let short = channel.label.strip_prefix("GPU ").unwrap_or(&channel.label);
        let color = tokens.graph_color(channel.kind);
        let value = painter.layout_no_wrap(
            fmt(entry.stats.current()),
            FontId::proportional(13.0),
            tokens.readable_on(color, &[fill], crate::theme::TEXT_CONTRAST),
        );
        // The reading wins: the name gives way when both do not fit.
        let room = rect.width() - 16.0 - value.size().x - 6.0;
        let label = one_line(&painter, short, 12.0, tokens.text_primary, room);
        painter.galley(rect.left_top() + vec2(8.0, 6.0), label, tokens.text_primary);
        painter.galley(
            rect.right_top() + vec2(-8.0 - value.size().x, 5.0),
            value,
            tokens.text_primary,
        );
        let plot = Rect::from_min_max(
            rect.left_top() + vec2(8.0, 24.0),
            rect.right_bottom() + vec2(-8.0, -19.0),
        );
        painter.rect_filled(plot, CornerRadius::ZERO, tokens.graph_bg);
        let start = now - TREND_S;
        let points = view
            .sampler
            .with_history(&channel.id, |h| h.points_since(start))
            .unwrap_or_default();
        let range = if channel.unit == Unit::Percent {
            (0.0, 100.0)
        } else {
            let peak = points
                .iter()
                .map(|p| p.1)
                .filter(|v| v.is_finite())
                .fold(0.0_f32, f32::max);
            graph::auto_range(0.0, f64::from(peak))
        };
        sparkline(
            &painter,
            plot,
            &points,
            (start, now),
            range,
            color,
            true,
            tokens,
        );
        let stats = one_line(
            &painter,
            &format!(
                "avg {} · peak {}",
                fmt(entry.stats.average()),
                fmt(entry.stats.max())
            ),
            10.5,
            tokens.text_secondary,
            rect.width() - 16.0,
        );
        painter.galley(
            rect.left_bottom() + vec2(8.0, -4.0 - stats.size().y),
            stats,
            tokens.text_secondary,
        );
    }
    let response = response.on_hover_text(format!(
        "{}\n{}\nThe last two minutes; average and peak since the statistics were reset. \
         Click for its graph.",
        channel.label,
        engine_hint(channel.id.key())
    ));
    if response.clicked() {
        action!("video.engine_graph", channel = %channel.id);
        actions.push(VideoAction::OpenGraph(channel.id.clone()));
    }
}

/// The line above the process table: how many processes work on video and where, whose
/// GPU use the figures cover, and why rows or figures are missing.
fn summary(ui: &mut Ui, table: &VideoTable, tokens: &ThemeTokens) {
    let working = table.rows.iter().filter(|r| !r.idle).count();
    let (software, hardware) = table.counts();
    let mut text = match working {
        0 => "No video work right now".to_string(),
        1 => "1 process working on video".to_string(),
        n => format!("{n} processes working on video"),
    };
    if working > 0 {
        text.push_str(&format!(
            " · {hardware} on a GPU · {software} on the CPU, using {} of all CPUs",
            percent(Some(table.software_cpu()))
        ));
    }
    let scope = match table.gpu_scope {
        GpuScope::All => "GPU figures cover every process",
        GpuScope::OwnProcesses => {
            "GPU figures cover only your processes: the helper reads every process's"
        }
        GpuScope::Unavailable => "No GPU use to read",
    };
    ui.horizontal_wrapped(|ui| {
        icons::icon(ui, Icon::Film, tokens.text_secondary);
        ui.label(RichText::new(text).strong().color(tokens.text_primary));
        ui.label(RichText::new("·").color(tokens.text_secondary));
        ui.label(RichText::new(scope).color(tokens.text_secondary));
    });
    for note in &table.notes {
        ui.label(RichText::new(note).color(tokens.text_secondary));
    }
    ui.add_space(4.0);
}

/// A header cell that sorts by its column when clicked. Returns whether it was.
fn header_cell(ui: &mut Ui, column: VideoColumn, state: &VideoState, tokens: &ThemeTokens) -> bool {
    let active = column.sortable() && state.sort == column;
    let hint = if column.sortable() {
        format!("{}. Click to sort.", column.hint())
    } else {
        column.hint().to_string()
    };
    let draw = |ui: &mut Ui| {
        let response = ui
            .add(Button::new(RichText::new(column.label()).strong()).frame(false))
            .on_hover_text(hint);
        if active {
            sort_marker(ui, state.descending, tokens.text_secondary);
        }
        response.clicked() && column.sortable()
    };
    if column.numeric() {
        ui.with_layout(EguiLayout::right_to_left(Align::Center), |ui| {
            ui.add_space(4.0);
            draw(ui)
        })
        .inner
    } else {
        ui.add_space(2.0);
        draw(ui)
    }
}

fn processes(
    ui: &mut Ui,
    view: &VideoView<'_>,
    state: &mut VideoState,
    actions: &mut Vec<VideoAction>,
) {
    let tokens = view.tokens;
    let table = view.table;
    if table.rows.is_empty() {
        let (title, detail) = if table.taken_at.is_none() {
            ("Looking for video work…", "")
        } else {
            (
                "No app is decoding, encoding or transcoding video",
                "Players, browsers, recorders, ffmpeg, GStreamer and HandBrake show up here \
                 while they work on video, with how they do it and what it costs.",
            )
        };
        ui.add_space(12.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(title).size(16.0).color(tokens.text_primary));
            if !detail.is_empty() {
                ui.label(RichText::new(detail).color(tokens.text_secondary));
            }
        });
        ui.add_space(12.0);
        return;
    }
    let rows = visible_rows(table, view.filter, state);
    if rows.is_empty() {
        ui.label(RichText::new("No process matches the filter").color(tokens.text_secondary));
        return;
    }
    let mut clicked_header = None;
    let mut clicked_row = None;
    let now = state.now();
    let mut builder = TableBuilder::new(ui)
        .id_salt("video-table")
        .striped(true)
        .resizable(true)
        .vscroll(false)
        .sense(Sense::click())
        .cell_layout(EguiLayout::left_to_right(Align::Center));
    for (i, column) in VideoColumn::ALL.into_iter().enumerate() {
        let base = if i + 1 == VideoColumn::ALL.len() {
            TableColumn::remainder()
        } else {
            TableColumn::initial(column.width())
        };
        builder = builder.column(base.at_least(column.width().min(48.0)).clip(true));
    }
    builder
        .header(HEADER_HEIGHT, |mut header| {
            for column in VideoColumn::ALL {
                header.col(|ui| {
                    if header_cell(ui, column, state, tokens) {
                        clicked_header = Some(column);
                    }
                });
            }
        })
        .body(|body| {
            body.rows(ROW_HEIGHT, rows.len(), |mut table_row| {
                let row = rows[table_row.index()];
                let pinned = row
                    .service
                    .as_deref()
                    .is_some_and(|key| view.pinned.iter().any(|k| k == key));
                let selected = state.selected == Some(row.pid);
                let trend = state.trends.get(&row.pid);
                if process_row(
                    &mut table_row,
                    row,
                    RowLook {
                        pinned,
                        selected,
                        trend,
                        now,
                        tokens,
                    },
                    actions,
                ) {
                    clicked_row = Some(row.pid);
                }
            });
        });
    if let Some(column) = clicked_header {
        state.sort_by(column);
    }
    if let Some(pid) = clicked_row {
        state.selected = Some(pid);
    }
    ui.add_space(10.0);
}

/// How a process row is drawn.
struct RowLook<'a> {
    pinned: bool,
    selected: bool,
    trend: Option<&'a VecDeque<TrendPoint>>,
    /// The trends' time of the latest table.
    now: f64,
    tokens: &'a ThemeTokens,
}

/// A label in a cell, aligned right for figures.
fn cell_text(ui: &mut Ui, text: RichText, right: bool) {
    if right {
        ui.with_layout(EguiLayout::right_to_left(Align::Center), |ui| {
            ui.add_space(4.0);
            ui.label(text);
        });
    } else {
        ui.label(text);
    }
}

/// Returns whether the row was clicked, to select it.
fn process_row(
    table_row: &mut TableRow<'_, '_>,
    row: &VideoRow,
    look: RowLook<'_>,
    actions: &mut Vec<VideoAction>,
) -> bool {
    let tokens = look.tokens;
    table_row.set_selected(look.selected);
    let color = if row.idle {
        tokens.text_secondary
    } else {
        tokens.text_primary
    };
    for column in VideoColumn::ALL {
        table_row.col(|ui| match column {
            VideoColumn::Process => {
                ui.add_space(4.0);
                let icon = if row.uses_hardware() {
                    tokens.accent
                } else {
                    tokens.text_secondary
                };
                icons::icon(ui, Icon::Film, icon);
                ui.add_space(4.0);
                ui.label(RichText::new(row.display_name()).color(color));
                if look.pinned {
                    ui.add_space(4.0);
                    icons::icon(ui, Icon::Sensor, tokens.accent);
                }
            }
            VideoColumn::Work => {
                let mut text = RichText::new(work_text(row)).color(color);
                if row.guessed {
                    text = text.italics();
                }
                ui.label(text);
            }
            VideoColumn::Method => {
                ui.label(RichText::new(row.method_text()).color(color));
            }
            VideoColumn::Engines => {
                ui.label(RichText::new(engines_text(row)).color(tokens.text_secondary));
            }
            VideoColumn::Video => cell_text(
                ui,
                RichText::new(percent(row.video_load)).color(color),
                true,
            ),
            VideoColumn::Cpu => cell_text(ui, RichText::new(percent(row.cpu)).color(color), true),
            VideoColumn::Active => {
                cell_text(ui, RichText::new(clock(row.active_for)).color(color), true);
            }
            VideoColumn::Trend => trend_cell(ui, row, look.trend, look.now, tokens),
        });
    }
    let response = table_row.response();
    if response.double_clicked()
        && let Some(key) = &row.service
    {
        actions.push(VideoAction::Service(ServiceAction::ShowGraph {
            key: Arc::clone(key),
            metric: "video",
        }));
    }
    let response = response.on_hover_ui(|ui| tooltip(ui, row, look.pinned));
    response.context_menu(|ui| menu(ui, row, look.pinned, actions));
    response.clicked()
}

/// The process's video engine load (filled) and CPU share (line) over the last two
/// minutes.
fn trend_cell(
    ui: &mut Ui,
    row: &VideoRow,
    trend: Option<&VecDeque<TrendPoint>>,
    now: f64,
    tokens: &ThemeTokens,
) {
    let size = vec2(ui.available_width().max(40.0), ROW_HEIGHT - 4.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| {
        WidgetInfo::labeled(
            Role::Image,
            true,
            format!("Trend of {}", row.display_name()),
        )
    });
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::ZERO, tokens.graph_bg);
    let Some(trend) = trend else {
        return;
    };
    let start = now - TREND_S;
    let video: Vec<(f64, f32)> = trend.iter().map(|p| (p.t, p.video)).collect();
    let cpu: Vec<(f64, f32)> = trend.iter().map(|p| (p.t, p.cpu)).collect();
    let range = (0.0, 100.0);
    sparkline(
        &painter,
        rect,
        &video,
        (start, now),
        range,
        tokens.graph_color(Kind::Usage),
        true,
        tokens,
    );
    sparkline(
        &painter,
        rect,
        &cpu,
        (start, now),
        range,
        tokens.graph_color(Kind::Clock),
        false,
        tokens,
    );
}

fn tooltip(ui: &mut Ui, row: &VideoRow, pinned: bool) {
    ui.strong(row.display_name());
    let mut how = Vec::new();
    if let Some(method) = row.decode {
        how.push(format!("decodes with {}", method.label()));
    }
    if let Some(method) = row.filters {
        how.push(format!("filters with {}", method.label()));
    }
    if let Some(method) = row.encode {
        how.push(format!("encodes with {}", method.label()));
    }
    if how.is_empty()
        && let Some(api) = row.api
    {
        how.push(format!("uses {}", api.label()));
    }
    let mut line = work_text(row);
    if !how.is_empty() {
        line.push_str(&format!(": {}", how.join(", ")));
    }
    ui.label(line);
    if row.guessed {
        ui.label("The operation is what the app usually does: nothing else tells.");
    }
    if let Some((_, gpu)) = &row.gpu {
        ui.label(format!("GPU: {gpu}"));
    }
    if !row.engines.is_empty() {
        let engines: Vec<String> = row
            .engines
            .iter()
            .map(|(engine, load)| format!("{engine} {load:.1} %"))
            .collect();
        ui.label(format!("GPU engines: {}", engines.join(", ")));
    }
    let stats = &row.stats;
    let mut session = Vec::new();
    if stats.video_avg.is_some() {
        session.push(format!(
            "video engine {} average, {} peak",
            percent(stats.video_avg),
            percent(stats.video_peak)
        ));
    }
    if stats.cpu_avg.is_some() {
        session.push(format!(
            "CPU {} average, {} peak",
            percent(stats.cpu_avg),
            percent(stats.cpu_peak)
        ));
    }
    if !session.is_empty() {
        ui.label(format!("This session: {}", session.join("; ")));
    }
    let mut about = format!(
        "Working on video for {} · PID {}",
        clock(row.active_for),
        row.pid
    );
    if let Some(user) = &row.user {
        about.push_str(&format!(" · user {user}"));
    }
    ui.label(about);
    if let Some(service) = &row.service {
        ui.label(format!("Service: {service}"));
    }
    if row.idle {
        ui.label("Idle: no video work for a few seconds.");
    }
    if !row.command.is_empty() {
        let mut command: String = row.command.chars().take(COMMAND_SHOWN).collect();
        if row.command.chars().count() > COMMAND_SHOWN {
            command.push('…');
        }
        ui.label(RichText::new(command).monospace().small());
    }
    if pinned {
        ui.label("In the sensor table");
    }
}

/// The menu of a process row.
fn menu(ui: &mut Ui, row: &VideoRow, pinned: bool, actions: &mut Vec<VideoAction>) {
    ui.set_min_width(220.0);
    if let Some(key) = &row.service {
        let (label, hint) = if pinned {
            (
                "Remove from sensors",
                "Take this process's service out of the sensor table",
            )
        } else {
            (
                "Add to sensors",
                "Show the CPU, memory, GPU and video engine use of this process's service \
                 as sensors, for graphs, logging, alerts and the tray",
            )
        };
        if ui.button(label).on_hover_text(hint).clicked() {
            actions.push(VideoAction::Service(ServiceAction::Pin {
                key: Arc::clone(key),
                on: !pinned,
            }));
        }
        ui.separator();
        for (label, metric, hint) in [
            (
                "Show video engine graph",
                "video",
                "A live graph of the video engine load of this process's service. \
                 Double-clicking the row shows it too.",
            ),
            (
                "Show CPU graph",
                "cpu",
                "A live graph of the CPU share of this process's service",
            ),
        ] {
            let button = if metric == "video" {
                Button::new(RichText::new(label).strong())
            } else {
                Button::new(label)
            };
            if ui.add(button).on_hover_text(hint).clicked() {
                actions.push(VideoAction::Service(ServiceAction::ShowGraph {
                    key: Arc::clone(key),
                    metric,
                }));
            }
        }
        ui.separator();
    }
    if !row.command.is_empty()
        && ui
            .button("Copy command line")
            .on_hover_text("What the process was started with")
            .clicked()
    {
        action!("video.copy_command", pid = row.pid);
        ui.ctx().copy_text(row.command.clone());
        actions.push(VideoAction::Service(ServiceAction::Copied(
            "the command line".to_string(),
        )));
    }
    if ui.button("Copy process ID").clicked() {
        action!("video.copy_pid", pid = row.pid);
        ui.ctx().copy_text(row.pid.to_string());
        actions.push(VideoAction::Service(ServiceAction::Copied(format!(
            "process ID {}",
            row.pid
        ))));
    }
}

/// The columns of the ended sessions: name, width, aligned right. Process, Work and
/// Method line up with the process table's.
const SESSION_COLUMNS: [(&str, f32, bool); 7] = [
    ("Process", 160.0, false),
    ("Work", 150.0, false),
    ("Method", 80.0, false),
    ("Ended", 80.0, false),
    ("Lasted", 52.0, true),
    ("Video avg / peak", 104.0, true),
    ("CPU avg / peak", 100.0, true),
];

fn sessions(ui: &mut Ui, view: &VideoView<'_>, actions: &mut Vec<VideoAction>) {
    let tokens = view.tokens;
    let sessions = visible_sessions(view.table, view.filter);
    if sessions.is_empty() {
        return;
    }
    let now = SystemTime::now();
    egui::CollapsingHeader::new(
        RichText::new(format!("Ended sessions ({})", sessions.len())).strong(),
    )
    .id_salt("video-sessions")
    .default_open(true)
    .show_unindented(ui, |ui| {
        let mut builder = TableBuilder::new(ui)
            .id_salt("video-sessions-table")
            .striped(true)
            .resizable(true)
            .vscroll(false)
            .sense(Sense::click())
            .cell_layout(EguiLayout::left_to_right(Align::Center));
        for (i, (_, width, _)) in SESSION_COLUMNS.iter().enumerate() {
            let base = if i + 1 == SESSION_COLUMNS.len() {
                TableColumn::remainder()
            } else {
                TableColumn::initial(*width)
            };
            builder = builder.column(base.at_least(48.0).clip(true));
        }
        builder
            .header(HEADER_HEIGHT, |mut header| {
                for (label, _, right) in SESSION_COLUMNS {
                    header.col(|ui| {
                        cell_text(ui, RichText::new(label).strong(), right);
                    });
                }
            })
            .body(|body| {
                body.rows(ROW_HEIGHT, sessions.len(), |mut table_row| {
                    let session = sessions[table_row.index()];
                    session_row(&mut table_row, session, now, tokens, actions);
                });
            });
    });
}

fn session_row(
    table_row: &mut TableRow<'_, '_>,
    session: &FinishedSession,
    now: SystemTime,
    tokens: &ThemeTokens,
    actions: &mut Vec<VideoAction>,
) {
    let name = if session.app.is_empty() || session.app == session.process {
        session.process.clone()
    } else {
        format!("{} ({})", session.process, session.app)
    };
    let stats = &session.stats;
    let pair = |avg: Option<f64>, peak: Option<f64>| match (avg, peak) {
        (None, None) => percent(None),
        _ => format!("{} / {}", percent(avg), percent(peak)),
    };
    let cells = [
        name.clone(),
        work(session.operation, &session.codecs),
        session.method.clone(),
        ago(session.ended, now),
        clock(session.duration()),
        pair(stats.video_avg, stats.video_peak),
        pair(stats.cpu_avg, stats.cpu_peak),
    ];
    for (text, (_, _, right)) in cells.into_iter().zip(SESSION_COLUMNS) {
        table_row.col(|ui| {
            cell_text(ui, RichText::new(text).color(tokens.text_primary), right);
        });
    }
    let response = table_row.response().on_hover_ui(|ui| {
        ui.strong(&name);
        ui.label(format!(
            "{} with {} · PID {}",
            work(session.operation, &session.codecs),
            session.method,
            session.pid
        ));
        if let Some(gpu) = &session.gpu {
            ui.label(format!("GPU: {gpu}"));
        }
        ui.label(format!(
            "From {} to {} (UTC)",
            kwinfo_core::logging::iso_utc(session.started),
            kwinfo_core::logging::iso_utc(session.ended)
        ));
        if let Some(user) = &session.user {
            ui.label(format!("User: {user}"));
        }
        if !session.command.is_empty() {
            let command: String = session.command.chars().take(COMMAND_SHOWN).collect();
            ui.label(RichText::new(command).monospace().small());
        }
    });
    response.context_menu(|ui| {
        ui.set_min_width(200.0);
        if !session.command.is_empty() && ui.button("Copy command line").clicked() {
            action!("video.copy_command", pid = session.pid);
            ui.ctx().copy_text(session.command.clone());
            actions.push(VideoAction::Service(ServiceAction::Copied(
                "the command line".to_string(),
            )));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use kwinfo_core::video::{Method, SessionStats};

    fn row(pid: u32, process: &str, video: Option<f64>, cpu: Option<f64>, idle: bool) -> VideoRow {
        VideoRow {
            pid,
            service: None,
            app: String::new(),
            process: process.to_string(),
            user: None,
            operation: Operation::Decode,
            guessed: false,
            decode: Some(Method::Vaapi),
            encode: None,
            filters: None,
            api: Some(Method::Vaapi),
            codecs: "AV1".to_string(),
            gpu: None,
            engines: vec![("Video".to_string(), video.unwrap_or(0.0))],
            video_load: video,
            cpu,
            active_for: Duration::from_secs(u64::from(pid)),
            stats: SessionStats::default(),
            idle,
            command: String::new(),
        }
    }

    fn table(rows: Vec<VideoRow>) -> VideoTable {
        VideoTable {
            rows,
            taken_at: Some(Instant::now()),
            ..VideoTable::default()
        }
    }

    fn pids(rows: &[&VideoRow]) -> Vec<u32> {
        rows.iter().map(|r| r.pid).collect()
    }

    #[test]
    fn rows_sort_with_idle_ones_and_missing_figures_last() {
        let table = table(vec![
            row(1, "mpv", Some(10.0), Some(5.0), false),
            row(2, "ffmpeg", Some(60.0), Some(2.0), false),
            row(3, "HandBrakeCLI", None, Some(80.0), false),
            row(4, "obs", Some(0.0), Some(0.1), true),
        ]);
        let mut state = VideoState::default();
        assert_eq!(pids(&visible_rows(&table, "", &state)), [2, 1, 3, 4]);
        state.sort_by(VideoColumn::Video);
        assert_eq!(
            pids(&visible_rows(&table, "", &state)),
            [1, 2, 3, 4],
            "smallest first, but the row without a figure still last"
        );
        state.sort_by(VideoColumn::Cpu);
        assert_eq!(pids(&visible_rows(&table, "", &state)), [3, 1, 2, 4]);
        state.sort_by(VideoColumn::Process);
        assert_eq!(pids(&visible_rows(&table, "", &state)), [2, 3, 1, 4]);
        state.sort_by(VideoColumn::Engines);
        assert_eq!(state.sort, VideoColumn::Process, "not sortable");
        assert_eq!(pids(&visible_rows(&table, "hand", &state)), [3]);
        assert_eq!(pids(&visible_rows(&table, "va-api", &state)), [2, 3, 1, 4]);
        assert!(visible_rows(&table, "hevc", &state).is_empty());
    }

    #[test]
    fn trends_follow_each_table_once_and_forget_ended_processes() {
        let base = Instant::now();
        let at = |seconds: u64| Some(base + Duration::from_secs(seconds));
        let mut state = VideoState::default();
        let mut first = table(vec![row(1, "mpv", Some(10.0), Some(5.0), false)]);
        first.taken_at = at(0);
        state.update(&first);
        state.update(&first);
        assert_eq!(state.trend_len(1), 1, "the same table counts once");
        first.taken_at = at(1);
        first.rows.push(row(2, "ffmpeg", None, None, false));
        state.update(&first);
        assert_eq!((state.trend_len(1), state.trend_len(2)), (2, 1));
        assert!(
            state.trends[&2][0].video.is_nan(),
            "a missing figure is a gap"
        );
        assert!((state.now() - 1.0).abs() < 1e-9);

        let mut later = table(vec![row(2, "ffmpeg", Some(1.0), None, false)]);
        later.taken_at = at(2);
        state.update(&later);
        assert_eq!((state.trend_len(1), state.trend_len(2)), (0, 2));
    }

    #[test]
    fn work_reads_as_words_without_arrows() {
        assert_eq!(codecs_text("H.264 → HEVC"), "H.264 to HEVC");
        assert_eq!(codecs_text("→ AV1"), "to AV1");
        assert_eq!(
            work(Operation::Transcode, "H.264 → HEVC"),
            "Transcode H.264 to HEVC"
        );
        assert_eq!(work(Operation::Transcode, "→ HEVC"), "Transcode to HEVC");
        assert_eq!(work(Operation::Encode, "→ H.264"), "Encode H.264");
        assert_eq!(work(Operation::Decode, "AV1"), "Decode AV1");
        assert_eq!(work(Operation::Unknown, ""), "Decode or encode");
    }

    #[test]
    fn times_read_as_clocks_and_ages() {
        assert_eq!(clock(Duration::from_secs(754)), "12:34");
        assert_eq!(clock(Duration::from_secs(3723)), "1:02:03");
        let now = SystemTime::now();
        assert_eq!(ago(now, now), "just now");
        assert_eq!(ago(now - Duration::from_secs(55 * 60), now), "55 min ago");
        assert_eq!(ago(now - Duration::from_secs(3 * 3600), now), "3 h ago");
    }

    #[test]
    fn engine_tiles_fill_their_rows_evenly() {
        // The default window: four tiles share a row; five make rows of three and two
        // rather than four and one; eight make two rows of four.
        assert_eq!(tile_layout(4, 764.0), (4, 185.0));
        assert_eq!(tile_layout(5, 764.0), (3, 249.0));
        assert_eq!(tile_layout(8, 764.0), (4, 185.0));
        // Fewer than fit grow to fill the width; a narrow window still has one a row.
        assert_eq!(tile_layout(2, 764.0), (2, 378.0));
        assert_eq!(tile_layout(3, 150.0), (1, 150.0));
        assert_eq!(tile_layout(0, 764.0), (1, 764.0));
    }

    #[test]
    fn engine_hints_say_what_and_from_where() {
        assert!(engine_hint("pmu.video").starts_with("Decoding and encoding"));
        assert!(engine_hint("pmu.video1").contains("helper"));
        assert!(engine_hint("clients.video-enhance").starts_with("Scaling"));
        assert!(engine_hint("amdgpu.vcn").contains("firmware"));
        assert!(engine_hint("amdgpu.freq1_input").ends_with("From the GPU's driver."));
        assert!(engine_hint("pmu.rc6_media").contains("RC6"));
    }
}
