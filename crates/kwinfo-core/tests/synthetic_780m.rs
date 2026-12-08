//! Runs every Linux backend and the services backend against
//! `tests/fixtures/synthetic-780m` through the real sampler, as the application does,
//! and checks what a laptop with a Ryzen 7 7840U and its Radeon 780M shows: the GPU by
//! its marketing name, amdgpu's sensors by name, the firmware's core and video engine
//! load and clocks, and the Video Apps group; and that a snapshot of it replays the same.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use kwinfo_core::{
    BackendChoice, BackendSet, Category, DeviceSnapshot, Sampler, SamplerConfig, Snapshot, SysRoot,
    services, snapshot, video,
};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-780m")
}

/// The snapshot after a few ticks of every backend replaying `dir`.
fn replay(dir: &Path) -> Arc<Snapshot> {
    let choice = BackendChoice::Replay(dir.to_path_buf());
    let mut set = BackendSet::build(choice.clone());
    let (backend, _handle) = services::backend_for(&choice, None);
    set.backends.push(Box::new(backend));
    let sampler = Sampler::start(
        set.backends,
        SamplerConfig {
            interval: Duration::from_millis(50),
            history_capacity: 4,
        },
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let snapshot = sampler.snapshot();
        // GPU Memory Used comes with an enumeration after the first tick.
        if snapshot.tick >= 3 {
            return snapshot;
        }
        assert!(Instant::now() < deadline, "the sampler did not get there");
        thread::sleep(Duration::from_millis(5));
    }
}

fn gpu(snapshot: &Snapshot) -> &DeviceSnapshot {
    snapshot
        .devices
        .iter()
        .find(|d| d.device.category == Category::Gpu)
        .expect("a GPU group")
}

/// The GPU group's rows: key, label and value.
fn gpu_rows(snapshot: &Snapshot) -> Vec<(String, String, Option<f64>)> {
    gpu(snapshot)
        .channels
        .iter()
        .map(|c| {
            (
                c.channel.id.key().to_string(),
                c.channel.label.clone(),
                c.stats.current(),
            )
        })
        .collect()
}

#[test]
fn the_780m_shows_its_engines_and_sensors_by_name() {
    let snapshot = replay(&fixture());
    let groups: Vec<(Category, &str)> = snapshot
        .devices
        .iter()
        .map(|d| (d.device.category, d.device.label.as_str()))
        .collect();
    assert_eq!(
        groups,
        [
            (
                Category::Cpu,
                "CPU [#0]: AMD Ryzen 7 7840U w/ Radeon 780M Graphics"
            ),
            (Category::Memory, "Memory"),
            (Category::Gpu, "GPU [#0]: AMD Radeon 780M Graphics"),
            (Category::Video, "Video Apps"),
        ]
    );

    let rows = gpu_rows(&snapshot);
    let labels: Vec<(&str, &str)> = rows
        .iter()
        .map(|(key, label, _)| (key.as_str(), label.as_str()))
        .collect();
    assert_eq!(
        labels,
        [
            ("amdgpu.temp1_input", "GPU Temperature"),
            ("amdgpu.in0_input", "GPU Core Voltage"),
            ("amdgpu.in1_input", "GPU SoC Voltage"),
            ("amdgpu.power1_input", "Package Power (PPT)"),
            ("amdgpu.freq1_input", "GPU Clock"),
            ("amdgpu.busy", "GPU Core Load"),
            ("amdgpu.vcn", "GPU Video Engine Load"),
            ("amdgpu.vclk", "GPU Video Clock"),
            ("amdgpu.dclk", "GPU Video Decode Clock"),
            (services::GPU_MEMORY_KEY, "GPU Memory Used"),
        ]
    );
    let value = |key: &str| {
        rows.iter()
            .find(|(k, _, _)| k == key)
            .and_then(|(_, _, value)| *value)
    };
    assert_eq!(value("amdgpu.busy"), Some(31.0));
    assert_eq!(value("amdgpu.vcn"), Some(18.0));
    assert_eq!(value("amdgpu.vclk"), Some(1190.0));
    assert_eq!(value("amdgpu.dclk"), Some(1055.0));
    assert_eq!(value("amdgpu.temp1_input"), Some(49.0));

    // The firmware counts the core and video engines for everyone, so the clients'
    // sums add no rows of their own (the fixture's clients use nothing else).
    assert!(
        !rows
            .iter()
            .any(|(k, ..)| k.starts_with(services::ENGINE_KEY_PREFIX)
                && k != services::GPU_MEMORY_KEY),
        "{rows:?}"
    );

    // The Video view's engine panel: loads and clocks, not the sensors.
    let engines: Vec<&str> = rows
        .iter()
        .filter(|(key, ..)| video::is_engine_channel(key))
        .map(|(_, label, _)| label.as_str())
        .collect();
    assert_eq!(
        engines,
        [
            "GPU Clock",
            "GPU Core Load",
            "GPU Video Engine Load",
            "GPU Video Clock",
            "GPU Video Decode Clock",
        ]
    );
}

#[test]
fn a_snapshot_of_the_780m_replays_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("snapshot");
    let report = snapshot::capture(&SysRoot::new(fixture()), &out).expect("capture succeeds");
    assert!(report.unreadable.is_empty(), "{:?}", report.unreadable);

    // libdrm's names for the 780M's chip only, with the list's version.
    let ids = fs::read_to_string(out.join("usr/share/libdrm/amdgpu.ids")).unwrap();
    assert!(ids.contains("\n1.0.0\n"), "{ids}");
    let entries: Vec<&str> = ids.lines().filter(|l| l.contains(',')).collect();
    assert!(!entries.is_empty());
    assert!(entries.iter().all(|l| l.starts_with("15BF,")), "{ids}");

    // What the amd_gpu backend reads, and the video engines' version.
    let gpu_dir = out.join("sys/devices/pci0000:00/0000:00:08.1/0000:c4:00.0");
    for file in [
        "revision",
        "gpu_busy_percent",
        "vcn_busy_percent",
        "gpu_metrics",
        "ip_discovery/die/0/UVD/0/major",
    ] {
        assert!(gpu_dir.join(file).exists(), "{file} was not copied");
    }

    // The same rows and readings, but GPU Memory Used: a snapshot has no processes.
    let without_memory = |snapshot: &Snapshot| {
        let mut rows = gpu_rows(snapshot);
        rows.retain(|(key, ..)| key != services::GPU_MEMORY_KEY);
        rows
    };
    let original = replay(&fixture());
    let replayed = replay(&out);
    assert_eq!(gpu(&replayed).device.label, gpu(&original).device.label);
    assert_eq!(without_memory(&replayed), without_memory(&original));
}
