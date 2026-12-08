//! Video work (PLAN.md section 3.9): which processes decode, encode or transcode video,
//! how (Quick Sync, VA-API, Vulkan Video, VDPAU, NVIDIA, or on the CPU), on which GPU
//! engines, and how much they use.
//!
//! Three sources, each with its limits:
//!
//! - The GPU clients' engine time ([`crate::services::gpu_clients`]) is what a
//!   process's GPU work costs, per engine. Intel counts decoding and encoding together on
//!   its video engines; AMD counts them apart.
//! - The command line ([`analysis`]) is what ffmpeg, GStreamer or HandBrake was asked to
//!   do: the only source of decode versus encode on Intel, and of the codecs.
//! - The loaded libraries ([`libraries`], from `/proc/<pid>/maps`) are the video API a
//!   process set up and the codec plugins a GStreamer or VLC pipeline loaded. A library
//!   says what a process can do, not what it does, so libraries only name the method of
//!   work that the engines or the CPU show.
//!
//! The [`tracker`] puts them together once per tick into a [`VideoTable`], which the
//! services backend publishes next to the Services table.

pub mod analysis;
pub mod libraries;
pub mod log;
pub(crate) mod mock;
pub(crate) mod tracker;

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::services::{ENGINE_KEY_PREFIX, GPU_MEMORY_KEY, GpuScope};

/// How video is decoded, encoded or processed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Method {
    /// Intel Quick Sync Video, through oneVPL or the Media SDK.
    QuickSync,
    /// VA-API: Intel's iHD or i965 driver, AMD's radeonsi.
    Vaapi,
    /// Vulkan Video.
    Vulkan,
    /// VDPAU, which only decodes.
    Vdpau,
    /// NVIDIA's NVENC and NVDEC.
    Nvidia,
    /// OpenCL filters on the GPU, such as tone mapping.
    OpenCl,
    /// The GPU, through an API KWinfo could not tell.
    Gpu,
    /// The CPU.
    Software,
}

impl Method {
    /// The Method column: "Quick Sync", "VA-API", "Software".
    pub fn label(self) -> &'static str {
        match self {
            Method::QuickSync => "Quick Sync",
            Method::Vaapi => "VA-API",
            Method::Vulkan => "Vulkan Video",
            Method::Vdpau => "VDPAU",
            Method::Nvidia => "NVENC/NVDEC",
            Method::OpenCl => "OpenCL",
            Method::Gpu => "GPU",
            Method::Software => "Software",
        }
    }

    pub fn is_hardware(self) -> bool {
        self != Method::Software
    }
}

/// What a process does with video.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Operation {
    Decode,
    Encode,
    /// Decoding and encoding again.
    Transcode,
    /// Only scaling, colour conversion, deinterlacing or tone mapping.
    Processing,
    /// A video engine is busy, but nothing tells whether it decodes or encodes: Intel
    /// counts both on the same engine.
    Unknown,
}

impl Operation {
    /// The Operation column.
    pub fn label(self) -> &'static str {
        match self {
            Operation::Decode => "Decode",
            Operation::Encode => "Encode",
            Operation::Transcode => "Transcode",
            Operation::Processing => "Processing",
            Operation::Unknown => "Decode or encode",
        }
    }

    /// The operation of a process that decodes, encodes, or both.
    pub fn of(decodes: bool, encodes: bool) -> Option<Operation> {
        match (decodes, encodes) {
            (true, true) => Some(Operation::Transcode),
            (true, false) => Some(Operation::Decode),
            (false, true) => Some(Operation::Encode),
            (false, false) => None,
        }
    }
}

/// Figures over a session so far: averages and peaks of the video engine load and of
/// the CPU share.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SessionStats {
    pub video_avg: Option<f64>,
    pub video_peak: Option<f64>,
    pub cpu_avg: Option<f64>,
    pub cpu_peak: Option<f64>,
}

/// One process doing video work, as of the latest tick.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoRow {
    pub pid: u32,
    /// The service or app the process belongs to, as a services key
    /// (`system:jellyfin.service`), for pinning; `None` outside any unit.
    pub service: Option<Arc<str>>,
    /// The app or service by name: "Jellyfin", "Firefox".
    pub app: String,
    /// The process: "ffmpeg", "Plex Transcoder", "Media decoder".
    pub process: String,
    /// The owner, by name.
    pub user: Option<String>,
    pub operation: Operation,
    /// Whether the operation is the app's usual one (a player decodes) rather than read
    /// from its command line or its engines.
    pub guessed: bool,
    pub decode: Option<Method>,
    pub encode: Option<Method>,
    /// Hardware filters: scaling, tone mapping.
    pub filters: Option<Method>,
    /// The hardware video API the process set up, when its video engines are busy:
    /// what the Method column shows when decode and encode cannot be told apart.
    pub api: Option<Method>,
    /// Codec families read and written, "H.264 → HEVC"; empty when not known.
    pub codecs: String,
    /// The GPU's device id and name, for a process using one.
    pub gpu: Option<(String, String)>,
    /// Load per engine of the process's GPU clients, busiest first: ("Video", 38.0).
    pub engines: Vec<(String, f64)>,
    /// Load of its busiest video engine (Video, Video Enhance, Decode, Encode, JPEG), in
    /// percent; `None` without GPU client data for the process.
    pub video_load: Option<f64>,
    /// Share of all CPUs, in percent; `None` on the process's first tick.
    pub cpu: Option<f64>,
    /// How long it has been doing video work.
    pub active_for: Duration,
    pub stats: SessionStats,
    /// No video work for a few seconds: shown until the session ends.
    pub idle: bool,
    /// The command line, for the tooltip and "Copy command line".
    pub command: String,
}

impl VideoRow {
    /// Every method the row uses, decode first: for the Method column.
    pub fn methods(&self) -> Vec<Method> {
        let mut methods = Vec::new();
        for method in [self.decode, self.filters, self.encode, self.api]
            .into_iter()
            .flatten()
        {
            if !methods.contains(&method) {
                methods.push(method);
            }
        }
        methods
    }

    /// "Quick Sync", "VA-API → Quick Sync", "Software".
    pub fn method_text(&self) -> String {
        let methods = self.methods();
        if methods.is_empty() {
            return "Unknown".to_string();
        }
        methods
            .iter()
            .map(|m| m.label())
            .collect::<Vec<_>>()
            .join(" + ")
    }

    pub fn uses_hardware(&self) -> bool {
        self.methods().iter().any(|m| m.is_hardware())
    }

    pub fn uses_software(&self) -> bool {
        self.methods().contains(&Method::Software)
    }

    /// The name as lists show it: "ffmpeg (Jellyfin)".
    pub fn display_name(&self) -> String {
        if self.app.is_empty() || self.app == self.process {
            self.process.clone()
        } else {
            format!("{} ({})", self.process, self.app)
        }
    }
}

/// A video session that ended: a process stopped its video work, or exited.
#[derive(Clone, Debug, PartialEq)]
pub struct FinishedSession {
    /// Numbered from 1 in the order the sessions ended since KWinfo started, so that
    /// the log can tell the new ones.
    pub id: u64,
    pub pid: u32,
    pub app: String,
    pub process: String,
    pub user: Option<String>,
    pub operation: Operation,
    pub method: String,
    pub codecs: String,
    pub gpu: Option<String>,
    pub started: SystemTime,
    pub ended: SystemTime,
    pub stats: SessionStats,
    pub command: String,
}

impl FinishedSession {
    pub fn duration(&self) -> Duration {
        self.ended.duration_since(self.started).unwrap_or_default()
    }
}

/// Whether a GPU group's channel belongs with its video engines, as the Video view and
/// `kwinfo-cli video` show them: an engine's load (from the helper's counters, the GPU
/// clients or AMD's firmware), the video clocks, the GPU clock and RC6 residency.
pub fn is_engine_channel(key: &str) -> bool {
    key.starts_with("pmu.")
        || (key.starts_with(ENGINE_KEY_PREFIX) && key != GPU_MEMORY_KEY)
        // The amd_gpu backend's rows, and amdgpu's own clock sensor.
        || matches!(
            key,
            "amdgpu.busy" | "amdgpu.vcn" | "amdgpu.vclk" | "amdgpu.dclk" | "amdgpu.freq1_input"
        )
        // Intel's actual clock, per GT: gt1 is the media GT on Meteor Lake.
        || (key.starts_with("gt") && key.ends_with(".act_freq"))
}

/// How many ended sessions the table keeps.
pub const SESSIONS_KEPT: usize = 50;

/// What the Video view shows, as of one tick.
#[derive(Clone, Debug, Default)]
pub struct VideoTable {
    /// The processes doing video work, in no particular order; the view sorts them.
    pub rows: Vec<VideoRow>,
    /// Sessions that ended, latest first, at most [`SESSIONS_KEPT`].
    pub sessions: Vec<FinishedSession>,
    /// Whose processes the GPU figures cover.
    pub gpu_scope: GpuScope,
    /// Whether other users' processes' libraries could be read (through the helper or as
    /// root), so that their methods are known.
    pub all_libraries: bool,
    /// Why rows or figures are missing, for the view's status line.
    pub notes: Vec<String>,
    /// When the table was collected; `None` before the first tick, or while nothing
    /// asks for video figures.
    pub taken_at: Option<Instant>,
}

impl VideoTable {
    /// Share of all CPUs that software video work uses, in percent.
    pub fn software_cpu(&self) -> f64 {
        self.rows
            .iter()
            .filter(|r| r.uses_software() && !r.idle)
            .filter_map(|r| r.cpu)
            .fold(0.0, |sum, cpu| sum + cpu)
    }

    /// Processes doing video work on the CPU and on a GPU.
    pub fn counts(&self) -> (usize, usize) {
        let active = || self.rows.iter().filter(|r| !r.idle);
        (
            active().filter(|r| r.uses_software()).count(),
            active().filter(|r| r.uses_hardware()).count(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_channels_are_loads_and_clocks_not_sensors() {
        for key in [
            "pmu.video",
            "pmu.video1",
            "pmu.rc6_media",
            "clients.enc",
            "amdgpu.vcn",
            "amdgpu.dclk",
            "amdgpu.freq1_input",
            "gt1.act_freq",
        ] {
            assert!(is_engine_channel(key), "{key}");
        }
        for key in [
            GPU_MEMORY_KEY,
            "amdgpu.temp1_input",
            "amdgpu.power1_input",
            "gt0.max_freq",
            "temp",
        ] {
            assert!(!is_engine_channel(key), "{key}");
        }
    }
}
