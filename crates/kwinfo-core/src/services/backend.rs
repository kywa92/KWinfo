//! The services backend in the sampler thread, and the handle the UI steers it with.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use arc_swap::ArcSwap;
use parking_lot::Mutex;

use super::{
    GpuScope, PINNED_ROWS, ServiceKind, ServiceTable, channel_id, device_id, key_of_device,
    metric_kind,
};
use crate::backend::Backend;
use crate::model::{self, Category, Channel, ChannelId, Device, DeviceId, Kind, Sample};

/// How often the GPUs are listed again when nothing else asks for an enumeration.
const RESCAN_EVERY: Duration = Duration::from_secs(60);

/// The channel key of a GPU's GPU Memory Used row.
pub const GPU_MEMORY_KEY: &str = "clients.memory";

/// Which services a tick needs.
pub(crate) struct Want<'a> {
    /// Every service, for the open Services view.
    pub all: bool,
    /// The pinned services, whose groups are in the sensor table.
    pub pinned: &'a [Arc<str>],
}

impl Want<'_> {
    pub fn includes(&self, key: &str) -> bool {
        self.all || self.pinned.iter().any(|k| &**k == key)
    }

    pub fn any(&self) -> bool {
        self.all || !self.pinned.is_empty()
    }
}

/// What a source collected in one tick.
pub(crate) struct Collected {
    pub table: ServiceTable,
    /// Resident memory of all of each GPU's clients, in bytes, by GPU device.
    pub gpu_memory: Vec<(DeviceId, Option<f64>)>,
    /// Where the GPU client data came from.
    pub gpu_source: model::Source,
}

/// Where services come from: the live system or the mock generator.
pub(crate) trait Source: Send {
    /// The GPUs, as the GPU backends name them.
    fn gpus(&mut self) -> Vec<Device>;

    /// The source of a pinned service's rows.
    fn channel_source(&self) -> model::Source;

    /// A service's kind, name and owner from its key alone, for a pinned service that is
    /// not running. `None` for something that is not a service key.
    fn describe(&mut self, key: &str) -> Option<(ServiceKind, String, Option<String>)>;

    /// One tick's figures for the services `want` asks for.
    fn collect(&mut self, want: &Want<'_>) -> Collected;
}

/// What the UI and the sampler thread share.
struct Shared {
    table: ArcSwap<ServiceTable>,
    control: Mutex<Control>,
    /// Bumped by every change of the pins, so that the backend enumerates again.
    generation: AtomicU64,
}

#[derive(Default)]
struct Control {
    pinned: Vec<Arc<str>>,
    view_open: bool,
}

/// How the UI reads the Services table and pins services. Cheap to clone.
#[derive(Clone)]
pub struct ServicesHandle {
    shared: Arc<Shared>,
}

impl ServicesHandle {
    /// The table as of the latest tick.
    pub fn table(&self) -> Arc<ServiceTable> {
        self.shared.table.load_full()
    }

    /// Says whether the Services view is showing. While it is not, only the pinned
    /// services are read.
    pub fn set_view_open(&self, open: bool) {
        self.shared.control.lock().view_open = open;
    }

    /// Replaces the pinned services. The sampler adds and drops their groups at its
    /// next tick.
    pub fn set_pinned(&self, keys: impl IntoIterator<Item = impl AsRef<str>>) {
        let mut seen = HashSet::new();
        let pinned: Vec<Arc<str>> = keys
            .into_iter()
            .filter(|k| seen.insert(k.as_ref().to_string()))
            .map(|k| Arc::from(k.as_ref()))
            .collect();
        let mut control = self.shared.control.lock();
        if control.pinned != pinned {
            control.pinned = pinned;
            self.shared.generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Pins one more service.
    pub fn pin(&self, key: &str) {
        let mut pinned = self.pinned();
        if !pinned.iter().any(|k| &**k == key) {
            pinned.push(Arc::from(key));
            self.set_pinned(pinned);
        }
    }

    pub fn unpin(&self, key: &str) {
        let pinned: Vec<Arc<str>> = self.pinned().into_iter().filter(|k| &**k != key).collect();
        self.set_pinned(pinned);
    }

    pub fn pinned(&self) -> Vec<Arc<str>> {
        self.shared.control.lock().pinned.clone()
    }

    pub fn is_pinned(&self, key: &str) -> bool {
        self.shared
            .control
            .lock()
            .pinned
            .iter()
            .any(|k| &**k == key)
    }
}

/// The services as a backend: pinned services as device groups, a GPU Memory Used row
/// per GPU, and the table for the Services view. See the module documentation.
pub struct ServicesBackend {
    source: Box<dyn Source>,
    shared: Arc<Shared>,
    /// The pins as of the last enumeration, whose groups the sampler has.
    groups: Vec<Arc<str>>,
    generation: u64,
    retired: Vec<DeviceId>,
    gpus: Vec<Device>,
    /// Whether the GPUs have their GPU Memory Used rows: once the GPU columns covered
    /// every process.
    memory_rows: bool,
    gpu_source: model::Source,
    /// Something changed that needs an enumeration at the next tick.
    rescan: bool,
    disabled: HashSet<ChannelId>,
}

impl ServicesBackend {
    pub(crate) fn new(source: Box<dyn Source>) -> (Self, ServicesHandle) {
        let shared = Arc::new(Shared {
            table: ArcSwap::from_pointee(ServiceTable::default()),
            control: Mutex::new(Control::default()),
            generation: AtomicU64::new(0),
        });
        let backend = Self {
            source,
            shared: Arc::clone(&shared),
            groups: Vec::new(),
            // Unlike any generation, so that the first enumeration reads the pins.
            generation: u64::MAX,
            retired: Vec::new(),
            gpus: Vec::new(),
            memory_rows: false,
            gpu_source: model::Source::Unprivileged,
            rescan: false,
            disabled: HashSet::new(),
        };
        (backend, ServicesHandle { shared })
    }

    /// The group of a pinned service: "App: Files", "Service: nginx (www-data)".
    fn group(&mut self, key: &Arc<str>, order: usize) -> (Device, Vec<Channel>) {
        let table = self.shared.table.load();
        let described = match table.rows.iter().find(|r| r.key == *key) {
            Some(row) => Some((row.kind, row.name.clone(), row.user.clone())),
            None => self.source.describe(key),
        };
        let (kind, name, user) =
            described.unwrap_or_else(|| (ServiceKind::Other, key.to_string(), None));
        let mut label = format!("{}: {name}", kind.group_prefix());
        if let Some(user) = user {
            label.push_str(&format!(" ({user})"));
        }
        let device = Device::new(device_id(key).as_str(), label, Category::Service)
            .with_order(u16::try_from(order).unwrap_or(u16::MAX));
        let source = self.source.channel_source();
        let has_gpu = !self.gpus.is_empty();
        let channels = PINNED_ROWS
            .iter()
            .filter(|(metric, _)| has_gpu || !metric.starts_with("gpu"))
            .map(|&(metric, label)| {
                Channel::new(&device.id, metric, label, metric_kind(metric)).with_source(source)
            })
            .collect();
        (device, channels)
    }
}

impl Backend for ServicesBackend {
    fn name(&self) -> &'static str {
        "services"
    }

    fn enumerate(&mut self) -> anyhow::Result<Vec<(Device, Vec<Channel>)>> {
        self.rescan = false;
        self.generation = self.shared.generation.load(Ordering::Acquire);
        let pinned = self.shared.control.lock().pinned.clone();
        self.gpus = self.source.gpus();

        let mut out: Vec<(Device, Vec<Channel>)> = Vec::new();
        for (order, key) in pinned.iter().enumerate() {
            out.push(self.group(key, order));
        }
        for gone in &self.groups {
            if !pinned.contains(gone) {
                self.retired.push(device_id(gone));
            }
        }
        self.groups = pinned;
        if self.memory_rows {
            for gpu in &self.gpus {
                let channel =
                    Channel::new(&gpu.id, GPU_MEMORY_KEY, "GPU Memory Used", Kind::Capacity)
                        .with_source(self.gpu_source);
                out.push((gpu.clone(), vec![channel]));
            }
        }
        Ok(out)
    }

    fn sample(&mut self, out: &mut Vec<Sample>) -> anyhow::Result<()> {
        let (pinned, all) = {
            let control = self.shared.control.lock();
            (control.pinned.clone(), control.view_open)
        };
        let collected = self.source.collect(&Want {
            all,
            pinned: &pinned,
        });
        let table = collected.table;

        for key in &self.groups {
            let row = table.rows.iter().find(|r| r.key == *key);
            for (metric, _) in PINNED_ROWS {
                let channel = channel_id(key, metric);
                if self.disabled.contains(&channel) {
                    continue;
                }
                let value = row.and_then(|row| match metric {
                    "cpu" => row.cpu,
                    "memory" => row.memory,
                    "gpu" => row.gpu,
                    _ => row.gpu_memory,
                });
                out.push(Sample::new(channel, value));
            }
        }

        let covers_all = table.gpu_scope == GpuScope::All;
        if self.memory_rows {
            for (gpu, value) in collected.gpu_memory {
                let channel = ChannelId::new(&gpu, GPU_MEMORY_KEY);
                if !self.disabled.contains(&channel) {
                    out.push(Sample::new(channel, value.filter(|_| covers_all)));
                }
            }
        } else if covers_all {
            // Enumerate again at the next tick to add the GPU Memory Used rows.
            self.memory_rows = true;
            self.gpu_source = collected.gpu_source;
            self.rescan = true;
        }
        self.shared.table.store(Arc::new(table));
        Ok(())
    }

    fn rescan_every(&self) -> Option<Duration> {
        let pins_changed = self.shared.generation.load(Ordering::Acquire) != self.generation;
        if self.rescan || pins_changed {
            Some(Duration::ZERO)
        } else {
            Some(RESCAN_EVERY)
        }
    }

    fn set_disabled(&mut self, disabled: &HashSet<ChannelId>) {
        self.disabled = disabled
            .iter()
            .filter(|id| key_of_device(id.device()).is_some() || id.key() == GPU_MEMORY_KEY)
            .cloned()
            .collect();
    }

    fn retired(&mut self) -> Vec<DeviceId> {
        std::mem::take(&mut self.retired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::mock::{MOCK_GPU, MockSource};

    fn mock() -> (ServicesBackend, ServicesHandle) {
        ServicesBackend::new(Box::new(MockSource::new()))
    }

    fn ids(found: &[(Device, Vec<Channel>)]) -> Vec<(&str, Vec<&str>)> {
        found
            .iter()
            .map(|(d, c)| (d.id.as_str(), c.iter().map(|c| c.label.as_str()).collect()))
            .collect()
    }

    #[test]
    fn pins_become_groups_and_unpinned_groups_retire() {
        let (mut backend, handle) = mock();
        handle.set_pinned(["system:jellyfin.service", "app:1001:org.gnome.Nautilus"]);
        assert_eq!(backend.rescan_every(), Some(Duration::ZERO));
        let found = backend.enumerate().unwrap();
        assert_eq!(backend.rescan_every(), Some(RESCAN_EVERY));
        assert_eq!(
            ids(&found),
            [
                (
                    "svc:system:jellyfin.service",
                    vec!["CPU Usage", "Memory Used", "GPU Load", "GPU Memory Used"]
                ),
                (
                    "svc:app:1001:org.gnome.Nautilus",
                    vec!["CPU Usage", "Memory Used", "GPU Load", "GPU Memory Used"]
                ),
            ]
        );
        assert_eq!(found[0].0.label, "Service: jellyfin");
        assert_eq!(found[1].0.label, "App: Files (alex)");
        assert_eq!(found[1].0.category, Category::Service);
        assert_eq!(found[1].0.order, 1);
        assert_eq!(found[0].1[1].kind, Kind::Capacity);
        assert_eq!(found[0].1[0].source, model::Source::Mock);
        assert!(backend.retired().is_empty());

        handle.unpin("system:jellyfin.service");
        assert!(!handle.is_pinned("system:jellyfin.service"));
        assert_eq!(backend.rescan_every(), Some(Duration::ZERO));
        let found = backend.enumerate().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            backend.retired(),
            [DeviceId::new("svc:system:jellyfin.service")]
        );
        assert!(backend.retired().is_empty(), "retired once");
    }

    #[test]
    fn pinned_rows_are_sampled_from_the_table() {
        let (mut backend, handle) = mock();
        handle.pin("app:1000:firefox_firefox");
        handle.pin("app:1000:firefox_firefox");
        assert_eq!(handle.pinned().len(), 1);
        backend.enumerate().unwrap();
        let mut out = Vec::new();
        backend.sample(&mut out).unwrap();
        let table = handle.table();
        // The view is closed: only the pinned service was read.
        assert!(!table.complete);
        assert_eq!(table.rows.len(), 1);
        let row = &table.rows[0];
        let value = |metric| {
            out.iter()
                .find(|s| s.channel == channel_id("app:1000:firefox_firefox", metric))
                .and_then(|s| s.value)
        };
        assert_eq!(value("cpu"), row.cpu);
        assert_eq!(value("memory"), row.memory);
        assert_eq!(value("gpu"), row.gpu);
        assert_eq!(value("gpu_memory"), row.gpu_memory);

        handle.set_view_open(true);
        backend.sample(&mut Vec::new()).unwrap();
        assert!(handle.table().complete);
        assert_eq!(handle.table().rows.len(), 14);
    }

    #[test]
    fn gpu_memory_rows_come_once_the_gpu_columns_cover_everyone() {
        let (mut backend, _handle) = mock();
        assert!(backend.enumerate().unwrap().is_empty());
        let mut out = Vec::new();
        backend.sample(&mut out).unwrap();
        // The mock covers everyone: the next tick enumerates to add the rows.
        assert_eq!(backend.rescan_every(), Some(Duration::ZERO));
        let found = backend.enumerate().unwrap();
        assert_eq!(ids(&found), [(MOCK_GPU, vec!["GPU Memory Used"])]);
        assert_eq!(found[0].0.category, Category::Gpu);
        out.clear();
        backend.sample(&mut out).unwrap();
        let channel = ChannelId::new(&DeviceId::new(MOCK_GPU), GPU_MEMORY_KEY);
        assert!(
            out.iter()
                .any(|s| s.channel == channel && s.value.is_some())
        );

        backend.set_disabled(&HashSet::from([channel.clone()]));
        out.clear();
        backend.sample(&mut out).unwrap();
        assert!(out.iter().all(|s| s.channel != channel));
    }

    #[test]
    fn a_pinned_service_that_is_not_running_keeps_its_group() {
        let (mut backend, handle) = mock();
        handle.pin("system:nginx.service");
        let found = backend.enumerate().unwrap();
        assert_eq!(found[0].0.label, "Service: nginx");
        let mut out = Vec::new();
        backend.sample(&mut out).unwrap();
        let cpu = channel_id("system:nginx.service", "cpu");
        assert_eq!(
            out.iter().find(|s| s.channel == cpu).map(|s| s.value),
            Some(None)
        );
    }
}
