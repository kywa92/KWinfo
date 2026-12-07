//! The `thermal` backend: the kernel's thermal zones that no hwmon chip already shows.
//!
//! `/sys/class/thermal/thermal_zoneN` has a zone for the CPU package (`x86_pkg_temp`),
//! for each ACPI thermal zone and, on laptops, for the platform's own sensors: Intel DPTF
//! participants such as the skin, the charger or the memory, which the firmware names
//! `SEN1`, `TSKN`, `TCHG`, ... Zones that register a hwmon device (`acpitz`, `pch_*`,
//! `iwlwifi_*`) already appear through the `hwmon` backend, and `coretemp` already shows
//! the package, so this backend shows the rest, in one "Thermal Zones" group. Intel's
//! virtual `INT3400 Thermal` zone is left out.
//!
//! Channel keys come from the zone type (`zone.SEN1`), not from the zone number, which
//! can change between boots; a second zone of the same type gets `zone.SEN1.2`. The
//! `critical` and `hot` trip points become the channel's limits. `passive` trip points
//! are where the firmware starts to throttle, a policy rather than a limit, and are not
//! used.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::backend::Backend;
use crate::model::{Category, Channel, ChannelId, Device, Kind, Limits, Sample};
use crate::sysroot::{SysRoot, list_dir, natural_cmp, read_i64, read_string};

use super::util::key_part;

/// Zone types never shown: the package temperature `coretemp` has, and a zone that
/// measures nothing.
const SKIPPED: [&str; 2] = ["x86_pkg_temp", "INT3400 Thermal"];

/// What the DPTF participants that firmware commonly declares measure.
const KNOWN: [(&str, &str); 14] = [
    ("TSKN", "Skin"),
    ("TAMB", "Ambient"),
    ("TCHG", "Charger"),
    ("TMEM", "Memory"),
    ("TVRM", "Voltage Regulator"),
    ("TPCH", "PCH"),
    ("TSSD", "SSD"),
    ("TBAT", "Battery"),
    ("TINL", "Inlet"),
    ("TFN1", "Fan"),
    ("TCPU", "CPU"),
    ("TCPU_PCI", "CPU"),
    ("B0D4", "CPU"),
    ("acpitz", "ACPI Thermal Zone"),
];

/// "Skin (TSKN)", "Platform Sensor 1 (SEN1)", or the zone type as it is.
fn zone_label(zone_type: &str) -> String {
    if let Some((_, what)) = KNOWN.iter().find(|(t, _)| *t == zone_type) {
        return format!("{what} ({zone_type})");
    }
    match zone_type.strip_prefix("SEN") {
        Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
            format!("Platform Sensor {n} ({zone_type})")
        }
        _ => zone_type.to_string(),
    }
}

/// The `critical` trip point as the critical level, `hot` as the warning level.
fn trip_limits(zone: &Path) -> Limits {
    let mut limits = Limits::default();
    for name in list_dir(zone) {
        let Some(n) = name
            .strip_prefix("trip_point_")
            .and_then(|rest| rest.strip_suffix("_type"))
        else {
            continue;
        };
        let Some(temp) = read_i64(&zone.join(format!("trip_point_{n}_temp")))
            .map(|v| v as f64 / 1000.0)
            .filter(|&t| t > 0.0 && t < 200.0)
        else {
            continue;
        };
        match read_string(&zone.join(&name)).as_deref() {
            Some("critical") if limits.crit.is_none() => limits.crit = Some(temp),
            Some("hot") if limits.max.is_none() => limits.max = Some(temp),
            _ => {}
        }
    }
    limits
}

/// See the module documentation.
pub struct ThermalBackend {
    root: SysRoot,
    readers: Vec<(ChannelId, PathBuf)>,
    /// Per reader: disabled by the user, not read. Empty means read everything.
    skip: Vec<bool>,
}

impl ThermalBackend {
    pub fn new(root: SysRoot) -> Self {
        Self {
            root,
            readers: Vec::new(),
            skip: Vec::new(),
        }
    }
}

impl Backend for ThermalBackend {
    fn name(&self) -> &'static str {
        "thermal"
    }

    fn enumerate(&mut self) -> anyhow::Result<Vec<(Device, Vec<Channel>)>> {
        self.readers.clear();
        self.skip.clear();
        let class = self.root.sys("class/thermal");
        let mut zones: Vec<(String, PathBuf)> = list_dir(&class)
            .into_iter()
            .filter(|name| {
                name.strip_prefix("thermal_zone")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
            .filter_map(|name| {
                let dir = self.root.resolve(&class.join(&name))?;
                Some((name, dir))
            })
            .collect();
        zones.sort_by(|a, b| natural_cmp(&a.0, &b.0));

        // The thermal core registers one hwmon device per zone type, under the first zone
        // of that type; the `hwmon` backend shows every zone of such a type.
        let covered: HashSet<String> = zones
            .iter()
            .filter(|(_, dir)| list_dir(dir).iter().any(|e| e.starts_with("hwmon")))
            .filter_map(|(_, dir)| read_string(&dir.join("type")))
            .collect();

        let device = Device::new("thermal", "Thermal Zones", Category::Other);
        let mut seen: HashMap<String, u32> = HashMap::new();
        let mut channels = Vec::new();
        for (_, dir) in zones {
            let Some(zone_type) = read_string(&dir.join("type")) else {
                continue;
            };
            if SKIPPED.contains(&zone_type.as_str()) || covered.contains(&zone_type) {
                continue;
            }
            // A zone the firmware switched off fails to read and would only be an
            // empty row.
            let path = dir.join("temp");
            if read_i64(&path).is_none() {
                continue;
            }
            let n = seen.entry(zone_type.clone()).or_default();
            *n += 1;
            let (key, label) = if *n == 1 {
                (
                    format!("zone.{}", key_part(&zone_type)),
                    zone_label(&zone_type),
                )
            } else {
                (
                    format!("zone.{}.{n}", key_part(&zone_type)),
                    format!("{} #{n}", zone_label(&zone_type)),
                )
            };
            let channel = Channel::new(&device.id, &key, label, Kind::Temperature)
                .with_limits(trip_limits(&dir));
            self.readers.push((channel.id.clone(), path));
            channels.push(channel);
        }
        if channels.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![(device, channels)])
    }

    fn sample(&mut self, out: &mut Vec<Sample>) -> anyhow::Result<()> {
        for (i, (channel, path)) in self.readers.iter().enumerate() {
            if self.skip.get(i).copied().unwrap_or(false) {
                continue;
            }
            let celsius = read_i64(path).map(|v| v as f64 / 1000.0);
            out.push(Sample::new(channel.clone(), celsius));
        }
        Ok(())
    }

    fn set_disabled(&mut self, disabled: &HashSet<ChannelId>) {
        self.skip = self
            .readers
            .iter()
            .map(|(channel, _)| disabled.contains(channel))
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::test_support::*;
    use crate::model::Unit;

    #[test]
    fn shows_platform_zones_that_hwmon_misses() {
        let mut backend = ThermalBackend::new(x1carbon_root());
        let (devices, samples) = enumerate_and_sample(&mut backend);
        let (device, channels) = device(&devices, "thermal");
        assert_eq!(device.label, "Thermal Zones");
        assert_eq!(device.category, Category::Other);
        // acpitz and iwlwifi_1 have hwmon devices, x86_pkg_temp is coretemp's package,
        // INT3400 measures nothing and SEN3 is switched off.
        assert_eq!(
            keys_and_labels(channels),
            [
                ("zone.SEN1", "Platform Sensor 1 (SEN1)"),
                ("zone.SEN2", "Platform Sensor 2 (SEN2)"),
                ("zone.TCPU", "CPU (TCPU)"),
                ("zone.TSKN", "Skin (TSKN)"),
                ("zone.TSKN.2", "Skin (TSKN) #2"),
            ]
        );
        assert!(channels.iter().all(|c| c.unit == Unit::Celsius));
        let tcpu = channel(channels, "zone.TCPU");
        assert_eq!(tcpu.limits.crit, Some(105.0));
        // The passive trip point is a throttling target, not a limit.
        assert_eq!(tcpu.limits.max, None);
        let values = sample_map(&samples);
        let get = |key: &str| values[&ChannelId::new(&device.id, key)];
        assert_close(get("zone.SEN1"), 41.05);
        assert_close(get("zone.TSKN"), 36.5);
        assert_close(get("zone.TSKN.2"), 33.0);
    }

    #[test]
    fn no_group_without_zones() {
        let mut backend = ThermalBackend::new(fixture_root());
        assert!(backend.enumerate().unwrap().is_empty());
    }

    #[test]
    fn disabled_zones_are_not_read() {
        let mut backend = ThermalBackend::new(x1carbon_root());
        backend.enumerate().unwrap();
        let skin = ChannelId::from_raw("thermal/zone.TSKN");
        backend.set_disabled(&HashSet::from([skin.clone()]));
        let mut samples = Vec::new();
        backend.sample(&mut samples).unwrap();
        assert!(samples.iter().all(|s| s.channel != skin));
        assert_eq!(samples.len(), 4);
    }

    #[test]
    fn labels() {
        assert_eq!(zone_label("TCHG"), "Charger (TCHG)");
        assert_eq!(zone_label("SEN12"), "Platform Sensor 12 (SEN12)");
        assert_eq!(zone_label("SENX"), "SENX");
        assert_eq!(zone_label("pch_skylake"), "pch_skylake");
    }
}
