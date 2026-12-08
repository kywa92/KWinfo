# KWinfo

A Linux hardware monitor in the spirit of HWiNFO64's *Sensor Status* window and its
floating sensor graphs. Written in Rust with [egui](https://github.com/emilk/egui), shipped
as a `.deb` and an AppImage, with dark and light themes.

![The Sensor Status window with three live graphs, dark theme](docs/screenshots/sensor-status-dark.png)

**Status:** version 0.1.0 is being prepared (milestone M6). The unprivileged Linux
backends (`hwmon`, `cpu`, `intel_gpu`, `block`, `memory`, `network`, `power_supply`, plus
lm-sensors labels) read real hardware on Linux; the Sensor Status window is complete (a
tree-table with sub-groups, per-kind icons, context menus, a quick filter, a toolbar and a
settings dialog, with every setting remembered between runs); every sensor has a live
graph, in its own window or in a panel of the main window; the privileged helper adds the
root-only sensors (RAPL power, core VIDs and package C-states from MSRs, S.M.A.R.T., GPU
engine load); and sensors can be logged to CSV, watched with alerts, and shown in the
system tray. KWinfo ships as a `.deb`, an AppImage and a `kwinfo-cli` tarball. Milestone
M7 adds a Services view (CPU, memory, GPU load and GPU memory per systemd service and
desktop app) and laptop temperatures (firmware thermal zones, the ThinkPad EC), aimed at a
ThinkPad X1 Carbon on Ubuntu 24.04 and an Intel server on Debian 13. Milestone M8 adds a
Video view: which apps decode, encode or transcode video, in software or with Quick Sync,
VA-API and the like, on which GPU engines and at what load, with graphs, statistics and
CSV logs, for Intel integrated graphics and AMD's Radeon 780M and its kin. See
[PLAN.md](PLAN.md) for the full design and the milestone list.

## Installing

Download a package from the [releases](https://github.com/kywa92/KWinfo/releases): the
`.deb` for Ubuntu 22.04+ and Debian 12+, the AppImage for other distributions with glibc
2.35 or later, or the `kwinfo-cli` tarball for machines without a desktop.

```bash
sudo apt install ./kwinfo_0.1.0-1_amd64.deb
```

[docs/install.md](docs/install.md) covers each package, the helper for root-only sensors,
and how to find and load the kernel module for a motherboard's sensor chip with
`sensors-detect` (`nct6775`, `nct6683` on MSI boards, `it87` through DKMS, DIMM and SATA
drive temperatures). The man pages are kwinfo(1), kwinfo-cli(1) and kwinfo-helper(8).

## Building

Requires a stable Rust toolchain (`rustup`), and on Linux the packages
`libsensors-dev clang pkg-config libxkbcommon-dev libgl1-mesa-dev libwayland-dev`.

```bash
cargo run -p kwinfo-app -- --mock
```

```bash
cargo run -p kwinfo-cli -- list --mock
```

`--mock` (or `KWINFO_BACKEND=mock`) selects the synthetic backend, which is also what the
app uses on macOS by default. On Linux both binaries read the real hardware:

```bash
cargo run -p kwinfo-cli -- list --ids
```

The `libsensors` cargo feature (on by default, Linux only) applies the labels, `ignore`
and `compute` statements of `/etc/sensors3.conf` and `/etc/sensors.d/`. Build with
`--no-default-features` to leave it out; nothing else needs `libsensors-dev` or `clang`.

The packages are built by the scripts in `packaging/`, on Ubuntu 22.04 or in GitHub
Actions (the Release workflow, which can be run by hand); see
[packaging/README.md](packaging/README.md), which also describes making a release. The man
pages in `docs/man/` are generated from the command lines:

```bash
cargo xtask man
```

## The Sensor Status window

- Devices are group rows; click one to collapse or expand it. Runs of similar rows
  (Core Clocks, Thread Usage, C-State Residency, Distance to TjMAX, …) are nested in
  sub-groups whose row shows the lowest minimum and highest maximum of its members.
- Right-click a sensor for Show Graph (a double-click does the same), Rename, Hide, Custom colour, Disable monitoring, Reset this sensor and Copy
  value. Right-click a device to collapse it, reset its values, disable monitoring of the
  whole device or copy its values as text; right-click the header to choose columns.
- Hidden sensors are counted in the title, `[N value(s) hidden]`. Settings → General (or
  Hidden sensors) → "Show hidden sensors" lists them greyed out so they can be un-hidden.
- Disabled sensors are not polled at all: the backends skip their files and their
  statistics are cleared until they are enabled again.
- Ctrl+F opens a quick filter over sensor, group and device names; Esc closes it.
- Column widths (drag the header dividers), visible columns, collapsed groups, names,
  colours, the theme, the temperature unit, the polling period and the window size are
  all remembered. Custom colours are stored once; each theme adjusts their lightness so
  they stay readable on its background.

The row and toolbar icons are painted vector shapes rather than Phosphor glyphs:
`egui-phosphor` has no release for egui 0.37 yet.

## Graphs

- Double-click a sensor (or right-click it, Show Graph) for a live graph like HWiNFO's:
  the readings as a filled area under a line on a grid, and beside it the top of the
  range, the current value, Auto Fit, Reset and the bottom of the range. Rows with an
  open graph show a small graph mark.
- Temperatures and loads start on a fixed 0 to 100 range; everything else starts with
  Auto Fit, which follows the readings with some headroom. Typing a value into the top or
  bottom field fixes the range (`1.5 GB`, `250M` and `48.5 °C` all work); Reset clears the
  sensor's graph, minimum, maximum and average. Hover the graph to read any point.
- Right-click a graph to choose how much of it to show (1 minute to 2 hours, within the
  history kept) or to close it. Settings → Graphs sets the history length (10 minutes
  to 2 hours; at most 14,400 readings per sensor).
- Graphs open in their own windows, which come back at their size and place after a
  restart. On Wayland the desktop decides where windows open, so the Automatic setting
  shows the graphs in a panel on the right of the main window instead; the toolbar's
  Graphs menu and Settings → Graphs switch between the two. The same menu tiles the
  graph windows beside the main window and closes them all.

## Logging, alerts and the tray

- **CSV logging.** The toolbar's document button starts and stops a log (a red dot while it
  runs); Settings → Logging sets the folder (default `~/.local/share/kwinfo/logs`), the
  interval, whether every listed sensor or only the ones marked "Log this sensor" are
  logged, a new file every day, and starting with KWinfo. Files have a UTC time and the
  seconds since the file began, then one column per sensor named
  `<device> / <sensor> [<unit>]`, in the sensor's base unit (°C, V, W, bytes); a new file
  starts whenever the logged sensors change. Video work is logged next to it (see
  [Video](#video)).
- **Alerts.** Right-click a sensor → *Set alert…* for an upper and/or lower limit, in the
  unit shown. While the reading is past a limit its Current cell turns orange, the toolbar
  says so and, if asked, a desktop notification appears (Linux). An alert ends once the
  reading is 2 % back inside the limit, so it does not flap. Settings → Alerts lists them.
- **Tray values (Linux).** Right-click a sensor → *Add to tray* puts its value in the
  system tray as a small icon; hover for the full reading, click to show or hide KWinfo.
  While anything is in the tray, closing the window hides it there (on Wayland it is
  minimised). KDE shows tray items as they are; GNOME needs the AppIndicator extension.

## Services

The switch at the top of the window changes to the Services view: every system service,
user service, desktop app, login session and container, with the CPU, memory, GPU load and
GPU memory it uses.

![The Services view, dark theme](docs/screenshots/services-dark.png)

- **CPU** is the share of all CPUs over the last poll, on the scale of Total CPU Usage.
  **Memory** is what `systemctl status` shows. Both come from the cgroup v2 tree under
  `/sys/fs/cgroup` and need no privileges.
- **GPU** is the load of the GPU engine the service uses most (render, video, copy, …);
  hover a row for every engine. **GPU Memory** is the GPU buffers the service holds. Both
  come from the GPU driver's per-client statistics (DRM fdinfo). Intel's `i915` reports
  engine time since Linux 5.19 and memory since 6.8, so Ubuntu 24.04 and Debian 13 have
  both. A buffer that two programs share, such as a window's that the compositor also
  holds, counts for both.
- Every system service runs as another user, and reading other users' processes needs
  the helper. Without it, the GPU columns cover only your own processes, and the line
  above the table says so.
- All windows of one app are one row; another user's rows say whose they are. Click a
  header to sort by it; Ctrl+F filters by name, unit, type or user.
- Right-click a service → *Add to sensors* to make it a group of the sensor table (CPU
  Usage, Memory Used, GPU Load, GPU Memory Used), with graphs, logging, alerts and tray
  values like any sensor. *Show CPU graph* and the other graph items add it first, and a
  double-click opens its CPU graph. Added services are remembered by unit or app id.
- Each GPU gets a **GPU Memory Used** row in the sensor table, the GPU buffers of every
  process, once every process can be read.
- KWinfo reads the cgroup files only while the view is open or a service is added.

From a terminal, `kwinfo-cli services` prints the same table; `--sort memory` sorts it,
and `--keys` adds the keys that `config.toml` uses for added services.

## Video

The Video entry of the switch shows the video work on the machine: every GPU's engines,
and every app decoding, encoding or transcoding video, whether on the GPU or the CPU.

![The Video view, dark theme](docs/screenshots/video-dark.png)

- **Engines.** Each GPU's engine loads and clocks as small graphs of the last two minutes,
  with the current reading, average and peak; click one for its full graph. On Intel
  these come from the GPU's own counters through the helper: render, the video engines
  (each one where there are two), video enhance, copy, and RC6. On AMD's APUs (Radeon
  680M, 780M, 760M, 740M and newer) the firmware reports the graphics and video (VCN)
  load and the video clocks to every user. Without either, the engines are the sum of
  every app's use, once the helper lets KWinfo read every process.
- **Apps.** Each process at work: what it does ("Transcode H.264 to HEVC", "Decode AV1"),
  how (Quick Sync, VA-API, Vulkan Video, VDPAU, NVENC/NVDEC or Software), the GPU engines
  it keeps busy and how busy, its video engine load and CPU share, how long it has been
  at it, and a graph of its last two minutes. Hover a row for its methods per stage, its
  averages and peaks, its service and its command line; right-click to add its service
  to the sensors or to open a graph; Ctrl+F filters by process, app, method or codec.
- **How KWinfo knows.** The GPU driver counts every process's engine time; the command
  line says what ffmpeg (also Jellyfin's, Emby's and Plex's), GStreamer, HandBrake or a
  codec tool was asked to do; the libraries a process loaded say which video API it set
  up. Intel's video engines decode and encode, and the kernel counts both alike, as AMD's
  newer video engines do, so the command line tells them apart. For other apps KWinfo
  goes by what they usually do (players decode, recorders encode) and shows that in
  italics. Reading other users' processes, such as a media server's, needs the helper.
- **Ended sessions** list what stopped while KWinfo ran, with how long it lasted and its
  average and peak video and CPU load.
- **Sensors.** A Video Apps group in the sensor table counts the software and hardware
  video processes and the CPU share of software video work, and an added service gets a
  GPU Video Load row, all with graphs, logging, alerts and tray values.
- **Logs.** While CSV logging runs, `kwinfo-video-<stamp>.csv` gets a row per working
  process at every logged tick (method, codecs, engines, video load, CPU) and
  `kwinfo-video-sessions-<stamp>.csv` a row per ended session (duration, averages, peaks,
  command line), next to the sensor log. The Logging settings show both files.

From a terminal, `kwinfo-cli video` watches for two seconds (`--duration 30s` for longer)
and prints the engines, the processes at work and the ended sessions; `--json` prints the
same as JSON.

## Settings

Settings live in `~/.config/kwinfo/config.toml` (`$XDG_CONFIG_HOME/kwinfo/` if set; on
macOS `~/Library/Application Support/io.github.kywa92.kwinfo/`). KWinfo writes the
file a moment after every change and on quit; it is plain TOML keyed by the stable device
and channel ids that `kwinfo-cli list --ids` prints:

```toml
[general]
temperature_unit = "Celsius"
show_hidden = false

[theme]
mode = "auto"

[polling]
interval_ms = 1000

[channels."cpu:0/clock.core0"]
label = "P-core 0"
color = "#ff8c00"
```

A file that cannot be read is kept as `config.toml.bad` and the defaults apply. For a
throwaway run, point KWinfo at another file; `--interval` and `--theme` override the
saved values for one run without changing them:

```bash
cargo run -p kwinfo-app -- --mock --config /tmp/kwinfo-test.toml --theme light
```

## Snapshots and replay

`kwinfo-cli snapshot` copies the parts of `/sys` and `/proc` the backends read into a
directory, with serial numbers, WWNs and MAC addresses replaced by placeholders:

```bash
cargo run --release -p kwinfo-cli --no-default-features -- snapshot --out my-machine
```

`--replay` runs the real Linux backends against such a tree on any OS, including macOS:

```bash
cargo run -p kwinfo-app -- --replay tests/fixtures/synthetic-8700k
```

```bash
cargo run -p kwinfo-cli -- list --replay tests/fixtures/synthetic-8700k
```

A snapshot is static, so usage and rate rows stay empty or at zero; temperatures,
voltages, fans and clocks show their captured values. `kwinfo-cli record` takes a
snapshot and then records every value that changes, frame by frame:

```bash
cargo run --release -p kwinfo-cli --no-default-features -- record --duration 2m --out my-machine
```

`--replay` plays a recording back one frame per polling tick and starts over at the end.
Rates and usage come out as recorded whatever the polling interval, because the backends
take the recorded time of each frame rather than the wall clock.

## Root-only sensors: the helper

CPU package power, core voltages, package C-states, S.M.A.R.T. data and GPU load need
root. `kwinfo-helper` reads them and nothing else, and never writes to the hardware.
KWinfo uses it as a D-Bus system service (installed by the packages, or from Settings →
Helper → Install helper…, which runs `pkexec kwinfo-helper install`), or, without an
install, started through `pkexec` for one session. The toolbar's Helper button shows its
state. To see what it reads on a machine:

```bash
sudo ./target/release/kwinfo-helper probe
```

See [docs/helper.md](docs/helper.md) for what each source needs, the files an install
writes, security notes and troubleshooting.

## Diagnostics and logs

Every KWinfo binary writes a log file per run (on Linux under `~/.local/state/kwinfo/logs/`)
that starts with a machine summary and records backend activity, user actions and panics.
To collect everything from a test machine in one file to attach to a bug report:

```bash
kwinfo-cli report
```

In the window, Settings → General → "Save diagnostic report…" writes the same report, with
the sensors as the window shows them (renamed, hidden and disabled ones marked). See
[docs/diagnostics.md](docs/diagnostics.md) for the locations, the environment variables
and what the report contains.

## Testing

```bash
cargo test --workspace
```

This includes headless interaction tests of the window (`crates/kwinfo-app/tests/
interaction.rs`): context menus, the rename and colour dialogs, the filter, columns,
collapsing, disabling monitoring, and a restart that must restore everything from
`config.toml`. kittest checks after every step that each control has an accessible name.

The backend tests parse the fixture trees in `tests/fixtures/`; the complete listing of
the synthetic i7-8700K fixture is compared with
`crates/kwinfo-core/tests/expected/synthetic-8700k.txt` (regenerate it with
`UPDATE_EXPECT=1 cargo test -p kwinfo-core --test synthetic_8700k` and review the diff).
The synthetic X1 Carbon fixture adds a laptop's thermal zones, the ThinkPad EC, a cgroup
tree and GPU clients; `crates/kwinfo-core/tests/synthetic_x1carbon.rs` replays it with the
services backend, as the window does. The synthetic Radeon 780M fixture does the same for
an AMD laptop's firmware engine loads, amdgpu sensors and video apps
(`crates/kwinfo-core/tests/synthetic_780m.rs`).

Linux-only code can be type-checked from macOS once the target is installed
(`rustup target add x86_64-unknown-linux-gnu`):

```bash
cargo check --workspace --target x86_64-unknown-linux-gnu --no-default-features
```

Two GPU-backed test suites are ignored by default because CI runners have no GPU:

```bash
cargo test -p kwinfo-app --test snapshots -- --ignored
```

compares the Sensor Status table (default, customised with hidden, renamed, recoloured and
disabled rows, and with a context menu open, each in both themes) and the Services view
(with an added service, and with its menu open) against the committed pictures in
`crates/kwinfo-app/tests/snapshots/` (set `UPDATE_SNAPSHOTS=true` to accept changes), and

```bash
cargo test -p kwinfo-app --test preview -- --ignored
```

renders the whole window into `target/preview/*.png` for a quick look: both themes, the
settings tabs, the context menu, the filter, the dialogs, the Services and Video views
and the replayed 8700K, X1 Carbon and Radeon 780M fixtures. Its `screenshots` test also
writes the pictures in `docs/screenshots/` (it takes two minutes, to fill the graphs).

## Layout

| Path | Contents |
|---|---|
| `crates/kwinfo-core` | sensor model, backends, sampler, statistics, history, settings |
| `crates/kwinfo-ipc` | the helper protocol and the client the app and CLI use |
| `crates/kwinfo-helper` | the privileged helper: providers, stdio and D-Bus service, installer |
| `crates/kwinfo-app` | the eframe GUI, binary `kwinfo` |
| `crates/kwinfo-cli` | the command line tool, binary `kwinfo-cli` |
| `crates/kwinfo-diag` | per-run log files and `kwinfo-cli report` bundles |
| `crates/xtask` | `cargo xtask man`: the man pages from the command lines |
| `packaging/` | the helper's systemd unit, D-Bus and polkit files, the desktop entry, icon and AppStream metadata, and the scripts that build the `.deb`, the AppImage and the `kwinfo-cli` tarball |
| `docs/` | the installation guide, helper and diagnostics guides, man pages, screenshots and the work log |
| `tests/fixtures/` | sysfs/procfs trees used by tests and `--replay` |

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
