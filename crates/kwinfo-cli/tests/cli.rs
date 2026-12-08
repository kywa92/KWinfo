//! Runs the `kwinfo-cli` binary against the synthetic fixtures: `list --replay` and a
//! `snapshot` round trip, as a user would on the 8700K, `services --replay` and
//! `list --replay` of the X1 Carbon, and `video` of the mock and the Radeon 780M laptop.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-8700k")
}

fn laptop() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-x1carbon")
}

fn amd_laptop() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-780m")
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
            "Video Apps",
            "ACPI Thermal Zone",
            "Intel Wi-Fi",
            "Thermal Zones",
        ]
    );
    // The capture has processes, so their video work is looked for: there is none.
    let hardware = out
        .lines()
        .find(|l| l.trim_start().starts_with("Hardware Video Processes"))
        .unwrap_or_else(|| panic!("no Hardware Video Processes row: {out}"));
    assert!(hardware.contains(" 0 "), "{hardware}");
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
fn video_shows_the_engines_the_work_and_the_ended_sessions() {
    let out = stdout(&cli(&["video", "--mock", "--duration", "0s"]));
    assert!(out.starts_with("GPU [#0]: Mock Graphics 630\n"), "{out}");
    assert!(out.contains("\n  GPU Video Engine Load "), "{out}");
    assert!(!out.contains("GPU Temperature"), "only engines: {out}");
    let line = |start: &str| {
        out.lines()
            .find(|l| l.trim_start().starts_with(start))
            .unwrap_or_else(|| panic!("no {start} line: {out}"))
    };
    let jellyfin = line("ffmpeg (jellyfin)");
    for part in [
        " 2841 ",
        " jellyfin ",
        " Transcode ",
        " Quick Sync ",
        " H.264 → HEVC ",
        " Video ",
    ] {
        assert!(jellyfin.contains(part), "{part}: {jellyfin}");
    }
    let handbrake = line("HandBrakeCLI (Terminal)");
    assert!(handbrake.contains(" Software "), "{handbrake}");
    assert!(handbrake.contains(" → HEVC "), "{handbrake}");
    assert!(line("obs (OBS Studio)").contains(" idle "));
    assert!(line("Media decoder").contains(" Decode* "), "a guess");
    assert!(out.contains("2 on a GPU · 2 on the CPU, using "), "{out}");
    assert!(line("Ended  ").ends_with("CPU peak"), "the header: {out}");
    assert!(line("55 min ago").contains("totem (Videos)"), "{out}");

    // The Radeon 780M laptop: its engines, and no work, since a capture's counters
    // stand still.
    let out = stdout(&cli(&[
        "video",
        "--replay",
        amd_laptop().to_str().unwrap(),
        "--duration",
        "0s",
    ]));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "GPU [#0]: AMD Radeon 780M Graphics", "{out}");
    let engines: Vec<&str> = lines[2..7]
        .iter()
        .map(|l| l.split("  ").find(|s| !s.is_empty()).unwrap())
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
    assert!(lines[4].contains("18.0 %"), "{out}");
    assert!(
        out.contains("No process is decoding, encoding or transcoding video."),
        "{out}"
    );
}

#[test]
fn video_json_has_everything_the_tables_show() {
    let out = stdout(&cli(&["video", "--mock", "--duration", "0s", "--json"]));
    let value: serde_json::Value = serde_json::from_str(&out).expect("JSON");
    let gpu = &value["gpus"][0];
    assert_eq!(gpu["name"], "GPU [#0]: Mock Graphics 630");
    let keys: Vec<&str> = gpu["engines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "gt0.act_freq",
            "pmu.render",
            "pmu.video",
            "pmu.video_enhance"
        ]
    );
    assert_eq!(gpu["engines"][2]["unit"], "%");
    assert!(gpu["engines"][2]["peak"].as_f64().unwrap() > 0.0);

    let processes = value["processes"].as_array().unwrap();
    assert_eq!(processes.len(), 5);
    let jellyfin = processes.iter().find(|p| p["pid"] == 2841).unwrap();
    assert_eq!(jellyfin["method"], "Quick Sync");
    assert_eq!(jellyfin["operation"], "Transcode");
    assert_eq!(jellyfin["service"], "system:jellyfin.service");
    assert_eq!(jellyfin["engines"][0]["engine"], "Video");
    assert!(jellyfin["video_load"].as_f64().unwrap() > 0.0);
    assert!(jellyfin["command"].as_str().unwrap().contains("hevc_qsv"));
    assert_eq!(processes[4]["process"], "obs", "idle last");
    assert_eq!(processes[4]["idle"], true);

    assert_eq!(value["ended_sessions"].as_array().unwrap().len(), 3);
    assert_eq!(value["ended_sessions"][0]["duration_seconds"], 47 * 60);
    assert_eq!(value["totals"]["hardware_processes"], 2);
    assert_eq!(value["totals"]["software_processes"], 2);
    assert_eq!(value["gpu_scope"], "all");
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
