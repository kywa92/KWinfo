# Changelog

All notable changes to KWinfo are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [0.1.0] - Unreleased

The first release. The Sensor Status window shows every sensor the kernel exposes, with
minimum, maximum and average, sub-groups, renaming, hiding, colours and per-sensor
monitoring switches; any sensor opens a live graph; a privileged helper adds CPU power,
core voltages, package C-states, S.M.A.R.T. data and GPU load; sensors can be logged to
CSV, watched with alerts and shown in the system tray. A Services view shows the CPU,
memory, GPU load and GPU memory of every service and desktop app, and a Video view the
video work of every app, in software or on the GPU. The first target is an Intel Core
i7-8700K with UHD 630 graphics, followed by a ThinkPad X1 Carbon (Gen 11 or older) on
Ubuntu 24.04 and an Intel server on Debian 13, both with integrated graphics, and AMD's
Radeon 780M as the model of RDNA mobile integrated graphics; other hardware works as far
as the kernel's drivers reach.

### Added

- Video (milestone M8). A third entry in the switch at the top of the window. The Video
  view shows each GPU's engines as two-minute graphs with average and peak, and every
  process decoding, encoding or transcoding video: the work and codecs, the method of
  each stage (Quick Sync, VA-API, Vulkan Video, VDPAU, NVENC/NVDEC, OpenCL or Software),
  the GPU engines it uses and their load, its video engine load and CPU share, how long it
  has worked, a two-minute graph, and its session's averages and peaks; then the sessions
  that ended. The work is found from the drivers' per-client engine time, the command
  lines of ffmpeg (also Jellyfin's, Emby's and Plex's builds), GStreamer, HandBrakeCLI
  and codec tools, and the video libraries a process loaded; other apps by what they
  usually do, shown as a guess. The rows sort and filter like the Services view, and a
  process's service can be added to the sensors, where it gets a GPU Video Load row. A
  Video Apps group in the sensor table counts software and hardware video processes and
  the CPU share of software video work.
- Video logs: while CSV logging runs, `kwinfo-video-<stamp>.csv` (a row per working
  process at every logged tick) and `kwinfo-video-sessions-<stamp>.csv` (a row per ended
  session with its averages, peaks and command line) next to the sensor log.
- `kwinfo-cli video` prints the engines, the processes at work and the ended sessions
  after watching for `--duration`, or JSON with `--json`.
- AMD APUs: an `amd_gpu` backend reads the firmware's graphics and video engine load
  (`gpu_busy_percent`, `vcn_busy_percent`) and video clocks (`gpu_metrics` 2.1 and 3.0)
  without privileges; GPUs are named from libdrm's `amdgpu.ids` by PCI revision ("AMD
  Radeon 780M Graphics" rather than "Phoenix1"), which snapshots copy; amdgpu's sensors get
  readable names (GPU Temperature, GPU Core Voltage, GPU SoC Voltage, Package Power (PPT),
  GPU Clock). A synthetic Radeon 780M laptop joins the fixtures.
- The helper reports each Intel video engine on its own where a GPU has two (GPU Video
  Engine 1 Load, GPU Video Engine 2 Load) and answers a new `VideoLibraries` request: for
  other users' processes, which video API and codec plugins they loaded, never the
  memory map itself.

- Services (milestone M7). A Sensors | Services switch at the top of the window. The
  Services view lists every system service, user service, desktop app (all instances of
  one app in one row), login session and container from the cgroup v2 tree. Each has its
  share of the CPUs, its memory, the load of its busiest GPU engine and its GPU memory;
  the GPU figures come from the drivers' per-client statistics (DRM fdinfo, `i915` and
  `xe`). The table sorts by any column and the quick filter applies to it. *Add to
  sensors* makes a service a group of the sensor table, with graphs, logging, alerts and
  tray values; added services are saved under `[services]` in `config.toml`. Each GPU gets
  a GPU Memory Used row. The helper reads other users' GPU clients through a new
  `DrmClients` request, which needs `CAP_SYS_PTRACE` in its unit's bounding set.
  `kwinfo-cli services` prints the table, and `kwinfo-cli list` shows GPU Memory Used.
- Laptop temperatures: a `thermal` backend shows the firmware's thermal zones that no
  hwmon driver covers (DPTF skin, CPU and platform sensors such as `TSKN`, `TCPU` and
  `SEN1`), leaving the package temperature to `coretemp`; snapshots now capture thermal
  zones. The ThinkPad EC group is named after the model ("Lenovo ThinkPad X1 Carbon Gen
  11") and leaves out the temperatures the EC lists but the model does not have.

- Packages (milestone M6). A Debian package for Ubuntu 22.04+ and Debian 12+ with
  `kwinfo`, `kwinfo-cli` and the helper as a D-Bus-activated system service
  (`/usr/libexec/kwinfo/kwinfo-helper`, its systemd unit, D-Bus policy, polkit action and
  `msr` module list), whose maintainer scripts reload systemd and D-Bus and load `msr`.
  An AppImage for distributions with glibc 2.35 or later, with libsensors bundled, the
  command line tool and the helper inside (`KWinfo-x86_64.AppImage kwinfo-cli list`), and
  zsync update information for GitHub releases. A `kwinfo-cli` tarball with the helper.
  Scripts for each in `packaging/`, which also build on aarch64.
- Desktop integration: a desktop entry, an icon (SVG and 16 to 512 px PNGs), AppStream
  metadata with screenshots, and the man pages kwinfo(1), kwinfo-cli(1) and
  kwinfo-helper(8), generated from the command lines by `cargo xtask man`.
- Release workflow: a tag `v*` builds the packages on Ubuntu 22.04, runs lintian, installs
  and starts them on Ubuntu 22.04 and 24.04, Debian 12 and Fedora, and drafts a GitHub
  release with the packages, `SHA256SUMS` and notes from this file; run by hand, it builds
  and tests without releasing. CI also validates the desktop entry, the AppStream
  metadata, the shell scripts and the man pages.
- `docs/install.md`: installing each package, the helper, `sensors-detect`, and the kernel
  modules for Nuvoton (`nct6775`, `nct6683 force=1` on MSI boards), ITE (`it87` through
  DKMS, Secure Boot), ASUS, DIMM (`jc42`, `spd5118`) and SATA drive (`drivetemp`) sensors.
- CSV logging (milestone M5) on the sampler thread: a UTC ISO 8601 time and elapsed
  seconds, then one column per sensor in its base unit; a new file when the logged sensors
  change and, optionally, every day; every reading or a chosen interval; every listed
  sensor or only the ones marked "Log this sensor"; optional start with KWinfo. The
  toolbar's Logging button starts and stops it, Settings → Logging configures it.
- Alerts: upper and lower limits per sensor (Set alert… in the sensor menu, Settings →
  Alerts), with 2 % hysteresis; an orange Current cell while in alert, a toolbar message,
  and a desktop notification on Linux (notify-rust).
- Tray values on Linux: a StatusNotifierItem (ksni) per sensor added with "Add to tray",
  its icon the value drawn in the sensor's colour, with Show/Hide, Remove from tray and
  Quit; closing the window hides it in the tray while items are there.
- `[logging]` and per-sensor `log`, `tray` and `alert` settings in `config.toml`.
- The privileged helper (milestone M4), `kwinfo-helper`: RAPL power (package, IA
  cores, GT, DRAM, platform) averaged over at least 250 ms; Intel MSRs (core VIDs, core and
  package power-limit status, package C2-C10 residency); S.M.A.R.T. through `smartctl`
  JSON (temperature, remaining life, failure and warning flags, hours, host reads and
  writes, error counters; sleeping disks are not woken); i915 engine load and RC6 through
  `perf_event_open`. Rows join the CPU and GPU groups of the unprivileged backends.
- Helper transports: `stdio` (one JSON message per line, for `pkexec`) and `serve`, a D-Bus
  system service started by D-Bus activation, authorising callers through polkit
  (`io.github.kywa92.KWinfo.read-sensors`, active local sessions) and exiting when idle.
  `kwinfo-helper install` / `uninstall` set up and remove the service (systemd unit with
  sandboxing, D-Bus files, polkit action, `msr` at boot); templates in `packaging/`.
  `kwinfo-helper probe` prints what the helper reads.
- Helper client in `kwinfo-ipc`: a sampler backend that merges the helper's devices and
  readings, reconnects quietly, and starts a session helper on request. The toolbar's
  Helper button shows the state; Settings → Helper installs, uninstalls or runs it for the
  session. `kwinfo-cli list` includes the service's rows, `kwinfo-cli helper [--session]`
  shows them, and diagnostic reports record the helper's state.
- `kwinfo-cli snapshot` also captures the RAPL domains and the i915 PMU's events; the
  synthetic 8700K fixture has both, and `tests/fixtures/smartctl` holds smartctl output.
- Graphs (milestone M3): a live, HWiNFO-style graph per sensor, opened by double-clicking
  a row or from its menu. Filled area under a line on a grid, spikes kept when there are
  more readings than pixels, gaps for failed readings, a hover readout, and a column with
  editable range bounds, the current value, Auto Fit and Reset. Each graph is its own
  native window (an eframe deferred viewport) or, on Wayland by default, a card in a
  panel of the main window. Tile and Close all in a toolbar menu, a time span per graph
  (right-click), a history length setting, and open graphs restored after a restart with
  their range, size and (outside Wayland) position.
- `[graphs]` section in `config.toml`, `Sampler::set_history_capacity`,
  `History::points_since`, and value parsing for edit fields (`kwinfo_core::parse_input`).

- Diagnostic logging (`kwinfo-diag`): a log file per run with a machine header, panic
  backtraces, user-action and sampler-health lines, and `kwinfo-cli report` bundling the
  logs, configuration and sensor inventory into one text file (docs/diagnostics.md).

- Bootstrap the Cargo workspace: `kwinfo-core`, `kwinfo-ipc`, `kwinfo-helper`,
  `kwinfo-app`, `kwinfo-cli` (milestone M0).
- Sensor data model, sampler thread and a mock backend for development on any OS.
- eframe application shell with the Sensor Status table, dark and light palettes and
  system theme detection.
- `kwinfo-cli list` to print devices and channels as a table.
- GitHub Actions CI: rustfmt, clippy, tests on Ubuntu 22.04 and macOS, cargo-deny.
- Headless `egui_kittest` snapshot tests of the table in both palettes, and a preview
  test that renders the whole window to `target/preview/`.
- Unprivileged Linux backends (milestone M1), all reading through a `SysRoot` so that
  they build and are tested on any OS: `hwmon` (every `/sys/class/hwmon` chip, scaled,
  labelled, with limits and alarm rows; `coretemp`, `nvme`/`drivetemp` and GPU chips join
  their CPU, drive or GPU group), `cpu` (per-thread and total usage, core clocks and
  ratios, C-state residency, thermal throttling), `intel_gpu` (actual, requested, max and
  boost clocks), `block` (activity, rates and totals per physical disk, full ATA models),
  `memory`, `network` (rates and totals; loopback and virtual interfaces hidden) and
  `power_supply` (batteries and UPSes).
- Stable device ids from driver names and bus paths (`hwmon:nct6793:nct6775.656`,
  `cpu:0`, `drm:0000:00:02.0`); drive ids carry a hash of the WWID or serial number
  instead of the number itself.
- `libsensors` cargo feature (default on Linux, built on the `lm-sensors` crate): labels,
  `ignore` and `compute` statements from the lm-sensors configuration.
- `kwinfo-cli snapshot --out <dir>`: captures the sensor-relevant parts of `/sys` and
  `/proc` with serial numbers, WWNs and MAC addresses scrubbed.
- `--replay <dir>` for `kwinfo` and `kwinfo-cli list`: runs the real backends against a
  captured tree. `kwinfo-cli list --ids` shows device and channel ids.
- `kwinfo-cli record --duration <time> --interval <ms> --out <dir>`: a snapshot plus every
  changing value frame by frame (`kwinfo-recording.txt`). `--replay` plays recordings
  back in a loop with the recorded timing, so usage and rates move as they did.
- Hand-built `tests/fixtures/synthetic-8700k` fixture with unit tests and a full expected
  listing.
- The complete Sensor Status window (milestone M2): runs of similar rows nest in
  collapsible sub-groups (Core Clocks, Thread Usage, C-State Residency, Distance to TjMAX,
  Alarms, …) whose row shows the members' lowest minimum and highest maximum; painted
  per-kind row icons and per-category device icons (no `egui-phosphor` release supports
  egui 0.37); context menus for sensors (Show Graph, which logs until graph windows land
  in M3, Rename, Hide/Unhide, Custom colour, Disable/Enable monitoring, Reset this sensor,
  Copy value), devices (collapse, reset, disable/enable monitoring, copy values),
  sub-groups and the header (column visibility, reset widths); double-click reserved for
  Show Graph; a Ctrl+F quick filter; `[N value(s) hidden]` and, on Linux, KWinfo's own CPU
  use in the window title; a "Show hidden sensors" setting that lists hidden rows greyed.
- Toolbar with painted icons: expand/collapse all, reset, logging (M5), elapsed time,
  polling period, a helper-status placeholder (M4), filter, settings and quit.
- Settings dialog tabs: General, Theme, Columns and Hidden sensors (with Unhide and Enable
  buttons); the Logging, Helper and Alerts tabs say which milestone fills them.
- Persistent settings in `~/.config/kwinfo/config.toml` (`kwinfo_core::config`): theme,
  temperature unit, polling period, column visibility and widths, window size, per-device
  collapsed and disabled state and collapsed sub-groups, and per-sensor hidden, name,
  colour and disabled state, keyed by the stable ids. Saved a moment after each change and
  on quit; an unreadable file is kept as `config.toml.bad`. `--config <file>` (or
  `KWINFO_CONFIG`) selects another file.
- "Disable monitoring" for sensors and whole devices: the sampler ignores them, clears
  their statistics and history, and tells the backends through the new
  `Backend::set_disabled`, so `hwmon`, `cpu`, `intel_gpu`, `block`, `network`,
  `power_supply` and the mock backend skip the reads (keeping inputs that enabled
  derived rows such as Core Max need).
- Custom row colours keep their hue and get their lightness clamped per theme to reach
  4.5:1 contrast on every row background; kind icons are clamped to 3:1. An "Other
  colour…" dialog previews a colour in both themes.
- User actions in the window are logged with `kwinfo_diag::action!`: hide, rename,
  colour, disable/enable, reset, copy, expand/collapse, filter and settings open/close,
  settings changes, Show Graph and quit.
- "Save diagnostic report…" in Settings → General writes a `kwinfo_diag` report whose
  sensor inventory is the window's current view, on a background thread, and shows the
  file's path.
- The sampler logs a `kwinfo::health` line every 60 ticks: average and maximum tick cost,
  device and channel counts, unreadable and disabled channels, failing backends.
- Headless interaction tests of the window that run with `cargo test`, and snapshot
  baselines for a customised table and an open context menu in both themes.

### Changed

- The mock GPU is keyed and labelled like an Intel GPU read through the helper (GPU
  Clock, GPU Core Load, GPU Video Engine Load, GPU Video Enhance Load), and the mock
  backend has video work and ended sessions.
- `kwinfo-helper uninstall` leaves the D-Bus activation file and the polkit action in
  place when the Debian package has been installed over a local install and owns them.
- The command lines of `kwinfo`, `kwinfo-cli` and `kwinfo-helper` live in each binary's
  `args.rs`, which `cargo xtask man` compiles too.
- The application id, D-Bus names, polkit action and platform directory qualifier are now
  `io.github.kywa92.KWinfo`, matching the GitHub repository.

- `kwinfo-cli list` samples through the sampler thread, so devices that several backends
  contribute to are merged as in the GUI.
- The sampler schedules its first tick after the initial enumeration, so the second tick
  (the first with rates) comes a full interval later.
- New units `Wh` and `x` (multiplier); channels carry optional `max`/`crit` limits.
- Rate-based backends (`cpu`, `block`, `network`) take the time from their `SysRoot`, which
  is the wall clock except while a recording is replayed.
- Channels carry an optional `group` (sub-group name); the expected 8700K listing shows it.
  Snapshots flag disabled channels (`ChannelSnapshot::disabled`), and the sampler can
  reset several channels at once.
- `--interval` and `--theme` of `kwinfo` now override the saved settings for one run
  instead of always applying their defaults. `ThemeMode` moved to `kwinfo_core::config`.
- Labels no longer take clicks for text selection, so a click anywhere on a row reaches
  the row.

### Fixed

- A reading that rounds to zero from below, such as an empty sum of CPU shares, showed as
  "-0.0".
- An app-level test flaked on slow CI runners (`Harness::run exceeded max_steps`); the
  interaction tests now allow more frames to settle and step while background work runs.

[0.1.0]: https://github.com/kywa92/KWinfo/releases/tag/v0.1.0
