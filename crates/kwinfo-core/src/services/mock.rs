//! Made-up services for the mock backend: a desktop's worth of system services, user
//! services and apps whose figures move a little every tick. Deterministic: the values
//! depend only on how many ticks were collected.

use std::f64::consts::TAU;
use std::sync::Arc;

use super::backend::{Collected, Source, Want};
use super::names::unit_name;
use super::units::parse_key;
use super::{GpuScope, ServiceKind, ServiceRow, ServiceTable};
use crate::model::{self, Category, Device, DeviceId};

const MIB: f64 = 1024.0 * 1024.0;

/// The mock backend's GPU, which the services' GPU figures are for.
pub const MOCK_GPU: &str = "drm:mock:gpu0";

struct Fake {
    key: &'static str,
    name: &'static str,
    unit: &'static str,
    kind: ServiceKind,
    user: Option<&'static str>,
    instances: u32,
    /// Average CPU share in percent, and how far it swings.
    cpu: (f64, f64),
    /// MiB; `None` for a service without memory accounting.
    memory: Option<f64>,
    /// Average load per engine class and how far it swings; empty for no GPU use.
    gpu: &'static [(&'static str, f64, f64)],
    /// MiB.
    gpu_memory: f64,
    /// Seconds per swing.
    period: f64,
}

const SERVICES: [Fake; 14] = [
    Fake {
        key: "system:NetworkManager.service",
        name: "NetworkManager",
        unit: "NetworkManager.service",
        kind: ServiceKind::System,
        user: None,
        instances: 1,
        cpu: (0.2, 0.15),
        memory: Some(18.0),
        gpu: &[],
        gpu_memory: 0.0,
        period: 23.0,
    },
    Fake {
        key: "system:systemd-journald.service",
        name: "systemd-journald",
        unit: "systemd-journald.service",
        kind: ServiceKind::System,
        user: None,
        instances: 1,
        cpu: (0.1, 0.08),
        memory: Some(32.0),
        gpu: &[],
        gpu_memory: 0.0,
        period: 31.0,
    },
    Fake {
        key: "system:jellyfin.service",
        name: "jellyfin",
        unit: "jellyfin.service",
        kind: ServiceKind::System,
        user: None,
        instances: 1,
        cpu: (6.0, 4.0),
        memory: Some(520.0),
        gpu: &[("Video", 35.0, 15.0), ("Render", 8.0, 4.0)],
        gpu_memory: 96.0,
        period: 47.0,
    },
    Fake {
        key: "system:ssh.service",
        name: "ssh",
        unit: "ssh.service",
        kind: ServiceKind::System,
        user: None,
        instances: 1,
        cpu: (0.0, 0.0),
        memory: Some(6.0),
        gpu: &[],
        gpu_memory: 0.0,
        period: 60.0,
    },
    Fake {
        key: "system:cups.service",
        name: "cups",
        unit: "cups.service",
        kind: ServiceKind::System,
        user: None,
        instances: 1,
        cpu: (0.02, 0.02),
        memory: None,
        gpu: &[],
        gpu_memory: 0.0,
        period: 60.0,
    },
    Fake {
        key: "container:docker-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.scope",
        name: "docker 0123456789ab",
        unit: "docker-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.scope",
        kind: ServiceKind::Container,
        user: None,
        instances: 1,
        cpu: (1.5, 1.0),
        memory: Some(100.0),
        gpu: &[],
        gpu_memory: 0.0,
        period: 37.0,
    },
    Fake {
        key: "other:init.scope",
        name: "systemd",
        unit: "init.scope",
        kind: ServiceKind::Other,
        user: None,
        instances: 1,
        cpu: (0.05, 0.04),
        memory: Some(12.0),
        gpu: &[],
        gpu_memory: 0.0,
        period: 29.0,
    },
    Fake {
        key: "session:1000:session-2.scope",
        name: "Login session 2",
        unit: "session-2.scope",
        kind: ServiceKind::Session,
        user: None,
        instances: 1,
        cpu: (0.3, 0.2),
        memory: Some(4.0),
        gpu: &[],
        gpu_memory: 0.0,
        period: 19.0,
    },
    Fake {
        key: "user:1000:org.gnome.Shell@wayland.service",
        name: "org.gnome.Shell@wayland",
        unit: "org.gnome.Shell@wayland.service",
        kind: ServiceKind::User,
        user: None,
        instances: 1,
        cpu: (3.5, 2.0),
        memory: Some(300.0),
        gpu: &[("Render", 18.0, 10.0)],
        gpu_memory: 280.0,
        period: 13.0,
    },
    Fake {
        key: "user:1000:pipewire.service",
        name: "pipewire",
        unit: "pipewire.service",
        kind: ServiceKind::User,
        user: None,
        instances: 1,
        cpu: (0.8, 0.3),
        memory: Some(16.0),
        gpu: &[],
        gpu_memory: 0.0,
        period: 17.0,
    },
    Fake {
        key: "app:1000:firefox_firefox",
        name: "Firefox Web Browser",
        unit: "snap.firefox.firefox-2f3b0c2a-7f0d-4b65-8d0e-0a4b0f0c3d1e.scope",
        kind: ServiceKind::App,
        user: None,
        instances: 2,
        cpu: (9.0, 6.0),
        memory: Some(900.0),
        gpu: &[("Render", 12.0, 8.0), ("Video", 4.0, 4.0)],
        gpu_memory: 192.0,
        period: 11.0,
    },
    Fake {
        key: "app:1000:org.gnome.Nautilus",
        name: "Files",
        unit: "app-gnome-org.gnome.Nautilus-777.scope",
        kind: ServiceKind::App,
        user: None,
        instances: 1,
        cpu: (0.1, 0.1),
        memory: Some(60.0),
        gpu: &[("Render", 0.2, 0.2)],
        gpu_memory: 8.0,
        period: 41.0,
    },
    Fake {
        key: "app:1000:google-chrome",
        name: "Google Chrome",
        unit: r"app-gnome-google\x2dchrome-2020.scope",
        kind: ServiceKind::App,
        user: None,
        instances: 1,
        cpu: (4.0, 3.0),
        memory: Some(400.0),
        gpu: &[("Render", 5.0, 3.0)],
        gpu_memory: 50.0,
        period: 7.0,
    },
    Fake {
        key: "app:1001:org.gnome.Nautilus",
        name: "Files",
        unit: "app-gnome-org.gnome.Nautilus-6100.scope",
        kind: ServiceKind::App,
        user: Some("alex"),
        instances: 1,
        cpu: (0.05, 0.05),
        memory: Some(40.0),
        gpu: &[("Render", 0.1, 0.1)],
        gpu_memory: 8.0,
        period: 43.0,
    },
];

pub(crate) struct MockSource {
    ticks: u32,
}

impl MockSource {
    pub fn new() -> Self {
        Self { ticks: 0 }
    }
}

/// `base` swinging by `swing` with `period` seconds, one second per tick, never below 0.
fn wave(base: f64, swing: f64, period: f64, t: f64, phase: f64) -> f64 {
    (base + swing * (TAU * t / period + phase).sin()).max(0.0)
}

impl Source for MockSource {
    fn gpus(&mut self) -> Vec<Device> {
        vec![Device::new(
            MOCK_GPU,
            "GPU [#0]: Mock Graphics 630",
            Category::Gpu,
        )]
    }

    fn channel_source(&self) -> model::Source {
        model::Source::Mock
    }

    fn describe(&mut self, key: &str) -> Option<(ServiceKind, String, Option<String>)> {
        if let Some(fake) = SERVICES.iter().find(|f| f.key == key) {
            return Some((
                fake.kind,
                fake.name.to_string(),
                fake.user.map(str::to_string),
            ));
        }
        let parsed = parse_key(key)?;
        Some((parsed.kind, unit_name(parsed.kind, parsed.name), None))
    }

    fn collect(&mut self, want: &Want<'_>) -> Collected {
        let t = f64::from(self.ticks);
        self.ticks += 1;
        let rows: Vec<ServiceRow> = SERVICES
            .iter()
            .enumerate()
            .filter(|(_, fake)| want.includes(fake.key))
            .map(|(i, fake)| {
                let phase = i as f64;
                let mut engines: Vec<(String, f64)> = fake
                    .gpu
                    .iter()
                    .map(|&(class, base, swing)| {
                        let load = wave(base, swing, fake.period, t, phase + 1.0).min(100.0);
                        (class.to_string(), load)
                    })
                    .filter(|(_, load)| *load > 0.0)
                    .collect();
                engines.sort_by(|a, b| b.1.total_cmp(&a.1));
                let video = engines
                    .iter()
                    .filter(|(label, _)| label.starts_with("Video"))
                    .map(|e| e.1)
                    .fold(0.0, f64::max);
                let gpu_memory = fake.gpu_memory * MIB;
                let breathing = 1.0 + 0.02 * (TAU * t / fake.period + phase).sin();
                ServiceRow {
                    key: Arc::from(fake.key),
                    name: fake.name.to_string(),
                    unit: fake.unit.to_string(),
                    kind: fake.kind,
                    user: fake.user.map(str::to_string),
                    instances: fake.instances,
                    cpu: Some(wave(fake.cpu.0, fake.cpu.1, fake.period, t, phase).min(100.0)),
                    memory: fake.memory.map(|mib| mib * MIB * breathing),
                    gpu: Some(engines.first().map_or(0.0, |e| e.1)),
                    gpu_engines: engines,
                    video: Some(video),
                    gpu_memory: Some(gpu_memory),
                }
            })
            .collect();
        let total_gpu_memory = SERVICES.iter().map(|f| f.gpu_memory * MIB).sum::<f64>();
        Collected {
            table: ServiceTable {
                rows,
                complete: want.all,
                gpu_scope: GpuScope::All,
                notes: Vec::new(),
                taken_at: Some(std::time::Instant::now()),
            },
            gpu_memory: vec![(DeviceId::new(MOCK_GPU), Some(total_gpu_memory))],
            // The mock GPU has engine rows of its own.
            gpu_engines: Vec::new(),
            gpu_source: model::Source::Mock,
            video: want.video.then(|| crate::video::mock::table(t)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_of_services() {
        let mut source = MockSource::new();
        let first = source.collect(&Want {
            all: true,
            pinned: &[],
            video: false,
        });
        assert!(first.video.is_none());
        assert_eq!(first.table.rows.len(), 14);
        assert_eq!(first.table.gpu_scope, GpuScope::All);
        for row in &first.table.rows {
            let cpu = row.cpu.unwrap();
            assert!((0.0..=100.0).contains(&cpu), "{}: {cpu}", row.key);
            assert!(row.gpu.is_some_and(|gpu| (0.0..=100.0).contains(&gpu)));
        }
        let jellyfin = first
            .table
            .rows
            .iter()
            .find(|r| &*r.key == "system:jellyfin.service")
            .unwrap();
        assert_eq!(jellyfin.gpu_engines[0].0, "Video");
        assert_eq!(first.gpu_memory[0].1, Some(634.0 * MIB));

        let pinned: Vec<Arc<str>> = vec![Arc::from("app:1000:firefox_firefox")];
        let second = source.collect(&Want {
            all: false,
            pinned: &pinned,
            video: true,
        });
        assert_eq!(second.video.unwrap().rows.len(), 5);
        assert_eq!(second.table.rows.len(), 1);
        assert!(!second.table.complete);
    }

    #[test]
    fn values_depend_only_on_the_tick() {
        let want = Want {
            all: true,
            pinned: &[],
            video: false,
        };
        let (mut a, mut b) = (MockSource::new(), MockSource::new());
        for _ in 0..3 {
            let (ra, rb) = (a.collect(&want).table.rows, b.collect(&want).table.rows);
            assert_eq!(ra, rb);
        }
    }
}
