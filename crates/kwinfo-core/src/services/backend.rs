//! The services backend in the sampler thread, and the handle the UI steers it with.
//! It also runs the video tracker (PLAN.md section 3.9), which needs the same GPU
//! clients.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use arc_swap::ArcSwap;
use parking_lot::Mutex;

use super::gpu_clients::engine_order;
use super::{
    GpuScope, PINNED_ROWS, ServiceKind, ServiceTable, channel_id, device_id, key_of_device,
    metric_kind,
};
use crate::backend::Backend;
use crate::model::{self, Category, Channel, ChannelId, Device, DeviceId, Kind, Sample};
use crate::video::VideoTable;
use crate::video::log::{VideoLog, VideoLogSpec, VideoLogStatus};

/// How often the GPUs are listed again when nothing else asks for an enumeration.
const RESCAN_EVERY: Duration = Duration::from_secs(60);

/// The channel key of a GPU's GPU Memory Used row.
pub const GPU_MEMORY_KEY: &str = "clients.memory";

/// What the channel keys of a GPU's engine rows, summed from its clients, start with:
/// `clients.video`. [`GPU_MEMORY_KEY`] starts with it too.
pub const ENGINE_KEY_PREFIX: &str = "clients.";

/// The Video Apps group of the sensor table.
pub const VIDEO_DEVICE: &str = "video:apps";

/// The rows of the Video Apps group: channel key, label, kind.
pub const VIDEO_ROWS: [(&str, &str, Kind); 3] = [
    ("software.cpu", "Software Video CPU Usage", Kind::Usage),
    (
        "software.processes",
        "Software Video Processes",
        Kind::Count,
    ),
    (
        "hardware.processes",
        "Hardware Video Processes",
        Kind::Count,
    ),
];

/// A GPU engine row's label, as the helper's PMU rows read: `GPU Video Engine Load`.
pub fn engine_row_label(class: &str) -> String {
    match class {
        "render" | "gfx" => "GPU Core Load",
        "video" => "GPU Video Engine Load",
        "video-enhance" => "GPU Video Enhance Load",
        "copy" => "GPU Copy Engine Load",
        "compute" => "GPU Compute Load",
        "dma" => "GPU DMA Load",
        "dec" => "GPU Video Decode Load",
        "enc" => "GPU Video Encode Load",
        "enc_1" => "GPU Video Encode 2 Load",
        "jpeg" => "GPU JPEG Decode Load",
        "vpe" => "GPU Video Processing Load",
        other => return format!("GPU {other} Load"),
    }
    .to_string()
}

/// Which services a tick needs.
pub(crate) struct Want<'a> {
    /// Every service, for the open Services view.
    pub all: bool,
    /// The pinned services, whose groups are in the sensor table.
    pub pinned: &'a [Arc<str>],
    /// The video table: the Video view is open, or the Video Apps rows are on.
    pub video: bool,
}

impl Want<'_> {
    pub fn includes(&self, key: &str) -> bool {
        self.all || self.pinned.iter().any(|k| &**k == key)
    }

    /// Whether anything needs the GPU clients.
    pub fn any(&self) -> bool {
        self.all || self.video || !self.pinned.is_empty()
    }
}

/// What a source collected in one tick.
/// A GPU's load per engine class, in percent; `None` before a second reading.
pub(crate) type EngineLoads = Vec<(String, Option<f64>)>;

pub(crate) struct Collected {
    pub table: ServiceTable,
    /// Resident memory of all of each GPU's clients, in bytes, by GPU device.
    pub gpu_memory: Vec<(DeviceId, Option<f64>)>,
    /// Load per engine class summed over each GPU's clients, for the GPUs whose clients
    /// all count and whose engines no other source reads; `None` before a second
    /// reading.
    pub gpu_engines: Vec<(DeviceId, EngineLoads)>,
    /// Where the GPU client data came from.
    pub gpu_source: model::Source,
    /// The video table, when [`Want::video`] asked for it.
    pub video: Option<VideoTable>,
}

/// Where services come from: the live system or the mock generator.
pub(crate) trait Source: Send {
    /// The GPUs, as the GPU backends name them.
    fn gpus(&mut self) -> Vec<Device>;

    /// The source of a pinned service's rows.
    fn channel_source(&self) -> model::Source;

    /// Whether there are processes to look at for video work: not in a captured tree
    /// without any, as `kwinfo-cli snapshot` writes them.
    fn has_processes(&self) -> bool {
        true
    }

    /// A service's kind, name and owner from its key alone, for a pinned service that is
    /// not running. `None` for something that is not a service key.
    fn describe(&mut self, key: &str) -> Option<(ServiceKind, String, Option<String>)>;

    /// One tick's figures for the services `want` asks for.
    fn collect(&mut self, want: &Want<'_>) -> Collected;
}

/// What the UI and the sampler thread share.
struct Shared {
    table: ArcSwap<ServiceTable>,
    video: ArcSwap<VideoTable>,
    video_log: Mutex<VideoLogStatus>,
    control: Mutex<Control>,
    /// Bumped by every change of the pins, so that the backend enumerates again.
    generation: AtomicU64,
}

#[derive(Default)]
struct Control {
    pinned: Vec<Arc<str>>,
    view_open: bool,
    video_open: bool,
    /// The video log the UI wants, while CSV logging is on.
    video_log: Option<VideoLogSpec>,
}

/// How the UI reads the Services and Video tables and pins services. Cheap to clone.
#[derive(Clone)]
pub struct ServicesHandle {
    shared: Arc<Shared>,
}

impl ServicesHandle {
    /// The table as of the latest tick.
    pub fn table(&self) -> Arc<ServiceTable> {
        self.shared.table.load_full()
    }

    /// The video table as of the latest tick; empty (no `taken_at`) while nothing asks
    /// for it.
    pub fn video_table(&self) -> Arc<VideoTable> {
        self.shared.video.load_full()
    }

    /// Says whether the Services view is showing. While it is not, only the pinned
    /// services are read.
    pub fn set_view_open(&self, open: bool) {
        self.shared.control.lock().view_open = open;
    }

    /// Says whether the Video view is showing. While it is not, processes are looked at
    /// only if the Video Apps rows are on.
    /// Starts, changes or stops the CSV log of video work; see [`crate::video::log`].
    /// A changed log starts new files.
    pub fn set_video_log(&self, spec: Option<VideoLogSpec>) {
        self.shared.control.lock().video_log = spec;
    }

    /// How the video log is going.
    pub fn video_log_status(&self) -> VideoLogStatus {
        self.shared.video_log.lock().clone()
    }

    pub fn set_video_view_open(&self, open: bool) {
        self.shared.control.lock().video_open = open;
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

/// The services as a backend: pinned services as device groups, GPU Memory Used and
/// engine rows per GPU, the Video Apps group, and the tables for the Services and Video
/// views. See the module documentation.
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
    /// The engine classes with a row, per GPU, in row order. Rows only come, so that
    /// their history stays while the helper is away.
    engine_rows: Vec<(DeviceId, Vec<String>)>,
    gpu_source: model::Source,
    /// Something changed that needs an enumeration at the next tick.
    rescan: bool,
    disabled: HashSet<ChannelId>,
    video_log: Option<VideoLog>,
}

impl ServicesBackend {
    pub(crate) fn new(source: Box<dyn Source>) -> (Self, ServicesHandle) {
        let shared = Arc::new(Shared {
            table: ArcSwap::from_pointee(ServiceTable::default()),
            video: ArcSwap::from_pointee(VideoTable::default()),
            video_log: Mutex::new(VideoLogStatus::default()),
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
            engine_rows: Vec::new(),
            gpu_source: model::Source::Unprivileged,
            rescan: false,
            disabled: HashSet::new(),
            video_log: None,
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
            .filter(|(metric, _)| has_gpu || !(metric.starts_with("gpu") || *metric == "video"))
            .map(|&(metric, label)| {
                Channel::new(&device.id, metric, label, metric_kind(metric)).with_source(source)
            })
            .collect();
        (device, channels)
    }

    /// Whether anything needs the video table this tick: the Video Apps rows, or
    /// `asked`, for the Video view or the video log.
    fn video_wanted(&self, asked: bool) -> bool {
        let device = DeviceId::new(VIDEO_DEVICE);
        let rows = || {
            VIDEO_ROWS
                .iter()
                .any(|(key, ..)| !self.disabled.contains(&ChannelId::new(&device, key)))
        };
        self.source.has_processes() && (asked || rows())
    }
}

impl ServicesBackend {
    /// Starts, changes or stops the video log as the UI asked, and logs this tick.
    fn log_video(&mut self, spec: Option<VideoLogSpec>, video: &VideoTable) {
        if self.video_log.as_ref().map(VideoLog::spec) != spec.as_ref() {
            self.video_log = spec.map(|spec| VideoLog::new(spec, video));
            if self.video_log.is_none() {
                // Stopped: the status keeps the files and counts.
                self.shared.video_log.lock().active = false;
            }
        }
        if let Some(log) = &mut self.video_log {
            let now = video.taken_at.unwrap_or_else(Instant::now);
            log.record(video, now, SystemTime::now());
            *self.shared.video_log.lock() = log.status().clone();
        }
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

        if self.source.has_processes() {
            let video = Device::new(VIDEO_DEVICE, "Video Apps", Category::Video);
            let source = self.source.channel_source();
            let channels = VIDEO_ROWS
                .iter()
                .map(|&(key, label, kind)| {
                    Channel::new(&video.id, key, label, kind).with_source(source)
                })
                .collect();
            out.push((video, channels));
        }

        for gpu in &self.gpus {
            let mut channels = Vec::new();
            if let Some((_, classes)) = self.engine_rows.iter().find(|(id, _)| *id == gpu.id) {
                for class in classes {
                    let key = format!("{ENGINE_KEY_PREFIX}{class}");
                    channels.push(
                        Channel::new(&gpu.id, &key, engine_row_label(class), Kind::Usage)
                            .with_source(self.gpu_source),
                    );
                }
            }
            if self.memory_rows {
                channels.push(
                    Channel::new(&gpu.id, GPU_MEMORY_KEY, "GPU Memory Used", Kind::Capacity)
                        .with_source(self.gpu_source),
                );
            }
            if !channels.is_empty() {
                out.push((gpu.clone(), channels));
            }
        }
        Ok(out)
    }

    fn sample(&mut self, out: &mut Vec<Sample>) -> anyhow::Result<()> {
        let (pinned, all, video_open, log_spec) = {
            let control = self.shared.control.lock();
            (
                control.pinned.clone(),
                control.view_open,
                control.video_open,
                control.video_log.clone(),
            )
        };
        let video_wanted = self.video_wanted(video_open || log_spec.is_some());
        let collected = self.source.collect(&Want {
            all,
            pinned: &pinned,
            video: video_wanted,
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
                    "video" => row.video,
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

        // Engine rows: a class seen for the first time needs an enumeration.
        for (gpu, loads) in &collected.gpu_engines {
            let index = match self.engine_rows.iter().position(|(id, _)| id == gpu) {
                Some(index) => index,
                None => {
                    self.engine_rows.push((gpu.clone(), Vec::new()));
                    self.engine_rows.len() - 1
                }
            };
            let classes = &mut self.engine_rows[index].1;
            for (class, _) in loads {
                if !classes.contains(class) {
                    classes.push(class.clone());
                    classes.sort_by(|a, b| engine_order(a).cmp(&engine_order(b)));
                    self.gpu_source = collected.gpu_source;
                    self.rescan = true;
                }
            }
        }
        for (gpu, classes) in &self.engine_rows {
            let loads = collected
                .gpu_engines
                .iter()
                .find(|(id, _)| id == gpu)
                .map(|(_, loads)| loads);
            for class in classes {
                let channel = ChannelId::new(gpu, format!("{ENGINE_KEY_PREFIX}{class}"));
                if self.disabled.contains(&channel) {
                    continue;
                }
                // A class missing from a GPU's loads is idle; a GPU missing from them is
                // unknown this tick.
                let value = loads.and_then(|loads| {
                    loads
                        .iter()
                        .find(|(c, _)| c == class)
                        .map_or(Some(0.0), |(_, load)| *load)
                });
                out.push(Sample::new(channel, value));
            }
        }

        let video = collected.video.unwrap_or_default();
        if video_wanted {
            let device = DeviceId::new(VIDEO_DEVICE);
            let (software, hardware) = video.counts();
            for (key, ..) in VIDEO_ROWS {
                let channel = ChannelId::new(&device, key);
                if self.disabled.contains(&channel) {
                    continue;
                }
                let value = match key {
                    "software.cpu" => video.software_cpu(),
                    "software.processes" => software as f64,
                    _ => hardware as f64,
                };
                out.push(Sample::new(channel, video.taken_at.map(|_| value)));
            }
        }
        self.log_video(log_spec, &video);
        self.shared.video.store(Arc::new(video));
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
            .filter(|id| {
                key_of_device(id.device()).is_some()
                    || id.device() == VIDEO_DEVICE
                    || id.key().starts_with(ENGINE_KEY_PREFIX)
            })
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

    const PINNED: [&str; 5] = [
        "CPU Usage",
        "Memory Used",
        "GPU Load",
        "GPU Video Load",
        "GPU Memory Used",
    ];

    fn video_group() -> (&'static str, Vec<&'static str>) {
        (
            VIDEO_DEVICE,
            VIDEO_ROWS.iter().map(|&(_, label, _)| label).collect(),
        )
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
                ("svc:system:jellyfin.service", PINNED.to_vec()),
                ("svc:app:1001:org.gnome.Nautilus", PINNED.to_vec()),
                video_group(),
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
        assert_eq!(found.len(), 2);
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
        assert_eq!(value("video"), row.video);
        assert_eq!(value("gpu_memory"), row.gpu_memory);

        // The Video Apps rows are on, so the video table is there.
        let video = handle.video_table();
        assert_eq!(video.rows.len(), 5);
        let apps = DeviceId::new(VIDEO_DEVICE);
        let count = |key| {
            out.iter()
                .find(|s| s.channel == ChannelId::new(&apps, key))
                .and_then(|s| s.value)
        };
        assert_eq!(count("software.processes"), Some(2.0));
        assert_eq!(count("hardware.processes"), Some(2.0));
        assert_eq!(count("software.cpu"), Some(video.software_cpu()));

        handle.set_view_open(true);
        backend.sample(&mut Vec::new()).unwrap();
        assert!(handle.table().complete);
        assert_eq!(handle.table().rows.len(), 14);
    }

    #[test]
    fn gpu_memory_rows_come_once_the_gpu_columns_cover_everyone() {
        let (mut backend, _handle) = mock();
        assert_eq!(ids(&backend.enumerate().unwrap()), [video_group()]);
        let mut out = Vec::new();
        backend.sample(&mut out).unwrap();
        // The mock covers everyone: the next tick enumerates to add the rows.
        assert_eq!(backend.rescan_every(), Some(Duration::ZERO));
        let found = backend.enumerate().unwrap();
        assert_eq!(
            ids(&found),
            [video_group(), (MOCK_GPU, vec!["GPU Memory Used"])]
        );
        assert_eq!(found[0].0.category, Category::Video);
        assert_eq!(found[1].0.category, Category::Gpu);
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

    #[test]
    fn the_video_log_runs_while_asked_even_with_the_video_rows_hidden() {
        let (mut backend, handle) = mock();
        backend.enumerate().unwrap();
        let hidden: HashSet<ChannelId> = VIDEO_ROWS
            .iter()
            .map(|(key, ..)| ChannelId::new(&DeviceId::new(VIDEO_DEVICE), key))
            .collect();
        backend.set_disabled(&hidden);
        let mut out = Vec::new();
        backend.sample(&mut out).unwrap();
        assert!(handle.video_table().taken_at.is_none(), "nothing asks");

        let dir = tempfile::tempdir().unwrap();
        let spec = VideoLogSpec {
            folder: dir.path().to_path_buf(),
            interval: Duration::ZERO,
            rotate_daily: false,
        };
        handle.set_video_log(Some(spec));
        backend.sample(&mut out).unwrap();
        backend.sample(&mut out).unwrap();
        assert!(handle.video_table().taken_at.is_some());
        let status = handle.video_log_status();
        assert!(status.active);
        assert_eq!(status.rows, 10, "the mock's five processes, twice");
        let path = status.activity_path.clone().unwrap();
        assert!(path.starts_with(dir.path()));

        handle.set_video_log(None);
        backend.sample(&mut out).unwrap();
        let stopped = handle.video_log_status();
        assert!(!stopped.active);
        assert_eq!(
            stopped.activity_path,
            Some(path),
            "the status keeps the file"
        );
        assert!(handle.video_table().taken_at.is_none());
    }

    /// A source with one GPU whose engine loads the test sets.
    struct Engines {
        loads: Arc<Mutex<Vec<(DeviceId, EngineLoads)>>>,
        wanted_video: Arc<Mutex<Vec<bool>>>,
    }

    impl Source for Engines {
        fn gpus(&mut self) -> Vec<Device> {
            vec![Device::new("drm:0000:c1:00.0", "GPU: AMD", Category::Gpu)]
        }

        fn channel_source(&self) -> model::Source {
            model::Source::Unprivileged
        }

        fn describe(&mut self, _: &str) -> Option<(ServiceKind, String, Option<String>)> {
            None
        }

        fn collect(&mut self, want: &Want<'_>) -> Collected {
            self.wanted_video.lock().push(want.video);
            Collected {
                table: ServiceTable {
                    gpu_scope: GpuScope::All,
                    ..ServiceTable::default()
                },
                gpu_memory: Vec::new(),
                gpu_engines: self.loads.lock().clone(),
                gpu_source: model::Source::Helper,
                video: want.video.then(VideoTable::default),
            }
        }
    }

    #[test]
    fn engine_rows_come_with_their_first_load_and_stay() {
        let gpu = DeviceId::new("drm:0000:c1:00.0");
        let loads = Arc::new(Mutex::new(vec![(
            gpu.clone(),
            vec![
                ("gfx".to_string(), Some(12.0)),
                ("dec".to_string(), Some(40.0)),
            ],
        )]));
        let wanted_video = Arc::new(Mutex::new(Vec::new()));
        let source = Engines {
            loads: Arc::clone(&loads),
            wanted_video: Arc::clone(&wanted_video),
        };
        let (mut backend, handle) = ServicesBackend::new(Box::new(source));
        backend.enumerate().unwrap();
        let mut out = Vec::new();
        backend.sample(&mut out).unwrap();
        assert_eq!(backend.rescan_every(), Some(Duration::ZERO));
        let found = backend.enumerate().unwrap();
        assert_eq!(
            ids(&found),
            [
                video_group(),
                (
                    "drm:0000:c1:00.0",
                    vec!["GPU Core Load", "GPU Video Decode Load", "GPU Memory Used"]
                ),
            ]
        );
        assert_eq!(found[1].1[0].source, model::Source::Helper);

        let value = |out: &[Sample], class: &str| {
            let channel = ChannelId::new(&gpu, format!("{ENGINE_KEY_PREFIX}{class}"));
            out.iter().find(|s| s.channel == channel).map(|s| s.value)
        };
        out.clear();
        backend.sample(&mut out).unwrap();
        assert_eq!(value(&out, "dec"), Some(Some(40.0)));
        // Nobody uses the GPU: idle, not unknown.
        *loads.lock() = vec![(gpu.clone(), Vec::new())];
        out.clear();
        backend.sample(&mut out).unwrap();
        assert_eq!(value(&out, "gfx"), Some(Some(0.0)));
        // The helper went away: the rows stay, without values.
        loads.lock().clear();
        out.clear();
        backend.sample(&mut out).unwrap();
        assert_eq!(value(&out, "dec"), Some(None));
        assert_eq!(backend.rescan_every(), Some(RESCAN_EVERY));

        // With the Video Apps rows off and the Video view closed, processes are not
        // looked at.
        let apps = DeviceId::new(VIDEO_DEVICE);
        let off: HashSet<ChannelId> = VIDEO_ROWS
            .iter()
            .map(|(key, ..)| ChannelId::new(&apps, key))
            .collect();
        backend.set_disabled(&off);
        backend.sample(&mut Vec::new()).unwrap();
        assert_eq!(handle.video_table().taken_at, None);
        handle.set_video_view_open(true);
        backend.sample(&mut Vec::new()).unwrap();
        assert_eq!(*wanted_video.lock(), [true, true, true, true, false, true]);
    }
}
