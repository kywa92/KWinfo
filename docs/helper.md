# The privileged helper

Some readings are root-only on Linux: the RAPL energy counters behind CPU power (since
CVE-2020-8694), model-specific registers, S.M.A.R.T. data, the GPU's performance
counters, other users' GPU use and the video libraries other users' processes load.
KWinfo itself never runs as root. `kwinfo-helper` reads those sources, and
nothing else, for it; it never writes to the hardware.

## What it reads

| Source | Rows | Needs |
|---|---|---|
| RAPL (`/sys/class/powercap/intel-rapl:*`) | CPU Package Power, IA Cores Power, GT Cores Power, DRAM Power, Platform Power | Intel, or AMD Zen 2 and later; the `intel_rapl_msr` driver |
| MSRs (`/dev/cpu/N/msr`) | Core #N VID, Core #N Power Limit Exceeded, Package Power Limit Exceeded, Package C2-C10 Residency | Intel; the `msr` module (an install loads it at every boot) |
| S.M.A.R.T. (`smartctl -j`) | a "S.M.A.R.T.: <model>" group per drive: temperature, remaining life, failure and warning, power-on hours, power cycles, host reads and writes, reallocated, pending and uncorrectable sectors (ATA), available spare, media errors and unsafe shutdowns (NVMe) | smartmontools 7.0 or later |
| i915 PMU (`perf_event_open`) | GPU Core Load, Video Engine Load (and Video Engine 1 and 2 Load on GPUs with two video engines), Video Enhance Load, Copy Engine Load, RC6 Residency | an Intel GPU on the `i915` driver |
| GPU clients (`/proc/<pid>/fd` and `fdinfo`) | the Services view's GPU and GPU Memory columns and the Video view's engine loads for every process, not only yours, and the GPU group's GPU Memory Used | `CAP_SYS_PTRACE`; on `i915`, engine time from Linux 5.19 and memory from 6.8 |
| Process libraries (`/proc/<pid>/maps`) | the Video view's method (Quick Sync, VA-API, Vulkan Video, ...) for other users' processes, such as a media server's | `CAP_SYS_PTRACE` |

RAPL and MSR rows join the CPU group, and PMU rows the GPU group, of the unprivileged
backends. Power is averaged over at least 250 ms and raw energy counters never leave the
helper. Drives are told apart by a hash of their serial number, which is never shown or
logged. Sleeping disks are queried with `-n standby`, so they stay asleep (and are tried
again every minute). Thermal throttling is not repeated: the `cpu` backend reads it from
the kernel's counters without root.

## How KWinfo reaches it

1. **System service** (recommended). The packages install it; for the AppImage or a build
   from source, Settings → Helper → *Install helper…* runs `pkexec kwinfo-helper install`
   once. D-Bus activation then starts the helper as root on KWinfo's first call, and it
   exits after two minutes without calls. polkit allows it for the active local session
   without a password (action `io.github.kywa92.KWinfo.read-sensors`); SSH and inactive
   sessions are refused.
2. **Session helper.** Settings → Helper → *Run for this session* runs
   `pkexec kwinfo-helper stdio`, which asks for an administrator password and lasts until
   KWinfo quits.

The toolbar's Helper button shows the state: green running, blue starting, grey not
installed (or not used, with the mock backend or `--replay`), orange a problem. Hover it
for details; click it for the Helper settings.

## What an install writes

`kwinfo-helper install` copies itself to `/usr/local/libexec/kwinfo/kwinfo-helper` and
writes:

| File | Purpose |
|---|---|
| `/etc/systemd/system/kwinfo-helper.service` | the service, sandboxed (read-only file system, no network, only `CAP_SYS_RAWIO`, `CAP_SYS_ADMIN`, `CAP_PERFMON` and `CAP_SYS_PTRACE`) |
| `/usr/share/dbus-1/system-services/io.github.kywa92.KWinfo.Helper.service` | D-Bus activation |
| `/etc/dbus-1/system.d/io.github.kywa92.KWinfo.Helper.conf` | only root may own the name |
| `/usr/share/polkit-1/actions/io.github.kywa92.KWinfo.policy` | who may read |
| `/etc/modules-load.d/kwinfo.conf` | loads `msr` at boot |

The list goes to `/usr/local/libexec/kwinfo/installed-files`;
`pkexec /usr/local/libexec/kwinfo/kwinfo-helper uninstall` (or *Uninstall helper…*)
removes exactly those files. An install refuses to shadow a packaged helper
(`/usr/libexec/kwinfo/kwinfo-helper`).

The Debian package installs the same files, rendered for
`/usr/libexec/kwinfo/kwinfo-helper`, in the places meant for packages: the unit in
`/usr/lib/systemd/system`, the D-Bus policy in `/usr/share/dbus-1/system.d` and the module
list in `/usr/lib/modules-load.d`. Installed over a local install, the package takes over
the two files at the same paths (the D-Bus activation file and the polkit action), and
`uninstall` then leaves them to it.

## Testing it on a machine

From a release build on the machine (`cargo build --release`):

```bash
sudo ./target/release/kwinfo-helper probe
```

prints every source the helper could open, why the others are missing, two rounds of
readings, and how many GPU clients it found. Through KWinfo's client, as a session helper (asks for a password):

```bash
./target/release/kwinfo-cli helper --session
```

Install the service, then check it the way KWinfo uses it:

```bash
pkexec "$PWD/target/release/kwinfo-helper" install
```

```bash
./target/release/kwinfo-cli helper
```

```bash
journalctl -b -u kwinfo-helper.service
```

`kwinfo-cli report` and Settings → General → *Save diagnostic report…* record the
helper's state and notes. `sudo kwinfo-cli snapshot --out <dir>` also captures the RAPL
counters and the i915 PMU's events for a fixture.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| "The msr kernel module is not loaded" | `sudo modprobe msr`; an install adds it to `/etc/modules-load.d`. |
| "smartctl is not installed" | `sudo apt install smartmontools` (or your distribution's package). |
| "polkit did not allow it (is a polkit authentication agent running?)" | `pkexec` needs an agent to ask for the password; GNOME and KDE have one, minimal window managers may not (start e.g. `lxpolkit`). |
| "The helper was refused" over SSH | polkit allows only the active local session, on purpose. |
| No RAPL rows | the CPU or kernel has no RAPL domains in `/sys/class/powercap`. |
| No GPU load rows | not an i915 GPU, or `perf_event_open` failed; see the note. AMD APUs report their load without the helper; the `xe` driver comes later. |
| The Video view shows no method for other users' processes | the helper is not running or is older than KWinfo; the line above the table says so. |
| The Services view says its GPU columns cover only your processes | the helper is not running, or it is older than KWinfo (install it again), or its unit lacks `CAP_SYS_PTRACE`; see the note. |

## Security notes

- The helper only reads files and registers and runs `smartctl`; it takes no paths or
  commands from its callers, and the requests are six fixed messages.
- `CAP_SYS_PTRACE` lets the helper list other processes' open files, read their
  `fdinfo` and, for `VideoLibraries`, read the list of files mapped into them
  (`/proc/<pid>/maps`). The `ptrace()` system call stays outside its system call filter,
  so it cannot attach to a process. The capability would also let it open a process's
  `/proc/<pid>/mem`; the helper never does, and it takes no paths from its callers. A
  `DrmClients` answer carries, per GPU client, its cgroup (which `/proc/<pid>/cgroup`
  shows every user anyway), its GPU, engine counters, resident memory and the id of the
  process that holds it (every user can list process ids): no names or command lines.
- `VideoLibraries` takes up to 64 process ids and returns, for each, only what its
  loaded libraries say about video: the VA-API driver's name (`iHD`, `radeonsi`), whether
  the Quick Sync, VDPAU, Vulkan, NVIDIA or OpenCL runtime is loaded, and the names of
  codec plugins and software codec libraries (`gst:x264`, `dav1d`). Never paths,
  addresses or the map itself. Every user can already read a process's command line.
- polkit decides per caller; D-Bus answers go to the caller only (the helper sends no
  broadcast signals, which every local user could receive).
- A session helper started from an AppImage is first copied to `$XDG_RUNTIME_DIR/kwinfo/`
  because root cannot read the user's FUSE mount; another process of the same user could
  swap that copy before root runs it. The installed service has no such window.
