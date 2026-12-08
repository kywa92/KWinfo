//! Runs every Linux backend and the services backend against
//! `tests/fixtures/synthetic-x1carbon` through the real sampler, as the application does,
//! and checks what a ThinkPad X1 Carbon Gen 11 shows: CPU temperatures from `coretemp`,
//! the ThinkPad EC, the firmware's thermal zones, memory, the integrated GPU's memory and
//! engine load from its clients, the Video Apps group, and a pinned service.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use kwinfo_core::services::{self, GpuScope};
use kwinfo_core::{BackendChoice, BackendSet, Category, Sampler, SamplerConfig, Snapshot};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-x1carbon")
}

/// The snapshot once `done` holds for it.
fn replay(
    pinned: &[&str],
    done: impl Fn(&Snapshot) -> bool,
) -> (Arc<Snapshot>, services::ServicesHandle) {
    let choice = BackendChoice::Replay(fixture());
    let mut set = BackendSet::build(choice.clone());
    let (backend, handle) = services::backend_for(&choice, None);
    handle.set_pinned(pinned);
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
        if snapshot.tick >= 2 && done(&snapshot) {
            return (snapshot, handle);
        }
        assert!(Instant::now() < deadline, "the sampler did not get there");
        thread::sleep(Duration::from_millis(5));
    }
}

fn current(snapshot: &Snapshot, device: &str, key: &str) -> Option<f64> {
    let id = kwinfo_core::ChannelId::new(&device.into(), key);
    snapshot.find(&id).and_then(|c| c.stats.current())
}

#[test]
fn the_laptop_shows_every_temperature_once_and_its_gpu_memory() {
    let (snapshot, handle) = replay(&["system:jellyfin.service"], |s| {
        current(s, "drm:0000:00:02.0", services::GPU_MEMORY_KEY).is_some()
            && current(s, "drm:0000:00:02.0", "clients.video").is_some()
    });
    let groups: Vec<(Category, &str)> = snapshot
        .devices
        .iter()
        .map(|d| (d.device.category, d.device.label.as_str()))
        .collect();
    assert_eq!(
        groups,
        [
            (Category::Cpu, "CPU [#0]: Intel Core i7-1365U"),
            (
                Category::Motherboard,
                "Lenovo ThinkPad X1 Carbon Gen 11 (ThinkPad EC)"
            ),
            (Category::Memory, "Memory"),
            (Category::Gpu, "GPU [#0]: Intel Iris Xe Graphics"),
            (Category::Video, "Video Apps"),
            (Category::Other, "ACPI Thermal Zone"),
            (Category::Other, "Intel Wi-Fi"),
            (Category::Other, "Thermal Zones"),
            (Category::Service, "Service: jellyfin"),
        ]
    );

    // The package temperature comes from coretemp; the thermal zone that repeats it
    // (x86_pkg_temp) is left out, the firmware's own CPU sensor (TCPU) is not.
    let cpu = &snapshot.devices[0];
    assert_eq!(cpu.channels[0].channel.label, "CPU Package");
    assert_eq!(cpu.channels[0].stats.current(), Some(53.0));
    let zones: Vec<&str> = snapshot.devices[7]
        .channels
        .iter()
        .map(|c| c.channel.label.as_str())
        .collect();
    assert_eq!(
        zones,
        [
            "Platform Sensor 1 (SEN1)",
            "Platform Sensor 2 (SEN2)",
            "CPU (TCPU)",
            "Skin (TSKN)",
            "Skin (TSKN) #2",
        ]
    );

    // Every process's GPU buffers, as the fixture's GPU clients hold them.
    let gpu_memory = current(&snapshot, "drm:0000:00:02.0", services::GPU_MEMORY_KEY);
    assert_eq!(gpu_memory, Some(626.0 * 1024.0 * 1024.0));

    // Without the helper's counters, engine load comes from all the clients together;
    // a captured tree's counters do not move.
    let gpu = &snapshot.devices[3];
    let engines: Vec<(&str, &str)> = gpu
        .channels
        .iter()
        .filter(|c| c.channel.id.key().starts_with(services::ENGINE_KEY_PREFIX))
        .filter(|c| c.channel.id.key() != services::GPU_MEMORY_KEY)
        .map(|c| (c.channel.id.key(), c.channel.label.as_str()))
        .collect();
    assert_eq!(
        engines,
        [
            ("clients.render", "GPU Core Load"),
            ("clients.video", "GPU Video Engine Load"),
            ("clients.video-enhance", "GPU Video Enhance Load"),
            ("clients.copy", "GPU Copy Engine Load"),
        ]
    );
    assert_eq!(
        current(&snapshot, "drm:0000:00:02.0", "clients.video"),
        Some(0.0)
    );

    // Nothing in the capture decodes or encodes.
    assert_eq!(
        current(&snapshot, services::VIDEO_DEVICE, "hardware.processes"),
        Some(0.0)
    );
    assert!(handle.video_table().rows.is_empty());

    // The pinned service, with its memory and GPU memory; CPU and GPU load need two
    // readings of counters that move, which a captured tree's do not.
    let service = "svc:system:jellyfin.service";
    assert_eq!(
        current(&snapshot, service, "memory"),
        Some(500.0 * 1024.0 * 1024.0)
    );
    assert_eq!(
        current(&snapshot, service, "gpu_memory"),
        Some(96.0 * 1024.0 * 1024.0)
    );
    assert_eq!(current(&snapshot, service, "cpu"), Some(0.0));

    // With the Services view closed, only the pinned service is read.
    let table = handle.table();
    assert!(!table.complete);
    assert_eq!(table.rows.len(), 1);
    assert_eq!(
        table.gpu_scope,
        GpuScope::All,
        "a captured tree is readable"
    );
}
