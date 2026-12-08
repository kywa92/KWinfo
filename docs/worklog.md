# KWinfo work log

What has been done in this repository, how it was checked, what is still unverified, and
the conventions to keep. It is written for coding agents that pick the work up. People
should read [worklog.html](worklog.html), which tells the same story in plainer words.
[PLAN.md](../PLAN.md) is the design and [CHANGELOG.md](../CHANGELOG.md) is what users
see. Add every piece of work to both log files.

Last updated 2026-12-08, with M8 committed on `claude/m8-video`.

## Where things stand

- Milestones M0–M7 are done; PLAN.md's milestone table lists them. All of them are on
  `main` and pushed. CI passed on M6 (`1267c54`). M7 (`b61f008`) and this log
  (`9c7b68d`, `229971c`) were committed on the branch `claude/m7-services` and reached
  `main` by a fast-forward push on 2026-12-07.
- CI on `main` then failed in one job, cargo-deny: two new advisories against
  serde_json 1.0.154 (RUSTSEC-2026-0649 and RUSTSEC-2026-0650). The fix (`c7fb96c`)
  moves `Cargo.lock` to 1.0.157 and changes nothing else. It is the first commit on the
  branch `claude/m8-video`, so it can go to `main` alone.
- M8, video work, is committed on `claude/m8-video`, on top of that fix. M8 adds AMD's
  RDNA mobile integrated graphics, modelled on the Radeon 780M, as a target that only a
  fixture has exercised so far.
- Nothing on `claude/m8-video` is pushed yet: each push needs the owner's approval.
- `v0.1.0` is not tagged. It waits for the owner's test of the release packages on the
  first target machine, an Intel Core i7-8700K with UHD 630 graphics, and for the fixes
  that test brings. Pushing a `v*` tag drafts the GitHub release: ask before doing it.
- M7 added two targets, both Intel with integrated graphics:
  - a ThinkPad X1 Carbon, Gen 11 or older (`i915`, not `xe`), on Ubuntu 24.04 (Linux 6.8);
  - a Debian 13 server (Linux 6.12) that has its own desktop and runs the same window
    (no TUI).

  Later targets in PLAN.md: an AMD CPU with an NVIDIA GPU, then an Intel CPU with an
  NVIDIA GPU.
- Open question: is the Debian server the i7-8700K machine? Ask before assuming.
- Nothing has run on any target machine yet. Every Linux reader is tested on macOS
  against fixture trees. The packages were built, linted and smoke-tested in Linux
  containers (M6).

## Conventions

- Commit or push only when asked; each push needs its own approval.
- Stage files by explicit path.
- A milestone commit's subject is `feat: <what> (Mn)`. Its body is prose: what changed,
  why, any `Cargo.lock` movement, and what is unverified. It ends with
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Fixtures are hand-built or scrubbed captures. The people in them are `sam` (uid 1000)
  and `alex` (uid 1001). They hold no real names, serial numbers, WWNs or MAC addresses.
- Keep these in step with the code:
  - README.md;
  - CHANGELOG.md, whose 0.1.0 section stays undated until the release;
  - PLAN.md's as-built notes;
  - docs/;
  - the man pages;
  - the AppStream metadata.

  `cargo xtask man` writes the man pages from each binary's `args.rs`, which may use
  only `clap` and `std`.

## Building and checking

Rust 1.99.1 is pinned in `rust-toolchain.toml`, the MSRV is 1.88, and the edition is
2024, so let chains are fine. On the development Mac, rustup comes from Homebrew and is
keg-only:

```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
```

Before a commit, run what CI runs:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo xtask man --check
cargo deny check
```

CI runs on Ubuntu 22.04 and macOS. It also validates the desktop entry, the AppStream
metadata, the D-Bus and polkit XML, the shell scripts and the workflows.

The picture tests need a GPU (wgpu), so they are `#[ignore]`d and CI skips them. Run
them on the Mac:

```sh
cargo test -p kwinfo-app --test snapshots --test graph_snapshots -- --ignored
```

- `UPDATE_SNAPSHOTS=true` accepts changed pictures.
- A failure leaves `*.new.png` and `*.diff.png` behind; git ignores both.
- `cargo test -p kwinfo-app --test preview -- --ignored` renders every surface into
  `target/preview/`. Its `screenshots` test rewrites `docs/screenshots/`.

Linux-only code can be linted from macOS. `sensors-sys` needs the libsensors headers,
so use its bundled copy and a stub `stdio.h` that holds `#include <stddef.h>` and
`typedef struct _IO_FILE FILE;`:

```sh
DOCS_RS=1 CC_x86_64_unknown_linux_gnu=clang \
BINDGEN_EXTRA_CLANG_ARGS_x86_64_unknown_linux_gnu="-isystem <dir with the stub>" \
LIBCLANG_PATH=/Library/Developer/CommandLineTools/usr/lib \
CARGO_TARGET_DIR=<a separate directory> \
cargo clippy --target x86_64-unknown-linux-gnu --workspace --all-targets -- -D warnings
```

- Run it once more with `--no-default-features`, which leaves out libsensors.
- `DOCS_RS=1` works for checking only, never for linking.

Packages can be built and smoke-tested in arm64 Linux containers (OrbStack) with:

- `packaging/build-release.sh`
- `packaging/deb/build.sh`
- `packaging/appimage/build.sh`
- `packaging/smoke-test.sh`

### egui 0.37 and kittest pitfalls

- **Fonts:** egui's bundled fonts have no emoji, and kittest panics on a missing glyph,
  so UI text sticks to plain characters. The icons are painted in
  `crates/kwinfo-app/src/icons.rs`, because egui-phosphor has no release for egui 0.37.
- **Accessibility check:** it is on.
  - Name icon-only buttons with `widget_info`, and text fields with `labelled_by`.
  - `get_by_label` panics on duplicate names; use `query_all_by_label`.
- **Menus:** they close on any click inside, so sliders, pickers and text fields go in
  dialogs.
- **App-level harnesses:** they need `with_max_steps(16)` and a long sampler interval
  (60 s).
- **Viewports:** kittest embeds them, so in tests the native graph windows fall back to
  the in-window panel.
- **Off-screen rows:** rows below the visible area are not laid out, so they are not in
  the accessibility tree. Filter first, or assert on `latest_snapshot()`.
- **Coordinates:** never click at fixed coordinates. Take positions from a node, such
  as `get_by_label("Sensor").rect().center().y`.
- **Arrows:** the bundled fonts have no `→` (U+2192) either. The Video view writes
  "H.264 to HEVC", and hover texts write "Settings > Logging".
- **Label text:** in kittest a label's text is the node's `value()`, not its `label()`.
  `get_by_label` and `query_all_by_label_contains` match it; a custom search over
  `node.label()` finds nothing.
- **Table width:** the default window is 780 px wide. A `TableBuilder` whose columns add
  up to more pushes its last columns off screen, where kittest cannot click them. Size
  the columns to fit and leave the last one as `remainder()`.
- **Mock values:** the mock backend draws every channel's noise from one random
  sequence, so adding a mock channel changes later readings and the sensor-table
  snapshots. Check that `*.diff.png` shows only digits before accepting them.

## History

### M0: the workspace (2026-10-18, `7c47aaa`)

- Crates:
  - `kwinfo-core`: the sensor model, sampler thread, statistics, history and mock
    backend;
  - `kwinfo-ipc`;
  - `kwinfo-helper`, a stub at this point;
  - `kwinfo-app`: an eframe shell with the Sensor Status table in dark and light
    palettes;
  - `kwinfo-cli list`.
- Project setup:
  - CI: rustfmt, clippy, tests on Ubuntu 22.04 and macOS, cargo-deny;
  - the pinned toolchain;
  - MIT/Apache-2.0 licences;
  - README, CHANGELOG and PLAN.md;
  - kittest snapshot baselines.

### M1: Linux backends, snapshots and replay (2026-10-18, `63fcced`, `eed6bbd`)

- Backends read through a `SysRoot` (the live `/` or a captured tree), so they build and
  are tested on macOS. They are:
  - hwmon, cpu, intel_gpu, block, memory, network and power_supply;
  - the libsensors overlay: the `libsensors` feature, on by default, Linux only.
- `kwinfo-cli snapshot` copies an allow-list of /sys and /proc, with serials, WWNs and
  MACs scrubbed. `--replay <dir>` runs the real backends on such a tree.
- `tests/fixtures/synthetic-8700k` backs the unit tests.
- `kwinfo-cli record` writes frames of the files that change. A replay plays them back
  into a private copy, so usage and rates move as recorded.

### Diagnostics (2026-10-18, `0603683`, `af85987`)

- `kwinfo-diag` writes one log file per run, keeping 30 files and up to 50 MB. Each
  file holds:
  - a machine summary at the start;
  - user actions, through `action!`;
  - panics, with backtraces.
- `kwinfo-cli report` bundles the logs, the summary, the configuration and the sensor
  inventory.
- See docs/diagnostics.md.

### M2: the Sensor Status window (2026-10-18, `221183d`, `7da0980`)

- `config.toml` holds:
  - per sensor and device: hidden, label, colour, disabled;
  - theme, units, polling interval, columns and window size.

  It is written atomically, and a file that fails to parse is kept as
  `config.toml.bad`.
- "Disable monitoring" stops the reads in the backends.
- The window:
  - a tree table with sub-groups and painted icons;
  - the Ctrl+F filter, context menus, a toolbar and settings tabs;
  - custom colours clamped for contrast;
  - settings saved 0.8 s after a change.
- Settings → General → *Save diagnostic report*; a sampler health line every 60 ticks.

### Housekeeping (2026-10-18 and 19, `8ca9df5`, `9528d88`, `ad3f03b`)

- The repository metadata points at github.com/kywa92/KWinfo.
- The app id, the D-Bus names and the polkit action became `io.github.kywa92.KWinfo`.
- App-level kittest harnesses got 16 `max_steps` after a CI flake.

### M3: graph windows (2026-10-19, `9e0bdd4`)

- Every sensor has a live graph, opened by double-click or from its menu. It is painted
  with egui's painter and has:
  - the area under a line, with gaps for failed readings;
  - spikes kept when there are more readings than pixels;
  - a hover readout;
  - editable bounds, Auto Fit and Reset.
- Graphs open as native windows (deferred viewports) that reopen where they were, or as
  cards in a panel docked on the right. *Automatic* picks the panel on Wayland.

### M4: the privileged helper (2026-10-19, `2ef8fe6`)

- `kwinfo-helper` reads:
  - RAPL power;
  - Intel MSRs: core VIDs, power-limit status and package C-states;
  - S.M.A.R.T. data through smartctl's JSON, without waking sleeping disks;
  - i915 engine load and RC6, through perf_event_open.
- Transports:
  - `stdio`, JSON lines for pkexec;
  - `serve`, a D-Bus system service started by activation. It authorises each caller
    through polkit and exits when idle. Clients pull readings with a `Sample` method.
- Subcommands: `install`, `uninstall` and `probe`.
- Tested only through:
  - fixtures;
  - fakes behind the `MsrDevice` and `PerfCounters` traits;
  - a peer-to-peer D-Bus connection;
  - a stdio end-to-end test.

  See docs/helper.md.

### M5: logging, alerts and tray values (2026-10-20, `fc4404c`)

- CSV logging runs on the sampler thread.
- Alerts have upper and lower limits with 2 % hysteresis, and send desktop
  notifications on Linux.
- Tray values are StatusNotifierItems, through ksni.

### M6: packages and releases (2026-10-20, `1267c54`)

- Desktop integration: a desktop entry, an icon, AppStream metadata with screenshots, and
  man pages from `cargo xtask man`.
- Packages:
  - the .deb, built with cargo-deb. It puts the helper in `/usr/libexec/kwinfo`, with
    its unit, D-Bus, polkit and msr files;
  - the AppImage: linuxdeploy pinned by checksum, with zsync updates;
  - a kwinfo-cli tarball, SHA256SUMS, and release notes taken from CHANGELOG.md.

  Each package is smoke-tested in a fresh container.
- `release.yml` drafts a release on a `v*` tag, after checking the tag against
  Cargo.toml, CHANGELOG.md and the metadata.
- docs/install.md covers the packages and kernel modules.

### M7: services and laptop temperatures (2026-12-05 to 2026-12-07, `b61f008`)

The request was temperature monitoring and per-service CPU, system memory and video
memory, on the X1 Carbon and the Debian server. Per-service GPU load was added at the
owner's choice. The design is in PLAN.md sections 3.8, 4.5 and 6.4.

What was built, by place:

| Where | What |
|---|---|
| `kwinfo-core/src/backends/thermal.rs` | New `thermal` backend: a "Thermal Zones" group of the zones no hwmon chip shows (more below) |
| `backends/hwmon.rs` | Drops ThinkPad EC temperatures that fail to read (ENXIO) or read 0 °C. The EC lists 8 or 16 whatever the model wires up |
| `backends/dmi.rs` | Names Lenovo machines by `product_version` (the model), not by the machine type in `board_name`. The EC group becomes "Lenovo ThinkPad X1 Carbon Gen 11 (ThinkPad EC)" |
| `snapshot.rs` | `kwinfo-cli snapshot` also captures `/sys/class/thermal` |
| `backend.rs`, `sampler.rs` | `Backend::retired()` lets a backend drop devices, and the sampler removes them with their statistics and history. `Sampler::tick_now()` runs the next tick at once |
| `model.rs`, `config.rs` | `Category::Service`, which sorts last. `[services] pinned = [...]` stores pins by service key |
| `services.rs` and `services/` | The services reader, one module per job (more below) |
| Pinned service | Device `svc:<key>` with channels `cpu`, `memory`, `gpu` and `gpu_memory` (CPU Usage, Memory Used, GPU Load, GPU Memory Used). Keys look like `system:jellyfin.service`, `user:<uid>:<unit>` and `app:<uid>:<app id>` |
| GPU Memory Used | Channel `clients.memory` (`GPU_MEMORY_KEY`) on `drm:<pdev>`: the resident memory of every client, summed |
| `kwinfo-ipc`, `kwinfo-helper` | The new `DrmClients` request (more below) |
| `kwinfo-app/src/services.rs`, `app.rs` | The Services view (more below) |
| `graphs.rs`, `menu.rs`, `table.rs` | A service's graph can open before its pinned group exists. Unpinning closes the service's graphs. A service group's menu has *Remove from sensors* |
| `kwinfo-cli` | `kwinfo-cli services [--mock \| --replay DIR] [--sort cpu\|memory\|gpu\|gpu-memory\|name\|type] [--keys]`, through the helper service on Linux when it runs. `kwinfo-cli list` shows GPU Memory Used |
| Tests | The fixture `tests/fixtures/synthetic-x1carbon` (see tests/fixtures/README.md) and `kwinfo-core/tests/synthetic_x1carbon.rs`. Interaction tests for pinning, removal, graphs, the filter, the first poll and sorting. The snapshots `services_table_*` and `services_menu_*`. CLI tests. The previews `app_services_*` and `app_x1carbon_*` |
| Docs | The README's "Services" section with `docs/screenshots/services-dark.png`, CHANGELOG, PLAN.md, docs/helper.md, tests/fixtures/README.md, the man pages, and the AppStream metadata (a screenshot and the release notes) |

The `thermal` backend:

- **Zones it skips:**
  - zone types that register a hwmon device: `acpitz`, `pch_*` and `iwlwifi_*`;
  - `x86_pkg_temp`, because coretemp already shows the package;
  - `INT3400 Thermal`;
  - zones that fail to read.
- **Labels:** DPTF participants get names such as `Skin (TSKN)`, `CPU (TCPU)` and
  `Platform Sensor 1 (SEN1)`. A repeated name gets `#2`.
- **Trip points:** `critical` sets the critical level and `hot` the warning level.
  `passive` is a throttling target, so it sets no limit.

The services modules:

- `units.rs` walks the cgroup v2 tree. It takes every `.service` and `.scope`, and looks
  inside `user@UID.service` and no other unit. Apps, named
  `app[-<launcher>]-<id>-<random>.scope`, merge into one row per app and user.
- `names.rs` takes:
  - app names from `.desktop` files: system, snap and Flatpak;
  - user names from `/etc/passwd`;
  - unit names with escapes such as `\x2d` undone.
- `gpu_clients.rs`:
  - finds `/proc/<pid>/fd` links to `/dev/dri/*`;
  - parses fdinfo: i915's `drm-engine-*` in ns, xe's `drm-cycles-*` over
    `drm-total-cycles-*`, and `drm-resident-*`;
  - counts one client per (`drm-pdev`, `drm-client-id`).
- `live.rs` computes:
  - CPU from the change in `cpu.stat`'s `usage_usec`, as a share of all CPUs;
  - memory from `memory.current`;
  - GPU load and memory per unit;
  - the `GpuScope`.
- `mock.rs` provides the services for `--mock` and for macOS.
- `backend.rs` is the sampler backend, with `ServicesHandle` (`set_pinned`,
  `set_view_open`, `table`).

The helper's `DrmClients` request:

- The helper scans /proc as root. Per client it answers with the cgroup, the GPU, the
  engine counters and the resident memory; no process ids, names or command lines.
- `HelperHandle::gpu_clients()` is the app's `GpuClientSource`.
- `probe` prints how many GPU clients it found.
- The unit's `CapabilityBoundingSet` gains `CAP_SYS_PTRACE`, while `ptrace()` itself stays
  outside the syscall filter.

The Services view, built with `TableBuilder`:

- Columns: Service, Type, CPU, Memory, GPU and GPU Memory. A click on a header sorts by
  that column; a second click reverses it.
- A summary line gives the totals and the GPU scope.
- The context menu has *Add to sensors* or *Remove from sensors*, a graph for each
  figure (which pins the service first), and *Copy unit name*. A double-click opens the
  CPU graph.
- The `MainView` switch (Sensors | Services) sits in a top panel.
- `sync_pinned` and `sync_services_view` tell the reader which units to read, then call
  `tick_now`.

Decisions and things learned:

- **GPU load:** the GPU column shows the busiest engine class, as Windows Task Manager
  does; the tooltip lists every engine.
- **Shared buffers:** buffers that two programs share (a window's buffers that the
  compositor also holds) count for each holder, per service and in GPU Memory Used. The
  kernel keeps no total for an integrated GPU.
- **Cost:**
  - cgroup files are read only while the view is open or a service is pinned, and only
    for the units needed;
  - the tree is walked every 5 s;
  - GPU clients are read every tick when every process's can be read (helper, root or a
    captured tree), for GPU Memory Used; otherwise only while needed;
  - new processes are looked at every tick, and all of them every 30 s.
- **`GpuScope`** has three values:
  - `All`: every process was read;
  - `OwnProcesses`: some were denied, because the helper is not running;
  - `Unavailable`: there is no GPU, or the tree has no processes.

  A bug fixed in M7: replaying a `kwinfo-cli snapshot` capture, which has no processes,
  showed 0 B of GPU memory. `ScanResult::processes == 0` now means `Unavailable`.
- **Kernel support:** i915 reports engine time since Linux 5.19 and memory since 6.8.
  Ubuntu 24.04 ships 6.8 and Debian 13 ships 6.12. Sources:
  - [Phoronix: Intel FDINFO memory stats in Linux 6.8](https://www.phoronix.com/news/Intel-FDINFO-Mem-Linux-6.8)
  - [drm-intel-gt-next pull, December 2023](https://lists.freedesktop.org/archives/dim-tools/2023-December/002526.html)
  - [fdinfo memory stats, v8](https://lists.freedesktop.org/archives/intel-gfx/2023-September/336114.html)
- **Fixture counters:** they don't move, so a replay shows 0 % CPU and GPU load. Tests
  that need load copy the fixture and change `cpu.stat` and the fdinfo between readings.
- **cargo-deny:** RUSTSEC-2026-0592 against `url` was fixed by moving to url 2.5.9 with
  form_urlencoded 1.2.3. Yanked versions moved: async-executor 1.14.0 → 1.14.1 and
  pin-project-lite 0.2.17 → 0.2.19.
- **kittest:** the new top panel moved the table header, so tests now take positions
  from nodes. A pinned service group sorts last and is off screen in tests.

Checked on macOS on 2026-12-07:

- fmt, clippy `--locked -D warnings` and `cargo xtask man --check` are clean.
- `cargo test --workspace --locked` passes all 279 tests:

  | Crate | Tests |
  |---|---|
  | core | 148 unit, 3 on the 8700K fixture, 1 on the X1 Carbon fixture |
  | app | 42 unit, 30 interaction |
  | helper | 30 unit, 3 end-to-end |
  | ipc | 10 |
  | diag | 6 |
  | cli | 1 unit, 5 integration |

- Ignored picture tests: snapshots 10/10 and graph snapshots 4/4. The 14 previews were
  rendered during M7.
- Also during M7: clippy for the Linux target with and without default features,
  cargo-deny, and xmllint on the metainfo.

Not verified, because it needs the machines:

- the cgroup v2 tree on Ubuntu 24.04 and Debian 13: real unit names, snaps, Flatpaks,
  containers and login sessions;
- real i915 fdinfo keys and values on 6.8 and 6.12, and GPU Memory Used compared with
  `intel_gpu_top`;
- the helper's `DrmClients` inside the systemd sandbox with `CAP_SYS_PTRACE`, through
  D-Bus and polkit, and through pkexec for the AppImage;
- the ThinkPad EC sensors and thermal zone names on the real X1 Carbon, which differ
  between generations;
- the cost of reading services on a server with many units and processes;
- the window on Ubuntu's GNOME (Wayland) and on the server's desktop.

### Pushing M7, and a cargo-deny failure (2026-12-07 and 08, `c7fb96c`)

The owner asked to push to `main`. `1267c54..229971c` went up as a fast-forward. CI then
failed only in cargo-deny: two advisories published on 2026-12-06, after M7 was checked,
affect serde_json 1.0.154.

- RUSTSEC-2026-0649: a `RawValue` deserialized from an untrusted `Map` can hold more
  than one JSON value.
- RUSTSEC-2026-0650: crafted input can get past the parser's nesting limit of 128 and
  overflow the stack.

1.0.157 fixes both. `cargo update -p serde_json` moved `Cargo.lock` to it and changed
nothing else. On 2026-12-08 the owner approved committing, and the fix went in on its
own, as the first commit on `claude/m8-video`, so it can reach `main` ahead of other
work. Checked in a clean checkout of `229971c` with only the new `Cargo.lock`:
`cargo deny check` (advisories, bans, licenses and sources), clippy with `-D warnings`
and `cargo test --workspace --locked` (279 tests) pass.

M8's `kwinfo-cli` change also touches `Cargo.lock`: it adds `serde_json` to
kwinfo-cli's dependencies.

### M8: video work (2026-12-07 and 08, on `claude/m8-video`)

The request: "Add detailed logging, graphs and statistics for all video engines and
hardware that's operating. This should include software video workers like software
encode, decode or transcode, radeon rdna mobile integrated graphics, Intel integrated
graphics and qsv quick sync encode, transcode and decode, and what apps are using what
video methods and engines as well as their usage percent". The design is in PLAN.md
sections 3.9, 4.6 and 6.5. Three research agents read the kernel, Mesa, libdrm, ffmpeg
and the distributions' packages first; their findings are below.

What was built, by place:

| Where | What |
|---|---|
| `kwinfo-core/src/video.rs` and `video/` | The video model. `analysis.rs` reads command lines (ffmpeg and its Jellyfin, Emby and Plex builds, `gst-launch-1.0`, HandBrakeCLI, one-codec tools, other apps by name). `libraries.rs` reduces `/proc/<pid>/maps` to the video API and codec plugins. `tracker.rs` turns them and the GPU clients into a `VideoTable` per tick, with sessions. `log.rs` writes the two CSV logs. `mock.rs` is the mock's video work. `is_engine_channel` picks a GPU's engine rows for the Video view |
| `services/gpu_clients.rs` | Each client records the pid that holds it. `amd_vcn` reads the VCN version and instances from `ip_discovery`, and `unify_vcn` reports VCN 4's `enc` ring as one `video` class. `is_video_engine`, `engine_order` and the engine labels |
| `services/live.rs` | Builds the video table when something wants it. Sums each GPU's clients into engine loads (`clients.<class>`) when every process counts, leaving out the classes the helper's PMU or AMD's firmware already reports (`device_wide_classes`) |
| `services/backend.rs` | Engine rows per GPU; the Video Apps group (`video:apps` with `software.cpu`, `software.processes`, `hardware.processes`); a pinned service's `video` row (GPU Video Load); `set_video_view_open`, `video_table`, `set_video_log` and `video_log_status`. The video log is written here, on the sampler thread |
| `backends/amd_gpu.rs` | New backend: `gpu_busy_percent`, `vcn_busy_percent` and `gpu_metrics` 2.1 and 3.0, as `amdgpu.busy`, `amdgpu.vcn`, `amdgpu.vclk` and `amdgpu.dclk` |
| `backends/pci.rs`, `drm.rs`, `hwmon.rs` | `amdgpu_name` looks a GPU up in libdrm's `amdgpu.ids` by device and PCI revision; `drm.rs` reads `revision`. amdgpu's hwmon labels |
| `snapshot.rs` | Copies the `amdgpu.ids` lines of the GPUs it finds, the AMD files above and `ip_discovery` |
| `format.rs`, `logging.rs`, `mock.rs`, `model.rs` | No more "-0.0". `create_unique`, `utc_day` and `file_stamp` are shared with the video log. The mock GPU is keyed like an Intel GPU read through the helper, with Video Enhance added. `Category::Video` |
| `kwinfo-ipc`, `kwinfo-helper` | `Request::VideoLibraries` (at most `MAX_LIBRARY_PIDS`, 64), `Capabilities::video_libraries` and `ProcessLibraries`, over stdio and D-Bus. `DrmClients` answers now carry the holding pid. The PMU provider reads every engine of a class (`pmu.video0`, `pmu.video1`) |
| `kwinfo-app/src/video.rs`, `app.rs` | The Video view (more below), `MainView::Video` and `Icon::Film` |
| `csvlog.rs` | Starts and stops the video log with the sensor log; its files in the toolbar hover and the Logging tab |
| `kwinfo-cli` | `kwinfo-cli video [--mock \| --replay DIR] [--duration 2s] [--json]` |
| Tests | The fixture `tests/fixtures/synthetic-780m` (see tests/fixtures/README.md) and `kwinfo-core/tests/synthetic_780m.rs`. Unit tests in each new module. Three interaction tests of the Video view. CLI tests for text and JSON. The previews `app_video_*`, `app_video_tooltip_dark`, `app_780m_dark` and `app_780m_video_dark` |
| Docs | The README's "Video" section with `docs/screenshots/video-dark.png` (the other screenshots were redrawn for the three-way switch), CHANGELOG, PLAN.md, docs/helper.md, tests/fixtures/README.md, the man page and the AppStream metadata |

How a process gets a row (`tracker.rs`):

- Its command line asks for video work. It keeps the row for as long as it runs and is
  marked idle while it waits.
- One of its GPU clients keeps a video engine busy.
- It is a player, recorder or codec tool by name and uses the CPU: 3 % of one CPU, 25 %
  for a recorder. That is software work, and the operation is a guess, shown in italics.

A row stays 10 s after its work stops. When it goes, its session moves to the table's
ended sessions and to the log. Processes are looked at only while the Video view is
open, the Video Apps rows are shown, or video logging runs. New processes are read every
tick, all processes every 5 s, and the libraries of working processes every 60 s.

The Video view (`kwinfo-app/src/video.rs`):

- **Engine tiles** per GPU from the sampler's history: the last two minutes, the reading,
  average and peak. `tile_layout` fits as many as it can per row (at least 176 px each)
  and spreads them evenly over the rows. A click opens the channel's graph.
- **A summary line:** processes at work, on a GPU and on the CPU, the CPU share of the
  software work, and the GPU scope; then the table's notes.
- **The process table:** Process, Work, Method, GPU Engines, Video, CPU, Active, and
  "Last 2 min". The last is drawn from `VideoState`'s trends, up to 600 points per pid,
  recorded once per table while the view is drawn. Idle rows sort last. The tooltip,
  context menu and double-click are described in PLAN.md section 4.6.
- **Ended sessions:** a collapsible table whose Process, Work and Method columns line up
  with the table above.
- `sync_services_view` tells the services backend which views are open and calls
  `tick_now` when one opens.

Decisions and things learned:

- **Intel cannot tell decoding from encoding.** Its video engines (VCS) do both, and i915
  reports them as one `video` class. ffmpeg's, GStreamer's and HandBrakeCLI's command
  lines say which; for other apps KWinfo guesses from what they are.
- **AMD's VCN 4 and later count decoding as encoding.** One unified ring serves both
  and shows as `enc`. The uapi comment in `amdgpu_drm.h` says
  `AMDGPU_HW_IP_VCN_ENC` "is re-used to support both encoding and decoding jobs", and
  `vcn_v4_0.c` says "re-use enc ring as unified ring". A 780M playing video with mpv
  shows its decoding as `enc`
  ([drm/amd#3784](https://gitlab.freedesktop.org/drm/amd/-/issues/3784)). Rembrandt's
  VCN 3.1.1 still splits `dec` and `enc`. KWinfo reports the unified ring as `video`,
  with as many engines as the GPU has VCN instances.
- **amdgpu's per-client time includes time queued in the ring.** One client can then
  read more than the engine was busy, and a sum can pass 100 %; sums are capped at 100.
- **AMD device-wide load without root.** `vcn_busy_percent` arrived in Linux 6.10
  (commit `d1b2703cc287`) for Rembrandt, Phoenix, Hawk Point and Strix Point, and in
  6.15 for Krackan and Strix Halo. Ubuntu 24.04's 6.8 lacks it. The fallback is
  `gpu_metrics`: format 2.1 on Rembrandt, Phoenix and Hawk Point, which has the media
  activity in hundredths of a percent and the average VCLK and DCLK; format 3.0 on the
  Strix APUs, whose VCN activity is left out because its unit is unclear. Firmware
  fields that are not filled read as all ones and are skipped.
- **PPT on an APU is the whole package**, CPU included (µW), so the row is "Package
  Power (PPT)", not GPU power. SMU 14 (Strix) reports 0 for vddgfx and vddnb; KWinfo
  shows those zeros for now.
- **Names:** `pci.ids` calls the 780M's chip "Phoenix1"; libdrm's `amdgpu.ids` has the
  marketing names by revision
  ([amdgpu.ids](https://gitlab.freedesktop.org/mesa/drm/-/blob/92e145ce8f6a/data/amdgpu.ids)).
  The fixture carries the 15BF lines with libdrm's MIT notice.
- **Two video engines on Intel laptops:** Tiger Lake and later laptop parts have two
  VCS. The PMU numbers them `vcs0` and `vcs1` whatever their hardware number. The class
  row is their average, which is what the clients' figures add up to.
- **`xe` wakes the GPU** when a client's fdinfo is read (`show_run_ticks` takes runtime
  PM and forcewake). Lunar Lake and Battlemage use `xe` by default in 6.12; Meteor Lake,
  Tiger Lake, Alder Lake and DG2 stay on i915. The targets are i915, so this is a note
  for later.
- **Debian 13's kernel restricts perf** (`CONFIG_SECURITY_PERF_EVENTS_RESTRICT`, so
  `perf_event_paranoid` is 3). The helper's `CAP_PERFMON` still opens the PMU.
- **Quick Sync** shows as `libmfx-gen.so` (oneVPL, Gen 12 and later; Ubuntu's `libvpl2`,
  Debian's `libmfx-gen1.2`) or `libmfxhw64.so` (the older Media SDK) in a process's map.
  VA-API shows as the driver it loaded (`iHD_drv_video.so`, `radeonsi_drv_video.so`).
  Codec libraries linked into a program (`libx264`, `libdav1d`) only say what it could
  do, so they never make a row.
- **Firefox** decodes in its RDD process (`-contentproc … rdd`), which the view calls
  "Media decoder (Firefox Web Browser)".
- **The helper's `DrmClients` answer now includes pids**, so the Video view can tie other
  users' GPU work to processes. docs/helper.md's security notes say so, and no longer
  claim the helper "cannot read a process's memory": with `CAP_SYS_PTRACE` it could open
  `/proc/<pid>/mem`. It never does, and it takes no paths.
- **Layout:** the first previews showed both tables wider than the 780 px window. The
  columns were narrowed, the sessions table lost its indent, and the engine tiles
  became `tile_layout`'s even rows.
- **Clippy** wanted a type alias for a GPU's engine loads (`EngineLoads`).

Sources, beyond the kernel tree:

- [DRM client usage stats](https://docs.kernel.org/gpu/drm-usage-stats.html)
- [intel_gpu_top](https://gitlab.freedesktop.org/drm/igt-gpu-tools/-/blob/master/tools/intel_gpu_top.c),
  [nvtop](https://github.com/Syllo/nvtop) and [amdgpu_top](https://github.com/Umio-Yasuno/amdgpu_top)
- [Tiger Lake configurations (Intel PRM)](https://cdrdv2-public.intel.com/703057/intel-gfx-prm-osrc-tgl-vol-04-configurations.pdf)
- [Debian's perf_event_open restriction patch](https://salsa.debian.org/kernel-team/linux/-/raw/debian/6.12/trixie/debian/patches/features/all/security-perf-allow-further-restriction-of-perf_event_open.patch)
- [Ubuntu's libvpl2 files](https://packages.ubuntu.com/noble/amd64/libvpl2/filelist),
  [Debian's libmfx-gen1.2 files](https://packages.debian.org/trixie/amd64/libmfx-gen1.2/filelist),
  [intel-mediasdk in Debian](https://tracker.debian.org/pkg/intel-mediasdk)
- [ffmpeg's documentation](https://ffmpeg.org/ffmpeg.html)

Checked on macOS on 2026-12-08:

- fmt, clippy `--locked -D warnings`, `cargo xtask man --check` and `cargo deny check`
  are clean. Clippy for the Linux target passes with and without default features.
- `cargo test --workspace --locked` passes all 326 tests:

  | Crate | Tests |
  |---|---|
  | core | 178 unit, 3 on the 8700K fixture, 1 on the X1 Carbon fixture, 2 on the 780M fixture |
  | app | 49 unit, 33 interaction |
  | helper | 32 unit, 3 end-to-end |
  | ipc | 11 |
  | diag | 6 |
  | cli | 1 unit, 7 integration |

- Ignored picture tests: snapshots 10/10 and graph snapshots 4/4, after accepting the
  six sensor-table pictures whose readings changed with the mock's new channel (the
  diffs were digits only). All 16 previews render; the Video view was checked by eye in
  both themes, with its tooltip, on the 780M, and once with a 2.5 s trend window to see
  the graphs filled.
- xmllint on the AppStream metadata.

Not verified, because it needs the machines:

- real i915 fdinfo and PMU readings while a video plays (VA-API in Firefox and mpv) and
  while ffmpeg transcodes with Quick Sync, compared with `intel_gpu_top`;
- the helper's `VideoLibraries` and per-engine PMU rows inside the systemd sandbox;
- the command lines and libraries of real Jellyfin, Plex, OBS and HandBrake processes;
- anything on real AMD hardware: no AMD machine is available, so the 780M exists only
  as the fixture;
- the cost of watching processes on a busy server.

## Next steps

1. Push: the serde_json fix (`c7fb96c`) can go to `main` alone, so CI passes again, and
   M8 follows on `claude/m8-video`. Ask first: every push needs the owner's approval.
2. On the X1 Carbon and on the server, install a .deb from a Release workflow run, or
   build one. Then run:
   - `kwinfo-cli services --sort memory`;
   - the helper's probe: `sudo /usr/libexec/kwinfo/kwinfo-helper probe` from the
     package, or `sudo ./target/release/kwinfo-helper probe` from a build;
   - `kwinfo-cli helper`;
   - `kwinfo-cli report`.

   A `sudo kwinfo-cli snapshot --out <dir>` from each machine would give real fixtures,
   though captures hold no processes or cgroups.
3. On the same machines, with the helper running, check M8's video work:
   - play a video in Firefox and in `mpv --hwdec=vaapi`, then run
     `kwinfo-cli video --duration 30s`;
   - transcode with Quick Sync, for example
     `ffmpeg -hwaccel qsv -c:v h264_qsv -i in.mp4 -c:v hevc_qsv out.mkv`, and compare
     the Video view's engine tiles with `sudo intel_gpu_top`;
   - check that the X1 Carbon shows both video engines (GPU Video Engine 1 and 2 Load).
4. Test on the i7-8700K and fix what it shows. Then ask about tagging `v0.1.0`.
