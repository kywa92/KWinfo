//! Per-service usage (PLAN.md section 3.8): how much CPU, memory, GPU time and GPU memory
//! each systemd unit uses, from the cgroup v2 tree and the DRM clients' fdinfo.
//!
//! The [`ServicesBackend`] runs in the sampler thread like any other backend. It publishes
//! a [`ServiceTable`] for the Services view through a [`ServicesHandle`], makes every
//! service the user pinned a device group of the sensor table, and adds a GPU Memory Used
//! row to every GPU.

mod backend;
pub mod gpu_clients;
mod live;
pub(crate) mod mock;
pub mod names;
pub mod units;

use std::cmp::Ordering;
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};

pub use backend::{
    ENGINE_KEY_PREFIX, GPU_MEMORY_KEY, ServicesBackend, ServicesHandle, VIDEO_DEVICE, VIDEO_ROWS,
    engine_row_label,
};
pub use gpu_clients::{ClientScanner, EngineCounter, GpuClient, ScanResult};

use crate::backends::BackendChoice;
use crate::model::{ChannelId, DeviceId, Kind};
use crate::sysroot::{SysRoot, natural_cmp};
use crate::video::libraries::Libraries;

/// What a service row stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ServiceKind {
    /// A `.service` of the system manager.
    System,
    /// A service of a user's own manager, the desktop session's included (GNOME Shell,
    /// PipeWire).
    User,
    /// A desktop application, all its running instances together.
    App,
    /// A login session (`session-N.scope`): a terminal or SSH login and what it started.
    Session,
    /// A container or virtual machine: Docker, Podman, systemd-nspawn, LXC.
    Container,
    /// Any other unit of the system manager, such as `init.scope` (systemd itself).
    Other,
}

impl ServiceKind {
    /// The Type column.
    pub fn label(self) -> &'static str {
        match self {
            ServiceKind::System => "System service",
            ServiceKind::User => "User service",
            ServiceKind::App => "App",
            ServiceKind::Session => "Login session",
            ServiceKind::Container => "Container",
            ServiceKind::Other => "System",
        }
    }

    /// What a pinned service's group in the sensor table starts with: "Service: nginx".
    pub fn group_prefix(self) -> &'static str {
        match self {
            ServiceKind::System => "Service",
            ServiceKind::User => "User service",
            ServiceKind::App => "App",
            ServiceKind::Session => "Session",
            ServiceKind::Container => "Container",
            ServiceKind::Other => "System",
        }
    }

    /// The first part of a service key.
    fn key_prefix(self) -> &'static str {
        match self {
            ServiceKind::System => "system",
            ServiceKind::User => "user",
            ServiceKind::App => "app",
            ServiceKind::Session => "session",
            ServiceKind::Container => "container",
            ServiceKind::Other => "other",
        }
    }

    fn from_key_prefix(prefix: &str) -> Option<Self> {
        Some(match prefix {
            "system" => ServiceKind::System,
            "user" => ServiceKind::User,
            "app" => ServiceKind::App,
            "session" => ServiceKind::Session,
            "container" => ServiceKind::Container,
            "other" => ServiceKind::Other,
            _ => return None,
        })
    }
}

/// One service and what it used during the last tick.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceRow {
    /// Stable identity, also across restarts and new app instances: `system:nginx.service`,
    /// `user:1000:pipewire.service`, `app:1000:org.gnome.Nautilus`.
    pub key: Arc<str>,
    /// What the view shows: "nginx", "Files", "Login session 2".
    pub name: String,
    /// The unit, for the tooltip and "Copy unit name"; an app's first instance.
    pub unit: String,
    pub kind: ServiceKind,
    /// The owner of a user's unit, by name.
    pub user: Option<String>,
    /// Running instances merged into the row (apps).
    pub instances: u32,
    /// Share of all CPUs during the last tick, in percent; `None` on a service's first tick.
    pub cpu: Option<f64>,
    /// `memory.current` in bytes; `None` without memory accounting.
    pub memory: Option<f64>,
    /// Load of the busiest GPU engine class, in percent; `None` without GPU client data.
    pub gpu: Option<f64>,
    /// Every engine class the service used, with its load, busiest first.
    pub gpu_engines: Vec<(String, f64)>,
    /// Load of the busiest video engine class (Video, Video Enhance, Video Decode, Video
    /// Encode, JPEG), in percent; `None` without GPU client data.
    pub video: Option<f64>,
    /// Resident GPU memory in bytes; `None` when the kernel does not report it.
    pub gpu_memory: Option<f64>,
}

impl ServiceRow {
    /// The name as lists show it: "Files", or "Files (alex)" for another user's.
    pub fn display_name(&self) -> String {
        match &self.user {
            Some(user) => format!("{} ({user})", self.name),
            None => self.name.clone(),
        }
    }
}

/// What lists of services are sorted by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Type,
    Cpu,
    Memory,
    Gpu,
    GpuMemory,
}

impl SortKey {
    /// Whether the key is a figure (largest first is the natural order) rather than a
    /// name (A to Z).
    pub fn numeric(self) -> bool {
        !matches!(self, SortKey::Name | SortKey::Type)
    }

    /// The row's figure for a numeric key.
    pub fn value(self, row: &ServiceRow) -> Option<f64> {
        match self {
            SortKey::Cpu => row.cpu,
            SortKey::Memory => row.memory,
            SortKey::Gpu => row.gpu,
            SortKey::GpuMemory => row.gpu_memory,
            SortKey::Name | SortKey::Type => None,
        }
    }
}

/// Sorts `rows` by `key`, reversed when `descending`. Rows without a figure for the key
/// come last either way; ties go by name, then owner, then key, so that rows keep their
/// places from one poll to the next.
pub fn sort_rows(rows: &mut [&ServiceRow], key: SortKey, descending: bool) {
    rows.sort_by(|a, b| {
        let by_name = || {
            natural_cmp(&a.name.to_lowercase(), &b.name.to_lowercase())
                .then_with(|| a.user.cmp(&b.user))
                .then_with(|| a.key.cmp(&b.key))
        };
        let directed = |order: Ordering| {
            if descending { order.reverse() } else { order }
        };
        match key {
            SortKey::Name => directed(by_name()),
            SortKey::Type => directed(a.kind.label().cmp(b.kind.label())).then_with(by_name),
            key => match (key.value(a), key.value(b)) {
                (Some(x), Some(y)) => directed(x.total_cmp(&y)).then_with(by_name),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => by_name(),
            },
        }
    });
}

/// Whose GPU clients the GPU columns include.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuScope {
    /// Every process's: through the helper, or because KWinfo runs as root.
    All,
    /// Only the processes of the user KWinfo runs as.
    OwnProcesses,
    /// None: there is no GPU, or nothing to read.
    #[default]
    Unavailable,
}

/// What the Services view shows, as of one sampler tick.
#[derive(Clone, Debug, Default)]
pub struct ServiceTable {
    /// The services, in no particular order; the view sorts them.
    pub rows: Vec<ServiceRow>,
    /// `true` when every service is in `rows`, `false` when only the pinned ones are
    /// (the view was closed).
    pub complete: bool,
    pub gpu_scope: GpuScope,
    /// Why rows or columns are missing, for the view's status line.
    pub notes: Vec<String>,
    /// When the table was collected; `None` before the first tick.
    pub taken_at: Option<Instant>,
}

impl ServiceTable {
    /// What the services use together: CPU, memory and GPU memory; `None` where no row
    /// has the figure.
    pub fn totals(&self) -> (Option<f64>, Option<f64>, Option<f64>) {
        let sum = |key: SortKey| {
            self.rows
                .iter()
                .filter_map(|row| key.value(row))
                .reduce(|a, b| a + b)
        };
        (
            sum(SortKey::Cpu),
            sum(SortKey::Memory),
            sum(SortKey::GpuMemory),
        )
    }
}

/// GPU clients, and when they were read.
pub type ClientReading = (Instant, Arc<Vec<GpuClient>>);

/// GPU clients from a source that can read every process: the privileged helper.
pub trait GpuClientSource: Send {
    /// The clients as of the latest sampler tick; `None` when the source has none right
    /// now (the helper is not running, or too old to ask).
    fn clients(&mut self) -> Option<ClientReading>;

    /// What the libraries of `pids` say about their video work, for processes KWinfo
    /// may not read itself (other users'). `None` when the source cannot read them; a
    /// process missing from the answer has exited.
    fn libraries(&mut self, pids: &[u32]) -> Option<Vec<(u32, Libraries)>> {
        let _ = pids;
        None
    }

    /// Whether the source reads the engine counters of `driver`'s GPUs itself (the
    /// helper's i915 PMU rows), which engine rows summed from the clients would repeat.
    fn engine_counters(&self, driver: &str) -> bool {
        let _ = driver;
        false
    }
}

/// The metrics of a pinned service, as channel keys and row labels.
pub const PINNED_ROWS: [(&str, &str); 5] = [
    ("cpu", "CPU Usage"),
    ("memory", "Memory Used"),
    ("gpu", "GPU Load"),
    ("video", "GPU Video Load"),
    ("gpu_memory", "GPU Memory Used"),
];

/// What a metric of [`PINNED_ROWS`] measures: a share (CPU, GPU, video engines) or an
/// amount of memory.
pub fn metric_kind(metric: &str) -> Kind {
    if metric.ends_with("memory") {
        Kind::Capacity
    } else {
        Kind::Usage
    }
}

/// The sensor-table group of a pinned service: `svc:<key>`.
pub fn device_id(key: &str) -> DeviceId {
    DeviceId::new(format!("svc:{key}"))
}

/// One row of a pinned service's group; `metric` is a key of [`PINNED_ROWS`].
pub fn channel_id(key: &str, metric: &str) -> ChannelId {
    ChannelId::new(&device_id(key), metric)
}

/// The service key a pinned group's device id stands for.
pub fn key_of_device(device: &str) -> Option<&str> {
    device.strip_prefix("svc:")
}

/// The services backend for the same choice as [`BackendSet::build`]: the live system,
/// a captured tree, or the mock generator (also on machines without Linux).
///
/// [`BackendSet::build`]: crate::BackendSet::build
pub fn backend_for(
    choice: &BackendChoice,
    privileged: Option<Box<dyn GpuClientSource>>,
) -> (ServicesBackend, ServicesHandle) {
    match choice {
        BackendChoice::Mock => ServicesBackend::new(Box::new(mock::MockSource::new())),
        BackendChoice::Replay(dir) => {
            let source = live::LiveSource::new(SysRoot::new(dir), privileged);
            ServicesBackend::new(Box::new(source))
        }
        BackendChoice::Auto => {
            if cfg!(target_os = "linux") {
                let source = live::LiveSource::new(SysRoot::host(), privileged);
                ServicesBackend::new(Box::new(source))
            } else {
                ServicesBackend::new(Box::new(mock::MockSource::new()))
            }
        }
    }
}
