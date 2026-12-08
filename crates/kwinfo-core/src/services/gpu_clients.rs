//! GPU clients: every open DRM file with its engine time and memory, from
//! `/proc/<pid>/fdinfo/<fd>` (the kernel's "DRM client usage stats").
//!
//! i915 reports engine time in nanoseconds (`drm-engine-render: 2287476 ns`) since Linux
//! 5.19 and memory per region (`drm-resident-system0: 10240 KiB`) since 6.8; `xe`
//! reports busy and total GPU cycles instead of time. A client that several descriptors
//! or processes share (after `dup` or `fork`) is the same `drm-client-id` on the same
//! `drm-pdev`, and is counted once.
//!
//! Reading another user's `/proc/<pid>/fd` takes `CAP_SYS_PTRACE`, so KWinfo itself sees
//! only its user's processes; the privileged helper runs the same scanner for all of them.
//!
//! `amdgpu` names its video rings `dec` and `enc`, but from VCN 4 on (Radeon 740M–780M,
//! 880M/890M and later) one unified ring does both, and the kernel reports it as `enc`
//! (`AMDGPU_HW_IP_VCN_ENC` "re-used to support both encoding and decoding jobs"). On
//! those GPUs the scanner reports that ring as `video`, decode and encode together as on
//! Intel, with as many engines as the GPU has VCN instances; only VCN 3 and older count
//! `dec` and `enc` apart. The VCN version comes from `ip_discovery` in sysfs.

use std::collections::{HashMap, HashSet};
use std::io;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::units::process_cgroup;
use crate::sysroot::{SysRoot, list_dir};

/// How often every process is looked at again, for those that open a GPU late. New
/// processes are looked at on every scan.
pub const FULL_SCAN_EVERY: Duration = Duration::from_secs(30);

/// One open DRM file and what it used so far.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GpuClient {
    /// The cgroup of the process that holds it, below the cgroup root:
    /// `system.slice/jellyfin.service`.
    pub cgroup: String,
    /// PCI address of the GPU (`drm-pdev`), e.g. `0000:00:02.0`.
    pub pdev: String,
    /// `i915`, `xe`, `amdgpu`, ...
    pub driver: String,
    pub client_id: u64,
    /// Engine time per engine class, as counters.
    pub engines: Vec<EngineCounter>,
    /// Resident memory in bytes, all regions together; `None` when the kernel does not
    /// report memory per client.
    #[serde(default)]
    pub resident: Option<u64>,
    /// The process that holds it (the first, when several share it); `None` from a
    /// helper older than M8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// One engine class's busy counter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineCounter {
    /// `render`, `copy`, `video`, `video-enhance`, `compute`, ...
    pub class: String,
    /// Busy time in nanoseconds, or busy cycles when `total` is set.
    pub busy: u64,
    /// The GPU cycles that passed, for drivers that count cycles (`xe`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    /// Engines of the class; the busy counter adds up over all of them.
    pub capacity: u32,
}

impl EngineCounter {
    /// The class's load between `prev` and this reading, `elapsed` apart, in percent of
    /// all its engines. `None` when the counter went backwards.
    pub fn load_since(&self, prev: &EngineCounter, elapsed: Duration) -> Option<f64> {
        let busy = self.busy.checked_sub(prev.busy)? as f64;
        let span = match (self.total, prev.total) {
            (Some(now), Some(then)) => now.checked_sub(then)? as f64,
            (None, None) => elapsed.as_nanos() as f64,
            _ => return None,
        };
        if span <= 0.0 {
            return None;
        }
        Some((busy / span / f64::from(self.capacity.max(1)) * 100.0).clamp(0.0, 100.0))
    }
}

/// What one scan found.
#[derive(Clone, Debug, Default)]
pub struct ScanResult {
    pub clients: Vec<GpuClient>,
    /// Processes whose descriptors could not be read: other users' without the right to.
    pub denied: usize,
    /// Processes looked at. None means the tree has no processes to read, as a capture
    /// by `kwinfo-cli snapshot` has none, rather than that nobody uses the GPU.
    pub processes: usize,
}

/// xe's engine class names, as i915 calls the same engines.
fn class_name(class: &str) -> &str {
    match class {
        "rcs" => "render",
        "bcs" => "copy",
        "vcs" => "video",
        "vecs" => "video-enhance",
        "ccs" => "compute",
        other => other,
    }
}

/// An engine class as the Services and Video views show it: `Render`, `Video`,
/// `Video Enhance`; for AMD `Graphics`, `Video Decode`, `Video Encode`.
pub fn engine_label(class: &str) -> String {
    match class {
        "render" => "Render",
        "copy" => "Copy",
        "video" => "Video",
        "video-enhance" => "Video Enhance",
        "compute" => "Compute",
        "gfx" => "Graphics",
        "dma" => "DMA",
        "dec" => "Video Decode",
        "enc" => "Video Encode",
        "enc_1" => "Video Encode 2",
        "jpeg" => "JPEG",
        "vpe" => "Video Processing",
        other => return other.to_string(),
    }
    .to_string()
}

/// Whether an engine class does video work: Intel's video and video enhance engines,
/// AMD's VCN decode, encode and JPEG rings and its video processing engine (VPE).
pub fn is_video_engine(class: &str) -> bool {
    matches!(
        class,
        "video" | "video-enhance" | "dec" | "enc" | "enc_1" | "jpeg" | "vpe"
    )
}

/// Where an engine class comes in lists of a GPU's engines: 3D and compute first, then
/// the video engines, then copy engines and classes KWinfo does not know.
pub fn engine_order(class: &str) -> (u8, &str) {
    let rank = match class {
        "render" | "gfx" => 0,
        "compute" => 1,
        "video" | "dec" => 2,
        "enc" => 3,
        "enc_1" => 4,
        "jpeg" => 5,
        "video-enhance" | "vpe" => 6,
        "copy" | "dma" => 7,
        _ => 8,
    };
    (rank, class)
}

/// `10240 KiB` → 10485760.
fn bytes(value: &str) -> Option<u64> {
    let mut parts = value.split_ascii_whitespace();
    let n: u64 = parts.next()?.parse().ok()?;
    let scale = match parts.next() {
        None => 1,
        Some("KiB") => 1 << 10,
        Some("MiB") => 1 << 20,
        Some("GiB") => 1 << 30,
        Some(_) => return None,
    };
    Some(n * scale)
}

/// The DRM part of one fdinfo file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Fdinfo {
    pub driver: String,
    pub pdev: String,
    pub client_id: u64,
    pub engines: Vec<EngineCounter>,
    pub resident: Option<u64>,
}

/// Parses an fdinfo file; `None` for a descriptor that is not a DRM client.
pub(crate) fn parse_fdinfo(text: &str) -> Option<Fdinfo> {
    let mut driver = None;
    let mut pdev = None;
    let mut client_id = None;
    let mut busy: Vec<(String, u64)> = Vec::new();
    let mut totals: HashMap<String, u64> = HashMap::new();
    let mut capacity: HashMap<String, u32> = HashMap::new();
    let mut resident: Option<u64> = None;
    let mut legacy: Option<u64> = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let first = || value.split_ascii_whitespace().next()?.parse::<u64>().ok();
        match key {
            "drm-driver" => driver = Some(value.to_string()),
            "drm-pdev" => pdev = Some(value.to_string()),
            "drm-client-id" => client_id = value.parse().ok(),
            _ => {}
        }
        if let Some(class) = key.strip_prefix("drm-engine-capacity-") {
            capacity.insert(class_name(class).to_string(), value.parse().unwrap_or(1));
        } else if let Some(class) = key.strip_prefix("drm-engine-") {
            if let Some(ns) = first() {
                busy.push((class_name(class).to_string(), ns));
            }
        } else if let Some(class) = key.strip_prefix("drm-total-cycles-") {
            if let Some(cycles) = first() {
                totals.insert(class_name(class).to_string(), cycles);
            }
        } else if let Some(class) = key.strip_prefix("drm-cycles-") {
            if let Some(cycles) = first() {
                busy.push((class_name(class).to_string(), cycles));
            }
        } else if key.starts_with("drm-resident-") {
            if let Some(b) = bytes(value) {
                resident = Some(resident.unwrap_or(0) + b);
            }
        } else if key.starts_with("drm-memory-")
            && let Some(b) = bytes(value)
        {
            // What drivers printed before drm-resident- existed.
            legacy = Some(legacy.unwrap_or(0) + b);
        }
    }
    let engines = busy
        .into_iter()
        .map(|(class, busy)| EngineCounter {
            total: totals.get(&class).copied(),
            capacity: capacity.get(&class).copied().unwrap_or(1),
            class,
            busy,
        })
        .collect();
    Some(Fdinfo {
        driver: driver?,
        pdev: pdev?,
        client_id: client_id?,
        engines,
        resident: resident.or(legacy),
    })
}

/// The descriptors of `pid` that are open DRM devices.
fn drm_descriptors(root: &SysRoot, pid: u32) -> io::Result<Vec<u32>> {
    let dir = root.proc(format!("{pid}/fd"));
    let mut fds = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let Some(fd) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        if std::fs::read_link(entry.path()).is_ok_and(|target| target.starts_with("/dev/dri/")) {
            fds.push(fd);
        }
    }
    fds.sort_unstable();
    Ok(fds)
}

/// An AMD GPU's video engines: the VCN major version and how many instances work, from
/// `/sys/bus/pci/devices/<pdev>/ip_discovery/die/0/UVD/<n>/{major,harvest}`. `None`
/// without IP discovery (or for another vendor's GPU).
pub fn amd_vcn(root: &SysRoot, pdev: &str) -> Option<(u32, u32)> {
    let dir = root.sys(format!("bus/pci/devices/{pdev}/ip_discovery/die/0/UVD"));
    let mut major = None;
    let mut instances = 0;
    for name in list_dir(&dir) {
        if name.parse::<u32>().is_err() {
            continue;
        }
        let instance = dir.join(&name);
        let read = |file: &str| {
            std::fs::read_to_string(instance.join(file))
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
        };
        if read("harvest").unwrap_or(0) != 0 {
            continue;
        }
        if let Some(found) = read("major") {
            major.get_or_insert(found);
            instances += 1;
        }
    }
    major.map(|major| (major, instances.max(1)))
}

/// Reports a VCN 4 or later GPU's unified ring as one `video` class; see the module
/// documentation.
fn unify_vcn(engines: &mut Vec<EngineCounter>, instances: u32) {
    let mut video: Option<EngineCounter> = None;
    engines.retain(|engine| {
        if engine.class != "enc" && engine.class != "dec" {
            return true;
        }
        let entry = video.get_or_insert(EngineCounter {
            class: "video".to_string(),
            busy: 0,
            total: None,
            capacity: instances,
        });
        entry.busy += engine.busy;
        false
    });
    engines.extend(video);
}

/// Finds and reads GPU clients, remembering which processes have DRM descriptors so that
/// a scan reads only those and the processes that are new.
pub struct ClientScanner {
    root: SysRoot,
    /// Per process looked at: its DRM descriptors, or `None` when it could not be read.
    known: HashMap<u32, Option<Vec<u32>>>,
    last_full: Option<Instant>,
    /// Per AMD GPU: the instances of its unified video ring, or `None` for VCN 3 and
    /// older or when unknown.
    unified_vcn: HashMap<String, Option<u32>>,
}

impl ClientScanner {
    pub fn new(root: SysRoot) -> Self {
        Self {
            root,
            known: HashMap::new(),
            last_full: None,
            unified_vcn: HashMap::new(),
        }
    }

    /// Every GPU client this process may read. See the module documentation.
    pub fn scan(&mut self, now: Instant) -> ScanResult {
        let full = self
            .last_full
            .is_none_or(|t| now.saturating_duration_since(t) >= FULL_SCAN_EVERY);
        if full {
            self.last_full = Some(now);
        }
        let mut pids: Vec<u32> = list_dir(&self.root.proc(""))
            .iter()
            .filter_map(|name| name.parse().ok())
            .collect();
        pids.sort_unstable();
        let alive: HashSet<u32> = pids.iter().copied().collect();
        self.known.retain(|pid, _| alive.contains(pid));
        for &pid in &pids {
            if full || !self.known.contains_key(&pid) {
                match drm_descriptors(&self.root, pid) {
                    Ok(fds) => {
                        self.known.insert(pid, Some(fds));
                    }
                    // It exited in the meantime.
                    Err(_) if !self.root.proc(pid.to_string()).exists() => {
                        self.known.remove(&pid);
                    }
                    Err(_) => {
                        self.known.insert(pid, None);
                    }
                }
            }
        }

        let mut result = ScanResult {
            denied: self.known.values().filter(|fds| fds.is_none()).count(),
            processes: self.known.len(),
            ..ScanResult::default()
        };
        let mut seen: HashSet<(String, u64)> = HashSet::new();
        for pid in pids {
            let Some(Some(fds)) = self.known.get_mut(&pid) else {
                continue;
            };
            if fds.is_empty() {
                continue;
            }
            let cgroup = process_cgroup(&self.root, pid).unwrap_or_default();
            let root = &self.root;
            let unified_vcn = &mut self.unified_vcn;
            fds.retain(|fd| {
                let path = root.proc(format!("{pid}/fdinfo/{fd}"));
                let Some(mut info) = std::fs::read_to_string(path)
                    .ok()
                    .as_deref()
                    .and_then(parse_fdinfo)
                else {
                    // Closed, or reused for something else; the next full scan finds
                    // whatever the process opens instead.
                    return false;
                };
                if info.driver == "amdgpu" {
                    let unified = *unified_vcn.entry(info.pdev.clone()).or_insert_with(|| {
                        amd_vcn(root, &info.pdev)
                            .and_then(|(major, instances)| (major >= 4).then_some(instances))
                    });
                    if let Some(instances) = unified {
                        unify_vcn(&mut info.engines, instances);
                    }
                }
                if seen.insert((info.pdev.clone(), info.client_id)) {
                    result.clients.push(GpuClient {
                        cgroup: cgroup.clone(),
                        pdev: info.pdev,
                        driver: info.driver,
                        client_id: info.client_id,
                        engines: info.engines,
                        resident: info.resident,
                        pid: Some(pid),
                    });
                }
                true
            });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::test_support::x1carbon_root;

    const I915: &str = "pos:\t0\nflags:\t02100002\ndrm-driver:\ti915\ndrm-client-id:\t12\n\
        drm-pdev:\t0000:00:02.0\ndrm-total-system0:\t10240 KiB\ndrm-shared-system0:\t0\n\
        drm-resident-system0:\t10240 KiB\ndrm-resident-stolen-system0:\t1 MiB\n\
        drm-engine-render:\t2287476 ns\ndrm-engine-copy:\t0 ns\ndrm-engine-video:\t500 ns\n\
        drm-engine-capacity-video:\t2\n";

    const XE: &str = "drm-driver:\txe\ndrm-client-id:\t4\ndrm-pdev:\t0000:00:02.0\n\
        drm-total-vram0:\t0\ndrm-resident-gtt:\t4096\ndrm-cycles-rcs:\t28257900\n\
        drm-total-cycles-rcs:\t7655183225\ndrm-cycles-vcs:\t0\n\
        drm-total-cycles-vcs:\t7655183225\ndrm-engine-capacity-vcs:\t2\n";

    /// amdgpu on Linux 6.11: mpv decoding with VA-API on a Radeon 780M (VCN 4.0.2),
    /// where the decode time shows as `enc`.
    const AMDGPU: &str = "pos:\t0\nflags:\t02100002\nmnt_id:\t27\nino:\t1091\n\
        drm-driver:\tamdgpu\ndrm-client-id:\t608\ndrm-pdev:\t0000:c4:00.0\npasid:\t32785\n\
        drm-memory-vram:\t72048 KiB\ndrm-memory-gtt: \t44840 KiB\ndrm-memory-cpu: \t0 KiB\n\
        amd-memory-visible-vram:\t72048 KiB\namd-evicted-vram:\t24000 KiB\n\
        drm-shared-vram:\t25688 KiB\ndrm-shared-gtt:\t0 KiB\ndrm-shared-cpu:\t0 KiB\n\
        drm-engine-gfx:\t51148124558 ns\ndrm-engine-enc:\t25198935219 ns\n";

    #[test]
    fn amd_vcn_4_reports_decode_and_encode_as_one_video_engine() {
        let info = parse_fdinfo(AMDGPU).unwrap();
        assert_eq!(info.resident, Some((72048 + 44840) * 1024));
        let mut engines = info.engines.clone();
        unify_vcn(&mut engines, 1);
        let classes: Vec<(&str, u64, u32)> = engines
            .iter()
            .map(|e| (e.class.as_str(), e.busy, e.capacity))
            .collect();
        assert_eq!(
            classes,
            [("gfx", 51148124558, 1), ("video", 25198935219, 1)]
        );

        let dir = tempfile::tempdir().unwrap();
        let root = SysRoot::new(dir.path());
        let uvd = dir
            .path()
            .join("sys/bus/pci/devices/0000:c4:00.0/ip_discovery/die/0/UVD");
        for (instance, harvest) in [("0", "0"), ("1", "1")] {
            std::fs::create_dir_all(uvd.join(instance)).unwrap();
            std::fs::write(uvd.join(instance).join("major"), "4\n").unwrap();
            std::fs::write(uvd.join(instance).join("harvest"), format!("{harvest}\n")).unwrap();
        }
        assert_eq!(
            amd_vcn(&root, "0000:c4:00.0"),
            Some((4, 1)),
            "one harvested"
        );
        assert_eq!(amd_vcn(&root, "0000:00:02.0"), None);
    }

    #[test]
    fn parses_i915_and_xe_fdinfo() {
        let info = parse_fdinfo(I915).unwrap();
        assert_eq!(
            (info.driver.as_str(), info.pdev.as_str(), info.client_id),
            ("i915", "0000:00:02.0", 12)
        );
        assert_eq!(info.resident, Some(10240 * 1024 + 1024 * 1024));
        assert_eq!(
            info.engines,
            [
                EngineCounter {
                    class: "render".into(),
                    busy: 2_287_476,
                    total: None,
                    capacity: 1
                },
                EngineCounter {
                    class: "copy".into(),
                    busy: 0,
                    total: None,
                    capacity: 1
                },
                EngineCounter {
                    class: "video".into(),
                    busy: 500,
                    total: None,
                    capacity: 2
                },
            ]
        );

        let info = parse_fdinfo(XE).unwrap();
        assert_eq!(info.driver, "xe");
        assert_eq!(info.resident, Some(4096));
        assert_eq!(info.engines[0].class, "render");
        assert_eq!(info.engines[0].total, Some(7_655_183_225));
        assert_eq!(info.engines[1].capacity, 2);

        assert!(parse_fdinfo("pos:\t0\nflags:\t0100002\n").is_none());
        // Before Linux 6.8 i915 reported no memory.
        let old = I915
            .lines()
            .filter(|l| !l.starts_with("drm-resident") && !l.starts_with("drm-total"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(parse_fdinfo(&old).unwrap().resident, None);
    }

    #[test]
    fn loads_from_time_and_from_cycles() {
        let counter = |busy, total, capacity| EngineCounter {
            class: "video".into(),
            busy,
            total,
            capacity,
        };
        let second = Duration::from_secs(1);
        // 0.5 s busy over 1 s, spread over two engines.
        assert_eq!(
            counter(1_500_000_000, None, 2).load_since(&counter(1_000_000_000, None, 2), second),
            Some(25.0)
        );
        assert_eq!(
            counter(300, Some(1000), 1).load_since(&counter(100, Some(600), 1), second),
            Some(50.0)
        );
        assert_eq!(
            counter(0, None, 1).load_since(&counter(10, None, 1), second),
            None
        );
    }

    #[test]
    fn scans_processes_once_per_client() {
        let mut scanner = ClientScanner::new(x1carbon_root());
        let result = scanner.scan(Instant::now());
        assert_eq!(result.denied, 0);
        assert_eq!(result.processes, 10);
        let found: Vec<(&str, u64)> = result
            .clients
            .iter()
            .map(|c| (c.cgroup.rsplit('/').next().unwrap(), c.client_id))
            .collect();
        // gnome-shell's two descriptors of client 3 and Firefox's two processes sharing
        // client 9 count once.
        assert_eq!(
            found,
            [
                ("jellyfin.service", 5),
                ("org.gnome.Shell@wayland.service", 3),
                ("org.gnome.Shell@wayland.service", 4),
                (r"app-gnome-google\x2dchrome-2020.scope", 12),
                (
                    "snap.firefox.firefox-2f3b0c2a-7f0d-4b65-8d0e-0a4b0f0c3d1e.scope",
                    9
                ),
                (
                    "snap.firefox.firefox-2f3b0c2a-7f0d-4b65-8d0e-0a4b0f0c3d1e.scope",
                    10
                ),
                ("app-gnome-org.gnome.Nautilus-6100.scope", 14),
            ]
        );
        let jellyfin = &result.clients[0];
        assert_eq!(jellyfin.resident, Some(98_304 * 1024));
        assert_eq!(jellyfin.engines[2].class, "video");
        assert_eq!(jellyfin.engines[2].capacity, 2);
    }

    #[test]
    fn unreadable_processes_are_counted() {
        let (_dir, root) = crate::backends::test_support::copy_of(
            &crate::backends::test_support::synthetic_x1carbon(),
        );
        std::fs::remove_dir_all(root.proc("900/fd")).unwrap();
        let mut scanner = ClientScanner::new(root);
        let result = scanner.scan(Instant::now());
        assert_eq!(result.denied, 1);
        assert!(result.clients.iter().all(|c| c.client_id != 5));
    }
}
