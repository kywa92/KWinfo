//! The Services view (PLAN.md section 4.5): every systemd unit with the CPU, memory, GPU
//! load and GPU memory it uses, sorted by any column, narrowed by the quick filter, and
//! pinnable into the sensor table, where graphs, logging, alerts and the tray work for it.

use std::sync::Arc;

use egui::{Align, Button, Color32, Layout as EguiLayout, RichText, Sense, Ui, pos2, vec2};
use egui_extras::{Column as TableColumn, TableBuilder, TableRow};
use kwinfo_core::services::{GpuScope, ServiceRow, ServiceTable, SortKey, sort_rows};
use kwinfo_core::{TemperatureUnit, Unit, format_value};

use kwinfo_diag::action;

use crate::icons::{self, Icon};
use crate::table::{HEADER_HEIGHT, ROW_HEIGHT};
use crate::theme::ThemeTokens;

/// A column of the view, which it can be sorted by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortColumn {
    Service,
    Type,
    Cpu,
    Memory,
    Gpu,
    GpuMemory,
}

impl SortColumn {
    pub const ALL: [SortColumn; 6] = [
        SortColumn::Service,
        SortColumn::Type,
        SortColumn::Cpu,
        SortColumn::Memory,
        SortColumn::Gpu,
        SortColumn::GpuMemory,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SortColumn::Service => "Service",
            SortColumn::Type => "Type",
            SortColumn::Cpu => "CPU",
            SortColumn::Memory => "Memory",
            SortColumn::Gpu => "GPU",
            SortColumn::GpuMemory => "GPU Memory",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            SortColumn::Service => "The unit, or the application all of whose windows it runs",
            SortColumn::Type => "System or user service, app, login session, container",
            SortColumn::Cpu => "Share of all CPUs during the last poll",
            SortColumn::Memory => {
                "Memory charged to the service's cgroup, as systemctl status shows it"
            }
            SortColumn::Gpu => {
                "Load of the GPU engine the service uses most (3D, video, ...), as Windows \
                 Task Manager shows it"
            }
            SortColumn::GpuMemory => {
                "GPU buffers the service holds. A buffer two programs share, such as a \
                 window's, counts for both"
            }
        }
    }

    fn key(self) -> SortKey {
        match self {
            SortColumn::Service => SortKey::Name,
            SortColumn::Type => SortKey::Type,
            SortColumn::Cpu => SortKey::Cpu,
            SortColumn::Memory => SortKey::Memory,
            SortColumn::Gpu => SortKey::Gpu,
            SortColumn::GpuMemory => SortKey::GpuMemory,
        }
    }

    fn numeric(self) -> bool {
        self.key().numeric()
    }

    fn value(self, row: &ServiceRow) -> Option<f64> {
        self.key().value(row)
    }

    fn unit(self) -> Unit {
        match self {
            SortColumn::Memory | SortColumn::GpuMemory => Unit::Bytes,
            _ => Unit::Percent,
        }
    }

    fn width(self) -> f32 {
        match self {
            SortColumn::Service => 250.0,
            SortColumn::Type => 110.0,
            SortColumn::Cpu | SortColumn::Gpu => 72.0,
            SortColumn::Memory | SortColumn::GpuMemory => 96.0,
        }
    }
}

/// What the view keeps between frames.
#[derive(Debug)]
pub struct ServicesState {
    pub sort: SortColumn,
    pub descending: bool,
    pub selected: Option<Arc<str>>,
}

impl Default for ServicesState {
    /// The busiest services first.
    fn default() -> Self {
        Self {
            sort: SortColumn::Cpu,
            descending: true,
            selected: None,
        }
    }
}

impl ServicesState {
    /// Sorts by `column`: figures largest first, names A to Z. Sorting by the same
    /// column again reverses the order.
    pub fn sort_by(&mut self, column: SortColumn) {
        if self.sort == column {
            self.descending = !self.descending;
        } else {
            self.sort = column;
            self.descending = column.numeric();
        }
        action!(
            "services.sort",
            column = column.label(),
            descending = self.descending
        );
    }
}

/// Something only the application can do, asked for by a row or its menu.
#[derive(Clone, Debug, PartialEq)]
pub enum ServiceAction {
    /// Add the service to the sensor table (`true`) or take it out.
    Pin { key: Arc<str>, on: bool },
    /// Pin the service if it is not, then open the graph of one of its rows
    /// ([`kwinfo_core::services::PINNED_ROWS`]).
    ShowGraph { key: Arc<str>, metric: &'static str },
    /// Text went to the clipboard; the application confirms it briefly.
    Copied(String),
}

/// What the view reads in one frame.
pub struct ServicesView<'a> {
    pub table: &'a ServiceTable,
    pub tokens: &'a ThemeTokens,
    /// The keys of the pinned services.
    pub pinned: &'a [String],
    /// The quick filter in effect.
    pub filter: &'a str,
}

/// Whether a row matches the quick filter: its name, unit, type or owner.
fn matches(row: &ServiceRow, needle: &str) -> bool {
    [
        row.name.as_str(),
        row.unit.as_str(),
        row.kind.label(),
        row.user.as_deref().unwrap_or(""),
    ]
    .iter()
    .any(|text| text.to_lowercase().contains(needle))
}

/// The rows the filter keeps, in the chosen order. Rows without a figure in the sort
/// column come last whichever way it is sorted.
pub fn visible_rows<'a>(
    table: &'a ServiceTable,
    filter: &str,
    state: &ServicesState,
) -> Vec<&'a ServiceRow> {
    let needle = filter.trim().to_lowercase();
    let mut rows: Vec<&ServiceRow> = table
        .rows
        .iter()
        .filter(|row| needle.is_empty() || matches(row, &needle))
        .collect();
    sort_rows(&mut rows, state.sort.key(), state.descending);
    rows
}

/// What the line above the table says about whose GPU use the GPU columns show.
pub fn scope_text(scope: GpuScope) -> &'static str {
    match scope {
        GpuScope::All => "GPU columns cover every process",
        GpuScope::OwnProcesses => {
            "GPU columns cover only your processes: the helper reads every service's"
        }
        GpuScope::Unavailable => "No GPU to report on",
    }
}

/// Shows the view and returns what the application should do.
pub fn show(ui: &mut Ui, view: ServicesView<'_>, state: &mut ServicesState) -> Vec<ServiceAction> {
    let ServicesView {
        table,
        tokens,
        pinned,
        filter,
    } = view;
    let mut actions = Vec::new();
    if !table.complete {
        waiting(ui, tokens);
        return actions;
    }
    summary(ui, table, tokens);
    if table.rows.is_empty() {
        return actions;
    }
    let rows = visible_rows(table, filter, state);
    let gpu = table.gpu_scope != GpuScope::Unavailable;
    let mut clicked_header = None;
    let mut clicked_row = None;
    let height = ui.available_height();
    let mut builder = TableBuilder::new(ui)
        .id_salt("services-table")
        .striped(true)
        .resizable(true)
        .sense(Sense::click())
        .cell_layout(EguiLayout::left_to_right(Align::Center))
        .min_scrolled_height(0.0)
        .max_scroll_height(height);
    for (i, column) in SortColumn::ALL.into_iter().enumerate() {
        let base = if i + 1 == SortColumn::ALL.len() {
            TableColumn::remainder()
        } else {
            TableColumn::initial(column.width())
        };
        let minimum = if column.numeric() { 64.0 } else { 90.0 };
        builder = builder.column(base.at_least(minimum).clip(!column.numeric()));
    }
    builder
        .header(HEADER_HEIGHT, |mut header| {
            for column in SortColumn::ALL {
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
                let is_pinned = pinned.iter().any(|k| **k == *row.key);
                let selected = state.selected.as_deref() == Some(&*row.key);
                if service_row(
                    &mut table_row,
                    row,
                    is_pinned,
                    selected,
                    gpu,
                    tokens,
                    &mut actions,
                ) {
                    clicked_row = Some(Arc::clone(&row.key));
                }
            });
        });
    if let Some(column) = clicked_header {
        state.sort_by(column);
    }
    if let Some(key) = clicked_row {
        state.selected = Some(key);
    }
    actions
}

fn waiting(ui: &mut Ui, tokens: &ThemeTokens) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.3);
        ui.label(RichText::new("Collecting services…").size(18.0));
        ui.add_space(6.0);
        ui.label(
            RichText::new("CPU figures follow at the next poll.").color(tokens.text_secondary),
        );
    });
}

/// The line above the table: how many services, what they use together, and whose GPU
/// use is included; then why rows or columns are missing.
fn summary(ui: &mut Ui, table: &ServiceTable, tokens: &ThemeTokens) {
    let fmt = |v: Option<f64>, unit| format_value(v, unit, 1, TemperatureUnit::Celsius);
    let (cpu, memory, gpu_memory) = table.totals();
    let mut text = match table.rows.len() {
        1 => "1 service".to_string(),
        n => format!("{n} services"),
    };
    text.push_str(&format!(
        " · CPU {} · Memory {}",
        fmt(cpu, Unit::Percent),
        fmt(memory, Unit::Bytes)
    ));
    if table.gpu_scope != GpuScope::Unavailable {
        text.push_str(&format!(" · GPU memory {}", fmt(gpu_memory, Unit::Bytes)));
    }
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(text).color(tokens.text_primary));
                ui.label(RichText::new("·").color(tokens.text_secondary));
                ui.label(RichText::new(scope_text(table.gpu_scope)).color(tokens.text_secondary));
            });
            for note in &table.notes {
                ui.label(RichText::new(note).color(tokens.text_secondary));
            }
        });
}

/// A header cell that sorts by its column when clicked. Returns whether it was.
fn header_cell(
    ui: &mut Ui,
    column: SortColumn,
    state: &ServicesState,
    tokens: &ThemeTokens,
) -> bool {
    let active = state.sort == column;
    let draw = |ui: &mut Ui| {
        let response = ui
            .add(Button::new(RichText::new(column.label()).strong()).frame(false))
            .on_hover_text(format!("{}. Click to sort.", column.hint()));
        if active {
            sort_marker(ui, state.descending, tokens.text_secondary);
        }
        response.clicked()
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

/// A small triangle: pointing down for largest (or Z) first.
pub(crate) fn sort_marker(ui: &mut Ui, descending: bool, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(10.0, HEADER_HEIGHT), Sense::hover());
    let c = rect.center();
    let points = if descending {
        vec![
            pos2(c.x - 3.5, c.y - 2.0),
            pos2(c.x + 3.5, c.y - 2.0),
            pos2(c.x, c.y + 2.5),
        ]
    } else {
        vec![
            pos2(c.x - 3.5, c.y + 2.0),
            pos2(c.x + 3.5, c.y + 2.0),
            pos2(c.x, c.y - 2.5),
        ]
    };
    ui.painter().add(egui::Shape::convex_polygon(
        points,
        color,
        egui::Stroke::NONE,
    ));
}

/// Returns whether the row was clicked, to select it.
fn service_row(
    table_row: &mut TableRow<'_, '_>,
    row: &ServiceRow,
    pinned: bool,
    selected: bool,
    gpu: bool,
    tokens: &ThemeTokens,
    actions: &mut Vec<ServiceAction>,
) -> bool {
    table_row.set_selected(selected);
    for column in SortColumn::ALL {
        table_row.col(|ui| match column {
            SortColumn::Service => {
                ui.add_space(4.0);
                icons::icon(ui, Icon::Gear, tokens.text_secondary);
                ui.add_space(4.0);
                ui.label(RichText::new(row.display_name()).color(tokens.text_primary));
                if pinned {
                    ui.add_space(4.0);
                    icons::icon(ui, Icon::Sensor, tokens.accent);
                }
            }
            SortColumn::Type => {
                ui.label(RichText::new(row.kind.label()).color(tokens.text_secondary));
            }
            column => {
                let value = if gpu || !matches!(column, SortColumn::Gpu | SortColumn::GpuMemory) {
                    column.value(row)
                } else {
                    None
                };
                let text = format_value(value, column.unit(), 1, TemperatureUnit::Celsius);
                ui.with_layout(EguiLayout::right_to_left(Align::Center), |ui| {
                    ui.add_space(4.0);
                    ui.label(RichText::new(text).color(tokens.text_primary));
                });
            }
        });
    }
    let response = table_row.response();
    if response.double_clicked() {
        actions.push(ServiceAction::ShowGraph {
            key: Arc::clone(&row.key),
            metric: "cpu",
        });
    }
    let response = response.on_hover_ui(|ui| tooltip(ui, row, pinned, gpu));
    response.context_menu(|ui| menu(ui, row, pinned, gpu, actions));
    response.clicked()
}

fn tooltip(ui: &mut Ui, row: &ServiceRow, pinned: bool, gpu: bool) {
    ui.strong(row.display_name());
    ui.label(format!("{}: {}", row.kind.label(), row.unit));
    if row.instances > 1 {
        ui.label(format!("{} instances", row.instances));
    }
    if gpu && !row.gpu_engines.is_empty() {
        let engines: Vec<String> = row
            .gpu_engines
            .iter()
            .map(|(engine, load)| format!("{engine} {load:.1} %"))
            .collect();
        ui.label(format!("GPU engines: {}", engines.join(", ")));
    }
    if pinned {
        ui.label("In the sensor table");
    }
}

/// The menu of a service row.
fn menu(ui: &mut Ui, row: &ServiceRow, pinned: bool, gpu: bool, actions: &mut Vec<ServiceAction>) {
    ui.set_min_width(210.0);
    let key = || Arc::clone(&row.key);
    let (label, hint) = if pinned {
        (
            "Remove from sensors",
            "Take this service's group out of the sensor table",
        )
    } else {
        (
            "Add to sensors",
            "Show this service's CPU, memory and GPU use as sensors, for graphs, logging, \
             alerts and the tray",
        )
    };
    if ui.button(label).on_hover_text(hint).clicked() {
        actions.push(ServiceAction::Pin {
            key: key(),
            on: !pinned,
        });
    }
    ui.separator();
    let mut graphs = vec![("Show CPU graph", "cpu"), ("Show memory graph", "memory")];
    if gpu {
        graphs.extend([
            ("Show GPU graph", "gpu"),
            ("Show GPU memory graph", "gpu_memory"),
        ]);
    }
    for (label, metric) in graphs {
        let button = if label == "Show CPU graph" {
            Button::new(RichText::new(label).strong())
        } else {
            Button::new(label)
        };
        let hint = if pinned {
            "A live graph of this figure. Double-clicking the row shows the CPU graph."
        } else {
            "Adds the service to the sensors, then shows a live graph of this figure"
        };
        if ui.add(button).on_hover_text(hint).clicked() {
            actions.push(ServiceAction::ShowGraph { key: key(), metric });
        }
    }
    ui.separator();
    if ui
        .button("Copy unit name")
        .on_hover_text("For systemctl and journalctl")
        .clicked()
    {
        action!("services.copy_unit", service = %row.key);
        ui.ctx().copy_text(row.unit.clone());
        actions.push(ServiceAction::Copied(row.unit.clone()));
    }
}

#[cfg(test)]
mod tests {
    use kwinfo_core::services::ServiceKind;

    use super::*;

    fn row(key: &str, name: &str, cpu: Option<f64>, memory: Option<f64>) -> ServiceRow {
        ServiceRow {
            key: Arc::from(key),
            name: name.to_string(),
            unit: format!("{name}.service"),
            kind: ServiceKind::System,
            user: None,
            instances: 1,
            cpu,
            memory,
            gpu: None,
            gpu_engines: Vec::new(),
            video: None,
            gpu_memory: None,
        }
    }

    fn table() -> ServiceTable {
        let mut files = row(
            "app:1001:org.gnome.Nautilus",
            "Files",
            Some(0.1),
            Some(40.0),
        );
        files.kind = ServiceKind::App;
        files.user = Some("alex".into());
        ServiceTable {
            rows: vec![
                row("system:ssh.service", "ssh", Some(0.0), Some(6.0)),
                row("system:cups.service", "cups", Some(0.2), None),
                row(
                    "system:jellyfin.service",
                    "jellyfin",
                    Some(6.0),
                    Some(520.0),
                ),
                row("system:nginx.service", "nginx", None, Some(50.0)),
                files,
            ],
            complete: true,
            ..ServiceTable::default()
        }
    }

    fn names(rows: &[&ServiceRow]) -> Vec<String> {
        rows.iter().map(|r| r.display_name()).collect()
    }

    #[test]
    fn busiest_first_and_rows_without_figures_last() {
        let table = table();
        let mut state = ServicesState::default();
        assert_eq!(
            names(&visible_rows(&table, "", &state)),
            ["jellyfin", "cups", "Files (alex)", "ssh", "nginx"]
        );
        state.sort_by(SortColumn::Cpu);
        assert!(!state.descending);
        assert_eq!(
            names(&visible_rows(&table, "", &state)),
            ["ssh", "Files (alex)", "cups", "jellyfin", "nginx"],
            "still last when reversed"
        );
        state.sort_by(SortColumn::Memory);
        assert!(state.descending);
        assert_eq!(
            names(&visible_rows(&table, "", &state)),
            ["jellyfin", "nginx", "Files (alex)", "ssh", "cups"]
        );
        state.sort_by(SortColumn::Service);
        assert!(!state.descending, "names go A to Z first");
        assert_eq!(
            names(&visible_rows(&table, "", &state)),
            ["cups", "Files (alex)", "jellyfin", "nginx", "ssh"]
        );
    }

    #[test]
    fn the_filter_looks_at_names_units_types_and_owners() {
        let table = table();
        let state = ServicesState::default();
        assert_eq!(
            names(&visible_rows(&table, "ALEX", &state)),
            ["Files (alex)"]
        );
        assert_eq!(
            names(&visible_rows(&table, " app ", &state)),
            ["Files (alex)"]
        );
        assert_eq!(
            names(&visible_rows(&table, "jellyfin.service", &state)),
            ["jellyfin"]
        );
        assert!(visible_rows(&table, "nothing like it", &state).is_empty());
    }
}
