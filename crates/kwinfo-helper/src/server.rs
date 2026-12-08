//! Answering requests, whatever the transport: [`Helper::handle`] turns a
//! [`Request`] into a [`Response`].

use std::time::{Duration, Instant};

use kwinfo_core::services::{ClientScanner, GpuClient};
use kwinfo_core::video::libraries::Libraries;
use kwinfo_core::{Channel, Device, SysRoot};
use kwinfo_ipc::{
    Capabilities, DeviceEntry, MAX_LIBRARY_PIDS, PROTOCOL_VERSION, ProcessLibraries, Request,
    Response, SampleEntry,
};
use tracing::{debug, info};

use crate::providers::{self, Provider, Sources};

/// Requests closer together than this get the previous readings: every reading is an
/// average over at least this long (see `providers::rapl::MIN_WINDOW`).
pub const MIN_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);

/// Why [`Capabilities::gpu_clients`] is off although the helper looks for GPU clients.
pub const GPU_CLIENTS_NOTE: &str = "The helper cannot read other users' processes \
     (CAP_SYS_PTRACE is missing), so the Services view's GPU columns cover only yours.";

struct Slot {
    provider: Box<dyn Provider>,
    devices: Vec<(Device, Vec<Channel>)>,
    scanned: Option<Instant>,
}

/// Every process's GPU clients, for [`Request::DrmClients`], and their libraries, for
/// [`Request::VideoLibraries`].
struct Clients {
    root: SysRoot,
    scanner: ClientScanner,
    /// Whether the last scan could read every process; `None` before the first.
    reads_all: Option<bool>,
    last: Option<(Instant, Vec<GpuClient>)>,
}

impl Clients {
    fn read(&mut self, now: Instant) -> Vec<GpuClient> {
        if let Some((then, clients)) = &self.last
            && now.saturating_duration_since(*then) < MIN_SAMPLE_INTERVAL
        {
            return clients.clone();
        }
        let scan = self.scanner.scan(now);
        if scan.denied > 0 {
            debug!(
                processes = scan.denied,
                "GPU clients of some processes are unreadable"
            );
        }
        self.reads_all = Some(scan.denied == 0);
        self.last = Some((now, scan.clients.clone()));
        scan.clients
    }

    fn reads_all(&mut self, now: Instant) -> bool {
        if self.reads_all.is_none() {
            self.read(now);
        }
        self.reads_all == Some(true)
    }

    /// The video libraries of the first [`MAX_LIBRARY_PIDS`] of `pids`; processes that
    /// are gone are left out.
    fn libraries(&self, pids: &[u32]) -> Vec<ProcessLibraries> {
        pids.iter()
            .take(MAX_LIBRARY_PIDS)
            .filter_map(|&pid| {
                let maps = std::fs::read_to_string(self.root.proc(format!("{pid}/maps"))).ok()?;
                Some(ProcessLibraries {
                    pid,
                    libraries: Libraries::parse(&maps),
                })
            })
            .collect()
    }
}

/// The helper's state: its providers, what they found, and the last readings.
pub struct Helper {
    slots: Vec<Slot>,
    last: Option<(Instant, Vec<SampleEntry>)>,
    clients: Option<Clients>,
    clock: Box<dyn Fn() -> Instant + Send>,
}

impl Helper {
    pub fn new(providers: Vec<Box<dyn Provider>>) -> Self {
        Self {
            slots: providers
                .into_iter()
                .map(|provider| Slot {
                    provider,
                    devices: Vec::new(),
                    scanned: None,
                })
                .collect(),
            last: None,
            clients: None,
            clock: Box::new(Instant::now),
        }
    }

    /// Every provider, and the GPU clients, reading `sources`.
    pub fn with_sources(sources: &Sources) -> Self {
        Self::new(providers::all(sources)).with_gpu_clients(sources.root.clone())
    }

    /// Answers [`Request::DrmClients`] from the processes under `root`.
    pub fn with_gpu_clients(mut self, root: SysRoot) -> Self {
        self.clients = Some(Clients {
            scanner: ClientScanner::new(root.clone()),
            root,
            reads_all: None,
            last: None,
        });
        self
    }

    /// Replaces the clock, for tests.
    pub fn with_clock(mut self, clock: impl Fn() -> Instant + Send + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    pub fn handle(&mut self, request: &Request) -> Response {
        let now = (self.clock)();
        match request {
            Request::Hello { protocol } if *protocol == PROTOCOL_VERSION => Response::Hello {
                protocol: PROTOCOL_VERSION,
                version: env!("CARGO_PKG_VERSION").to_string(),
            },
            Request::Hello { protocol } => Response::Error {
                message: format!(
                    "this helper speaks protocol {PROTOCOL_VERSION} and KWinfo speaks {protocol}; \
                     install the helper of the same KWinfo version"
                ),
            },
            Request::Capabilities => {
                self.scan_due(now);
                Response::Capabilities(self.capabilities(now))
            }
            Request::Enumerate => {
                self.scan_due(now);
                Response::Enumerate {
                    devices: self.devices(),
                }
            }
            Request::Sample => {
                self.scan_due(now);
                Response::Samples {
                    samples: self.sample(now),
                }
            }
            Request::DrmClients => match &mut self.clients {
                Some(clients) => Response::DrmClients {
                    clients: clients.read(now),
                },
                None => Response::Error {
                    message: "this helper does not read GPU clients".to_string(),
                },
            },
            Request::VideoLibraries { pids } => match &self.clients {
                Some(clients) => Response::VideoLibraries {
                    libraries: clients.libraries(pids),
                },
                None => Response::Error {
                    message: "this helper does not read processes".to_string(),
                },
            },
        }
    }

    /// Re-enumerates every provider whose rescan is due.
    fn scan_due(&mut self, now: Instant) {
        for slot in &mut self.slots {
            let due = slot.scanned.is_none_or(|then| {
                now.saturating_duration_since(then) >= slot.provider.rescan_every()
            });
            if !due {
                continue;
            }
            slot.devices = slot.provider.enumerate();
            slot.scanned = Some(now);
            let channels: usize = slot.devices.iter().map(|(_, c)| c.len()).sum();
            let status = slot.provider.status();
            if status.available {
                info!(provider = slot.provider.name(), channels, note = ?status.note, "provider ready");
            } else {
                info!(provider = slot.provider.name(), note = ?status.note, "provider unavailable");
            }
            // New channels mean new readings: the next sample is taken fresh.
            self.last = None;
        }
    }

    /// The providers' devices, merged by id in the order the providers found them: RAPL
    /// and MSR rows share the CPU package device.
    fn devices(&self) -> Vec<DeviceEntry> {
        let mut out: Vec<DeviceEntry> = Vec::new();
        for (device, channels) in self.slots.iter().flat_map(|s| s.devices.iter()) {
            match out.iter_mut().find(|e| e.device.id == device.id) {
                Some(entry) => entry.channels.extend(channels.iter().cloned()),
                None => out.push(DeviceEntry {
                    device: device.clone(),
                    channels: channels.clone(),
                }),
            }
        }
        out
    }

    fn sample(&mut self, now: Instant) -> Vec<SampleEntry> {
        if let Some((then, samples)) = &self.last
            && now.saturating_duration_since(*then) < MIN_SAMPLE_INTERVAL
        {
            debug!("sample requested again within {MIN_SAMPLE_INTERVAL:?}; repeating the last");
            return samples.clone();
        }
        let mut raw = Vec::new();
        for slot in &mut self.slots {
            slot.provider.sample(now, &mut raw);
        }
        let samples: Vec<SampleEntry> = raw
            .into_iter()
            .map(|s| SampleEntry {
                channel: s.channel,
                value: s.value,
            })
            .collect();
        self.last = Some((now, samples.clone()));
        samples
    }

    fn capabilities(&mut self, now: Instant) -> Capabilities {
        let mut caps = Capabilities::default();
        for slot in &self.slots {
            let status = slot.provider.status();
            let flag = match slot.provider.name() {
                "rapl" => &mut caps.rapl,
                "msr" => &mut caps.msr,
                "smart" => &mut caps.smart,
                "gpu_pmu" => &mut caps.gpu_pmu,
                _ => continue,
            };
            *flag = status.available;
            caps.notes.extend(status.note);
        }
        if let Some(clients) = &mut self.clients {
            caps.gpu_clients = clients.reads_all(now);
            // Reading another process's maps takes the same right as its descriptors.
            caps.video_libraries = caps.gpu_clients;
            if !caps.gpu_clients {
                caps.notes.push(GPU_CLIENTS_NOTE.to_string());
            }
        }
        caps
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::Status;
    use kwinfo_core::{Category, ChannelId, Kind, Sample, Source};
    use std::sync::{Arc, Mutex};

    /// A provider counting its enumerations and samples.
    struct Counting {
        name: &'static str,
        device: &'static str,
        key: &'static str,
        samples: Arc<Mutex<u32>>,
        scans: Arc<Mutex<u32>>,
        status: Status,
    }

    impl Provider for Counting {
        fn name(&self) -> &'static str {
            self.name
        }

        fn enumerate(&mut self) -> Vec<(Device, Vec<Channel>)> {
            *self.scans.lock().unwrap() += 1;
            let device = Device::new(self.device, "CPU [#0]: Test", Category::Cpu);
            let channel = Channel::new(&device.id, self.key, self.key, Kind::Power)
                .with_source(Source::Helper);
            vec![(device, vec![channel])]
        }

        fn sample(&mut self, _: Instant, out: &mut Vec<Sample>) {
            let mut n = self.samples.lock().unwrap();
            *n += 1;
            out.push(Sample::new(
                ChannelId::from_raw(format!("{}/{}", self.device, self.key)),
                f64::from(*n),
            ));
        }

        fn status(&self) -> Status {
            self.status.clone()
        }
    }

    fn helper(now: Arc<Mutex<Instant>>) -> (Helper, Arc<Mutex<u32>>, Arc<Mutex<u32>>) {
        let samples = Arc::new(Mutex::new(0));
        let scans = Arc::new(Mutex::new(0));
        let rapl = Counting {
            name: "rapl",
            device: "cpu:0",
            key: "rapl.package",
            samples: samples.clone(),
            scans: scans.clone(),
            status: Status::working(),
        };
        let msr = Counting {
            name: "msr",
            device: "cpu:0",
            key: "msr.vid.core0",
            samples: Arc::new(Mutex::new(0)),
            scans: Arc::new(Mutex::new(0)),
            status: Status::missing("The msr kernel module is not loaded"),
        };
        let helper = Helper::new(vec![Box::new(rapl), Box::new(msr)])
            .with_clock(move || *now.lock().unwrap());
        (helper, samples, scans)
    }

    #[test]
    fn hello_checks_the_protocol_version() {
        let (mut helper, _, _) = helper(Arc::new(Mutex::new(Instant::now())));
        assert!(matches!(
            helper.handle(&Request::Hello {
                protocol: PROTOCOL_VERSION
            }),
            Response::Hello {
                protocol: PROTOCOL_VERSION,
                ..
            }
        ));
        let Response::Error { message } = helper.handle(&Request::Hello { protocol: 99 }) else {
            panic!("a newer client is refused");
        };
        assert!(message.contains("protocol 1"));
    }

    #[test]
    fn devices_merge_and_capabilities_explain_what_is_missing() {
        let (mut helper, _, _) = helper(Arc::new(Mutex::new(Instant::now())));
        let Response::Enumerate { devices } = helper.handle(&Request::Enumerate) else {
            panic!();
        };
        assert_eq!(devices.len(), 1, "both providers' rows join cpu:0");
        assert_eq!(devices[0].channels.len(), 2);
        let Response::Capabilities(caps) = helper.handle(&Request::Capabilities) else {
            panic!();
        };
        assert!(caps.rapl);
        assert!(!caps.msr);
        assert_eq!(caps.notes, ["The msr kernel module is not loaded"]);
    }

    fn laptop() -> SysRoot {
        SysRoot::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/synthetic-x1carbon"),
        )
    }

    #[test]
    fn gpu_clients_come_from_every_process() {
        let now = Arc::new(Mutex::new(Instant::now()));
        let clock = Arc::clone(&now);
        let mut helper = Helper::new(Vec::new())
            .with_gpu_clients(laptop())
            .with_clock(move || *clock.lock().unwrap());
        let Response::Capabilities(caps) = helper.handle(&Request::Capabilities) else {
            panic!();
        };
        assert!(caps.gpu_clients);
        assert!(caps.notes.is_empty(), "{:?}", caps.notes);
        assert!(caps.video_libraries);
        assert_eq!(caps.summary(), "per-service GPU use, video methods");

        let Response::DrmClients { clients } = helper.handle(&Request::DrmClients) else {
            panic!();
        };
        // Seven clients; the descriptors and processes that share one count once.
        assert_eq!(clients.len(), 7);
        let jellyfin = clients.iter().find(|c| c.client_id == 5).unwrap();
        assert_eq!(jellyfin.cgroup, "system.slice/jellyfin.service");
        assert_eq!(jellyfin.resident, Some(96 << 20));

        *now.lock().unwrap() += Duration::from_millis(100);
        let Response::DrmClients { clients: again } = helper.handle(&Request::DrmClients) else {
            panic!();
        };
        assert_eq!(again, clients, "repeated within 250 ms");
    }

    #[test]
    fn video_libraries_come_from_the_maps_of_live_processes() {
        let dir = tempfile::tempdir().unwrap();
        let proc_dir = dir.path().join("proc/4242");
        std::fs::create_dir_all(&proc_dir).unwrap();
        std::fs::write(
            proc_dir.join("maps"),
            "7f1c4f000000-7f1c4f900000 r-xp 00000000 103:02 2107 \
             /usr/lib/x86_64-linux-gnu/dri/radeonsi_drv_video.so\n",
        )
        .unwrap();
        let mut helper = Helper::new(Vec::new()).with_gpu_clients(SysRoot::new(dir.path()));
        let Response::VideoLibraries { libraries } = helper.handle(&Request::VideoLibraries {
            pids: vec![4242, 4243],
        }) else {
            panic!();
        };
        assert_eq!(libraries.len(), 1, "4243 is gone");
        assert_eq!(libraries[0].pid, 4242);
        assert_eq!(libraries[0].libraries.va_drivers, ["radeonsi"]);

        let mut plain = Helper::new(Vec::new());
        assert!(matches!(
            plain.handle(&Request::VideoLibraries { pids: vec![1] }),
            Response::Error { .. }
        ));
    }

    #[test]
    fn unreadable_processes_turn_gpu_clients_off() {
        let dir = tempfile::tempdir().unwrap();
        let proc_dir = dir.path().join("proc/42");
        std::fs::create_dir_all(&proc_dir).unwrap();
        std::fs::write(proc_dir.join("cgroup"), "0::/system.slice/x.service\n").unwrap();
        // /proc/42 exists but its descriptors cannot be listed: another user's process.
        let mut helper = Helper::new(Vec::new()).with_gpu_clients(SysRoot::new(dir.path()));
        let Response::Capabilities(caps) = helper.handle(&Request::Capabilities) else {
            panic!();
        };
        assert!(!caps.gpu_clients);
        assert_eq!(caps.notes, [GPU_CLIENTS_NOTE]);

        let mut plain = Helper::new(Vec::new());
        assert!(matches!(
            plain.handle(&Request::DrmClients),
            Response::Error { .. }
        ));
    }

    #[test]
    fn samples_are_rate_limited_and_providers_rescanned_on_schedule() {
        let now = Arc::new(Mutex::new(Instant::now()));
        let (mut helper, samples, scans) = helper(now.clone());
        let value = |response: Response| match response {
            Response::Samples { samples } => samples[0].value,
            other => panic!("{other:?}"),
        };
        assert_eq!(value(helper.handle(&Request::Sample)), Some(1.0));
        *now.lock().unwrap() += Duration::from_millis(100);
        assert_eq!(
            value(helper.handle(&Request::Sample)),
            Some(1.0),
            "repeated within 250 ms"
        );
        *now.lock().unwrap() += Duration::from_millis(200);
        assert_eq!(value(helper.handle(&Request::Sample)), Some(2.0));
        assert_eq!(*samples.lock().unwrap(), 2);
        assert_eq!(*scans.lock().unwrap(), 1);
        *now.lock().unwrap() += Duration::from_secs(601);
        helper.handle(&Request::Sample);
        assert_eq!(*scans.lock().unwrap(), 2, "rescanned after ten minutes");
    }
}
