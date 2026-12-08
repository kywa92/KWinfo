//! The services of the running system, or of a captured tree: units from the cgroup v2
//! tree, GPU clients from `/proc` or from the privileged helper (PLAN.md section 3.8).
//! The video tracker (section 3.9) runs here too, on the same GPU clients.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::backend::{Collected, EngineLoads, Source, Want};
use super::gpu_clients::{
    ClientScanner, EngineCounter, GpuClient, engine_label, engine_order, is_video_engine,
};
use super::names::{Namer, unit_name};
use super::units::{self, UnitCgroup, cpu_usage_usec, memory_current, parse_key, process_cgroup};
use super::{ClientReading, GpuClientSource, GpuScope, ServiceKind, ServiceRow, ServiceTable};
use crate::backends::amd_gpu::device_wide_classes;
use crate::backends::shared;
use crate::model::{self, Device, DeviceId};
use crate::sysroot::{SysRoot, list_dir, parse_cpu_list, read_string};
use crate::video::tracker::{Attribution, Tick, Tracker};

/// How often the cgroup tree is walked again, for units that started or stopped.
pub const WALK_EVERY: Duration = Duration::from_secs(5);
/// How often `/etc/passwd` and the `.desktop` files are read again.
const NAMES_EVERY: Duration = Duration::from_secs(60);

pub(crate) const NO_CGROUP_V2: &str =
    "There is no cgroup v2 hierarchy at /sys/fs/cgroup, so there are no per-service figures.";
pub(crate) const NO_MEMORY_ACCOUNTING: &str =
    "The cgroups have no memory.current: memory accounting is off, so Memory is empty.";

/// A GPU client's counters at its previous reading, and the loads they gave.
struct ClientPrev {
    at: Instant,
    engines: Vec<EngineCounter>,
    loads: Option<Vec<(String, f64)>>,
}

/// What all of a GPU's clients add up to.
#[derive(Default)]
struct GpuSum {
    driver: String,
    /// Load per engine class: every class a client counts, 0 when idle.
    loads: HashMap<String, f64>,
    /// Whether any client had a previous reading to compute its load from.
    measured: bool,
}

/// What a row's GPU clients add up to.
#[derive(Clone, Default)]
struct RowGpu {
    clients: u32,
    /// Whether any client had a previous reading to compute its load from.
    measured: bool,
    /// Load per (GPU, engine class), summed over the clients.
    engines: HashMap<(String, String), f64>,
    memory: f64,
}

pub(crate) struct LiveSource {
    root: SysRoot,
    privileged: Option<Box<dyn GpuClientSource>>,
    scanner: ClientScanner,
    namer: Namer,
    /// The user KWinfo runs as, on the live system; `None` for a captured tree.
    own_uid: Option<u32>,
    /// The live system, or a captured tree with processes.
    has_processes: bool,
    /// The units as of the last walk; `None` without cgroup v2.
    units: Option<Vec<UnitCgroup>>,
    walked_at: Option<Instant>,
    names_at: Instant,
    /// Online CPUs, the scale of the CPU column.
    cpus: f64,
    /// The GPUs, by PCI address; `None` until first needed.
    gpus: Option<Vec<(String, Device)>>,
    /// Per AMD GPU, the engine classes its firmware reports load for.
    device_wide: HashMap<String, Vec<&'static str>>,
    /// `usage_usec` per cgroup at the previous tick.
    cpu_prev: HashMap<String, (Instant, u64)>,
    /// Per GPU client (`drm-pdev`, `drm-client-id`).
    gpu_prev: HashMap<(String, u64), ClientPrev>,
    tracker: Tracker,
}

impl LiveSource {
    pub fn new(root: SysRoot, privileged: Option<Box<dyn GpuClientSource>>) -> Self {
        let own_uid = if root.is_host() { own_uid(&root) } else { None };
        let has_processes = root.is_host()
            || list_dir(&root.proc(""))
                .iter()
                .any(|n| n.parse::<u32>().is_ok());
        Self {
            has_processes,
            scanner: ClientScanner::new(root.clone()),
            namer: Namer::new(root.clone()),
            own_uid,
            units: None,
            walked_at: None,
            names_at: root.now(),
            cpus: 1.0,
            gpus: None,
            device_wide: HashMap::new(),
            cpu_prev: HashMap::new(),
            gpu_prev: HashMap::new(),
            tracker: Tracker::new(root.clone()),
            privileged,
            root,
        }
    }

    /// Treats the tree as the system of user `uid`, as if KWinfo ran there as that user.
    #[cfg(test)]
    fn running_as(mut self, uid: u32) -> Self {
        self.own_uid = Some(uid);
        self
    }

    fn gpu_list(&mut self) -> &[(String, Device)] {
        let root = &self.root;
        self.gpus.get_or_insert_with(|| {
            shared::gpus(root)
                .into_iter()
                .map(|gpu| (gpu.address, gpu.device))
                .collect()
        })
    }

    fn walk_if_due(&mut self, now: Instant) {
        if self
            .walked_at
            .is_some_and(|t| now.saturating_duration_since(t) < WALK_EVERY)
        {
            return;
        }
        self.walked_at = Some(now);
        self.units = units::list(&self.root);
        let online = read_string(&self.root.sys("devices/system/cpu/online"))
            .map_or(0, |list| parse_cpu_list(&list).len());
        self.cpus = online.max(1) as f64;
        if now.saturating_duration_since(self.names_at) >= NAMES_EVERY {
            self.namer.refresh();
            self.names_at = now;
        }
    }

    /// The owner to show for a unit of `uid`: anyone but the user KWinfo runs as.
    fn owner(&self, uid: Option<u32>) -> Option<String> {
        let uid = uid.filter(|&uid| Some(uid) != self.own_uid)?;
        Some(self.namer.user(uid).unwrap_or_else(|| format!("uid {uid}")))
    }

    fn new_row(&mut self, unit: &UnitCgroup) -> ServiceRow {
        let name = match (&unit.app, unit.uid) {
            (Some(id), Some(uid)) => self.namer.app(uid, id),
            _ => unit_name(unit.kind, &unit.unit),
        };
        ServiceRow {
            key: Arc::clone(&unit.key),
            name,
            unit: unit.unit.clone(),
            kind: unit.kind,
            user: self.owner(unit.uid),
            instances: 0,
            cpu: None,
            memory: None,
            gpu: None,
            gpu_engines: Vec::new(),
            video: None,
            gpu_memory: None,
        }
    }

    /// The GPU clients of this tick, when they are needed, how far they reach, and where
    /// they come from.
    fn gpu_clients(
        &mut self,
        now: Instant,
        want: &Want<'_>,
    ) -> (GpuScope, Option<ClientReading>, model::Source) {
        if self.gpu_list().is_empty() {
            return (GpuScope::Unavailable, None, model::Source::Unprivileged);
        }
        if let Some(helper) = &mut self.privileged
            && let Some(clients) = helper.clients()
        {
            return (GpuScope::All, Some(clients), model::Source::Helper);
        }
        // Without the helper, every process's clients can be read only as root, or from
        // a captured tree. Otherwise only the user's own are, and only the Services view
        // and pinned services need them: GPU Memory Used is for all clients.
        let reads_all = !self.root.is_host() || self.own_uid == Some(0);
        if !reads_all && !want.any() {
            return (GpuScope::OwnProcesses, None, model::Source::Unprivileged);
        }
        let scan = self.scanner.scan(now);
        let scope = if scan.processes == 0 {
            // A captured tree without processes: nothing is known about GPU use.
            return (GpuScope::Unavailable, None, model::Source::Unprivileged);
        } else if scan.denied == 0 {
            GpuScope::All
        } else {
            GpuScope::OwnProcesses
        };
        (
            scope,
            Some((now, Arc::new(scan.clients))),
            model::Source::Unprivileged,
        )
    }

    /// The engine loads of a client since its previous reading, remembering this one.
    fn client_loads(
        &self,
        client: &GpuClient,
        at: Instant,
        next: &mut HashMap<(String, u64), ClientPrev>,
    ) -> Option<Vec<(String, f64)>> {
        let id = (client.pdev.clone(), client.client_id);
        let loads = match self.gpu_prev.get(&id) {
            Some(prev) if at > prev.at => {
                let elapsed = at - prev.at;
                Some(
                    client
                        .engines
                        .iter()
                        .filter_map(|engine| {
                            let before = prev.engines.iter().find(|e| e.class == engine.class)?;
                            Some((engine.class.clone(), engine.load_since(before, elapsed)?))
                        })
                        .collect(),
                )
            }
            // The same reading as last tick (the helper had nothing newer).
            Some(prev) => prev.loads.clone(),
            None => None,
        };
        next.insert(
            id,
            ClientPrev {
                at,
                engines: client.engines.clone(),
                loads: loads.clone(),
            },
        );
        loads
    }
}

impl Source for LiveSource {
    fn gpus(&mut self) -> Vec<Device> {
        self.gpus = None;
        self.device_wide.clear();
        self.gpu_list().iter().map(|(_, d)| d.clone()).collect()
    }

    fn channel_source(&self) -> model::Source {
        model::Source::Unprivileged
    }

    fn has_processes(&self) -> bool {
        self.has_processes
    }

    fn describe(&mut self, key: &str) -> Option<(ServiceKind, String, Option<String>)> {
        let parsed = parse_key(key)?;
        let name = match (parsed.kind, parsed.uid) {
            (ServiceKind::App, Some(uid)) => self.namer.app(uid, parsed.name),
            // D-Bus activated services go by their bus name (`names::user_unit_key`).
            (ServiceKind::User, _)
                if parsed.name.starts_with("dbus-") && !parsed.name.ends_with(".service") =>
            {
                parsed.name["dbus-".len()..].to_string()
            }
            (kind, _) => unit_name(kind, parsed.name),
        };
        Some((parsed.kind, name, self.owner(parsed.uid)))
    }

    fn collect(&mut self, want: &Want<'_>) -> Collected {
        let now = self.root.now();
        self.walk_if_due(now);
        let (scope, clients, gpu_source) = self.gpu_clients(now, want);
        let mut table = ServiceTable {
            complete: want.all,
            gpu_scope: scope,
            taken_at: Some(now),
            ..ServiceTable::default()
        };
        if self.units.is_none() {
            table.notes.push(NO_CGROUP_V2.to_string());
        }

        // CPU and memory of every unit wanted; an app's instances share a row.
        let units = self.units.take();
        let base = self.root.sys("fs/cgroup");
        let mut rows: Vec<ServiceRow> = Vec::new();
        let mut row_uids: Vec<Option<u32>> = Vec::new();
        let mut row_of_key: HashMap<Arc<str>, usize> = HashMap::new();
        let mut row_of_path: HashMap<&str, usize> = HashMap::new();
        let mut cpu_now = HashMap::new();
        for unit in units.iter().flatten().filter(|u| want.includes(&u.key)) {
            let stat = std::fs::read_to_string(base.join(&unit.path).join("cpu.stat"));
            let Some(usage) = stat.ok().as_deref().and_then(cpu_usage_usec) else {
                // Stopped since the last walk.
                continue;
            };
            let index = match row_of_key.get(&unit.key) {
                Some(&index) => index,
                None => {
                    rows.push(self.new_row(unit));
                    row_uids.push(unit.uid);
                    row_of_key.insert(Arc::clone(&unit.key), rows.len() - 1);
                    rows.len() - 1
                }
            };
            row_of_path.insert(unit.path.as_str(), index);
            let row = &mut rows[index];
            row.instances += 1;
            let mut reading = (now, usage);
            if let Some(&(then, before)) = self.cpu_prev.get(&unit.path) {
                let elapsed = now.saturating_duration_since(then).as_secs_f64();
                if elapsed > 0.0 {
                    if let Some(used) = usage.checked_sub(before) {
                        let share = used as f64 / 1e6 / elapsed / self.cpus * 100.0;
                        row.cpu = Some(row.cpu.unwrap_or(0.0) + share);
                    }
                } else {
                    // No time passed: keep the earlier reading to measure from.
                    reading = (then, before);
                }
            }
            cpu_now.insert(unit.path.clone(), reading);
            if let Some(bytes) = memory_current(&self.root, &unit.path) {
                row.memory = Some(row.memory.unwrap_or(0.0) + bytes as f64);
            }
        }
        self.cpu_prev = cpu_now;
        for row in &mut rows {
            row.cpu = row.cpu.map(|cpu| cpu.clamp(0.0, 100.0));
        }
        if want.all && !rows.is_empty() && rows.iter().all(|r| r.memory.is_none()) {
            table.notes.push(NO_MEMORY_ACCOUNTING.to_string());
        }

        // GPU load and memory: every client belongs to the unit its process is in.
        let gpus = self.gpu_list().to_vec();
        let mut per_gpu: HashMap<&str, (f64, bool)> = HashMap::new();
        let mut sums: HashMap<&str, GpuSum> = HashMap::new();
        let mut row_gpu = vec![RowGpu::default(); rows.len()];
        let mut memory_reported = true;
        // Each client's loads, for the video tracker.
        let mut client_loads = Vec::new();
        if let Some((at, clients)) = &clients {
            memory_reported = clients.is_empty() || clients.iter().any(|c| c.resident.is_some());
            let mut next = HashMap::new();
            for client in clients.iter() {
                let loads = self.client_loads(client, *at, &mut next);
                client_loads.push(loads.clone());
                let sum = sums.entry(client.pdev.as_str()).or_default();
                if sum.driver.is_empty() {
                    sum.driver.clone_from(&client.driver);
                }
                for engine in &client.engines {
                    sum.loads.entry(engine.class.clone()).or_default();
                }
                if let Some(loads) = &loads {
                    sum.measured = true;
                    for (class, load) in loads {
                        *sum.loads.entry(class.clone()).or_default() += load;
                    }
                }
                let total = per_gpu.entry(client.pdev.as_str()).or_default();
                if let Some(bytes) = client.resident {
                    *total = (total.0 + bytes as f64, true);
                }
                let Some(index) = owner_row(&client.cgroup, &row_of_path) else {
                    continue;
                };
                let gpu = &mut row_gpu[index];
                gpu.clients += 1;
                if let Some(loads) = loads {
                    gpu.measured = true;
                    for (class, load) in loads {
                        *gpu.engines.entry((client.pdev.clone(), class)).or_default() += load;
                    }
                }
                gpu.memory += client.resident.unwrap_or(0) as f64;
            }
            self.gpu_prev = next;
        }
        for ((row, gpu), uid) in rows.iter_mut().zip(&row_gpu).zip(&row_uids) {
            let readable = match scope {
                GpuScope::All => clients.is_some(),
                GpuScope::OwnProcesses => {
                    clients.is_some() && self.own_uid.is_some() && *uid == self.own_uid
                }
                GpuScope::Unavailable => false,
            };
            if !readable {
                continue;
            }
            let mut engines: Vec<(String, f64)> = gpu
                .engines
                .iter()
                .filter(|(_, load)| **load > 0.0)
                .map(|((pdev, class), load)| {
                    let label = engine_label(class);
                    let label = if gpus.len() > 1 {
                        format!("{label} ({pdev})")
                    } else {
                        label
                    };
                    (label, load.min(100.0))
                })
                .collect();
            engines.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let video = gpu
                .engines
                .iter()
                .filter(|((_, class), _)| is_video_engine(class))
                .map(|(_, load)| load.min(100.0))
                .fold(0.0, f64::max);
            (row.gpu, row.video) = if gpu.clients == 0 {
                (Some(0.0), Some(0.0))
            } else if gpu.measured {
                (Some(engines.first().map_or(0.0, |e| e.1)), Some(video))
            } else {
                (None, None)
            };
            row.gpu_engines = engines;
            row.gpu_memory = memory_reported.then_some(gpu.memory);
        }
        self.units = units;
        table.rows = rows;

        // Engine load per GPU from all its clients, unless they do not all count, or the
        // helper reads the GPU's own counters, or its firmware reports a class's load.
        let mut gpu_engines = Vec::new();
        if scope == GpuScope::All && clients.is_some() {
            for (address, device) in &gpus {
                let Some(sum) = sums.get(address.as_str()) else {
                    // Nobody uses it: every engine is idle.
                    gpu_engines.push((device.id.clone(), Vec::new()));
                    continue;
                };
                let pmu = self
                    .privileged
                    .as_ref()
                    .is_some_and(|helper| helper.engine_counters(&sum.driver));
                if pmu {
                    continue;
                }
                let covered: &[&str] = if sum.driver == "amdgpu" {
                    let root = &self.root;
                    self.device_wide
                        .entry(address.clone())
                        .or_insert_with(|| device_wide_classes(root, address))
                } else {
                    &[]
                };
                let mut loads: EngineLoads = sum
                    .loads
                    .iter()
                    .filter(|(class, _)| !covered.contains(&class.as_str()))
                    .map(|(class, load)| (class.clone(), sum.measured.then(|| load.min(100.0))))
                    .collect();
                loads.sort_by(|a, b| engine_order(&a.0).cmp(&engine_order(&b.0)));
                gpu_engines.push((device.id.clone(), loads));
            }
        }

        let video = want.video.then(|| {
            let list: &[GpuClient] = clients.as_ref().map_or(&[], |(_, c)| c.as_slice());
            let tick = Tick {
                now,
                cpus: self.cpus,
                clients: list,
                loads: &client_loads,
                scope,
                gpus: &gpus,
            };
            let helper: Option<&mut dyn GpuClientSource> = match &mut self.privileged {
                Some(helper) => Some(helper.as_mut()),
                None => None,
            };
            let (root, units, namer, own_uid) = (
                &self.root,
                self.units.as_deref().unwrap_or_default(),
                &mut self.namer,
                self.own_uid,
            );
            self.tracker.tick(&tick, helper, &mut |pid| {
                attribution(root, units, namer, own_uid, pid)
            })
        });

        let gpu_memory = gpus
            .iter()
            .map(|(address, device)| {
                let value = match (&clients, per_gpu.get(address.as_str())) {
                    (None, _) => None,
                    (Some(_), None) => Some(0.0),
                    (Some(_), Some(&(bytes, reported))) => reported.then_some(bytes),
                };
                (device.id.clone(), value)
            })
            .collect::<Vec<(DeviceId, Option<f64>)>>();
        Collected {
            table,
            gpu_memory,
            gpu_engines,
            gpu_source,
            video,
        }
    }
}

/// Who a process belongs to: the unit its cgroup is in, by name, and its owner unless
/// that is the user KWinfo runs as.
fn attribution(
    root: &SysRoot,
    units: &[UnitCgroup],
    namer: &mut Namer,
    own_uid: Option<u32>,
    pid: u32,
) -> Attribution {
    let unit = process_cgroup(root, pid).and_then(|cgroup| {
        let mut path = cgroup.as_str();
        loop {
            if let Some(unit) = units.iter().find(|u| u.path == path) {
                return Some(unit);
            }
            path = path.rsplit_once('/')?.0;
        }
    });
    let uid = status_uid(root, &pid.to_string()).or(unit.and_then(|u| u.uid));
    let user = uid
        .filter(|&uid| Some(uid) != own_uid)
        .map(|uid| namer.user(uid).unwrap_or_else(|| format!("uid {uid}")));
    match unit {
        Some(unit) => Attribution {
            service: Some(Arc::clone(&unit.key)),
            app: match (&unit.app, unit.uid) {
                (Some(id), Some(uid)) => namer.app(uid, id),
                _ => unit_name(unit.kind, &unit.unit),
            },
            user,
        },
        None => Attribution {
            user,
            ..Attribution::default()
        },
    }
}

/// The row of the unit a cgroup is in: the cgroup itself, or the nearest ancestor that
/// has a row (a container's scope, for its processes).
fn owner_row(cgroup: &str, rows: &HashMap<&str, usize>) -> Option<usize> {
    let mut path = cgroup;
    loop {
        if let Some(&index) = rows.get(path) {
            return Some(index);
        }
        path = path.rsplit_once('/')?.0;
    }
}

/// The real user id of this process, from `/proc/self/status`.
fn own_uid(root: &SysRoot) -> Option<u32> {
    status_uid(root, "self")
}

/// The real user id of a process (`self` or a process id), from its `status`.
fn status_uid(root: &SysRoot, process: &str) -> Option<u32> {
    let status = std::fs::read_to_string(root.proc(format!("{process}/status"))).ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?
        .split_ascii_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::test_support::{
        assert_close, copy_of, fixture_root, synthetic_x1carbon, write,
    };
    use crate::sysroot::ReplayClock;

    const GPU: &str = "drm:0000:00:02.0";
    const MIB: f64 = 1024.0 * 1024.0;

    /// A writable copy of the laptop fixture on a clock the test moves.
    fn laptop() -> (tempfile::TempDir, SysRoot, Arc<ReplayClock>) {
        let (dir, root) = copy_of(&synthetic_x1carbon());
        let clock = Arc::new(ReplayClock::new());
        let root = root.with_clock(Arc::clone(&clock));
        (dir, root, clock)
    }

    fn all() -> Want<'static> {
        Want {
            all: true,
            pinned: &[],
            video: false,
        }
    }

    fn row<'a>(table: &'a ServiceTable, key: &str) -> &'a ServiceRow {
        table
            .rows
            .iter()
            .find(|r| &*r.key == key)
            .unwrap_or_else(|| panic!("no row {key}"))
    }

    /// Adds `delta` to a counter line (`drm-engine-render:` or `usage_usec `) of a file.
    fn bump(root: &SysRoot, rel: &str, prefix: &str, delta: u64) {
        let path = root.path(rel);
        let text = std::fs::read_to_string(&path).unwrap();
        let bumped: Vec<String> = text
            .lines()
            .map(|line| match line.strip_prefix(prefix) {
                Some(rest) => {
                    let rest = rest.trim();
                    let (n, unit) = rest.split_once(' ').unwrap_or((rest, ""));
                    let n: u64 = n.parse().unwrap();
                    let sep = if prefix.ends_with(':') { "\t" } else { "" };
                    format!("{prefix}{sep}{} {unit}", n + delta)
                        .trim_end()
                        .to_string()
                }
                None => line.to_string(),
            })
            .collect();
        write(root, rel, &(bumped.join("\n") + "\n"));
    }

    #[test]
    fn every_unit_gets_a_row_with_its_memory_and_gpu_memory() {
        let (_dir, root, _clock) = laptop();
        let mut source = LiveSource::new(root, None);
        let collected = source.collect(&all());
        let table = &collected.table;
        assert!(table.complete);
        assert_eq!(table.gpu_scope, GpuScope::All);
        assert!(table.notes.is_empty(), "{:?}", table.notes);
        // Two Firefox windows are one row; Files of two users are two.
        assert_eq!(table.rows.len(), 18);
        let firefox = row(table, "app:1000:firefox_firefox");
        assert_eq!(firefox.name, "Firefox Web Browser");
        assert_eq!(firefox.instances, 2);
        assert_eq!(firefox.memory, Some((734_003_200 + 209_715_200) as f64));
        // Clients 9 and 10: 128 MiB and 64 MiB.
        assert_eq!(firefox.gpu_memory, Some(192.0 * MIB));
        // No load before a second reading, but no clients means no load.
        assert_eq!(firefox.cpu, None);
        assert_eq!(firefox.gpu, None);
        assert_eq!(row(table, "system:ssh.service").gpu, Some(0.0));
        assert_eq!(row(table, "system:ssh.service").gpu_memory, Some(0.0));

        let shell = row(table, "user:1000:org.gnome.Shell@wayland.service");
        assert_eq!(shell.name, "org.gnome.Shell@wayland");
        assert_eq!(shell.kind, ServiceKind::User);
        // Captured trees have no "own" user, so every owner is named.
        assert_eq!(shell.user.as_deref(), Some("sam"));
        // Client 3 (256 MiB + 8 MiB stolen) and client 4 (16 MiB).
        assert_eq!(shell.gpu_memory, Some(280.0 * MIB));

        let nginx_in_docker = table
            .rows
            .iter()
            .find(|r| r.kind == ServiceKind::Container)
            .unwrap();
        assert_eq!(nginx_in_docker.name, "docker 0123456789ab");
        assert_eq!(row(table, "system:cups.service").memory, None);
        assert_eq!(
            row(table, "app:1001:org.gnome.Nautilus").user.as_deref(),
            Some("alex")
        );
        assert_eq!(
            row(table, "user:1000:dbus-org.gnome.Shell.CalendarServer").name,
            "org.gnome.Shell.CalendarServer"
        );
        assert_eq!(
            row(table, "session:1000:session-2.scope").name,
            "Login session 2"
        );

        // Every client: 96 + 264 + 16 + 128 + 64 + 50 + 8 MiB.
        assert_eq!(
            collected.gpu_memory,
            vec![(DeviceId::new(GPU), Some(626.0 * MIB))]
        );
        assert_eq!(collected.gpu_source, model::Source::Unprivileged);
    }

    #[test]
    fn cpu_and_gpu_load_come_from_the_second_reading() {
        let (_dir, root, clock) = laptop();
        let mut source = LiveSource::new(root.clone(), None);
        source.collect(&all());

        clock.set(Duration::from_secs(2));
        let jellyfin = "sys/fs/cgroup/system.slice/jellyfin.service/cpu.stat";
        // 6 s of CPU time in 2 s, on 12 CPUs.
        bump(&root, jellyfin, "usage_usec ", 6_000_000);
        // 0.5 s render and 2 s of the two video engines' time in 2 s.
        bump(
            &root,
            "proc/900/fdinfo/7",
            "drm-engine-render:",
            500_000_000,
        );
        bump(
            &root,
            "proc/900/fdinfo/7",
            "drm-engine-video:",
            2_000_000_000,
        );
        let collected = source.collect(&all());
        let table = &collected.table;

        let jellyfin = row(table, "system:jellyfin.service");
        assert_close(jellyfin.cpu, 25.0);
        assert_close(jellyfin.gpu, 50.0);
        assert_eq!(
            jellyfin.gpu_engines,
            [("Video".to_string(), 50.0), ("Render".to_string(), 25.0)]
        );
        // Unchanged counters: idle, and still there.
        let shell = row(table, "user:1000:org.gnome.Shell@wayland.service");
        assert_eq!(shell.cpu, Some(0.0));
        assert_eq!(shell.gpu, Some(0.0));
        assert!(shell.gpu_engines.is_empty());
    }

    #[test]
    fn the_view_closed_reads_only_pinned_services() {
        let (_dir, root, _clock) = laptop();
        let mut source = LiveSource::new(root, None);
        let pinned: Vec<Arc<str>> = vec![Arc::from("system:jellyfin.service")];
        let collected = source.collect(&Want {
            all: false,
            pinned: &pinned,
            video: false,
        });
        assert!(!collected.table.complete);
        let keys: Vec<&str> = collected.table.rows.iter().map(|r| &*r.key).collect();
        assert_eq!(keys, ["system:jellyfin.service"]);
        assert_eq!(collected.table.rows[0].gpu_memory, Some(96.0 * MIB));
    }

    #[test]
    fn without_the_right_to_read_others_only_own_rows_have_gpu_figures() {
        let (_dir, root, _clock) = laptop();
        // jellyfin's descriptors are out of reach, as for any service of another user.
        std::fs::remove_dir_all(root.proc("900/fd")).unwrap();
        let mut source = LiveSource::new(root, None).running_as(1000);
        let collected = source.collect(&all());
        let table = &collected.table;
        assert_eq!(table.gpu_scope, GpuScope::OwnProcesses);
        let jellyfin = row(table, "system:jellyfin.service");
        assert_eq!((jellyfin.gpu, jellyfin.gpu_memory), (None, None));
        let alex = row(table, "app:1001:org.gnome.Nautilus");
        assert_eq!(alex.gpu_memory, None);
        let shell = row(table, "user:1000:org.gnome.Shell@wayland.service");
        assert_eq!(shell.gpu_memory, Some(280.0 * MIB));
        assert_eq!(shell.user, None);
        assert_eq!(alex.user.as_deref(), Some("alex"));
    }

    #[test]
    fn helper_clients_cover_everyone() {
        struct Helper(Arc<Vec<GpuClient>>);
        impl GpuClientSource for Helper {
            fn clients(&mut self) -> Option<ClientReading> {
                Some((Instant::now(), Arc::clone(&self.0)))
            }
        }
        let (_dir, root, _clock) = laptop();
        let client = GpuClient {
            cgroup: "system.slice/docker-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.scope/system.slice/nginx.service".into(),
            pdev: "0000:00:02.0".into(),
            driver: "i915".into(),
            client_id: 77,
            engines: Vec::new(),
            resident: Some(1 << 20),
            pid: None,
        };
        let helper = Helper(Arc::new(vec![client]));
        let mut source = LiveSource::new(root, Some(Box::new(helper))).running_as(1000);
        let collected = source.collect(&all());
        assert_eq!(collected.table.gpu_scope, GpuScope::All);
        assert_eq!(collected.gpu_source, model::Source::Helper);
        // nginx inside the container counts for the container's row.
        let docker = collected
            .table
            .rows
            .iter()
            .find(|r| r.kind == ServiceKind::Container)
            .unwrap();
        assert_eq!(docker.gpu_memory, Some(MIB));
        assert_eq!(collected.gpu_memory, vec![(DeviceId::new(GPU), Some(MIB))]);
    }

    #[test]
    fn no_cgroup_v2_says_so() {
        // The desktop fixture, like a capture by `kwinfo-cli snapshot`, has neither a
        // cgroup tree nor processes: there is no GPU use to tell, not a GPU nobody uses.
        let mut source = LiveSource::new(fixture_root(), None);
        let collected = source.collect(&all());
        assert!(collected.table.rows.is_empty());
        assert_eq!(collected.table.notes, [NO_CGROUP_V2]);
        assert_eq!(collected.table.gpu_scope, GpuScope::Unavailable);
        assert!(
            collected
                .gpu_memory
                .iter()
                .all(|(_, memory)| memory.is_none()),
            "{:?}",
            collected.gpu_memory
        );
    }

    #[test]
    fn pinned_services_are_described_by_their_key() {
        let mut source = LiveSource::new(crate::backends::test_support::x1carbon_root(), None);
        let describe = |source: &mut LiveSource, key| source.describe(key).unwrap();
        assert_eq!(
            describe(&mut source, "app:1000:org.gnome.Nautilus"),
            (
                ServiceKind::App,
                "Files".to_string(),
                Some("sam".to_string())
            )
        );
        assert_eq!(
            describe(&mut source, "system:nginx.service"),
            (ServiceKind::System, "nginx".to_string(), None)
        );
        assert_eq!(
            describe(&mut source, "user:1000:dbus-org.gnome.Shell.CalendarServer").1,
            "org.gnome.Shell.CalendarServer"
        );
        assert_eq!(describe(&mut source, "other:init.scope").1, "systemd");
        assert!(source.describe("cpu:0").is_none());
    }

    /// `/proc/<pid>/stat` of a process with `ticks` of CPU time, started at `start`.
    fn stat(pid: u32, comm: &str, ticks: u64, start: u64) -> String {
        format!(
            "{pid} ({comm}) S 1 {pid} {pid} 0 -1 4194560 2048 0 0 0 {ticks} 0 0 0 20 0 9 0 \
             {start} 2147483648 40960 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 3 0 0\n"
        )
    }

    #[test]
    fn a_quick_sync_transcode_gets_a_video_row_and_a_session() {
        let (_dir, root, clock) = laptop();
        // Jellyfin's process, here its transcoder, holds GPU client 5.
        write(&root, "proc/900/stat", &stat(900, "ffmpeg", 1_000, 50_000));
        write(
            &root,
            "proc/900/status",
            "Name:\tffmpeg\nUid:\t110\t110\t110\t110\n",
        );
        let args = [
            "/usr/lib/jellyfin-ffmpeg/ffmpeg",
            "-hwaccel",
            "qsv",
            "-c:v",
            "h264_qsv",
            "-i",
            "file:/srv/media/film.mkv",
            "-codec:v:0",
            "hevc_qsv",
            "-f",
            "hls",
            "/var/lib/jellyfin/transcodes/0123.m3u8",
        ];
        write(&root, "proc/900/cmdline", &(args.join("\0") + "\0"));
        write(
            &root,
            "proc/900/maps",
            "7f1c4d000000-7f1c4d300000 r-xp 00000000 103:02 2105 \
             /usr/lib/jellyfin-ffmpeg/lib/libmfx-gen.so.1.2.13\n\
             7f1c4f000000-7f1c4f900000 r-xp 00000000 103:02 2107 \
             /usr/lib/jellyfin-ffmpeg/lib/dri/iHD_drv_video.so\n",
        );
        let pinned: Vec<Arc<str>> = vec![Arc::from("system:jellyfin.service")];
        let want = Want {
            all: false,
            pinned: &pinned,
            video: true,
        };
        let mut source = LiveSource::new(root.clone(), None);
        let first = source.collect(&want).video.unwrap();
        // The command line asks for a transcode; nothing measured yet.
        assert_eq!(first.rows.len(), 1);
        assert!(first.rows[0].idle);

        clock.set(Duration::from_secs(2));
        // 1 s of CPU time and 2 s of the two video engines' time in 2 s.
        write(&root, "proc/900/stat", &stat(900, "ffmpeg", 1_100, 50_000));
        bump(
            &root,
            "proc/900/fdinfo/7",
            "drm-engine-video:",
            2_000_000_000,
        );
        let collected = source.collect(&want);
        let jellyfin = row(&collected.table, "system:jellyfin.service");
        assert_close(jellyfin.video, 50.0);
        let video = collected.video.unwrap();
        let ffmpeg = &video.rows[0];
        assert_eq!(
            (ffmpeg.process.as_str(), ffmpeg.app.as_str()),
            ("ffmpeg", "jellyfin")
        );
        assert_eq!(ffmpeg.service.as_deref(), Some("system:jellyfin.service"));
        assert_eq!(ffmpeg.user.as_deref(), Some("jellyfin"));
        assert_eq!(ffmpeg.operation, crate::video::Operation::Transcode);
        assert_eq!(ffmpeg.method_text(), "Quick Sync");
        assert_eq!(ffmpeg.codecs, "H.264 → HEVC");
        assert!(!ffmpeg.idle && !ffmpeg.guessed);
        assert_eq!(ffmpeg.engines, [("Video".to_string(), 50.0)]);
        assert_close(ffmpeg.video_load, 50.0);
        // 1 s in 2 s on 12 CPUs.
        assert_close(ffmpeg.cpu, 100.0 / 24.0);
        assert_eq!(
            ffmpeg.gpu.as_ref().map(|g| g.0.as_str()),
            Some("drm:0000:00:02.0")
        );
        assert_eq!(video.counts(), (0, 1));

        // The transcode ends with its process: its session is kept.
        clock.set(Duration::from_secs(4));
        std::fs::remove_dir_all(root.proc("900")).unwrap();
        let video = source.collect(&want).video.unwrap();
        assert!(video.rows.is_empty());
        let session = &video.sessions[0];
        assert_eq!(session.method, "Quick Sync");
        assert_eq!(session.stats.video_peak, Some(50.0));
        assert_eq!(session.duration(), Duration::from_secs(2));
    }

    #[test]
    fn the_780m_decodes_and_encodes_with_va_api_and_handbrake_uses_the_cpu() {
        let (_dir, root) = copy_of(&crate::backends::test_support::synthetic_780m());
        let clock = Arc::new(ReplayClock::new());
        let root = root.with_clock(Arc::clone(&clock));
        let want = Want {
            all: true,
            pinned: &[],
            video: true,
        };
        let mut source = LiveSource::new(root.clone(), None);
        let first = source.collect(&want);
        assert!(first.video.unwrap().rows.is_empty(), "nothing measured yet");

        clock.set(Duration::from_secs(2));
        // VCN 4 counts mpv's decoding as `enc`: 1 s in 2 s. OBS encodes 0.6 s.
        bump(
            &root,
            "proc/4321/fdinfo/17",
            "drm-engine-enc:",
            1_000_000_000,
        );
        bump(&root, "proc/5120/fdinfo/41", "drm-engine-enc:", 600_000_000);
        write(&root, "proc/4321/stat", &stat(4321, "mpv", 9_520, 48_000));
        write(&root, "proc/5120/stat", &stat(5120, "obs", 14_010, 51_000));
        // HandBrake: 16 s of CPU time in 2 s, half of the 16 CPUs.
        write(&root, "proc/6200/stat", &stat(6200, "ghb", 33_600, 60_000));
        let collected = source.collect(&want);
        let video = collected.video.unwrap();
        let by_process = |name: &str| {
            video
                .rows
                .iter()
                .find(|r| r.process == name)
                .unwrap_or_else(|| panic!("no row for {name}: {:?}", video.rows))
        };

        let mpv = by_process("mpv");
        assert_eq!(mpv.app, "mpv Media Player");
        assert_eq!(mpv.user.as_deref(), Some("sam"));
        assert_eq!(mpv.operation, crate::video::Operation::Decode);
        assert!(mpv.guessed, "VCN 4 does not tell decoding from encoding");
        assert_eq!(mpv.method_text(), "VA-API");
        assert_eq!(mpv.engines, [("Video".to_string(), 50.0)]);

        let obs = by_process("OBS Studio");
        assert_eq!(
            obs.service.as_deref(),
            Some("app:1000:com.obsproject.Studio")
        );
        assert_eq!(obs.operation, crate::video::Operation::Encode);
        assert_eq!(obs.method_text(), "VA-API");
        assert_close(obs.video_load, 30.0);

        let ghb = by_process("HandBrake");
        assert_eq!(ghb.operation, crate::video::Operation::Transcode);
        assert_eq!(ghb.method_text(), "Software");
        // HandBrake links every encoder it offers, so its libraries do not say which.
        assert_eq!(ghb.codecs, "");
        assert_close(ghb.cpu, 50.0);
        assert_eq!(video.counts(), (1, 2));

        let mpv_app = row(&collected.table, "app:1000:mpv");
        assert_close(mpv_app.video, 50.0);
        // The firmware reports graphics and video load for the whole GPU, so the
        // clients' sums add no rows.
        assert_eq!(
            collected.gpu_engines,
            [(DeviceId::new("drm:0000:c4:00.0"), Vec::new())]
        );
    }

    #[test]
    fn own_uid_is_the_real_uid() {
        let (_dir, root) = copy_of(&synthetic_x1carbon());
        std::fs::create_dir_all(root.proc("self")).unwrap();
        write(
            &root,
            "proc/self/status",
            "Name:\tkwinfo\nUid:\t1000\t1000\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\n",
        );
        assert_eq!(own_uid(&root), Some(1000));
    }
}
