//! What a command line says about a process's video work.
//!
//! - ffmpeg, and the builds that Jellyfin, Emby and Plex ("Plex Transcoder") run.
//!   Options apply to the file that follows them, so codec options before an `-i` pick
//!   decoders and those before an output file pick encoders. Encoder names carry the
//!   method (`hevc_qsv`, `h264_vaapi`, `libx264`), `-hwaccel` names the decoding method,
//!   and `-hwaccel auto` leaves it to the engines to tell.
//! - GStreamer's `gst-launch-1.0`: the element names (`vah264dec`, `qsvh265enc`,
//!   `x264enc`).
//! - HandBrakeCLI's `--encoder` and `--enable-hw-decoding`.
//! - Tools for one codec: x264, x265, SvtAv1EncApp, rav1e, aomenc, vpxenc, kvazaar and
//!   dav1d.
//! - Other apps by name, with the work they usually do: players decode, screen
//!   recorders encode. Firefox's media decoder (RDD) process only decodes; the GPU
//!   process of a Chromium-based browser may do either.

use super::Method;

/// What kind of video program a process is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Decodes for playback: mpv, VLC, Firefox's media decoder.
    Player,
    /// Encodes what it captures: OBS Studio, Sunshine, screen recorders.
    Recorder,
    /// Decodes and encodes again: HandBrake, ffmpeg.
    Transcoder,
    /// Encodes only: x265, SvtAv1EncApp.
    Encoder,
    /// Decodes only: dav1d.
    Decoder,
    /// May do any of it: a browser's GPU process, a video editor.
    Any,
}

impl Role {
    /// Whether the role decodes and whether it encodes, as far as the role says.
    pub fn work(self) -> (bool, bool) {
        match self {
            Role::Player | Role::Decoder => (true, false),
            Role::Recorder | Role::Encoder => (false, true),
            Role::Transcoder => (true, true),
            Role::Any => (false, false),
        }
    }
}

/// What a command line says about a process's video work.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Analysis {
    /// The process as the Video view names it: "ffmpeg", "HandBrake", "Media decoder".
    pub process: Option<String>,
    pub role: Option<Role>,
    /// Whether the command line spells the work out (ffmpeg, gst-launch-1.0,
    /// HandBrakeCLI, tools for one codec), rather than the work being the role's usual.
    pub explicit: bool,
    pub decode: Option<Method>,
    pub encode: Option<Method>,
    pub filters: Option<Method>,
    /// Decoding on whatever works (`-hwaccel auto`, `decodebin`): the engines tell
    /// whether that is the GPU or the CPU.
    pub decode_auto: bool,
    /// Codec families read and written: "H.264", "HEVC".
    pub inputs: Vec<&'static str>,
    pub outputs: Vec<&'static str>,
}

impl Analysis {
    pub fn decodes(&self) -> bool {
        self.decode.is_some() || self.decode_auto
    }

    pub fn encodes(&self) -> bool {
        self.encode.is_some()
    }

    /// Whether the command line asks for any video work.
    pub fn works(&self) -> bool {
        self.decodes() || self.encodes() || self.filters.is_some()
    }

    /// The codecs as the view shows them: "H.264 → HEVC", "AV1", "→ HEVC".
    pub fn codecs(&self) -> String {
        let inputs = self.inputs.join(", ");
        let outputs = self.outputs.join(", ");
        match (inputs.is_empty(), outputs.is_empty()) {
            (true, true) => String::new(),
            (false, true) => inputs,
            (true, false) if self.decodes() => format!("→ {outputs}"),
            (true, false) => outputs,
            (false, false) => format!("{inputs} → {outputs}"),
        }
    }
}

/// Apps known by their program name, the work they usually do, and how the view names
/// them.
const APPS: &[(&str, Role, &str)] = &[
    ("mpv", Role::Player, "mpv"),
    ("vlc", Role::Player, "VLC"),
    ("totem", Role::Player, "Videos"),
    ("showtime", Role::Player, "Showtime"),
    ("celluloid", Role::Player, "Celluloid"),
    ("clapper", Role::Player, "Clapper"),
    ("haruna", Role::Player, "Haruna"),
    ("smplayer", Role::Player, "SMPlayer"),
    ("kodi.bin", Role::Player, "Kodi"),
    ("kodi", Role::Player, "Kodi"),
    ("mplayer", Role::Player, "MPlayer"),
    ("ffplay", Role::Player, "ffplay"),
    ("gst-play-1.0", Role::Player, "gst-play-1.0"),
    ("parole", Role::Player, "Parole"),
    ("dragon", Role::Player, "Dragon Player"),
    ("jellyfinmediaplayer", Role::Player, "Jellyfin Media Player"),
    ("ffmpegthumbnailer", Role::Decoder, "ffmpegthumbnailer"),
    ("obs", Role::Recorder, "OBS Studio"),
    ("sunshine", Role::Recorder, "Sunshine"),
    ("gpu-screen-recorder", Role::Recorder, "GPU Screen Recorder"),
    ("wf-recorder", Role::Recorder, "wf-recorder"),
    ("kooha", Role::Recorder, "Kooha"),
    (
        "simplescreenrecorder",
        Role::Recorder,
        "SimpleScreenRecorder",
    ),
    ("vokoscreenNG", Role::Recorder, "vokoscreenNG"),
    ("ghb", Role::Transcoder, "HandBrake"),
    ("melt", Role::Transcoder, "melt"),
    ("kdenlive", Role::Any, "Kdenlive"),
    ("shotcut", Role::Any, "Shotcut"),
    ("pitivi", Role::Any, "Pitivi"),
];

/// Tools for one codec: program, role, codec family.
const CODEC_TOOLS: &[(&str, Role, &str)] = &[
    ("x264", Role::Encoder, "H.264"),
    ("x265", Role::Encoder, "HEVC"),
    ("SvtAv1EncApp", Role::Encoder, "AV1"),
    ("rav1e", Role::Encoder, "AV1"),
    ("aomenc", Role::Encoder, "AV1"),
    ("vpxenc", Role::Encoder, "VP9"),
    ("kvazaar", Role::Encoder, "HEVC"),
    ("dav1d", Role::Decoder, "AV1"),
];

/// Analyses a process's command line, split at its NUL bytes. `comm`, the kernel's
/// name for the process, stands in for the program when the command line is empty.
pub fn analyze(args: &[String], comm: &str) -> Analysis {
    // Chromium's zygote children rewrite their command line into one string.
    let split: Vec<String>;
    let args = if args.len() == 1 && args[0].contains(" -") {
        split = args[0].split_whitespace().map(str::to_string).collect();
        &split[..]
    } else {
        args
    };
    let program = args.first().map_or(comm, |a| basename(a));
    let program = if program.is_empty() { comm } else { program };

    if is_ffmpeg(program) {
        return ffmpeg(args, program);
    }
    if program == "gst-launch-1.0" {
        return gstreamer(args);
    }
    if program.eq_ignore_ascii_case("HandBrakeCLI") {
        return handbrake(args);
    }
    if let Some(&(name, role, family)) = CODEC_TOOLS.iter().find(|(name, ..)| *name == program) {
        let family = if name == "vpxenc" && args.iter().any(|a| a == "--codec=vp8") {
            "VP8"
        } else {
            family
        };
        let (decodes, encodes) = role.work();
        return Analysis {
            process: Some(name.to_string()),
            role: Some(role),
            explicit: true,
            decode: decodes.then_some(Method::Software),
            encode: encodes.then_some(Method::Software),
            inputs: if decodes { vec![family] } else { Vec::new() },
            outputs: if encodes { vec![family] } else { Vec::new() },
            ..Analysis::default()
        };
    }
    if args.iter().any(|a| a == "-contentproc") && args.last().is_some_and(|a| a == "rdd") {
        return Analysis {
            process: Some("Media decoder".to_string()),
            role: Some(Role::Player),
            ..Analysis::default()
        };
    }
    if args.iter().any(|a| a == "--type=gpu-process") {
        return Analysis {
            process: Some("GPU process".to_string()),
            role: Some(Role::Any),
            ..Analysis::default()
        };
    }
    if let Some(&(_, role, label)) = APPS.iter().find(|(name, ..)| *name == program) {
        return Analysis {
            process: Some(label.to_string()),
            role: Some(role),
            ..Analysis::default()
        };
    }
    Analysis::default()
}

/// `/usr/lib/jellyfin-ffmpeg/ffmpeg` → `ffmpeg`.
fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// ffmpeg, a versioned ffmpeg (`ffmpeg7`), or Plex's build.
fn is_ffmpeg(program: &str) -> bool {
    program == "Plex Transcoder"
        || program.strip_prefix("ffmpeg").is_some_and(|rest| {
            rest.chars()
                .all(|c| c.is_ascii_digit() || c == '-' || c == '.')
        })
}

/// A codec or coder name's family and method: `hevc_qsv` → ("HEVC", Quick Sync),
/// `libx264` → ("H.264", Software). `None` for anything but video (audio, subtitles).
pub fn codec(name: &str) -> Option<(&'static str, Method)> {
    const SUFFIXES: [(&str, Method); 8] = [
        ("_qsv", Method::QuickSync),
        ("_vaapi", Method::Vaapi),
        ("_vulkan", Method::Vulkan),
        ("_nvenc", Method::Nvidia),
        ("_cuvid", Method::Nvidia),
        ("_vdpau", Method::Vdpau),
        ("_v4l2m2m", Method::Gpu),
        ("_amf", Method::Gpu),
    ];
    let (base, method) = SUFFIXES
        .iter()
        .find_map(|&(suffix, method)| name.strip_suffix(suffix).map(|base| (base, method)))
        .unwrap_or((name, Method::Software));
    let family = match base {
        "h264" | "libx264" | "libx264rgb" | "libopenh264" => "H.264",
        "hevc" | "h265" | "libx265" | "libkvazaar" => "HEVC",
        "av1" | "libsvtav1" | "librav1e" | "libaom-av1" | "libaom" | "libdav1d" => "AV1",
        "vp9" | "libvpx-vp9" => "VP9",
        "vp8" | "libvpx" => "VP8",
        "mpeg2" | "mpeg2video" | "mpeg1video" => "MPEG-2",
        "mpeg4" | "libxvid" | "msmpeg4" | "msmpeg4v2" | "msmpeg4v3" => "MPEG-4",
        "mjpeg" | "jpeg" | "ljpeg" | "jpegls" => "MJPEG",
        "theora" | "libtheora" => "Theora",
        "prores" | "prores_ks" | "prores_aw" => "ProRes",
        "dnxhd" => "DNxHD",
        "ffv1" => "FFV1",
        "vc1" | "wmv3" => "VC-1",
        "h263" | "h263p" => "H.263",
        "png" | "apng" => "PNG",
        "webp" | "libwebp" | "libwebp_anim" => "WebP",
        _ => return None,
    };
    Some((family, method))
}

/// Options ffmpeg takes without a value, which could otherwise swallow the file name
/// that follows them.
const FFMPEG_FLAGS: &[&str] = &[
    "y",
    "n",
    "nostdin",
    "stdin",
    "hide_banner",
    "nostats",
    "stats",
    "re",
    "copyts",
    "start_at_zero",
    "shortest",
    "an",
    "vn",
    "sn",
    "dn",
    "benchmark",
    "benchmark_all",
    "xerror",
    "noautorotate",
    "autorotate",
    "noautoscale",
    "accurate_seek",
    "noaccurate_seek",
    "ignore_unknown",
    "copy_unknown",
    "report",
    "debug_ts",
];

/// Input formats that are raw frames (screen and camera capture, generated video):
/// nothing to decode.
const RAW_INPUTS: &[&str] = &[
    "kmsgrab",
    "x11grab",
    "xcbgrab",
    "fbdev",
    "lavfi",
    "rawvideo",
    "v4l2",
    "video4linux2",
];

fn is_option(arg: &str) -> bool {
    arg.strip_prefix('-')
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether an option names a video codec: `Some(true)` for one that names every
/// stream's or a stream by number (`-c`, `-codec:0`), where only a video codec's name
/// says it is about video.
fn video_codec_option(name: &str) -> Option<bool> {
    if name == "vcodec" {
        return Some(false);
    }
    let rest = name
        .strip_prefix("codec")
        .or_else(|| name.strip_prefix('c'))?;
    if rest.is_empty() {
        return Some(true);
    }
    match rest.strip_prefix(':')?.chars().next()? {
        'v' | 'V' => Some(false),
        c if c.is_ascii_digit() || c == '#' => Some(true),
        _ => None,
    }
}

/// The method of a hardware filter in a filter graph: `vpp_qsv` → Quick Sync.
fn filter_method(graph: &str) -> Option<Method> {
    let mut found: Option<Method> = None;
    for name in graph.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        let method = if name.ends_with("_qsv") {
            Method::QuickSync
        } else if name.ends_with("_vaapi") {
            Method::Vaapi
        } else if name.ends_with("_vulkan") || name == "libplacebo" {
            Method::Vulkan
        } else if name.ends_with("_cuda") || name.ends_with("_npp") {
            Method::Nvidia
        } else if name.ends_with("_opencl") {
            Method::OpenCl
        } else {
            continue;
        };
        // Quick Sync and VA-API name the engine best; OpenCL runs on the shaders.
        if found.is_none_or(|f| method < f) {
            found = Some(method);
        }
    }
    found
}

fn push_unique(list: &mut Vec<&'static str>, family: &'static str) {
    if !list.contains(&family) {
        list.push(family);
    }
}

/// What one output of ffmpeg does with video.
#[derive(Clone, Copy, PartialEq)]
enum Output {
    /// No video codec given: the format's default encoder, on the CPU.
    Default,
    /// `-c:v copy`: no decoding, no encoding.
    Copy,
    /// Decoded frames out, as with `-f rawvideo` or `-f null`.
    Raw,
    Encode(Option<&'static str>, Method),
    /// `-vn`.
    NoVideo,
}

type Options<'a> = Vec<(&'a str, Option<&'a str>)>;

fn ffmpeg(args: &[String], program: &str) -> Analysis {
    let mut inputs: Vec<Options<'_>> = Vec::new();
    let mut outputs: Vec<Options<'_>> = Vec::new();
    let mut options: Options<'_> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-i" {
            inputs.push(std::mem::take(&mut options));
            i += 2;
        } else if is_option(arg) {
            let name = &arg[1..];
            let value = args
                .get(i + 1)
                .map(String::as_str)
                .filter(|next| !FFMPEG_FLAGS.contains(&name) && !is_option(next));
            options.push((name, value));
            i += if value.is_some() { 2 } else { 1 };
        } else {
            outputs.push(std::mem::take(&mut options));
            i += 1;
        }
    }
    if !options.is_empty() {
        outputs.push(options);
    }

    let mut analysis = Analysis {
        process: Some(program.to_string()),
        role: Some(Role::Transcoder),
        explicit: true,
        ..Analysis::default()
    };

    // Filters may come anywhere (`-filter_complex` is global).
    for (name, value) in inputs.iter().chain(&outputs).flatten() {
        let is_filter = matches!(*name, "vf" | "filter_complex" | "lavfi")
            || name.starts_with("filter:v")
            || name.starts_with("filter:0");
        if is_filter
            && let Some(method) = value.and_then(filter_method)
            && analysis.filters.is_none_or(|f| method < f)
        {
            analysis.filters = Some(method);
        }
    }

    let mut hwaccel: Option<&str> = None;
    let mut decoder: Option<Method> = None;
    let mut all_raw = !inputs.is_empty();
    for input in &inputs {
        let mut raw = false;
        for &(name, value) in input {
            let Some(value) = value else { continue };
            if name == "f" && RAW_INPUTS.contains(&value) {
                raw = true;
            } else if name == "hwaccel" || name.starts_with("hwaccel:") {
                hwaccel = Some(value);
            } else if video_codec_option(name).is_some()
                && let Some((family, method)) = codec(value)
            {
                push_unique(&mut analysis.inputs, family);
                if method.is_hardware() {
                    decoder = Some(method);
                }
            } else if video_codec_option(name).is_some() && value == "rawvideo" {
                raw = true;
            }
        }
        all_raw &= raw;
    }

    let mut decodes = false;
    for output in &outputs {
        let mut kind = Output::Default;
        let mut format = None;
        for &(name, value) in output {
            if name == "vn" {
                kind = Output::NoVideo;
                break;
            }
            let Some(value) = value else { continue };
            if name == "f" {
                format = Some(value);
                continue;
            }
            let Some(by_number) = video_codec_option(name) else {
                continue;
            };
            kind = match (value, codec(value)) {
                ("copy", _) => Output::Copy,
                ("rawvideo" | "wrapped_avframe", _) => Output::Raw,
                (_, Some((family, method))) => Output::Encode(Some(family), method),
                // An encoder this list does not know, named for video.
                (_, None) if !by_number => Output::Encode(None, Method::Software),
                (_, None) => kind,
            };
        }
        if kind == Output::Default && matches!(format, Some("null" | "rawvideo")) {
            kind = Output::Raw;
        }
        match kind {
            Output::NoVideo | Output::Copy => {}
            Output::Raw => decodes = true,
            Output::Default => {
                decodes = true;
                analysis.encode.get_or_insert(Method::Software);
            }
            Output::Encode(family, method) => {
                decodes = true;
                if let Some(family) = family {
                    push_unique(&mut analysis.outputs, family);
                }
                if analysis.encode.is_none_or(|e| e == Method::Software) {
                    analysis.encode = Some(method);
                }
            }
        }
    }

    if decodes && !all_raw {
        analysis.decode = decoder.or(match hwaccel {
            Some("qsv") => Some(Method::QuickSync),
            Some("vaapi") => Some(Method::Vaapi),
            Some("vulkan") => Some(Method::Vulkan),
            Some("cuda" | "nvdec" | "cuvid") => Some(Method::Nvidia),
            Some("vdpau") => Some(Method::Vdpau),
            Some("drm" | "v4l2m2m") => Some(Method::Gpu),
            Some("auto") => None,
            _ => Some(Method::Software),
        });
        analysis.decode_auto = analysis.decode.is_none();
    }
    analysis
}

/// A GStreamer element's part in the pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Decode,
    Encode,
    Process,
}

/// The codec family an element or plugin name mentions: `vah265enc` → "HEVC".
pub fn family_in(name: &str) -> Option<&'static str> {
    const FAMILIES: [(&str, &str); 14] = [
        ("h264", "H.264"),
        ("x264", "H.264"),
        ("avc", "H.264"),
        ("h265", "HEVC"),
        ("x265", "HEVC"),
        ("hevc", "HEVC"),
        ("av1", "AV1"),
        ("vp9", "VP9"),
        ("vp8", "VP8"),
        ("mpeg2", "MPEG-2"),
        ("mpeg4", "MPEG-4"),
        ("jpeg", "MJPEG"),
        ("theora", "Theora"),
        ("vc1", "VC-1"),
    ];
    FAMILIES
        .iter()
        .find(|(needle, _)| name.contains(needle))
        .map(|&(_, family)| family)
}

/// A GStreamer element's part, method and codec family; `None` for anything that is
/// not a video decoder, encoder or hardware postprocessor. The method of an
/// autoplugging bin (`decodebin`, `playbin`) is `None`.
pub fn gst_element(name: &str) -> Option<(Part, Option<Method>, Option<&'static str>)> {
    let method = if name.starts_with("vaapi") || name.starts_with("va") {
        Method::Vaapi
    } else if name.starts_with("qsv") || name.starts_with("msdk") {
        Method::QuickSync
    } else if name.starts_with("nv") {
        Method::Nvidia
    } else if name.starts_with("vulkan") {
        Method::Vulkan
    } else if name.starts_with("v4l2") {
        Method::Gpu
    } else {
        Method::Software
    };
    if name.contains("decodebin") || name.starts_with("playbin") {
        return Some((Part::Decode, None, None));
    }
    if matches!(
        name,
        "vapostproc" | "vadeinterlace" | "vaapipostproc" | "qsvvpp" | "msdkvpp"
    ) {
        return Some((Part::Process, Some(method), None));
    }
    let part = if name.starts_with("avdec_") || name.ends_with("dec") {
        Part::Decode
    } else if name.starts_with("avenc_") || name.ends_with("enc") {
        Part::Encode
    } else {
        return None;
    };
    // Audio coders end in dec and enc too (`opusenc`, `avdec_aac`).
    let family = family_in(name)?;
    Some((part, Some(method), Some(family)))
}

fn gstreamer(args: &[String]) -> Analysis {
    let mut analysis = Analysis {
        process: Some("gst-launch-1.0".to_string()),
        role: Some(Role::Any),
        explicit: true,
        ..Analysis::default()
    };
    let elements = args
        .iter()
        .skip(1)
        .flat_map(|arg| arg.split_whitespace())
        .filter(|t| {
            t.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        });
    for element in elements {
        let Some((part, method, family)) = gst_element(element) else {
            continue;
        };
        match part {
            Part::Decode => {
                if let Some(family) = family {
                    push_unique(&mut analysis.inputs, family);
                }
                match method {
                    Some(method) => analysis.decode = Some(method),
                    None => analysis.decode_auto = analysis.decode.is_none(),
                }
            }
            Part::Encode => {
                if let Some(family) = family {
                    push_unique(&mut analysis.outputs, family);
                }
                analysis.encode = method;
            }
            Part::Process => analysis.filters = method,
        }
    }
    if analysis.decode.is_some() {
        analysis.decode_auto = false;
    }
    analysis
}

fn handbrake(args: &[String]) -> Analysis {
    let mut encoder = "x264";
    let mut hw_decoding = None;
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--encoder=") {
            encoder = value;
        } else if arg == "-e" || arg == "--encoder" {
            encoder = iter.next().unwrap_or(encoder);
        } else if let Some(value) = arg.strip_prefix("--enable-hw-decoding=") {
            hw_decoding = Some(value);
        } else if arg == "--enable-hw-decoding" {
            hw_decoding = iter.next();
        }
    }
    let lower = encoder.to_ascii_lowercase();
    let encode = if lower.starts_with("qsv_") {
        Method::QuickSync
    } else if lower.starts_with("nvenc_") {
        Method::Nvidia
    } else if lower.starts_with("vce_") || lower.starts_with("mf_") {
        Method::Gpu
    } else {
        Method::Software
    };
    let decode = match hw_decoding {
        Some("qsv") => Method::QuickSync,
        Some("nvdec") => Method::Nvidia,
        _ => Method::Software,
    };
    let family = family_in(&lower).or_else(|| lower.contains("ffv1").then_some("FFV1"));
    Analysis {
        process: Some("HandBrakeCLI".to_string()),
        role: Some(Role::Transcoder),
        explicit: true,
        decode: Some(decode),
        encode: Some(encode),
        outputs: family.into_iter().collect(),
        ..Analysis::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn jellyfin_quick_sync_transcode() {
        let a = analyze(
            &args(
                "/usr/lib/jellyfin-ffmpeg/ffmpeg -analyzeduration 200M -init_hw_device \
                 vaapi=va:,driver=iHD,kernel_driver=i915 -init_hw_device qsv=qs@va \
                 -filter_hw_device qs -hwaccel vaapi -hwaccel_output_format vaapi \
                 -noautorotate -i file:/media/film.mkv -noautoscale -map_metadata -1 \
                 -map 0:0 -map 0:1 -map -0:0 -codec:v:0 hevc_qsv -preset veryfast \
                 -b:v 9616000 -vf setparams=colorspace=bt709,hwmap=derive_device=qsv,\
                 format=qsv,vpp_qsv=w=1920:h=1080:format=nv12 -codec:a:0 libfdk_aac \
                 -ac 2 -copyts -avoid_negative_ts disabled -f hls -hls_time 3 -y \
                 /var/lib/jellyfin/transcodes/abc.m3u8",
            ),
            "ffmpeg",
        );
        assert_eq!(a.process.as_deref(), Some("ffmpeg"));
        assert!(a.explicit);
        assert_eq!(a.decode, Some(Method::Vaapi));
        assert_eq!(a.encode, Some(Method::QuickSync));
        assert_eq!(a.filters, Some(Method::QuickSync));
        assert_eq!(a.outputs, ["HEVC"]);
        assert_eq!(a.codecs(), "→ HEVC");
    }

    #[test]
    fn plex_names_streams_by_number() {
        let a = analyze(
            &[
                "/usr/lib/plexmediaserver/Plex Transcoder",
                "-codec:0",
                "h264",
                "-codec:1",
                "aac",
                "-hwaccel:0",
                "vaapi",
                "-hwaccel_device:0",
                "vaapi",
                "-i",
                "/data/movie.mkv",
                "-filter_complex",
                "[0:0]scale=w=1280:h=720,format=nv12,hwupload[0]",
                "-map",
                "[0]",
                "-codec:0",
                "h264_vaapi",
                "-b:0",
                "4000k",
                "-map",
                "0:1",
                "-codec:1",
                "aac",
                "-f",
                "dash",
                "dash",
            ]
            .map(String::from),
            "Plex Transcoder",
        );
        assert_eq!(a.process.as_deref(), Some("Plex Transcoder"));
        assert_eq!(a.decode, Some(Method::Vaapi));
        assert_eq!(a.encode, Some(Method::Vaapi));
        assert_eq!(a.codecs(), "H.264 → H.264");
    }

    #[test]
    fn software_remux_decode_only_and_capture() {
        let a = analyze(
            &args("ffmpeg -i in.mkv -c:v libx265 -crf 22 -c:a copy out.mkv"),
            "",
        );
        assert_eq!(
            (a.decode, a.encode),
            (Some(Method::Software), Some(Method::Software))
        );
        assert_eq!(a.outputs, ["HEVC"]);

        let remux = analyze(&args("ffmpeg -i in.mkv -c copy out.mp4"), "");
        assert!(!remux.works());

        // Frigate decoding a camera to raw frames.
        let a = analyze(
            &args(
                "ffmpeg -hide_banner -threads 2 -hwaccel vaapi -hwaccel_device \
                 /dev/dri/renderD128 -hwaccel_output_format yuv420p -i rtsp://cam/1 -r 5 \
                 -f rawvideo -pix_fmt yuv420p pipe:",
            ),
            "",
        );
        assert_eq!((a.decode, a.encode), (Some(Method::Vaapi), None));

        let a = analyze(
            &args(
                "ffmpeg -f kmsgrab -i - -vf hwmap=derive_device=vaapi,scale_vaapi=format=nv12 \
                 -c:v h264_vaapi out.mp4",
            ),
            "",
        );
        assert_eq!(
            (a.decode, a.filters, a.encode),
            (None, Some(Method::Vaapi), Some(Method::Vaapi))
        );

        // The default encoder of the format, and decoding on whatever works.
        let a = analyze(&args("ffmpeg7 -i in.webm out.mp4"), "");
        assert_eq!(
            (a.decode, a.encode),
            (Some(Method::Software), Some(Method::Software))
        );
        let a = analyze(&args("ffmpeg -hwaccel auto -i in.mp4 -f null -"), "");
        assert!(a.decode_auto && a.decode.is_none() && a.encode.is_none());
    }

    #[test]
    fn gstreamer_elements() {
        let a = analyze(
            &args(
                "gst-launch-1.0 filesrc location=in.mp4 ! qtdemux ! h264parse ! vah264dec ! \
                 vapostproc ! video/x-raw,format=NV12 ! vah265enc bitrate=4000 ! h265parse ! \
                 mp4mux ! filesink location=out.mp4",
            ),
            "gst-launch-1.0",
        );
        assert_eq!(
            (a.decode, a.filters, a.encode),
            (
                Some(Method::Vaapi),
                Some(Method::Vaapi),
                Some(Method::Vaapi)
            )
        );
        assert_eq!(a.codecs(), "H.264 → HEVC");

        let a = analyze(
            &args("gst-launch-1.0 uridecodebin uri=file:///a.mkv ! x264enc ! fakesink"),
            "",
        );
        assert!(a.decode_auto);
        assert_eq!(a.encode, Some(Method::Software));
        assert_eq!(gst_element("opusenc"), None);
        assert_eq!(
            gst_element("qsvav1enc"),
            Some((Part::Encode, Some(Method::QuickSync), Some("AV1")))
        );
        assert_eq!(
            gst_element("avdec_h264"),
            Some((Part::Decode, Some(Method::Software), Some("H.264")))
        );
    }

    #[test]
    fn handbrake_and_codec_tools() {
        let a = analyze(
            &args("HandBrakeCLI -i in.mkv -o out.mkv -e qsv_h265 --enable-hw-decoding qsv"),
            "",
        );
        assert_eq!(
            (a.decode, a.encode),
            (Some(Method::QuickSync), Some(Method::QuickSync))
        );
        assert_eq!(a.outputs, ["HEVC"]);
        let a = analyze(
            &args("HandBrakeCLI -i in -o out --encoder=svt_av1_10bit"),
            "",
        );
        assert_eq!(
            (a.decode, a.encode),
            (Some(Method::Software), Some(Method::Software))
        );
        assert_eq!(a.outputs, ["AV1"]);

        let a = analyze(&args("/usr/bin/SvtAv1EncApp -i in.y4m -b out.ivf"), "");
        assert_eq!((a.decode, a.encode), (None, Some(Method::Software)));
        assert_eq!(a.codecs(), "AV1");
    }

    #[test]
    fn apps_by_name_and_process_type() {
        let rdd = analyze(
            &args(
                "/usr/lib/firefox/firefox -contentproc -parentBuildID 20261201 \
                 -appDir /usr/lib/firefox/browser 3021 true rdd",
            ),
            "RDD Process",
        );
        assert_eq!(rdd.process.as_deref(), Some("Media decoder"));
        assert_eq!(rdd.role, Some(Role::Player));
        assert!(!rdd.explicit);

        // A zygote child's command line, rewritten into one string.
        let gpu = analyze(
            &["/opt/google/chrome/chrome --type=gpu-process --ozone-platform=wayland".into()],
            "chrome",
        );
        assert_eq!(gpu.role, Some(Role::Any));
        assert_eq!(gpu.process.as_deref(), Some("GPU process"));

        assert_eq!(analyze(&[], "obs").role, Some(Role::Recorder));
        assert_eq!(
            analyze(&args("/usr/bin/mpv film.mkv"), "mpv").role,
            Some(Role::Player)
        );
        assert_eq!(
            analyze(&args("ffmpegthumbnailer -i a"), "").role,
            Some(Role::Decoder)
        );
        assert_eq!(analyze(&args("/usr/bin/bash"), "bash"), Analysis::default());
    }

    #[test]
    fn codec_names() {
        assert_eq!(codec("hevc_qsv"), Some(("HEVC", Method::QuickSync)));
        assert_eq!(codec("av1_vaapi"), Some(("AV1", Method::Vaapi)));
        assert_eq!(codec("libsvtav1"), Some(("AV1", Method::Software)));
        assert_eq!(codec("h264_cuvid"), Some(("H.264", Method::Nvidia)));
        assert_eq!(codec("mpeg2_qsv"), Some(("MPEG-2", Method::QuickSync)));
        assert_eq!(codec("aac"), None);
        assert_eq!(codec("libopus"), None);
    }
}
