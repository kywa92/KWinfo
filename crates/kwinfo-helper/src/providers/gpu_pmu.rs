//! Intel GPU engine load and RC6 residency from the i915 performance counters (PMU),
//! which need `CAP_PERFMON`: what `intel_gpu_top` shows.
//!
//! The PMU is `/sys/bus/event_source/devices/i915` (or `i915_<PCI address>` on kernels
//! that support several GPUs): `type` is the perf type, `cpumask` the CPU to count on,
//! and `events/<name>` holds `config=0x...` for each event. Engine `busy` events and
//! `rc6-residency` count nanoseconds, so load is their increase over elapsed time.
//!
//! Every engine of a class is read: Tiger Lake and later laptop parts have two video
//! engines (`vcs0`, `vcs1`; the kernel numbers the engines of a class from 0 whatever
//! their hardware number). A class with several engines gets a row for their average,
//! which is what the class's GPU client figures add up to, and a row per engine.
//! Meteor Lake's media GT names its RC6 counter `rc6-residency-gt1`.
//!
//! The `xe` driver's PMU (Linux 6.15 and later) differs and is left for later; the
//! services backend sums xe's GPU clients instead.

use std::io;
use std::time::Instant;

use kwinfo_core::backends::shared::gpus;
use kwinfo_core::sysroot::{list_dir, parse_cpu_list, read_int, read_string};
use kwinfo_core::{Category, Channel, ChannelId, Device, Kind, Sample, Source, SysRoot};

use super::{Provider, Status};

/// Engine classes as the PMU names them, with the channel key and row label of the
/// class: `vcs1-busy` is the second engine of class `vcs`.
const ENGINES: [(&str, &str, &str); 5] = [
    ("rcs", "pmu.render", "GPU Core Load"),
    ("vcs", "pmu.video", "GPU Video Engine Load"),
    ("vecs", "pmu.video_enhance", "GPU Video Enhance Load"),
    ("bcs", "pmu.copy", "GPU Copy Engine Load"),
    ("ccs", "pmu.compute", "GPU Compute Load"),
];

/// RC6 counters: the events tried in turn, the channel key and the row label.
const RC6: [(&[&str], &str, &str); 2] = [
    (
        &["rc6-residency", "rc6-residency-gt0"],
        "pmu.rc6",
        "GPU RC6 Residency",
    ),
    (
        &["rc6-residency-gt1"],
        "pmu.rc6_media",
        "GPU Media RC6 Residency",
    ),
];

/// The engines of `class` among a PMU's events, by number: `vcs0-busy`, `vcs1-busy`.
fn instances(events: &[String], class: &str) -> Vec<(u32, String)> {
    let mut found: Vec<(u32, String)> = events
        .iter()
        .filter_map(|event| {
            let number = event.strip_prefix(class)?.strip_suffix("-busy")?;
            Some((number.parse().ok()?, event.clone()))
        })
        .collect();
    found.sort();
    found
}

/// Opens and reads performance counters.
pub trait PerfCounters: Send {
    /// A system-wide counter of `config` on PMU `pmu`, counting on `cpu`; returns a handle.
    fn open(&mut self, pmu: u32, config: u64, cpu: i32) -> io::Result<usize>;
    fn read(&mut self, counter: usize) -> io::Result<u64>;
}

/// No performance counters (not Linux, or a captured tree).
pub struct NoCounters;

impl PerfCounters for NoCounters {
    fn open(&mut self, _: u32, _: u64, _: i32) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    fn read(&mut self, _: usize) -> io::Result<u64> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// The counters for `root`: the kernel's on the live Linux system, none otherwise.
pub fn host_counters(root: &SysRoot) -> Box<dyn PerfCounters> {
    #[cfg(target_os = "linux")]
    if root.is_host() {
        return Box::new(perf::Perf::default());
    }
    let _ = root;
    Box::new(NoCounters)
}

/// `config=0x30002` → `0x30002`.
pub fn parse_event(text: &str) -> Option<u64> {
    text.split(',').find_map(|term| {
        let value = term.trim().strip_prefix("config=")?;
        match value.strip_prefix("0x") {
            Some(hex) => u64::from_str_radix(hex, 16).ok(),
            None => value.parse().ok(),
        }
    })
}

/// One open counter and its previous reading.
#[derive(Debug)]
struct Counter {
    handle: usize,
    prev: Option<(u64, Instant)>,
}

/// A row: the average load of its counters, one engine or all of a class.
#[derive(Debug)]
struct Row {
    channel: ChannelId,
    counters: Vec<usize>,
}

/// See the module documentation.
pub struct GpuPmu {
    root: SysRoot,
    counters: Box<dyn PerfCounters>,
    open: Vec<Counter>,
    rows: Vec<Row>,
    status: Status,
}

impl GpuPmu {
    pub fn new(root: SysRoot, counters: Box<dyn PerfCounters>) -> Self {
        Self {
            root,
            counters,
            open: Vec::new(),
            rows: Vec::new(),
            status: Status::missing("The GPU counters have not been read yet"),
        }
    }

    /// Opens the counter of `event`, by its index into `self.open`.
    fn open_event(
        &mut self,
        dir: &std::path::Path,
        event: &str,
        pmu: u32,
        cpu: i32,
        failure: &mut Option<io::Error>,
    ) -> Option<usize> {
        let config = read_string(&dir.join("events").join(event)).and_then(|t| parse_event(&t))?;
        match self.counters.open(pmu, config, cpu) {
            Ok(handle) => {
                self.open.push(Counter { handle, prev: None });
                Some(self.open.len() - 1)
            }
            Err(err) => {
                failure.get_or_insert(err);
                None
            }
        }
    }

    /// The GPU device a PMU belongs to: the i915 card for `i915`, the card at the
    /// address for `i915_0000_00_02.0`.
    fn device_of(&self, pmu: &str) -> Device {
        let gpus = gpus(&self.root);
        let address = pmu.strip_prefix("i915_").map(|a| a.replace('_', ":"));
        let found = match &address {
            Some(address) => gpus.iter().find(|g| &g.address == address),
            None => gpus.iter().find(|g| g.driver.as_deref() == Some("i915")),
        };
        match (found, address) {
            (Some(gpu), _) => gpu.device.clone(),
            (None, Some(address)) => Device::new(format!("drm:{address}"), "GPU", Category::Gpu),
            (None, None) => Device::new("drm:i915", "GPU: Intel", Category::Gpu),
        }
    }
}

impl Provider for GpuPmu {
    fn name(&self) -> &'static str {
        "gpu_pmu"
    }

    fn enumerate(&mut self) -> Vec<(Device, Vec<Channel>)> {
        self.open.clear();
        self.rows.clear();
        let base = self.root.sys("bus/event_source/devices");
        let mut out = Vec::new();
        let mut failure = None;
        for pmu in list_dir(&base) {
            if pmu != "i915" && !pmu.starts_with("i915_") {
                continue;
            }
            let dir = base.join(&pmu);
            let Ok(kind) = read_int(&dir.join("type")) else {
                continue;
            };
            let kind = kind as u32;
            let cpu = read_string(&dir.join("cpumask"))
                .and_then(|mask| parse_cpu_list(&mask).first().copied())
                .unwrap_or(0) as i32;
            let events = list_dir(&dir.join("events"));
            let device = self.device_of(&pmu);
            let mut channels = Vec::new();
            let mut add = |rows: &mut Vec<Row>, key: String, label: String, counters| {
                let channel =
                    Channel::new(&device.id, &key, label, Kind::Usage).with_source(Source::Helper);
                rows.push(Row {
                    channel: channel.id.clone(),
                    counters,
                });
                channels.push(channel);
            };
            for (class, key, label) in ENGINES {
                let mut opened = Vec::new();
                for (number, event) in instances(&events, class) {
                    if let Some(index) = self.open_event(&dir, &event, kind, cpu, &mut failure) {
                        opened.push((number, index));
                    }
                }
                if opened.is_empty() {
                    continue;
                }
                let all = opened.iter().map(|&(_, index)| index).collect();
                add(&mut self.rows, key.to_string(), label.to_string(), all);
                if opened.len() > 1 {
                    let name = label.trim_end_matches(" Load");
                    for (place, &(number, index)) in opened.iter().enumerate() {
                        add(
                            &mut self.rows,
                            format!("{key}{number}"),
                            format!("{name} {} Load", place + 1),
                            vec![index],
                        );
                    }
                }
            }
            for (candidates, key, label) in RC6 {
                let found = candidates.iter().find(|e| events.iter().any(|x| x == *e));
                if let Some(event) = found
                    && let Some(index) = self.open_event(&dir, event, kind, cpu, &mut failure)
                {
                    add(
                        &mut self.rows,
                        key.to_string(),
                        label.to_string(),
                        vec![index],
                    );
                }
            }
            if !channels.is_empty() {
                out.push((device, channels));
            }
        }
        self.status = match (self.rows.is_empty(), failure) {
            (false, _) => Status::working(),
            (true, Some(err)) if err.kind() == io::ErrorKind::Unsupported => {
                Status::missing("GPU performance counters are only read on the live Linux system.")
            }
            (true, Some(err)) => Status::missing(format!(
                "The i915 performance counters could not be opened: {err}."
            )),
            (true, None) => Status::missing("There is no i915 GPU with performance counters."),
        };
        out
    }

    fn sample(&mut self, now: Instant, out: &mut Vec<Sample>) {
        let loads: Vec<Option<f64>> = self
            .open
            .iter_mut()
            .map(|counter| match self.counters.read(counter.handle) {
                Ok(ns) => {
                    let load = counter.prev.and_then(|(before, then)| {
                        let elapsed = now.checked_duration_since(then)?.as_nanos() as f64;
                        (elapsed > 0.0 && ns >= before)
                            .then(|| ((ns - before) as f64 / elapsed * 100.0).clamp(0.0, 100.0))
                    });
                    counter.prev = Some((ns, now));
                    load
                }
                Err(_) => None,
            })
            .collect();
        for row in &self.rows {
            let values: Option<Vec<f64>> = row.counters.iter().map(|&i| loads[i]).collect();
            let value = values
                .filter(|v| !v.is_empty())
                .map(|v| v.iter().sum::<f64>() / v.len() as f64);
            out.push(Sample::new(row.channel.clone(), value));
        }
    }

    fn status(&self) -> Status {
        self.status.clone()
    }
}

#[cfg(target_os = "linux")]
mod perf {
    //! `perf_event_open(2)` for system-wide counting events.
    #![allow(unsafe_code)]

    use std::fs::File;
    use std::io::{self, Read as _};
    use std::os::fd::{FromRawFd as _, RawFd};

    use super::PerfCounters;

    /// The first published version of `struct perf_event_attr` (`PERF_ATTR_SIZE_VER0`,
    /// 64 bytes), which every kernel accepts. All flags off: the counter runs at once.
    #[repr(C)]
    #[derive(Default)]
    struct PerfEventAttr {
        kind: u32,
        size: u32,
        config: u64,
        sample_period: u64,
        sample_type: u64,
        read_format: u64,
        flags: u64,
        wakeup_events: u32,
        bp_type: u32,
        config1: u64,
    }

    const PERF_FLAG_FD_CLOEXEC: libc::c_ulong = 8;

    #[derive(Default)]
    pub(super) struct Perf {
        files: Vec<File>,
    }

    impl PerfCounters for Perf {
        fn open(&mut self, pmu: u32, config: u64, cpu: i32) -> io::Result<usize> {
            let attr = PerfEventAttr {
                kind: pmu,
                size: std::mem::size_of::<PerfEventAttr>() as u32,
                config,
                ..PerfEventAttr::default()
            };
            // SAFETY: `attr` is a fully initialised perf_event_attr whose `size` field
            // matches its layout; the kernel only reads it. pid -1 with a CPU counts
            // system-wide, group fd -1 starts a new group.
            let fd = unsafe {
                libc::syscall(
                    libc::SYS_perf_event_open,
                    &attr as *const PerfEventAttr,
                    -1 as libc::pid_t,
                    cpu as libc::c_int,
                    -1 as libc::c_int,
                    PERF_FLAG_FD_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the kernel just returned this descriptor; nothing else owns it.
            let file = unsafe { File::from_raw_fd(fd as RawFd) };
            self.files.push(file);
            Ok(self.files.len() - 1)
        }

        fn read(&mut self, counter: usize) -> io::Result<u64> {
            let file = self
                .files
                .get_mut(counter)
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            let mut bytes = [0u8; 8];
            file.read_exact(&mut bytes)?;
            Ok(u64::from_ne_bytes(bytes))
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn the_attribute_struct_has_the_kernels_first_layout() {
            assert_eq!(std::mem::size_of::<super::PerfEventAttr>(), 64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::Duration;

    /// Counters whose values the test sets; opened events are recorded by config.
    #[derive(Default)]
    struct FakeCounters {
        opened: Vec<(u32, u64, i32)>,
        values: HashMap<usize, u64>,
    }

    impl PerfCounters for std::sync::Arc<std::sync::Mutex<FakeCounters>> {
        fn open(&mut self, pmu: u32, config: u64, cpu: i32) -> io::Result<usize> {
            let mut fake = self.lock().unwrap();
            fake.opened.push((pmu, config, cpu));
            Ok(fake.opened.len() - 1)
        }

        fn read(&mut self, counter: usize) -> io::Result<u64> {
            Ok(self
                .lock()
                .unwrap()
                .values
                .get(&counter)
                .copied()
                .unwrap_or(0))
        }
    }

    fn root() -> SysRoot {
        SysRoot::new(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-8700k"),
        )
    }

    #[test]
    fn events_parse_from_their_config_terms() {
        assert_eq!(parse_event("config=0x30002\n"), Some(0x30002));
        assert_eq!(parse_event("config=12"), Some(12));
        assert_eq!(parse_event("event=0x1,config=0x0"), Some(0));
        assert_eq!(parse_event("event=0x1"), None);
    }

    #[test]
    fn the_uhd_630_gets_engine_load_rows_in_its_gpu_group() {
        let fake = std::sync::Arc::new(std::sync::Mutex::new(FakeCounters::default()));
        let mut pmu = GpuPmu::new(root(), Box::new(fake.clone()));
        let devices = pmu.enumerate();
        assert_eq!(pmu.status(), Status::working());
        assert_eq!(devices.len(), 1);
        let (device, channels) = &devices[0];
        assert_eq!(device.id.as_str(), "drm:0000:00:02.0");
        let labels: Vec<&str> = channels.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "GPU Core Load",
                "GPU Video Engine Load",
                "GPU Video Enhance Load",
                "GPU Copy Engine Load",
                "GPU RC6 Residency",
            ]
        );
        let opened = fake.lock().unwrap().opened.clone();
        assert_eq!(opened[0], (17, 0x0, 0));
        assert_eq!(opened[4], (17, 0x10_0003, 0), "rc6-residency");

        let t0 = Instant::now();
        let mut out = Vec::new();
        pmu.sample(t0, &mut out);
        assert!(out.iter().all(|s| s.value.is_none()));
        {
            let mut fake = fake.lock().unwrap();
            fake.values.insert(0, 400_000_000); // render busy 0.4 s of 1 s
            fake.values.insert(4, 900_000_000); // RC6 0.9 s
        }
        out.clear();
        pmu.sample(t0 + Duration::from_secs(1), &mut out);
        assert_eq!(out[0].value, Some(40.0));
        assert_eq!(out[1].value, Some(0.0));
        assert_eq!(out[4].value, Some(90.0));
    }

    /// A PMU like a Raptor Lake laptop's: two video engines.
    fn two_video_engines() -> (tempfile::TempDir, SysRoot) {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("sys/bus/event_source/devices/i915/events");
        std::fs::create_dir_all(&events).unwrap();
        let pmu = events.parent().unwrap();
        std::fs::write(pmu.join("type"), "18\n").unwrap();
        std::fs::write(pmu.join("cpumask"), "0\n").unwrap();
        for (event, config) in [
            ("rcs0-busy", "0x0"),
            ("bcs0-busy", "0x1000"),
            ("vcs0-busy", "0x2000"),
            ("vcs1-busy", "0x2010"),
            ("vcs1-sema", "0x2012"),
            ("vecs0-busy", "0x3000"),
            ("rc6-residency", "0x100003"),
        ] {
            std::fs::write(events.join(event), format!("config={config}\n")).unwrap();
        }
        let root = SysRoot::new(dir.path());
        (dir, root)
    }

    #[test]
    fn every_video_engine_gets_a_row_and_the_class_their_average() {
        let fake = std::sync::Arc::new(std::sync::Mutex::new(FakeCounters::default()));
        let (_dir, root) = two_video_engines();
        let mut pmu = GpuPmu::new(root, Box::new(fake.clone()));
        let devices = pmu.enumerate();
        let (_, channels) = &devices[0];
        let rows: Vec<(&str, &str)> = channels
            .iter()
            .map(|c| (c.id.key(), c.label.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("pmu.render", "GPU Core Load"),
                ("pmu.video", "GPU Video Engine Load"),
                ("pmu.video0", "GPU Video Engine 1 Load"),
                ("pmu.video1", "GPU Video Engine 2 Load"),
                ("pmu.video_enhance", "GPU Video Enhance Load"),
                ("pmu.copy", "GPU Copy Engine Load"),
                ("pmu.rc6", "GPU RC6 Residency"),
            ]
        );
        let configs: Vec<u64> = fake.lock().unwrap().opened.iter().map(|o| o.1).collect();
        assert_eq!(
            configs,
            [0x0, 0x2000, 0x2010, 0x3000, 0x1000, 0x10_0003],
            "each counter opened once"
        );

        let t0 = Instant::now();
        pmu.sample(t0, &mut Vec::new());
        // The first video engine busy all second, the second idle.
        fake.lock().unwrap().values.insert(1, 1_000_000_000);
        let mut out = Vec::new();
        pmu.sample(t0 + Duration::from_secs(1), &mut out);
        let value = |key: &str| out.iter().find(|s| s.channel.key() == key).unwrap().value;
        assert_eq!(value("pmu.video0"), Some(100.0));
        assert_eq!(value("pmu.video1"), Some(0.0));
        assert_eq!(value("pmu.video"), Some(50.0));
    }

    #[test]
    fn without_counters_the_note_says_why() {
        let mut pmu = GpuPmu::new(root(), Box::new(NoCounters));
        assert!(pmu.enumerate().is_empty());
        assert!(pmu.status().note.unwrap().contains("live Linux"));

        let dir = tempfile::tempdir().unwrap();
        let mut none = GpuPmu::new(SysRoot::new(dir.path()), Box::new(NoCounters));
        assert!(none.enumerate().is_empty());
        assert!(none.status().note.unwrap().contains("no i915"));
    }
}
