//! The mock backend's video work: a Jellyfin transcode on Quick Sync, Firefox decoding
//! with VA-API, mpv and HandBrake on the CPU, a recorder that just stopped, and a few
//! sessions that ended. Like the mock services, the figures depend only on the tick.

use std::f64::consts::TAU;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use super::{FinishedSession, Method, Operation, SessionStats, VideoRow, VideoTable};
use crate::services::GpuScope;
use crate::services::mock::MOCK_GPU;

const GPU_NAME: &str = "GPU [#0]: Mock Graphics 630";

/// `base` swinging by `swing` with `period` seconds, one second per tick, never below 0.
fn wave(base: f64, swing: f64, period: f64, t: f64) -> f64 {
    (base + swing * (TAU * t / period).sin()).max(0.0)
}

fn stats(video: Option<(f64, f64)>, cpu: (f64, f64)) -> SessionStats {
    SessionStats {
        video_avg: video.map(|v| v.0),
        video_peak: video.map(|v| v.1),
        cpu_avg: Some(cpu.0),
        cpu_peak: Some(cpu.1),
    }
}

fn gpu() -> Option<(String, String)> {
    Some((MOCK_GPU.to_string(), GPU_NAME.to_string()))
}

/// Engines busiest first, as the tracker lists them.
fn engines(loads: &[(&str, f64)]) -> Vec<(String, f64)> {
    let mut engines: Vec<(String, f64)> = loads
        .iter()
        .filter(|(_, load)| *load > 0.0)
        .map(|&(label, load)| (label.to_string(), load.min(100.0)))
        .collect();
    engines.sort_by(|a, b| b.1.total_cmp(&a.1));
    engines
}

/// The video table after `t` ticks.
pub(crate) fn table(t: f64) -> VideoTable {
    let seconds = |base: u64| Duration::from_secs(base + t as u64);

    let jellyfin_video = wave(35.0, 15.0, 31.0, t);
    let jellyfin_enhance = wave(12.0, 5.0, 17.0, t);
    let firefox_video = wave(5.0, 3.0, 13.0, t);
    let rows = vec![
        VideoRow {
            pid: 2841,
            service: Some(Arc::from("system:jellyfin.service")),
            app: "jellyfin".to_string(),
            process: "ffmpeg".to_string(),
            user: Some("jellyfin".to_string()),
            operation: Operation::Transcode,
            guessed: false,
            decode: Some(Method::QuickSync),
            encode: Some(Method::QuickSync),
            filters: Some(Method::QuickSync),
            api: Some(Method::QuickSync),
            codecs: "H.264 → HEVC".to_string(),
            gpu: gpu(),
            engines: engines(&[
                ("Video", jellyfin_video),
                ("Video Enhance", jellyfin_enhance),
                ("Render", wave(8.0, 4.0, 23.0, t)),
            ]),
            video_load: Some(jellyfin_video.max(jellyfin_enhance)),
            cpu: Some(wave(4.0, 1.5, 19.0, t)),
            active_for: seconds(754),
            stats: stats(Some((33.4, 58.0)), (4.2, 9.8)),
            idle: false,
            command: "/usr/lib/jellyfin-ffmpeg/ffmpeg -analyzeduration 200M \
                      -init_hw_device vaapi=va:/dev/dri/renderD128 \
                      -init_hw_device qsv=qs@va -filter_hw_device qs -hwaccel qsv \
                      -hwaccel_output_format qsv -c:v h264_qsv \
                      -i file:/srv/media/films/big-buck-bunny.mkv -map 0:0 -map 0:1 \
                      -codec:v:0 hevc_qsv -preset veryfast -b:v 7616000 \
                      -vf scale_qsv=w=1920:h=1080:format=nv12 -codec:a:0 libfdk_aac -ac 2 \
                      -ab 384000 -f hls -hls_time 3 /var/lib/jellyfin/transcodes/a1b2c3d4.m3u8"
                .to_string(),
        },
        VideoRow {
            pid: 3310,
            service: Some(Arc::from("app:1000:firefox_firefox")),
            app: "Firefox Web Browser".to_string(),
            process: "Media decoder".to_string(),
            user: None,
            operation: Operation::Decode,
            guessed: true,
            decode: Some(Method::Vaapi),
            encode: None,
            filters: None,
            api: Some(Method::Vaapi),
            codecs: String::new(),
            gpu: gpu(),
            engines: engines(&[("Video", firefox_video)]),
            video_load: Some(firefox_video),
            cpu: Some(wave(0.6, 0.3, 11.0, t)),
            active_for: seconds(312),
            stats: stats(Some((4.8, 9.0)), (0.6, 1.4)),
            idle: false,
            command: "/snap/firefox/current/usr/lib/firefox/firefox -contentproc \
                      -parentBuildID 20261120000000 -prefsLen 31337 -prefMapSize 244815 \
                      -appDir /snap/firefox/current/usr/lib/firefox/browser 3301 true rdd"
                .to_string(),
        },
        VideoRow {
            pid: 5120,
            service: Some(Arc::from("app:1000:mpv")),
            app: "mpv Media Player".to_string(),
            process: "mpv".to_string(),
            user: None,
            operation: Operation::Decode,
            guessed: true,
            decode: Some(Method::Software),
            encode: None,
            filters: None,
            api: None,
            codecs: "AV1".to_string(),
            gpu: gpu(),
            engines: engines(&[("Render", wave(3.0, 1.0, 7.0, t))]),
            video_load: Some(0.0),
            cpu: Some(wave(5.5, 1.0, 9.0, t)),
            active_for: seconds(1385),
            stats: stats(Some((0.0, 0.0)), (5.3, 8.1)),
            idle: false,
            command: "mpv --hwdec=no sintel-4k-av1.mkv".to_string(),
        },
        VideoRow {
            pid: 6001,
            service: Some(Arc::from("app:1000:org.gnome.Terminal")),
            app: "Terminal".to_string(),
            process: "HandBrakeCLI".to_string(),
            user: None,
            operation: Operation::Transcode,
            guessed: false,
            decode: Some(Method::Software),
            encode: Some(Method::Software),
            filters: None,
            api: None,
            codecs: "→ HEVC".to_string(),
            gpu: None,
            engines: Vec::new(),
            video_load: None,
            cpu: Some(wave(62.0, 8.0, 29.0, t)),
            active_for: seconds(2410),
            stats: stats(None, (61.2, 78.5)),
            idle: false,
            command: "HandBrakeCLI -i tears-of-steel.mkv -o tears-of-steel.mp4 -e x265 -q 22"
                .to_string(),
        },
        VideoRow {
            pid: 7044,
            service: Some(Arc::from("app:1000:com.obsproject.Studio")),
            app: "OBS Studio".to_string(),
            process: "obs".to_string(),
            user: None,
            operation: Operation::Encode,
            guessed: true,
            decode: None,
            encode: Some(Method::Software),
            filters: None,
            api: None,
            codecs: "→ H.264".to_string(),
            gpu: gpu(),
            engines: Vec::new(),
            video_load: Some(0.0),
            cpu: Some(0.4),
            active_for: Duration::from_secs(604),
            stats: stats(Some((0.0, 0.0)), (31.0, 44.6)),
            idle: true,
            command: "obs".to_string(),
        },
    ];

    let now = SystemTime::now();
    let ago = |minutes: u64| now - Duration::from_secs(minutes * 60);
    let sessions = vec![
        FinishedSession {
            id: 3,
            pid: 1904,
            app: "Videos".to_string(),
            process: "totem".to_string(),
            user: None,
            operation: Operation::Decode,
            method: "VA-API".to_string(),
            codecs: "H.264".to_string(),
            gpu: Some(GPU_NAME.to_string()),
            started: ago(102),
            ended: ago(55),
            stats: stats(Some((6.1, 12.0)), (0.9, 2.2)),
            command: "/usr/bin/totem /home/sam/Videos/holiday.mp4".to_string(),
        },
        FinishedSession {
            id: 2,
            pid: 1650,
            app: "Terminal".to_string(),
            process: "ffmpeg".to_string(),
            user: None,
            operation: Operation::Encode,
            method: "Software".to_string(),
            codecs: "→ AV1".to_string(),
            gpu: None,
            started: ago(131),
            ended: ago(119),
            stats: stats(None, (88.0, 97.5)),
            command: "ffmpeg -f rawvideo -pix_fmt yuv420p -s 1920x1080 -i frames.yuv \
                      -c:v libsvtav1 -preset 8 out.mkv"
                .to_string(),
        },
        FinishedSession {
            id: 1,
            pid: 1312,
            app: "jellyfin".to_string(),
            process: "ffmpeg".to_string(),
            user: Some("jellyfin".to_string()),
            operation: Operation::Transcode,
            method: "Quick Sync".to_string(),
            codecs: "HEVC → H.264".to_string(),
            gpu: Some(GPU_NAME.to_string()),
            started: ago(180),
            ended: ago(141),
            stats: stats(Some((41.0, 77.0)), (5.0, 11.0)),
            command: "/usr/lib/jellyfin-ffmpeg/ffmpeg -hwaccel qsv -c:v hevc_qsv \
                      -i file:/srv/media/series/episode-01.mkv -codec:v:0 h264_qsv -f hls \
                      /var/lib/jellyfin/transcodes/e5f6a7b8.m3u8"
                .to_string(),
        },
    ];

    VideoTable {
        rows,
        sessions,
        gpu_scope: GpuScope::All,
        all_libraries: true,
        notes: Vec::new(),
        taken_at: Some(Instant::now()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_work_is_there() {
        let table = table(0.0);
        assert_eq!(table.counts(), (2, 2));
        let methods: Vec<String> = table.rows.iter().map(VideoRow::method_text).collect();
        assert_eq!(
            methods,
            ["Quick Sync", "VA-API", "Software", "Software", "Software"]
        );
        assert!(table.software_cpu() > 60.0);
        assert!(table.rows.iter().all(|r| r.cpu.is_some()));
        assert_eq!(table.sessions.len(), 3);
        assert!(table.sessions.iter().all(|s| s.duration() > Duration::ZERO));
    }
}
