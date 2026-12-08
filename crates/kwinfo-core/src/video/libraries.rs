//! Video libraries in a process's memory map (`/proc/<pid>/maps`), reduced to what they
//! say about video work.
//!
//! Only libraries loaded on demand show work being set up: a VA-API driver
//! (`iHD_drv_video.so`, `radeonsi_drv_video.so`), the Quick Sync runtime (`libmfx-gen.so`
//! for oneVPL, `libmfxhw64.so` for the older Media SDK), a VDPAU driver, NVIDIA's encode
//! and decode libraries, an OpenCL driver, and GStreamer's and VLC's codec plugins.
//! Codec libraries linked into a program (`libx264`, `libdav1d`, `libavcodec`) only say
//! what it could do.
//!
//! Reading another user's map takes `CAP_SYS_PTRACE`. The helper reads it for KWinfo
//! and returns these findings, never the map itself.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::Method;
use super::analysis::{Part, family_in};

/// What a process's loaded libraries say about its video work.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Libraries {
    /// VA-API drivers loaded: `iHD`, `i965`, `radeonsi`, `nvidia`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub va_drivers: Vec<String>,
    /// The Quick Sync runtime: `libmfx-gen` (oneVPL) or `libmfxhw64` (Media SDK).
    #[serde(default, skip_serializing_if = "is_false")]
    pub quick_sync: bool,
    /// A VDPAU driver (`libvdpau_radeonsi.so`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub vdpau: bool,
    /// A Vulkan driver for a GPU (`libvulkan_intel.so`, `libvulkan_radeon.so`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub vulkan: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub nvenc: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub nvdec: bool,
    /// An OpenCL driver (Intel's `libigdrcl.so`, Mesa's rusticl).
    #[serde(default, skip_serializing_if = "is_false")]
    pub opencl: bool,
    /// Codec plugins loaded on demand, which are in use: `gst:x264`, `vlc:avcodec`,
    /// `firefox:avcodec`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<String>,
    /// Software codec libraries linked in, which it could use: `x264`, `dav1d`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub codecs: Vec<String>,
}

/// Software codec libraries by file name prefix.
const CODEC_LIBRARIES: [(&str, &str); 15] = [
    ("libx264.so", "x264"),
    ("libx265.so", "x265"),
    ("libSvtAv1Enc.so", "svt-av1"),
    ("libSvtAv1Dec.so", "svt-av1"),
    ("librav1e.so", "rav1e"),
    ("libaom.so", "aom"),
    ("libdav1d.so", "dav1d"),
    ("libvpx.so", "vpx"),
    ("libopenh264.so", "openh264"),
    ("libde265.so", "libde265"),
    ("libkvazaar.so", "kvazaar"),
    ("libtheora", "theora"),
    ("libxvidcore.so", "xvid"),
    ("libavcodec.so", "libavcodec"),
    ("libffmpeg.so", "libavcodec"),
];

/// OpenCL drivers (not the loader, `libOpenCL.so`, which every OpenCL program has).
const OPENCL_DRIVERS: [&str; 5] = [
    "libigdrcl.so",
    "libamdocl64.so",
    "libMesaOpenCL.so",
    "libRusticlOpenCL.so",
    "libnvidia-opencl.so",
];

/// The file of a mapping: the sixth field of a `maps` line, if it is a path.
fn mapped_path(line: &str) -> Option<&str> {
    let mut rest = line;
    for _ in 0..5 {
        rest = rest.trim_start();
        rest = &rest[rest.find(char::is_whitespace)?..];
    }
    let path = rest.trim();
    let path = path.strip_suffix(" (deleted)").unwrap_or(path);
    path.starts_with('/').then_some(path)
}

fn push_unique(list: &mut Vec<String>, item: &str) {
    if !list.iter().any(|i| i == item) {
        list.push(item.to_string());
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Libraries {
    /// Reads a `maps` file.
    pub fn parse(maps: &str) -> Libraries {
        let mut found = Libraries::default();
        let mut seen = HashSet::new();
        for path in maps.lines().filter_map(mapped_path) {
            if seen.insert(path) {
                found.add(path);
            }
        }
        found
    }

    fn add(&mut self, path: &str) {
        let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
        if let Some(driver) = file.strip_suffix("_drv_video.so") {
            push_unique(&mut self.va_drivers, driver);
        } else if file.starts_with("libmfx-gen.so") || file.starts_with("libmfxhw") {
            self.quick_sync = true;
        } else if file.starts_with("libvdpau_") {
            self.vdpau = true;
        } else if file.starts_with("libvulkan_") && !file.starts_with("libvulkan_lvp") {
            self.vulkan = true;
        } else if file.starts_with("libnvidia-encode.so") {
            self.nvenc = true;
        } else if file.starts_with("libnvcuvid.so") {
            self.nvdec = true;
        } else if OPENCL_DRIVERS.iter().any(|d| file.starts_with(d)) {
            self.opencl = true;
        } else if dir.ends_with("/gstreamer-1.0")
            && let Some(name) = file
                .strip_prefix("libgst")
                .and_then(|f| f.strip_suffix(".so"))
        {
            push_unique(&mut self.plugins, &format!("gst:{name}"));
        } else if dir.contains("/vlc/plugins")
            && let Some(name) = file
                .strip_prefix("lib")
                .and_then(|f| f.strip_suffix("_plugin.so"))
        {
            push_unique(&mut self.plugins, &format!("vlc:{name}"));
        } else if file == "libmozavcodec.so" {
            push_unique(&mut self.plugins, "firefox:avcodec");
        } else if let Some(&(_, codec)) = CODEC_LIBRARIES.iter().find(|(p, _)| file.starts_with(p))
        {
            push_unique(&mut self.codecs, codec);
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Libraries::default()
    }

    /// The hardware video API these libraries set up, the most specific first:
    /// Quick Sync (which runs on VA-API underneath), NVIDIA, VA-API, VDPAU.
    pub fn hardware_method(&self) -> Option<Method> {
        if self.quick_sync
            || self
                .plugins
                .iter()
                .any(|p| p == "gst:qsv" || p == "gst:msdk")
        {
            Some(Method::QuickSync)
        } else if self.nvenc || self.nvdec || self.plugins.iter().any(|p| p == "gst:nvcodec") {
            Some(Method::Nvidia)
        } else if !self.va_drivers.is_empty()
            || self
                .plugins
                .iter()
                .any(|p| matches!(p.as_str(), "gst:va" | "gst:vaapi") || p.starts_with("vlc:vaapi"))
        {
            Some(Method::Vaapi)
        } else if self.vdpau {
            Some(Method::Vdpau)
        } else {
            None
        }
    }

    /// The software codec work the loaded plugins show: the decode family and the
    /// encode family (`Some("")` when the plugin codes no one family), or `None`.
    pub fn software_plugins(&self) -> (Option<&'static str>, Option<&'static str>) {
        let mut decode = None;
        let mut encode = None;
        for plugin in &self.plugins {
            let Some((part, family)) = plugin_work(plugin) else {
                continue;
            };
            match part {
                Some(Part::Decode) => decode = decode.or(Some(family)),
                Some(Part::Encode) => encode = encode.or(Some(family)),
                _ => decode = decode.or(Some(family)),
            }
        }
        (decode, encode)
    }
}

/// What a software codec plugin does: decodes, encodes or either (`None`), and its
/// codec family ("" for many). `None` for plugins that are not software codecs.
fn plugin_work(plugin: &str) -> Option<(Option<Part>, &'static str)> {
    let (host, name) = plugin.split_once(':')?;
    Some(match (host, name) {
        ("gst", "x264" | "x265" | "svtav1" | "rav1e" | "rsrav1e") | ("vlc", "x264" | "x265") => {
            (Some(Part::Encode), family_in(name).unwrap_or("AV1"))
        }
        ("gst", "dav1d" | "rsdav1d") | ("vlc", "dav1d") => (Some(Part::Decode), "AV1"),
        ("gst", "libde265") => (Some(Part::Decode), "HEVC"),
        ("gst", "jpeg") => (None, "MJPEG"),
        ("gst", "vpx") | ("vlc", "vpx") => (None, "VP8/VP9"),
        ("gst", "openh264") => (None, "H.264"),
        ("gst", "aom") | ("vlc", "aom") => (None, "AV1"),
        ("gst", "theora") | ("vlc", "theora") => (None, "Theora"),
        ("gst", "libav") | ("vlc", "avcodec") | ("firefox", "avcodec") => (Some(Part::Decode), ""),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const JELLYFIN_QSV: &str = "\
5581a2c3e000-5581a2c40000 r--p 00000000 103:02 1311 /usr/lib/jellyfin-ffmpeg/ffmpeg
7f1c40000000-7f1c40021000 rw-p 00000000 00:00 0
7f1c4a000000-7f1c4a400000 r-xp 00000000 103:02 2101 /usr/lib/jellyfin-ffmpeg/lib/libavcodec.so.61
7f1c4a400000-7f1c4a600000 r-xp 00000000 103:02 2102 /usr/lib/jellyfin-ffmpeg/lib/libx264.so.164
7f1c4b000000-7f1c4b100000 r-xp 00000000 103:02 2103 /usr/lib/x86_64-linux-gnu/libva.so.2.2200.0
7f1c4c000000-7f1c4c900000 r-xp 00000000 103:02 2104 /usr/lib/jellyfin-ffmpeg/lib/dri/iHD_drv_video.so
7f1c4c900000-7f1c4c9a0000 r--p 00900000 103:02 2104 /usr/lib/jellyfin-ffmpeg/lib/dri/iHD_drv_video.so
7f1c4d000000-7f1c4d300000 r-xp 00000000 103:02 2105 /usr/lib/jellyfin-ffmpeg/lib/libmfx-gen.so.1.2.13
7f1c4e000000-7f1c4e100000 r-xp 00000000 103:02 2106 /usr/lib/jellyfin-ffmpeg/lib/libvpl.so.2.13
7ffd1c000000-7ffd1c021000 rw-p 00000000 00:00 0                          [stack]
";

    #[test]
    fn finds_the_quick_sync_runtime_and_the_va_driver() {
        let libs = Libraries::parse(JELLYFIN_QSV);
        assert_eq!(libs.va_drivers, ["iHD"]);
        assert!(libs.quick_sync && !libs.vdpau && !libs.opencl);
        assert_eq!(libs.codecs, ["libavcodec", "x264"]);
        assert!(libs.plugins.is_empty());
        assert_eq!(libs.hardware_method(), Some(Method::QuickSync));
    }

    #[test]
    fn plugins_show_work_in_use() {
        let maps = "\
7f00 r-xp 0 103:02 1 /usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstva.so
7f01 r-xp 0 103:02 2 /usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstx264.so
7f02 r-xp 0 103:02 3 /usr/lib/x86_64-linux-gnu/vlc/plugins/codec/libavcodec_plugin.so
7f03 r-xp 0 103:02 4 /usr/lib/x86_64-linux-gnu/dri/radeonsi_drv_video.so (deleted)
7f04 r-xp 0 103:02 5 /usr/lib/x86_64-linux-gnu/libvulkan_radeon.so
7f05 r-xp 0 103:02 6 /usr/lib/x86_64-linux-gnu/libvulkan_lvp.so
7f06 r-xp 0 103:02 7 /usr/lib/x86_64-linux-gnu/libRusticlOpenCL.so.1
";
        let libs = Libraries::parse(maps);
        assert_eq!(libs.plugins, ["gst:va", "gst:x264", "vlc:avcodec"]);
        assert_eq!(libs.va_drivers, ["radeonsi"]);
        assert!(libs.vulkan && libs.opencl);
        assert_eq!(libs.hardware_method(), Some(Method::Vaapi));
        assert_eq!(libs.software_plugins(), (Some(""), Some("H.264")));

        let firefox = Libraries::parse("7f00 r-xp 0 0:1 9 /usr/lib/firefox/libmozavcodec.so\n");
        assert_eq!(firefox.software_plugins(), (Some(""), None));
        assert_eq!(firefox.hardware_method(), None);
        assert!(Libraries::parse("").is_empty());
    }

    #[test]
    fn round_trips_through_json() {
        let libs = Libraries::parse(JELLYFIN_QSV);
        let json = serde_json::to_string(&libs).unwrap();
        assert!(!json.contains("plugins"));
        assert_eq!(serde_json::from_str::<Libraries>(&json).unwrap(), libs);
        assert_eq!(
            serde_json::from_str::<Libraries>("{}").unwrap(),
            Libraries::default()
        );
    }
}
