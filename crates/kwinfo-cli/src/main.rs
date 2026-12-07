//! `kwinfo-cli`: inspect what KWinfo's backends see, without the GUI, and capture
//! sensor snapshots for fixtures and bug reports.

mod args;

use std::io::IsTerminal as _;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use args::{Args, Command, ServiceSort};
use clap::Parser as _;
use kwinfo_core::recording::{RECORDING, Recorder};
use kwinfo_core::services::{GpuClientSource, GpuScope, ServiceTable, SortKey};
use kwinfo_core::snapshot::{self, MANIFEST};
use kwinfo_core::{
    BackendChoice, BackendSet, Sampler, SamplerConfig, Snapshot, SysRoot, TemperatureUnit, Unit,
    format_value,
};
use kwinfo_diag::report::{Inventory, ReportOptions};
use kwinfo_ipc::client::{self, ClientOptions, HelperState, SessionCommand};

/// Time between the two readings `list` takes: rates and usage need two.
const LIST_INTERVAL: Duration = Duration::from_millis(500);

fn main() -> anyhow::Result<()> {
    // Stderr plus a per-run log file; see the kwinfo-diag crate. Kept alive until exit.
    let _diag = kwinfo_diag::init(
        kwinfo_diag::DiagConfig::new("kwinfo-cli", env!("CARGO_PKG_VERSION"))
            .stderr_default("warn"),
    );

    let args = Args::parse();
    match args.command {
        Command::List {
            mock,
            replay,
            backend,
            fahrenheit,
            ids,
        } => {
            let choice = match replay {
                Some(dir) => BackendChoice::Replay(dir),
                None if mock || backend.as_deref() == Some("mock") => BackendChoice::Mock,
                None => BackendChoice::Auto,
            };
            let temperature = if fahrenheit {
                TemperatureUnit::Fahrenheit
            } else {
                TemperatureUnit::Celsius
            };
            list(choice, temperature, ids)
        }
        Command::Services {
            mock,
            replay,
            sort,
            keys,
        } => {
            let choice = match replay {
                Some(dir) => BackendChoice::Replay(dir),
                None if mock => BackendChoice::Mock,
                None => BackendChoice::Auto,
            };
            services(choice, sort, keys)
        }
        Command::Helper {
            session,
            fahrenheit,
        } => {
            let temperature = if fahrenheit {
                TemperatureUnit::Fahrenheit
            } else {
                TemperatureUnit::Celsius
            };
            helper(session, temperature)
        }
        Command::Report {
            out,
            mock,
            replay,
            no_inventory,
        } => {
            let inventory = if no_inventory {
                Inventory::None
            } else {
                Inventory::Collect(match replay {
                    Some(dir) => BackendChoice::Replay(dir),
                    None if mock => BackendChoice::Mock,
                    None => BackendChoice::Auto,
                })
            };
            let path = kwinfo_diag::report::write(ReportOptions {
                out,
                inventory,
                ..ReportOptions::default()
            })?;
            println!("Diagnostic report written to {}", path.display());
            println!(
                "Attach it when reporting a problem: it holds the machine summary, the \
                 configuration, the sensor inventory and the newest log files."
            );
            Ok(())
        }
        Command::Snapshot { out, root } => take_snapshot(&root, &out),
        Command::Record {
            out,
            duration,
            interval,
            root,
        } => record(&root, &out, duration, Duration::from_millis(interval)),
    }
}

/// Runs the backends through the real sampler for two ticks, so that devices several
/// backends contribute to are merged and ordered exactly as in the GUI.
fn sample_twice(choice: BackendChoice) -> anyhow::Result<std::sync::Arc<Snapshot>> {
    let live = matches!(choice, BackendChoice::Auto) && cfg!(target_os = "linux");
    let mut set = BackendSet::build(choice.clone());
    for note in &set.notes {
        eprintln!("note: {note}");
    }
    let mut privileged: Option<Box<dyn GpuClientSource>> = None;
    if live {
        // The system service's rows too, when it is installed; never a password prompt.
        let (backend, handle) = client::start(ClientOptions {
            service: true,
            session: None,
        });
        let state = handle.wait_settled(Duration::from_secs(3));
        if !state.is_running() {
            eprintln!("note: {}", state.describe());
        }
        privileged = Some(Box::new(handle.gpu_clients()));
        set.backends.push(Box::new(backend));
    }
    // After the helper, as in the GUI: GPU Memory Used, from every process's GPU
    // clients, when they can be read.
    let (services, _) = kwinfo_core::services::backend_for(&choice, privileged);
    set.backends.push(Box::new(services));
    sample_backends(set.backends)
}

/// Two ticks of `backends` through the real sampler.
fn sample_backends(
    backends: Vec<Box<dyn kwinfo_core::Backend>>,
) -> anyhow::Result<std::sync::Arc<Snapshot>> {
    let sampler = Sampler::start(
        backends,
        SamplerConfig {
            interval: LIST_INTERVAL,
            history_capacity: 1,
        },
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snapshot = sampler.snapshot();
        if snapshot.tick >= 2 {
            return Ok(snapshot);
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "timed out waiting for sensor readings"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

struct Line {
    sensor: String,
    value: String,
    kind: &'static str,
    id: String,
}

fn list(choice: BackendChoice, temperature: TemperatureUnit, ids: bool) -> anyhow::Result<()> {
    let snapshot = sample_twice(choice)?;
    print_snapshot(&snapshot, temperature, ids);
    Ok(())
}

/// `kwinfo-cli services`: every service over two polls (CPU and GPU load need two
/// readings), sorted, with what they use together.
fn services(choice: BackendChoice, sort: ServiceSort, keys: bool) -> anyhow::Result<()> {
    let mut backends: Vec<Box<dyn kwinfo_core::Backend>> = Vec::new();
    let mut privileged: Option<Box<dyn GpuClientSource>> = None;
    let mut helper = None;
    if matches!(choice, BackendChoice::Auto) {
        if cfg!(target_os = "linux") {
            // Every user's GPU use through the system service, when it is installed;
            // never a password prompt.
            let (backend, handle) = client::start(ClientOptions {
                service: true,
                session: None,
            });
            helper = Some(handle.wait_settled(Duration::from_secs(3)));
            privileged = Some(Box::new(handle.gpu_clients()));
            backends.push(Box::new(backend));
        } else {
            eprintln!("note: Services exist only on Linux; showing the mock services.");
        }
    }
    let (backend, handle) = kwinfo_core::services::backend_for(&choice, privileged);
    handle.set_view_open(true);
    backends.push(Box::new(backend));
    sample_backends(backends)?;
    let table = handle.table();
    print_services(&table, sort, keys);
    if table.gpu_scope == GpuScope::OwnProcesses {
        println!(
            "GPU columns cover only your processes. The privileged helper reads every \
             service's; see `kwinfo-cli helper`."
        );
        match &helper {
            Some(HelperState::Running { capabilities, .. }) => {
                for note in &capabilities.notes {
                    println!("Helper note: {note}");
                }
            }
            Some(state) => println!("Helper: {}", state.describe()),
            None => {}
        }
    }
    Ok(())
}

fn print_services(table: &ServiceTable, sort: ServiceSort, keys: bool) {
    for note in &table.notes {
        println!("Note: {note}");
    }
    if table.rows.is_empty() {
        println!("No services found.");
        return;
    }
    let key = match sort {
        ServiceSort::Cpu => SortKey::Cpu,
        ServiceSort::Memory => SortKey::Memory,
        ServiceSort::Gpu => SortKey::Gpu,
        ServiceSort::GpuMemory => SortKey::GpuMemory,
        ServiceSort::Name => SortKey::Name,
        ServiceSort::Type => SortKey::Type,
    };
    let mut rows: Vec<_> = table.rows.iter().collect();
    kwinfo_core::services::sort_rows(&mut rows, key, key.numeric());
    let gpu = table.gpu_scope != GpuScope::Unavailable;
    let fmt = |value: Option<f64>, unit| format_value(value, unit, 1, TemperatureUnit::Celsius);
    let mut lines: Vec<Vec<String>> = vec![
        [
            "Service",
            "Type",
            "CPU",
            "Memory",
            "GPU",
            "GPU Memory",
            "Key",
        ]
        .map(str::to_string)
        .to_vec(),
    ];
    for row in rows {
        lines.push(vec![
            row.display_name(),
            row.kind.label().to_string(),
            fmt(row.cpu, Unit::Percent),
            fmt(row.memory, Unit::Bytes),
            fmt(row.gpu, Unit::Percent),
            fmt(row.gpu_memory, Unit::Bytes),
            row.key.to_string(),
        ]);
    }
    // Columns 4 and 5 are the GPU's; the key comes last when asked for.
    let shown: Vec<usize> = (0..7)
        .filter(|&c| (gpu || !(4..=5).contains(&c)) && (keys || c != 6))
        .collect();
    let widths: Vec<usize> = (0..7)
        .map(|c| {
            lines
                .iter()
                .map(|l| l[c].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for line in &lines {
        let cells: Vec<String> = shown
            .iter()
            .map(|&c| match c {
                // Names and the key on the left, figures on the right.
                0 | 1 | 6 => format!("{:<width$}", line[c], width = widths[c]),
                _ => format!("{:>width$}", line[c], width = widths[c]),
            })
            .collect();
        println!("{}", cells.join("  ").trim_end());
    }
    println!();
    let (cpu, memory, gpu_memory) = table.totals();
    let mut totals = format!(
        "{} services · CPU {} · Memory {}",
        table.rows.len(),
        fmt(cpu, Unit::Percent),
        fmt(memory, Unit::Bytes)
    );
    if gpu {
        totals.push_str(&format!(" · GPU memory {}", fmt(gpu_memory, Unit::Bytes)));
    }
    println!("{totals}");
}

/// `kwinfo-cli helper`: the helper's state, its notes and its readings.
fn helper(session: bool, temperature: TemperatureUnit) -> anyhow::Result<()> {
    let session = if session {
        let helper = client::find_helper()
            .ok_or_else(|| anyhow::anyhow!("kwinfo-helper was not found next to kwinfo-cli"))?;
        Some(SessionCommand::pkexec(&client::runnable_by_root(&helper)?))
    } else {
        None
    };
    let (backend, handle) = client::start(ClientOptions {
        service: session.is_none(),
        session,
    });
    // Long enough for someone to type a password.
    let state = handle.wait_settled(Duration::from_secs(300));
    println!("{}", state.describe());
    let HelperState::Running { capabilities, .. } = &state else {
        anyhow::bail!("the helper is not running");
    };
    for note in &capabilities.notes {
        println!("Note: {note}");
    }
    println!();
    let snapshot = sample_backends(vec![Box::new(backend)])?;
    print_snapshot(&snapshot, temperature, true);
    Ok(())
}

fn print_snapshot(snapshot: &Snapshot, temperature: TemperatureUnit, ids: bool) {
    if snapshot.devices.is_empty() {
        println!("No devices found.");
        return;
    }

    let groups: Vec<(String, Vec<Line>)> = snapshot
        .devices
        .iter()
        .map(|device| {
            let mut header = device.device.label.clone();
            if ids {
                header = format!("{header}  [{}]", device.device.id);
            }
            let lines = device
                .channels
                .iter()
                .map(|entry| {
                    let c = &entry.channel;
                    Line {
                        sensor: c.label.clone(),
                        value: format_value(entry.stats.current(), c.unit, c.decimals, temperature),
                        kind: c.kind.label(),
                        id: c.id.key().to_string(),
                    }
                })
                .collect();
            (header, lines)
        })
        .collect();

    let lines = || groups.iter().flat_map(|(_, lines)| lines.iter());
    let sensor_width = lines()
        .map(|l| l.sensor.chars().count())
        .max()
        .unwrap_or(0)
        .max(6);
    let value_width = lines()
        .map(|l| l.value.chars().count())
        .max()
        .unwrap_or(0)
        .max(7);
    let kind_width = lines().map(|l| l.kind.len()).max().unwrap_or(0);
    for (device, lines) in &groups {
        println!("{device}");
        for line in lines {
            if ids {
                println!(
                    "  {:<sensor_width$}  {:>value_width$}  {:<kind_width$}  {}",
                    line.sensor, line.value, line.kind, line.id
                );
            } else {
                println!(
                    "  {:<sensor_width$}  {:>value_width$}  {}",
                    line.sensor, line.value, line.kind
                );
            }
        }
        println!();
    }
    println!(
        "{} devices, {} channels",
        groups.len(),
        snapshot.channel_count()
    );
}

fn take_snapshot(root: &Path, out: &Path) -> anyhow::Result<()> {
    let source = SysRoot::new(root);
    let report = snapshot::capture(&source, out)?;
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    println!(
        "Wrote {} files and {} symlinks to {}.",
        report.files,
        report.links,
        out.display()
    );
    println!(
        "Scrubbed {} files holding serial numbers, WWNs or MAC addresses.",
        report.scrubbed.len()
    );
    if !report.unreadable.is_empty() {
        println!(
            "{} files could not be read and were left out.",
            report.unreadable.len()
        );
    }
    println!("Details: {}", out.join(MANIFEST).display());
    println!("Check it: kwinfo-cli list --replay {}", out.display());
    Ok(())
}

fn record(root: &Path, out: &Path, duration: Duration, interval: Duration) -> anyhow::Result<()> {
    let frames = usize::try_from(duration.as_millis() / interval.as_millis().max(1))
        .unwrap_or(usize::MAX)
        .max(1);
    let mut recorder = Recorder::start(&SysRoot::new(root), out, interval)?;
    eprintln!(
        "Recording {frames} more frames, one every {} ms; Ctrl-C stops early and keeps what \
         was recorded.",
        interval.as_millis()
    );
    let started = recorder.started();
    let progress = std::io::stderr().is_terminal();
    for frame in 1..=frames {
        let due = started + interval * u32::try_from(frame).unwrap_or(u32::MAX);
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            thread::sleep(wait);
        }
        recorder.capture_frame(started.elapsed())?;
        if progress {
            eprint!("\r  frame {frame}/{frames}");
        }
    }
    if progress {
        eprintln!();
    }
    let report = recorder.finish()?;
    for warning in &report.snapshot.warnings {
        eprintln!("warning: {warning}");
    }
    println!(
        "Recorded {} frames of {} values ({} changes, {} KiB) to {}.",
        report.frames,
        report.tracked,
        report.changes,
        report.bytes.div_ceil(1024),
        out.join(RECORDING).display()
    );
    println!(
        "The snapshot under it has {} files; {} were scrubbed. Details: {}",
        report.snapshot.files,
        report.snapshot.scrubbed.len(),
        out.join(MANIFEST).display()
    );
    println!("Replay it: kwinfo --replay {}", out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::parse_duration;

    #[test]
    fn durations_take_seconds_minutes_and_milliseconds() {
        assert_eq!(parse_duration("90"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("120s"), Ok(Duration::from_secs(120)));
        assert_eq!(parse_duration("2m"), Ok(Duration::from_secs(120)));
        assert_eq!(parse_duration("500ms"), Ok(Duration::from_millis(500)));
        assert!(parse_duration("2h").is_err());
        assert!(parse_duration("soon").is_err());
    }
}
