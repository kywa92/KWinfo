//! Runs the `kwinfo-cli` binary against the synthetic fixtures: `list --replay` and a
//! `snapshot` round trip, as a user would on the 8700K, and `services --replay` and
//! `list --replay` of the X1 Carbon.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-8700k")
}

fn laptop() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-x1carbon")
}

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kwinfo-cli"))
        .args(args)
        .output()
        .expect("kwinfo-cli runs")
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "kwinfo-cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).unwrap()
}

/// The device header lines of a `list` output.
fn groups(listing: &str) -> Vec<&str> {
    listing
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with(' ') && !l.contains(" channels"))
        .collect()
}

#[test]
fn list_replays_the_fixture() {
    let out = stdout(&cli(&["list", "--replay", fixture().to_str().unwrap()]));
    assert_eq!(
        groups(&out),
        [
            "CPU [#0]: Intel Core i7-8700K",
            "ASUS PRIME Z370-A (Nuvoton NCT6793D)",
            "Memory",
            "GPU [#0]: Intel UHD Graphics 630",
            "Drive: Samsung SSD 970 EVO Plus 1TB",
            "Drive: Samsung SSD 860 EVO 500GB",
            "Network: enp0s31f6",
            "Battery: SMP 5B10W13930",
            "ACPI Thermal Zone",
        ]
    );
    assert!(out.contains("9 devices, 137 channels"), "{out}");
    assert!(out.contains("CPU Package"), "{out}");

    let fahrenheit = stdout(&cli(&[
        "list",
        "--replay",
        fixture().to_str().unwrap(),
        "--fahrenheit",
        "--ids",
    ]));
    assert!(
        fahrenheit.contains("100.4 °F"),
        "38 °C package: {fahrenheit}"
    );
    assert!(
        fahrenheit.contains("[hwmon:nct6793:nct6775.656]"),
        "{fahrenheit}"
    );
    assert!(fahrenheit.contains("coretemp.temp1_input"), "{fahrenheit}");
}

#[test]
fn list_shows_the_laptops_temperatures_and_gpu_memory() {
    let out = stdout(&cli(&["list", "--replay", laptop().to_str().unwrap()]));
    assert_eq!(
        groups(&out),
        [
            "CPU [#0]: Intel Core i7-1365U",
            "Lenovo ThinkPad X1 Carbon Gen 11 (ThinkPad EC)",
            "Memory",
            "GPU [#0]: Intel Iris Xe Graphics",
            "ACPI Thermal Zone",
            "Intel Wi-Fi",
            "Thermal Zones",
        ]
    );
    let gpu_memory = out
        .lines()
        .find(|l| l.trim_start().starts_with("GPU Memory Used"))
        .unwrap_or_else(|| panic!("no GPU Memory Used row: {out}"));
    assert!(gpu_memory.contains("626.0 MB"), "{gpu_memory}");
}

#[test]
fn services_lists_the_laptops_units_by_memory() {
    let out = stdout(&cli(&[
        "services",
        "--replay",
        laptop().to_str().unwrap(),
        "--sort",
        "memory",
        "--keys",
    ]));
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("Service "), "{out}");
    assert!(lines[0].ends_with("GPU Memory  Key"), "{out}");
    assert!(lines[1].starts_with("Firefox Web Browser (sam) "), "{out}");
    assert!(lines[1].ends_with("app:1000:firefox_firefox"), "{out}");
    assert!(
        out.contains("18 services · CPU 0.0 % · Memory "),
        "the totals: {out}"
    );
    assert!(out.contains(" · GPU memory 626.0 MB"), "{out}");
    assert!(
        !out.contains("only your processes"),
        "a captured tree is readable: {out}"
    );

    // The desktop fixture has no cgroup tree; the command says so.
    let out = stdout(&cli(&["services", "--replay", fixture().to_str().unwrap()]));
    assert!(out.contains("no cgroup v2 hierarchy"), "{out}");
    assert!(out.contains("No services found."), "{out}");
}

#[test]
fn snapshot_round_trips_and_refuses_to_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("snap");
    let report = stdout(&cli(&[
        "snapshot",
        "--root",
        fixture().to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ]));
    assert!(report.contains("Scrubbed"), "{report}");
    assert!(out.join("kwinfo-snapshot.txt").is_file());

    let original = stdout(&cli(&["list", "--replay", fixture().to_str().unwrap()]));
    let replayed = stdout(&cli(&["list", "--replay", out.to_str().unwrap()]));
    assert_eq!(groups(&replayed), groups(&original));

    let again = cli(&[
        "snapshot",
        "--root",
        fixture().to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ]);
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("not empty"));
}

#[test]
fn record_writes_a_replayable_recording() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("recording");
    let report = stdout(&cli(&[
        "record",
        "--root",
        fixture().to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--duration",
        "1s",
        "--interval",
        "250",
    ]));
    // Frame 0 and one frame per 250 ms.
    assert!(report.contains("Recorded 5 frames"), "{report}");
    let recording = std::fs::read_to_string(out.join("kwinfo-recording.txt")).unwrap();
    assert!(recording.starts_with("kwinfo-recording 1\ninterval-us 250000\n"));
    assert!(recording.contains("\nframe 4 "), "{recording}");

    let replayed = stdout(&cli(&["list", "--replay", out.to_str().unwrap()]));
    assert!(replayed.contains("9 devices, 137 channels"), "{replayed}");

    let bad = cli(&["record", "--out", "x", "--interval", "5"]);
    assert!(!bad.status.success(), "intervals below 50 ms are refused");
}
