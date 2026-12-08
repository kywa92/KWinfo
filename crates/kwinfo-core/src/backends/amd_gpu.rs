//! The `amd_gpu` backend: graphics and video engine load and video clocks of AMD GPUs
//! driven by `amdgpu`, from files every user may read under the PCI device
//! (`/sys/class/drm/cardN/device`):
//!
//! - `gpu_busy_percent`: the graphics engine's load, as the firmware measures it.
//! - `vcn_busy_percent`: the video engine's (VCN) load; Linux 6.10 and later for
//!   Rembrandt, Phoenix, Hawk Point and Strix Point, 6.15 for Krackan and Strix Halo.
//! - `gpu_metrics`: the firmware's metrics table. Format 2.1 (Rembrandt, Phoenix, Hawk
//!   Point) has the multimedia activity in hundredths of a percent, which stands in for
//!   `vcn_busy_percent` on older kernels, and the average video clocks (VCLK, DCLK);
//!   format 3.0 (the Strix APUs) has the average VCLK. What the firmware leaves unfilled
//!   reads as all ones and is skipped. Format 3.0's VCN activity is left out: its unit
//!   is unclear between the firmware header and the driver.
//!
//! Temperatures, voltages and power come from the `hwmon` backend; load per process and
//! per engine from the GPU clients ([`crate::services`]).

use std::collections::HashSet;
use std::path::PathBuf;

use crate::backend::Backend;
use crate::model::{Channel, ChannelId, Device, Kind, Sample};
use crate::sysroot::{SysRoot, read_int};

use super::drm;
use super::pci::PciNames;

/// What a row reads.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Field {
    /// A whole percentage file.
    Percent,
    /// The multimedia (VCN) activity in a format 2 metrics table, in hundredths.
    MetricsVcn,
    MetricsVclk,
    MetricsDclk,
}

/// The metrics table's layout: `(format, content)` → offsets of the fields read.
fn offsets(format: u8, content: u8) -> Option<(Option<usize>, Option<usize>, Option<usize>)> {
    match (format, content) {
        // gpu_metrics_v2_1 to v2_4 share the start: average_mm_activity at 30, then the
        // average clocks with VCLK at 72 and DCLK at 74.
        (2, 1..=4) => Some((Some(30), Some(72), Some(74))),
        // gpu_metrics_v3_0: average_vclk_frequency at 184, no DCLK.
        (3, 0) => Some((None, Some(184), None)),
        _ => None,
    }
}

/// A little-endian u16 at `offset`, unless the firmware left it unfilled.
fn field(table: &[u8], offset: usize) -> Option<u16> {
    let bytes = table.get(offset..offset + 2)?;
    let value = u16::from_le_bytes([bytes[0], bytes[1]]);
    (value != u16::MAX).then_some(value)
}

/// One GPU's figures from its metrics table.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Metrics {
    vcn: Option<f64>,
    vclk: Option<f64>,
    dclk: Option<f64>,
}

fn parse_metrics(table: &[u8]) -> Option<Metrics> {
    let size = usize::from(u16::from_le_bytes([*table.first()?, *table.get(1)?]));
    let (vcn, vclk, dclk) = offsets(*table.get(2)?, *table.get(3)?)?;
    let table = table.get(..size.min(table.len()))?;
    let at = |offset: Option<usize>| offset.and_then(|o| field(table, o));
    Some(Metrics {
        // Hundredths of a percent; anything above 100 % is not a reading.
        vcn: at(vcn)
            .filter(|&v| v <= 10_000)
            .map(|v| f64::from(v) / 100.0),
        vclk: at(vclk).filter(|&v| v > 0).map(f64::from),
        dclk: at(dclk).filter(|&v| v > 0).map(f64::from),
    })
}

/// The engine classes of an AMD GPU whose load its firmware reports for the whole GPU,
/// which [`AmdGpuBackend`] shows: the GPU clients' sum would only repeat them, less
/// exactly (it counts time jobs wait in the ring).
pub(crate) fn device_wide_classes(root: &SysRoot, address: &str) -> Vec<&'static str> {
    let dir = root.sys(format!("bus/pci/devices/{address}"));
    let mut classes = Vec::new();
    if read_int(&dir.join("gpu_busy_percent")).is_ok() {
        classes.push("gfx");
    }
    let vcn = read_int(&dir.join("vcn_busy_percent")).is_ok_and(|v| (0..=100).contains(&v))
        || std::fs::read(dir.join("gpu_metrics"))
            .ok()
            .and_then(|table| parse_metrics(&table))
            .is_some_and(|m| m.vcn.is_some());
    if vcn {
        classes.push("video");
    }
    classes
}

struct Reader {
    channel: ChannelId,
    field: Field,
    /// The percentage file, or the GPU's metrics table.
    path: PathBuf,
    skip: bool,
}

/// See the module documentation.
pub struct AmdGpuBackend {
    root: SysRoot,
    names: PciNames,
    readers: Vec<Reader>,
}

impl AmdGpuBackend {
    pub fn new(root: SysRoot) -> Self {
        Self {
            root,
            names: PciNames::default(),
            readers: Vec::new(),
        }
    }
}

impl Backend for AmdGpuBackend {
    fn name(&self) -> &'static str {
        "amd_gpu"
    }

    fn enumerate(&mut self) -> anyhow::Result<Vec<(Device, Vec<Channel>)>> {
        self.readers.clear();
        let mut result = Vec::new();
        for gpu in drm::gpus(&self.root, &mut self.names) {
            if gpu.vendor != 0x1002 || gpu.driver.as_deref() != Some("amdgpu") {
                continue;
            }
            let id = gpu.device.id.clone();
            let mut channels = Vec::new();
            let mut add = |key: &str, label: &str, kind, field, path: PathBuf| {
                let channel = Channel::new(&id, key, label, kind);
                self.readers.push(Reader {
                    channel: channel.id.clone(),
                    field,
                    path,
                    skip: false,
                });
                channels.push(channel);
            };
            let busy = gpu.pci_dir.join("gpu_busy_percent");
            if read_int(&busy).is_ok() {
                add(
                    "amdgpu.busy",
                    "GPU Core Load",
                    Kind::Usage,
                    Field::Percent,
                    busy,
                );
            }
            let metrics_path = gpu.pci_dir.join("gpu_metrics");
            let metrics = std::fs::read(&metrics_path)
                .ok()
                .and_then(|table| parse_metrics(&table));
            let vcn = gpu.pci_dir.join("vcn_busy_percent");
            if read_int(&vcn).is_ok_and(|v| (0..=100).contains(&v)) {
                add(
                    "amdgpu.vcn",
                    "GPU Video Engine Load",
                    Kind::Usage,
                    Field::Percent,
                    vcn,
                );
            } else if metrics.is_some_and(|m| m.vcn.is_some()) {
                add(
                    "amdgpu.vcn",
                    "GPU Video Engine Load",
                    Kind::Usage,
                    Field::MetricsVcn,
                    metrics_path.clone(),
                );
            }
            if metrics.is_some_and(|m| m.vclk.is_some()) {
                add(
                    "amdgpu.vclk",
                    "GPU Video Clock",
                    Kind::Clock,
                    Field::MetricsVclk,
                    metrics_path.clone(),
                );
            }
            if metrics.is_some_and(|m| m.dclk.is_some()) {
                add(
                    "amdgpu.dclk",
                    "GPU Video Decode Clock",
                    Kind::Clock,
                    Field::MetricsDclk,
                    metrics_path,
                );
            }
            if !channels.is_empty() {
                result.push((gpu.device, channels));
            }
        }
        Ok(result)
    }

    fn sample(&mut self, out: &mut Vec<Sample>) -> anyhow::Result<()> {
        // Each GPU's metrics table is read once per tick, whatever its rows.
        let mut tables: Vec<(PathBuf, Option<Metrics>)> = Vec::new();
        for reader in self.readers.iter().filter(|r| !r.skip) {
            let value = match reader.field {
                Field::Percent => read_int(&reader.path)
                    .ok()
                    .filter(|v| (0..=100).contains(v))
                    .map(|v| v as f64),
                metric => {
                    let metrics = match tables.iter().find(|(p, _)| *p == reader.path) {
                        Some((_, metrics)) => *metrics,
                        None => {
                            let metrics = std::fs::read(&reader.path)
                                .ok()
                                .and_then(|table| parse_metrics(&table));
                            tables.push((reader.path.clone(), metrics));
                            metrics
                        }
                    };
                    metrics.and_then(|m| match metric {
                        Field::MetricsVcn => m.vcn,
                        Field::MetricsVclk => m.vclk,
                        _ => m.dclk,
                    })
                }
            };
            out.push(Sample::new(reader.channel.clone(), value));
        }
        Ok(())
    }

    fn set_disabled(&mut self, disabled: &HashSet<ChannelId>) {
        for reader in &mut self.readers {
            reader.skip = disabled.contains(&reader.channel);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::test_support::*;

    /// A format 2.1 table as a Radeon 780M's firmware fills it: 12.5 % multimedia
    /// activity, VCLK 1,190 MHz, DCLK 1,055 MHz, and the current clocks unfilled.
    pub(crate) fn metrics_v2_1() -> Vec<u8> {
        let mut table = vec![0u8; 120];
        table[0..2].copy_from_slice(&120u16.to_le_bytes());
        table[2] = 2;
        table[3] = 1;
        table[28..30].copy_from_slice(&3_150u16.to_le_bytes());
        table[30..32].copy_from_slice(&1_250u16.to_le_bytes());
        table[72..74].copy_from_slice(&1_190u16.to_le_bytes());
        table[74..76].copy_from_slice(&1_055u16.to_le_bytes());
        for offset in (76..100).step_by(2) {
            table[offset..offset + 2].copy_from_slice(&u16::MAX.to_le_bytes());
        }
        table
    }

    #[test]
    fn metrics_tables_give_the_video_engine_and_its_clocks() {
        assert_eq!(
            parse_metrics(&metrics_v2_1()),
            Some(Metrics {
                vcn: Some(12.5),
                vclk: Some(1190.0),
                dclk: Some(1055.0),
            })
        );
        let mut strix = vec![0xFFu8; 264];
        strix[0..2].copy_from_slice(&264u16.to_le_bytes());
        strix[2] = 3;
        strix[3] = 0;
        strix[184..186].copy_from_slice(&800u16.to_le_bytes());
        assert_eq!(
            parse_metrics(&strix),
            Some(Metrics {
                vcn: None,
                vclk: Some(800.0),
                dclk: None,
            })
        );
        let mut unknown = metrics_v2_1();
        unknown[2] = 1;
        assert_eq!(parse_metrics(&unknown), None);
        assert_eq!(parse_metrics(&[120, 0]), None);
    }

    #[test]
    fn the_780m_gets_load_and_video_rows() {
        let mut backend = AmdGpuBackend::new(amd780m_root());
        let devices = backend.enumerate().unwrap();
        assert_eq!(devices.len(), 1);
        let (device, channels) = &devices[0];
        assert_eq!(device.id.as_str(), "drm:0000:c4:00.0");
        let rows: Vec<(&str, &str)> = channels
            .iter()
            .map(|c| (c.id.key(), c.label.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("amdgpu.busy", "GPU Core Load"),
                ("amdgpu.vcn", "GPU Video Engine Load"),
                ("amdgpu.vclk", "GPU Video Clock"),
                ("amdgpu.dclk", "GPU Video Decode Clock"),
            ]
        );
        let values = sample_values(&mut backend);
        let value = |key: &str| values[&ChannelId::new(&device.id, key)];
        assert_eq!(value("amdgpu.busy"), Some(31.0));
        assert_eq!(value("amdgpu.vcn"), Some(18.0));
        assert_eq!(value("amdgpu.vclk"), Some(1190.0));
        assert_eq!(value("amdgpu.dclk"), Some(1055.0));
    }

    #[test]
    fn older_kernels_take_the_video_load_from_the_metrics_table() {
        let (_dir, root) = copy_of(&synthetic_780m());
        std::fs::remove_file(
            root.sys("devices/pci0000:00/0000:00:08.1/0000:c4:00.0/vcn_busy_percent"),
        )
        .unwrap();
        let mut backend = AmdGpuBackend::new(root);
        let devices = backend.enumerate().unwrap();
        let values = sample_values(&mut backend);
        let vcn = ChannelId::new(&devices[0].0.id, "amdgpu.vcn");
        assert_eq!(values[&vcn], Some(12.5));
    }

    #[test]
    fn the_firmware_covers_graphics_and_video() {
        assert_eq!(
            device_wide_classes(&amd780m_root(), "0000:c4:00.0"),
            ["gfx", "video"]
        );
        assert!(device_wide_classes(&amd780m_root(), "0000:00:02.0").is_empty());
    }

    #[test]
    fn intel_gpus_are_left_to_the_intel_backend() {
        let mut backend = AmdGpuBackend::new(x1carbon_root());
        assert!(backend.enumerate().unwrap().is_empty());
    }
}
