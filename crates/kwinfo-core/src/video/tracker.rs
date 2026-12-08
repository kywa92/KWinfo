//! Which processes do video work, how, and how much: one [`VideoTable`] per tick from
//! the GPU clients' engine loads and the processes' CPU time, command lines and
//! libraries. See the [module documentation](super).
//!
//! A process gets a row when:
//! - its command line asks for video work (ffmpeg transcoding, gst-launch-1.0,
//!   HandBrakeCLI): for as long as it runs, marked idle while it waits;
//! - one of its GPU clients keeps a video engine busy;
//! - it is a player, recorder or codec tool by name and uses the CPU: software work, a
//!   guess that the view marks as one.
//!
//! A row stays for [`GRACE`] after its work stops, so that a paused player keeps its
//! session. When a session ends, its figures go to the table's list of ended sessions
//! and to the log.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use super::analysis::{Analysis, Role, analyze};
use super::libraries::Libraries;
use super::{
    FinishedSession, Method, Operation, SESSIONS_KEPT, SessionStats, VideoRow, VideoTable,
};
use crate::model::Device;
use crate::services::gpu_clients::{engine_label, is_video_engine};
use crate::services::{GpuClient, GpuClientSource, GpuScope};
use crate::sysroot::{SysRoot, list_dir, read_string};

/// Kernel clock ticks per second (`USER_HZ`), the unit of `/proc/<pid>/stat`'s times.
const TICKS_PER_SECOND: f64 = 100.0;
/// CPU use, in percent of one CPU, from which a player's or a codec tool's work counts
/// as software video work.
const ACTIVE_CPU: f64 = 3.0;
/// The same for a recorder, which also draws previews.
const RECORDER_CPU: f64 = 25.0;
/// How long a row stays after its work stops.
pub(crate) const GRACE: Duration = Duration::from_secs(10);
/// How often a working process's libraries are read again.
const LIBRARIES_EVERY: Duration = Duration::from_secs(60);
/// How often every process is looked at again, for a program that a known process
/// started with `exec` and for reused process ids. New processes, and those that may
/// do video work, are looked at on every tick.
const FULL_EVERY: Duration = Duration::from_secs(5);
/// The longest command line kept, in bytes.
const COMMAND_MAX: usize = 4096;

pub(crate) const OTHERS_LIBRARIES: &str = "Other users' processes: which video API they use \
     is unknown without the helper, which reads their libraries.";

/// Who a process belongs to.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Attribution {
    /// The service key, for pinning.
    pub service: Option<Arc<str>>,
    /// The service or app by name.
    pub app: String,
    pub user: Option<String>,
}

/// One tick's input from the services source.
pub(crate) struct Tick<'a> {
    pub now: Instant,
    /// Online CPUs: the scale of the CPU column.
    pub cpus: f64,
    pub clients: &'a [GpuClient],
    /// Engine loads per client since its previous reading, by index into `clients`.
    pub loads: &'a [Option<Vec<(String, f64)>>],
    pub scope: GpuScope,
    /// The GPUs, by PCI address.
    pub gpus: &'a [(String, Device)],
}

/// Averages and peaks over a session.
#[derive(Clone, Copy, Debug, Default)]
struct Accum {
    sum: f64,
    count: u32,
    peak: Option<f64>,
}

impl Accum {
    fn add(&mut self, value: Option<f64>) {
        if let Some(value) = value {
            self.sum += value;
            self.count += 1;
            self.peak = Some(self.peak.map_or(value, |p| p.max(value)));
        }
    }

    fn avg(&self) -> Option<f64> {
        (self.count > 0).then(|| self.sum / f64::from(self.count))
    }
}

struct Session {
    started: SystemTime,
    started_at: Instant,
    last_active: Instant,
    video: Accum,
    cpu: Accum,
    /// The row as of the latest tick.
    row: Option<VideoRow>,
}

impl Session {
    fn stats(&self) -> SessionStats {
        SessionStats {
            video_avg: self.video.avg(),
            video_peak: self.video.peak,
            cpu_avg: self.cpu.avg(),
            cpu_peak: self.cpu.peak,
        }
    }

    fn finish(self, id: u64) -> Option<FinishedSession> {
        let stats = self.stats();
        let ended = self.started + self.last_active.saturating_duration_since(self.started_at);
        let row = self.row?;
        Some(FinishedSession {
            id,
            pid: row.pid,
            method: row.method_text(),
            app: row.app,
            process: row.process,
            user: row.user,
            operation: row.operation,
            codecs: row.codecs,
            gpu: row.gpu.map(|(_, name)| name),
            started: self.started,
            ended,
            stats,
            command: row.command,
        })
    }
}

/// What the tracker keeps per process.
struct Proc {
    /// Start time in ticks after boot: a reused process id has another.
    start: u64,
    comm: String,
    /// The command line; kept only for processes that may do video work, and read again
    /// when another one starts some.
    args: Vec<String>,
    analysis: Analysis,
    attribution: Option<Attribution>,
    libraries: Option<Libraries>,
    libraries_at: Option<Instant>,
    /// Another user's map that nobody could read.
    libraries_denied: bool,
    cpu_prev: Option<(Instant, u64)>,
    /// Share of all CPUs since the previous tick, in percent.
    cpu: Option<f64>,
    session: Option<Session>,
}

impl Proc {
    fn new(root: &SysRoot, pid: u32, comm: String, start: u64) -> Self {
        let args = read_args(root, pid);
        let analysis = analyze(&args, &comm);
        let mut proc = Self {
            start,
            comm,
            args,
            analysis,
            attribution: None,
            libraries: None,
            libraries_at: None,
            libraries_denied: false,
            cpu_prev: None,
            cpu: None,
            session: None,
        };
        proc.forget_args();
        proc
    }

    /// Whether the process may do video work that only its CPU use shows, or does some:
    /// its CPU time is read on every tick.
    fn watched(&self) -> bool {
        self.session.is_some() || self.analysis.role.is_some() || self.analysis.explicit
    }

    /// Drops the command line of a process that does not look like a video app, which
    /// most processes are not. A captured tree's processes may lack a name, so theirs
    /// stays.
    fn forget_args(&mut self) {
        if !self.watched() && !self.comm.is_empty() {
            self.args = Vec::new();
        }
    }
}

/// A process's GPU clients together.
#[derive(Default)]
struct ProcEngines {
    /// The GPU of its first client.
    pdev: Option<String>,
    /// Whether any client had a previous reading to compute loads from.
    measured: bool,
    /// Load per (GPU, engine class), summed over the clients.
    loads: HashMap<(String, String), f64>,
}

impl ProcEngines {
    fn busy(&self, class: &str) -> bool {
        self.loads
            .iter()
            .any(|((_, c), &load)| c == class && load > 0.0)
    }

    /// The busiest video engine's load; `None` before a second reading.
    fn video_load(&self) -> Option<f64> {
        self.measured.then(|| {
            self.loads
                .iter()
                .filter(|((_, class), _)| is_video_engine(class))
                .map(|(_, &load)| load.min(100.0))
                .fold(0.0, f64::max)
        })
    }
}

/// How a process's work this tick was classified.
struct Classified {
    decode: Option<Method>,
    encode: Option<Method>,
    filters: Option<Method>,
    api: Option<Method>,
    operation: Operation,
    guessed: bool,
    codecs: String,
    /// Doing something this tick, rather than waiting.
    working: bool,
}

/// `/proc/<pid>/stat`: the name, user plus system time in ticks, and the start time in
/// ticks after boot.
fn parse_stat(text: &str) -> Option<(String, u64, u64)> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let comm = text.get(open + 1..close)?.to_string();
    let fields: Vec<&str> = text.get(close + 1..)?.split_ascii_whitespace().collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    let start: u64 = fields.get(19)?.parse().ok()?;
    Some((comm, utime + stime, start))
}

fn read_args(root: &SysRoot, pid: u32) -> Vec<String> {
    std::fs::read(root.proc(format!("{pid}/cmdline")))
        .map(|bytes| {
            bytes
                .split(|&b| b == 0)
                .filter(|arg| !arg.is_empty())
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The CPU use from which a role's work counts; `None` for roles whose CPU use says
/// nothing about video (a browser's GPU process).
fn cpu_threshold(role: Role) -> Option<f64> {
    match role {
        Role::Recorder => Some(RECORDER_CPU),
        Role::Any => None,
        _ => Some(ACTIVE_CPU),
    }
}

/// What a process does with video this tick; `None` when it does nothing that shows.
fn classify(
    analysis: &Analysis,
    libraries: Option<&Libraries>,
    engines: Option<&ProcEngines>,
    cpu_one: Option<f64>,
) -> Option<Classified> {
    let busy = |class: &str| engines.is_some_and(|e| e.busy(class));
    let video_busy = engines
        .and_then(ProcEngines::video_load)
        .is_some_and(|load| load > 0.0);
    let api = || {
        libraries
            .and_then(Libraries::hardware_method)
            .or_else(|| {
                libraries
                    .is_some_and(|l| l.vulkan)
                    .then_some(Method::Vulkan)
            })
            .unwrap_or(Method::Gpu)
    };
    let cpu_busy = cpu_one.is_some_and(|c| c >= ACTIVE_CPU);

    if analysis.explicit && analysis.works() {
        let decode = if analysis.decode_auto {
            Some(if video_busy { api() } else { Method::Software })
        } else {
            analysis.decode
        };
        let hardware = [decode, analysis.encode, analysis.filters]
            .into_iter()
            .flatten()
            .any(Method::is_hardware);
        return Some(Classified {
            operation: Operation::of(decode.is_some(), analysis.encode.is_some())
                .unwrap_or(Operation::Processing),
            decode,
            encode: analysis.encode,
            filters: analysis.filters,
            api: (video_busy && hardware).then(api),
            guessed: false,
            codecs: analysis.codecs(),
            working: video_busy || cpu_busy,
        });
    }

    if video_busy {
        let method = api();
        // AMD counts decoding and encoding on rings of their own; Intel's video engine
        // does both, so only the app's usual work can say which.
        let (decodes, encodes) = (busy("dec") || busy("jpeg"), busy("enc") || busy("enc_1"));
        let (decodes, encodes, guessed) = if decodes || encodes {
            (decodes, encodes, false)
        } else if busy("video") {
            match analysis.role.map(Role::work) {
                Some((d, e)) if d || e => (d, e, true),
                _ => (false, false, false),
            }
        } else {
            (false, false, false)
        };
        let processing = busy("video-enhance") || busy("vpe");
        let operation = match Operation::of(decodes, encodes) {
            Some(operation) => operation,
            None if processing && !busy("video") => Operation::Processing,
            None => Operation::Unknown,
        };
        return Some(Classified {
            decode: decodes.then_some(method),
            encode: encodes.then_some(method),
            filters: processing.then_some(method),
            api: Some(method),
            operation,
            guessed,
            codecs: String::new(),
            working: true,
        });
    }

    // Software work, by what the app is and how much CPU it uses.
    let role = analysis.role?;
    if !cpu_threshold(role).is_some_and(|t| cpu_one.is_some_and(|c| c >= t)) {
        return None;
    }
    let (decodes, encodes) = role.work();
    let operation = Operation::of(decodes, encodes)?;
    let (decoded, encoded) = libraries
        .map(Libraries::software_plugins)
        .unwrap_or_default();
    let family = |f: Option<&'static str>| f.filter(|f| !f.is_empty());
    let codecs = match (family(decoded), family(encoded)) {
        (Some(d), Some(e)) => format!("{d} → {e}"),
        (Some(d), None) => d.to_string(),
        (None, Some(e)) => format!("→ {e}"),
        (None, None) => analysis.codecs(),
    };
    Some(Classified {
        decode: decodes.then_some(Method::Software),
        encode: encodes.then_some(Method::Software),
        filters: None,
        api: None,
        operation,
        guessed: true,
        codecs,
        working: true,
    })
}

/// See the module documentation.
pub(crate) struct Tracker {
    root: SysRoot,
    procs: HashMap<u32, Proc>,
    /// When every process was last looked at.
    full_at: Option<Instant>,
    /// Ended sessions, latest first.
    finished: Vec<FinishedSession>,
    /// How many sessions ended so far: the last one's id.
    ended: u64,
}

impl Tracker {
    pub fn new(root: SysRoot) -> Self {
        Self {
            root,
            procs: HashMap::new(),
            full_at: None,
            finished: Vec::new(),
            ended: 0,
        }
    }

    fn end(&mut self, session: Session) {
        let Some(finished) = session.finish(self.ended + 1) else {
            return;
        };
        self.ended = finished.id;
        let minutes = finished.duration().as_secs_f64() / 60.0;
        let percent = |v: Option<f64>| v.map_or_else(|| "-".to_string(), |v| format!("{v:.0}%"));
        tracing::info!(
            "video session ended: {} ({}), {} {} {}, {minutes:.1} min, video engine average {} \
             peak {}, CPU average {} peak {}",
            finished.process,
            finished.app,
            finished.method,
            finished.operation.label(),
            finished.codecs,
            percent(finished.stats.video_avg),
            percent(finished.stats.video_peak),
            percent(finished.stats.cpu_avg),
            percent(finished.stats.cpu_peak),
        );
        self.finished.insert(0, finished);
        self.finished.truncate(SESSIONS_KEPT);
    }

    /// The processes' loads per GPU engine, from the GPU clients that name their process.
    fn engines_by_process(tick: &Tick<'_>) -> HashMap<u32, ProcEngines> {
        let mut by_pid: HashMap<u32, ProcEngines> = HashMap::new();
        for (client, loads) in tick.clients.iter().zip(tick.loads) {
            let Some(pid) = client.pid else { continue };
            let entry = by_pid.entry(pid).or_default();
            entry.pdev.get_or_insert_with(|| client.pdev.clone());
            if let Some(loads) = loads {
                entry.measured = true;
                for (class, load) in loads {
                    *entry
                        .loads
                        .entry((client.pdev.clone(), class.clone()))
                        .or_default() += load;
                }
            }
        }
        by_pid
    }

    /// The CPU time of the processes that may do video work, and the name and command
    /// line of new ones. Every few seconds, every process is looked at again.
    fn read_processes(&mut self, now: Instant, cpus: f64, engines: &HashMap<u32, ProcEngines>) {
        let full = self
            .full_at
            .is_none_or(|t| now.saturating_duration_since(t) >= FULL_EVERY);
        if full {
            self.full_at = Some(now);
        }
        let mut alive = HashSet::new();
        for name in list_dir(&self.root.proc("")) {
            let Ok(pid) = name.parse::<u32>() else {
                continue;
            };
            let skip = !full
                && !engines.contains_key(&pid)
                && self.procs.get(&pid).is_some_and(|p| !p.watched());
            if skip {
                alive.insert(pid);
                continue;
            }
            let stat = read_string(&self.root.proc(format!("{pid}/stat")))
                .and_then(|text| parse_stat(&text));
            let (comm, ticks, start) = match stat {
                Some((comm, ticks, start)) => (comm, Some(ticks), start),
                // A captured tree may lack stat; a GPU client still counts.
                None if engines.contains_key(&pid) => (String::new(), None, 0),
                None => continue,
            };
            alive.insert(pid);
            match self.procs.get_mut(&pid) {
                Some(proc) if proc.start == start => {
                    if proc.comm != comm && !comm.is_empty() {
                        // Another program, started with exec: the same process with a
                        // new name and command line.
                        proc.args = read_args(&self.root, pid);
                        proc.analysis = analyze(&proc.args, &comm);
                        proc.comm = comm;
                        proc.libraries_at = None;
                        proc.forget_args();
                    }
                }
                _ => {
                    if let Some(old) = self.procs.remove(&pid)
                        && let Some(session) = old.session
                    {
                        self.end(session);
                    }
                    self.procs
                        .insert(pid, Proc::new(&self.root, pid, comm, start));
                }
            }
            let Some(proc) = self.procs.get_mut(&pid) else {
                continue;
            };
            let Some(ticks) = ticks else { continue };
            match proc.cpu_prev {
                Some((then, before)) if now > then => {
                    let seconds = now.duration_since(then).as_secs_f64();
                    proc.cpu = ticks.checked_sub(before).map(|used| {
                        (used as f64 / TICKS_PER_SECOND / seconds / cpus * 100.0).clamp(0.0, 100.0)
                    });
                    proc.cpu_prev = Some((now, ticks));
                }
                // No time passed: keep the earlier reading and figure.
                Some(_) => {}
                None => proc.cpu_prev = Some((now, ticks)),
            }
        }
        let gone: Vec<u32> = self
            .procs
            .keys()
            .filter(|pid| !alive.contains(pid))
            .copied()
            .collect();
        for pid in gone {
            if let Some(session) = self.procs.remove(&pid).and_then(|p| p.session) {
                self.end(session);
            }
        }
    }

    /// Reads the libraries of `pids` whose reading is missing or old: the user's own
    /// directly, other users' through the helper.
    fn read_libraries(
        &mut self,
        now: Instant,
        pids: &[u32],
        helper: Option<&mut (dyn GpuClientSource + '_)>,
    ) {
        let mut denied = Vec::new();
        for pid in pids {
            let Some(proc) = self.procs.get_mut(pid) else {
                continue;
            };
            if proc
                .libraries_at
                .is_some_and(|t| now.saturating_duration_since(t) < LIBRARIES_EVERY)
            {
                continue;
            }
            match std::fs::read_to_string(self.root.proc(format!("{pid}/maps"))) {
                Ok(text) => {
                    proc.libraries = Some(Libraries::parse(&text));
                    proc.libraries_at = Some(now);
                    proc.libraries_denied = false;
                }
                // Asked of the helper on every tick until it answers: its answers come
                // with its next readings.
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => denied.push(*pid),
                // Gone, or a captured tree without maps.
                Err(_) => proc.libraries_at = Some(now),
            }
        }
        if denied.is_empty() {
            return;
        }
        let found = helper
            .and_then(|h| h.libraries(&denied))
            .unwrap_or_default();
        for pid in denied {
            if let Some(proc) = self.procs.get_mut(&pid) {
                match found.iter().find(|(p, _)| *p == pid) {
                    Some((_, libraries)) => {
                        proc.libraries = Some(libraries.clone());
                        proc.libraries_at = Some(now);
                        proc.libraries_denied = false;
                    }
                    None => proc.libraries_denied = proc.libraries.is_none(),
                }
            }
        }
    }

    /// One tick: see the module documentation.
    pub fn tick(
        &mut self,
        tick: &Tick<'_>,
        helper: Option<&mut (dyn GpuClientSource + '_)>,
        attribute: &mut dyn FnMut(u32) -> Attribution,
    ) -> VideoTable {
        let now = tick.now;
        let engines = Self::engines_by_process(tick);
        self.read_processes(now, tick.cpus, &engines);

        // Which processes may be working: those with a session, a busy video engine, a
        // command line that asks for video work, or a role and some CPU use.
        let candidates: Vec<u32> = self
            .procs
            .iter()
            .filter(|(pid, proc)| {
                let cpu_one = proc.cpu.map(|c| c * tick.cpus);
                proc.session.is_some()
                    || engines
                        .get(pid)
                        .and_then(ProcEngines::video_load)
                        .is_some_and(|l| l > 0.0)
                    || (proc.analysis.explicit && proc.analysis.works())
                    || proc.analysis.role.is_some_and(|role| {
                        cpu_threshold(role).is_some_and(|t| cpu_one.is_some_and(|c| c >= t))
                    })
            })
            .map(|(&pid, _)| pid)
            .collect();
        self.read_libraries(now, &candidates, helper);

        let mut rows = Vec::new();
        let mut ended = Vec::new();
        let mut denied = 0;
        for pid in candidates {
            let Some(proc) = self.procs.get_mut(&pid) else {
                continue;
            };
            let engines = engines.get(&pid);
            let cpu_one = proc.cpu.map(|c| c * tick.cpus);
            let classified = classify(&proc.analysis, proc.libraries.as_ref(), engines, cpu_one);
            let Some(classified) = classified else {
                // Nothing this tick: the row stays, idle, until the grace period ends.
                let expired = proc
                    .session
                    .as_ref()
                    .is_some_and(|s| now.saturating_duration_since(s.last_active) > GRACE);
                if expired {
                    ended.extend(proc.session.take());
                } else if let Some(session) = &mut proc.session
                    && let Some(row) = &mut session.row
                {
                    row.idle = true;
                    row.cpu = proc.cpu;
                    row.video_load = engines.and_then(ProcEngines::video_load);
                    row.engines.clear();
                    row.active_for = now.saturating_duration_since(session.started_at);
                    rows.push(row.clone());
                }
                continue;
            };
            if proc.libraries_denied && classified.api.is_some() {
                denied += 1;
            }
            let attribution = proc
                .attribution
                .get_or_insert_with(|| attribute(pid))
                .clone();
            let video_load = engines.and_then(ProcEngines::video_load);
            let session = proc.session.get_or_insert_with(|| Session {
                started: SystemTime::now(),
                started_at: now,
                last_active: now,
                video: Accum::default(),
                cpu: Accum::default(),
                row: None,
            });
            let fresh = session.row.is_none();
            if classified.working {
                session.last_active = now;
                session.video.add(video_load);
                session.cpu.add(proc.cpu);
            }
            let several_gpus = tick.gpus.len() > 1;
            let mut engine_loads: Vec<(String, f64)> = engines
                .map(|e| {
                    e.loads
                        .iter()
                        .filter(|(_, load)| **load > 0.0)
                        .map(|((pdev, class), load)| {
                            let label = engine_label(class);
                            let label = if several_gpus {
                                format!("{label} ({pdev})")
                            } else {
                                label
                            };
                            (label, load.min(100.0))
                        })
                        .collect()
                })
                .unwrap_or_default();
            engine_loads.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let gpu = engines.and_then(|e| e.pdev.as_deref()).and_then(|pdev| {
                tick.gpus
                    .iter()
                    .find(|(address, _)| address == pdev)
                    .map(|(_, device)| (device.id.to_string(), device.label.clone()))
            });
            if proc.args.is_empty() {
                proc.args = read_args(&self.root, pid);
            }
            let mut command = proc.args.join(" ");
            if command.len() > COMMAND_MAX {
                let mut cut = COMMAND_MAX;
                while !command.is_char_boundary(cut) {
                    cut -= 1;
                }
                command.truncate(cut);
                command.push('…');
            }
            let process = proc.analysis.process.clone().unwrap_or_else(|| {
                if proc.comm.is_empty() {
                    proc.args
                        .first()
                        .map(|a| a.rsplit('/').next().unwrap_or(a).to_string())
                        .unwrap_or_else(|| format!("process {pid}"))
                } else {
                    proc.comm.clone()
                }
            });
            let row = VideoRow {
                pid,
                service: attribution.service,
                app: attribution.app,
                process,
                user: attribution.user,
                operation: classified.operation,
                guessed: classified.guessed,
                decode: classified.decode,
                encode: classified.encode,
                filters: classified.filters,
                api: classified.api,
                codecs: classified.codecs,
                gpu,
                engines: engine_loads,
                video_load,
                cpu: proc.cpu,
                active_for: now.saturating_duration_since(session.started_at),
                stats: session.stats(),
                idle: !classified.working,
                command,
            };
            if fresh {
                tracing::info!(
                    "video session started: {} ({}), {} {} {}",
                    row.process,
                    row.app,
                    row.method_text(),
                    row.operation.label(),
                    row.codecs,
                );
            }
            session.row = Some(row.clone());
            rows.push(row);
        }
        for session in ended {
            self.end(session);
        }

        let mut notes = Vec::new();
        if denied > 0 {
            notes.push(OTHERS_LIBRARIES.to_string());
        }
        VideoTable {
            rows,
            sessions: self.finished.clone(),
            gpu_scope: tick.scope,
            all_libraries: denied == 0,
            notes,
            taken_at: Some(now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_stat_with_spaces_and_parentheses_in_the_name() {
        let stat = "4242 (Plex Transcoder) S 4100 4100 4100 0 -1 4194560 1543 0 0 0 \
                    1250 310 0 0 20 0 9 0 98765 812345678 20480 18446744073709551615";
        assert_eq!(
            parse_stat(stat),
            Some(("Plex Transcoder".to_string(), 1560, 98765))
        );
        assert_eq!(
            parse_stat("17 (a) b) R 1 1 1 0 -1 0 0 0 0 0 7 3 0 0 20 0 1 0 55 0 0"),
            Some(("a) b".to_string(), 10, 55))
        );
        assert_eq!(parse_stat("garbage"), None);
    }

    fn engines(loads: &[(&str, f64)]) -> ProcEngines {
        ProcEngines {
            pdev: Some("0000:00:02.0".into()),
            measured: true,
            loads: loads
                .iter()
                .map(|&(class, load)| (("0000:00:02.0".to_string(), class.to_string()), load))
                .collect(),
        }
    }

    fn analysis(line: &str) -> Analysis {
        let args: Vec<String> = line.split_whitespace().map(str::to_string).collect();
        analyze(&args, "")
    }

    #[test]
    fn amd_engines_tell_decode_from_encode() {
        let player = analysis("/usr/bin/mpv film.mkv");
        let vaapi = Libraries {
            va_drivers: vec!["radeonsi".into()],
            ..Libraries::default()
        };
        let c = classify(
            &player,
            Some(&vaapi),
            Some(&engines(&[("dec", 12.0)])),
            Some(4.0),
        )
        .unwrap();
        assert_eq!(c.operation, Operation::Decode);
        assert_eq!(c.decode, Some(Method::Vaapi));
        assert!(!c.guessed);

        // Encoding while an app that usually plays: the engines win.
        let c = classify(
            &player,
            Some(&vaapi),
            Some(&engines(&[("enc", 30.0)])),
            None,
        )
        .unwrap();
        assert_eq!(
            (c.operation, c.encode),
            (Operation::Encode, Some(Method::Vaapi))
        );
    }

    #[test]
    fn intel_video_engine_needs_the_role_or_the_command_line() {
        let qsv = Libraries {
            va_drivers: vec!["iHD".into()],
            quick_sync: true,
            ..Libraries::default()
        };
        let busy = engines(&[("video", 40.0), ("video-enhance", 10.0)]);
        let unknown = classify(&Analysis::default(), Some(&qsv), Some(&busy), None).unwrap();
        assert_eq!(unknown.operation, Operation::Unknown);
        assert_eq!(unknown.api, Some(Method::QuickSync));
        assert_eq!(unknown.filters, Some(Method::QuickSync));

        let rdd = analysis("/usr/lib/firefox/firefox -contentproc 3021 true rdd");
        let c = classify(&rdd, None, Some(&engines(&[("video", 5.0)])), None).unwrap();
        assert_eq!((c.operation, c.guessed), (Operation::Decode, true));
        assert_eq!(c.decode, Some(Method::Gpu));

        let auto = analysis("ffmpeg -hwaccel auto -i in.mkv -f null -");
        let c = classify(&auto, Some(&qsv), Some(&engines(&[("video", 5.0)])), None).unwrap();
        assert_eq!(c.decode, Some(Method::QuickSync));
        let c = classify(&auto, Some(&qsv), Some(&engines(&[])), Some(250.0)).unwrap();
        assert_eq!(c.decode, Some(Method::Software));
    }

    #[test]
    fn software_work_needs_a_role_and_cpu() {
        let mpv = analysis("mpv clip.webm");
        assert!(classify(&mpv, None, None, Some(1.0)).is_none());
        let c = classify(&mpv, None, None, Some(45.0)).unwrap();
        assert_eq!(
            (c.decode, c.operation),
            (Some(Method::Software), Operation::Decode)
        );
        assert!(c.guessed);

        let obs = analysis("obs");
        assert!(classify(&obs, None, None, Some(10.0)).is_none());
        let x264 = Libraries {
            plugins: vec!["gst:x264".into()],
            ..Libraries::default()
        };
        let c = classify(&obs, Some(&x264), None, Some(80.0)).unwrap();
        assert_eq!(
            (c.encode, c.codecs.as_str()),
            (Some(Method::Software), "→ H.264")
        );

        // A browser's GPU process using the CPU is not video work.
        let gpu = analysis("/opt/google/chrome/chrome --type=gpu-process");
        assert!(classify(&gpu, None, None, Some(90.0)).is_none());
        // Unknown programs never count as software video.
        assert!(classify(&analysis("cc1plus a.cpp"), None, None, Some(100.0)).is_none());
    }
}
