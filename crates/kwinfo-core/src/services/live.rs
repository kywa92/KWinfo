//! The services of the running system, or of a captured tree: units from the cgroup v2
//! tree, GPU clients from `/proc` or from the privileged helper (PLAN.md section 3.8).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::backend::{Collected, Source, Want};
use super::gpu_clients::{ClientScanner, EngineCounter, GpuClient, engine_label};
use super::names::{Namer, unit_name};
use super::units::{self, UnitCgroup, cpu_usage_usec, memory_current, parse_key};
use super::{ClientReading, GpuClientSource, GpuScope, ServiceKind, ServiceRow, ServiceTable};
use crate::backends::shared;
use crate::model::{self, Device, DeviceId};
use crate::sysroot::{SysRoot, parse_cpu_list, read_string};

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
    /// The units as of the last walk; `None` without cgroup v2.
    units: Option<Vec<UnitCgroup>>,
    walked_at: Option<Instant>,
    names_at: Instant,
    /// Online CPUs, the scale of the CPU column.
    cpus: f64,
    /// The GPUs, by PCI address; `None` until first needed.
    gpus: Option<Vec<(String, Device)>>,
    /// `usage_usec` per cgroup at the previous tick.
    cpu_prev: HashMap<String, (Instant, u64)>,
    /// Per GPU client (`drm-pdev`, `drm-client-id`).
    gpu_prev: HashMap<(String, u64), ClientPrev>,
}

impl LiveSource {
    pub fn new(root: SysRoot, privileged: Option<Box<dyn GpuClientSource>>) -> Self {
        let own_uid = if root.is_host() { own_uid(&root) } else { None };
        Self {
            scanner: ClientScanner::new(root.clone()),
            namer: Namer::new(root.clone()),
            own_uid,
            units: None,
            walked_at: None,
            names_at: root.now(),
            cpus: 1.0,
            gpus: None,
            cpu_prev: HashMap::new(),
            gpu_prev: HashMap::new(),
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
        self.gpu_list().iter().map(|(_, d)| d.clone()).collect()
    }

    fn channel_source(&self) -> model::Source {
        model::Source::Unprivileged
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
        let mut row_gpu = vec![RowGpu::default(); rows.len()];
        let mut memory_reported = true;
        if let Some((at, clients)) = &clients {
            memory_reported = clients.is_empty() || clients.iter().any(|c| c.resident.is_some());
            let mut next = HashMap::new();
            for client in clients.iter() {
                let loads = self.client_loads(client, *at, &mut next);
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
            row.gpu = if gpu.clients == 0 {
                Some(0.0)
            } else if gpu.measured {
                Some(engines.first().map_or(0.0, |e| e.1))
            } else {
                None
            };
            row.gpu_engines = engines;
            row.gpu_memory = memory_reported.then_some(gpu.memory);
        }
        self.units = units;
        table.rows = rows;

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
            gpu_source,
        }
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
    let status = std::fs::read_to_string(root.proc("self/status")).ok()?;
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
