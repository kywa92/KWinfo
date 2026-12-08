//! CSV logs of video work, written next to the sensor log while logging is on (PLAN.md
//! section 3.9). The services backend calls [`VideoLog::record`] on the sampler thread
//! after every tick.
//!
//! - `kwinfo-video-<stamp>.csv`: one row per process doing video work at every logged
//!   tick: what it does, how, on which engines, and how much GPU and CPU it uses.
//! - `kwinfo-video-sessions-<stamp>.csv`: one row per session that ended, with its
//!   averages and peaks and the command line.
//!
//! Times are UTC (ISO 8601, with milliseconds), loads and CPU shares percent with one
//! decimal and a `.` decimal point; a missing figure is an empty field. A file is only
//! created once it has a row, and, if asked, a new one starts every day at 00:00 UTC.

use std::fs::{self, File};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use tracing::{info, warn};

use super::{FinishedSession, VideoRow, VideoTable};
use crate::logging::{create_unique, file_stamp, iso_utc, utc_day};

/// The activity log's columns.
pub const ACTIVITY_COLUMNS: [&str; 20] = [
    "time_utc",
    "elapsed_s",
    "pid",
    "process",
    "app",
    "user",
    "service",
    "operation",
    "operation_guessed",
    "method",
    "decode",
    "encode",
    "filters",
    "codecs",
    "gpu",
    "engines",
    "video_load_pct",
    "cpu_pct",
    "active_s",
    "idle",
];

/// The sessions log's columns.
pub const SESSION_COLUMNS: [&str; 16] = [
    "started_utc",
    "ended_utc",
    "duration_s",
    "pid",
    "process",
    "app",
    "user",
    "operation",
    "method",
    "codecs",
    "gpu",
    "video_avg_pct",
    "video_peak_pct",
    "cpu_avg_pct",
    "cpu_peak_pct",
    "command",
];

/// Where and how often to log; the sensor log's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoLogSpec {
    pub folder: PathBuf,
    /// Time between activity rows; zero logs every tick.
    pub interval: Duration,
    /// Start new files at 00:00 UTC.
    pub rotate_daily: bool,
}

/// How the video log is going, for the UI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoLogStatus {
    pub active: bool,
    /// The activity file being written, once there was video work to log.
    pub activity_path: Option<PathBuf>,
    /// The sessions file, once a session ended.
    pub sessions_path: Option<PathBuf>,
    /// Activity rows written since logging started.
    pub rows: u64,
    /// Sessions written since logging started.
    pub sessions: u64,
    /// Why logging stopped, when it stopped by itself.
    pub error: Option<String>,
}

struct LogFile {
    writer: csv::Writer<File>,
    started: Instant,
}

/// See the module documentation.
pub struct VideoLog {
    spec: VideoLogSpec,
    activity: Option<LogFile>,
    sessions: Option<LogFile>,
    /// The day the files belong to, for daily rotation.
    day: Option<i64>,
    last_row: Option<Instant>,
    last_tick: Option<Instant>,
    /// The id of the newest session written, or of the newest that had ended when
    /// logging started.
    last_session: u64,
    status: VideoLogStatus,
}

impl VideoLog {
    /// Starts logging; sessions that already ended in `table` are not logged.
    pub fn new(spec: VideoLogSpec, table: &VideoTable) -> Self {
        Self {
            spec,
            activity: None,
            sessions: None,
            day: None,
            last_row: None,
            last_tick: None,
            last_session: table.sessions.first().map_or(0, |s| s.id),
            status: VideoLogStatus {
                active: true,
                ..VideoLogStatus::default()
            },
        }
    }

    pub fn spec(&self) -> &VideoLogSpec {
        &self.spec
    }

    pub fn status(&self) -> &VideoLogStatus {
        &self.status
    }

    /// Writes the sessions that ended since the last call, and the activity rows when
    /// they are due. `now` is the tick's time, `wall` the time to stamp rows with. An
    /// I/O error stops logging and is kept in the status.
    pub fn record(&mut self, table: &VideoTable, now: Instant, wall: SystemTime) {
        if !self.status.active {
            return;
        }
        if let Err(err) = self.write(table, now, wall) {
            warn!("video logging stopped: {err}");
            self.status.error = Some(err.to_string());
            self.status.active = false;
            self.activity = None;
            self.sessions = None;
        }
    }

    fn write(&mut self, table: &VideoTable, now: Instant, wall: SystemTime) -> io::Result<()> {
        let day = utc_day(wall);
        if self.spec.rotate_daily && self.day.is_some_and(|d| d != day) {
            self.activity = None;
            self.sessions = None;
        }
        self.day = Some(day);

        // Sessions, oldest first; the table lists them latest first.
        let ended: Vec<&FinishedSession> = table
            .sessions
            .iter()
            .take_while(|s| s.id > self.last_session)
            .collect();
        for session in ended.into_iter().rev() {
            let record = session_record(session);
            let file = self.open_sessions(now, wall)?;
            file.writer.write_record(&record)?;
            file.writer.flush()?;
            self.last_session = session.id;
            self.status.sessions += 1;
        }

        // Half a tick of slack, so that jitter does not skip a row.
        let gap = self
            .last_tick
            .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
        self.last_tick = Some(now);
        let due = self
            .last_row
            .is_none_or(|last| now.saturating_duration_since(last) + gap / 2 >= self.spec.interval);
        if !due || table.taken_at.is_none() {
            return Ok(());
        }
        self.last_row = Some(now);
        let mut rows: Vec<&VideoRow> = table.rows.iter().collect();
        rows.sort_by_key(|r| r.pid);
        for row in rows {
            let file = self.open_activity(now, wall)?;
            let elapsed = now.saturating_duration_since(file.started).as_secs_f64();
            let record = activity_record(row, iso_utc(wall), elapsed);
            file.writer.write_record(&record)?;
            file.writer.flush()?;
            self.status.rows += 1;
        }
        Ok(())
    }

    fn open_activity(&mut self, now: Instant, wall: SystemTime) -> io::Result<&mut LogFile> {
        if self.activity.is_none() {
            let (path, file) = self.create("kwinfo-video", &ACTIVITY_COLUMNS, now, wall)?;
            self.status.activity_path = Some(path);
            self.activity = Some(file);
        }
        Ok(self.activity.as_mut().expect("just opened"))
    }

    fn open_sessions(&mut self, now: Instant, wall: SystemTime) -> io::Result<&mut LogFile> {
        if self.sessions.is_none() {
            let (path, file) = self.create("kwinfo-video-sessions", &SESSION_COLUMNS, now, wall)?;
            self.status.sessions_path = Some(path);
            self.sessions = Some(file);
        }
        Ok(self.sessions.as_mut().expect("just opened"))
    }

    fn create(
        &self,
        prefix: &str,
        header: &[&str],
        now: Instant,
        wall: SystemTime,
    ) -> io::Result<(PathBuf, LogFile)> {
        fs::create_dir_all(&self.spec.folder)?;
        let (path, file) = create_unique(&self.spec.folder, prefix, &file_stamp(wall))?;
        let mut writer = csv::Writer::from_writer(file);
        writer.write_record(header)?;
        writer.flush()?;
        info!(path = %path.display(), "video log file started");
        Ok((
            path,
            LogFile {
                writer,
                started: now,
            },
        ))
    }
}

fn percent(value: Option<f64>) -> String {
    value
        .filter(|v| v.is_finite())
        .map_or_else(String::new, |v| format!("{v:.1}"))
}

fn flag(value: bool) -> String {
    (if value { "1" } else { "0" }).to_string()
}

/// "Video 38.0; Render 8.0".
fn engines_text(engines: &[(String, f64)]) -> String {
    engines
        .iter()
        .map(|(label, load)| format!("{label} {load:.1}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn method(method: Option<super::Method>) -> String {
    method.map_or_else(String::new, |m| m.label().to_string())
}

fn activity_record(row: &VideoRow, time: String, elapsed: f64) -> Vec<String> {
    vec![
        time,
        format!("{elapsed:.3}"),
        row.pid.to_string(),
        row.process.clone(),
        row.app.clone(),
        row.user.clone().unwrap_or_default(),
        row.service.as_deref().unwrap_or_default().to_string(),
        row.operation.label().to_string(),
        flag(row.guessed),
        row.method_text(),
        method(row.decode),
        method(row.encode),
        method(row.filters),
        row.codecs.clone(),
        row.gpu
            .as_ref()
            .map(|(_, name)| name.clone())
            .unwrap_or_default(),
        engines_text(&row.engines),
        percent(row.video_load),
        percent(row.cpu),
        row.active_for.as_secs().to_string(),
        flag(row.idle),
    ]
}

fn session_record(session: &FinishedSession) -> Vec<String> {
    let stats = &session.stats;
    vec![
        iso_utc(session.started),
        iso_utc(session.ended),
        format!("{:.1}", session.duration().as_secs_f64()),
        session.pid.to_string(),
        session.process.clone(),
        session.app.clone(),
        session.user.clone().unwrap_or_default(),
        session.operation.label().to_string(),
        session.method.clone(),
        session.codecs.clone(),
        session.gpu.clone().unwrap_or_default(),
        percent(stats.video_avg),
        percent(stats.video_peak),
        percent(stats.cpu_avg),
        percent(stats.cpu_peak),
        session.command.clone(),
    ]
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use super::*;
    use crate::video::mock;

    /// 2026-10-20T23:59:58Z.
    fn late_evening() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(20_746 * 86_400 + 86_398)
    }

    fn spec(folder: &std::path::Path, interval: Duration) -> VideoLogSpec {
        VideoLogSpec {
            folder: folder.to_path_buf(),
            interval,
            rotate_daily: true,
        }
    }

    fn lines(path: &std::path::Path) -> Vec<String> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn every_working_process_gets_a_row_per_logged_tick() {
        let dir = tempfile::tempdir().unwrap();
        let table = mock::table(0.0);
        let mut log = VideoLog::new(spec(dir.path(), Duration::from_secs(5)), &table);
        let start = Instant::now();
        let wall = late_evening() - Duration::from_secs(60);
        for second in 0..6 {
            let now = start + Duration::from_secs(second);
            log.record(&table, now, wall + Duration::from_secs(second));
        }
        let status = log.status().clone();
        assert!(status.active, "{status:?}");
        // At 0 s and 5 s: five processes each time.
        assert_eq!(status.rows, 10);
        let path = status.activity_path.unwrap();
        assert_eq!(
            path.file_name().unwrap().to_str().unwrap(),
            "kwinfo-video-20261020-235858.csv"
        );
        let lines = lines(&path);
        assert_eq!(lines[0], ACTIVITY_COLUMNS.join(","));
        assert_eq!(lines.len(), 11);
        let jellyfin = &lines[1];
        assert!(
            jellyfin.starts_with(
                "2026-10-20T23:58:58.000Z,0.000,2841,ffmpeg,jellyfin,jellyfin,\
                 system:jellyfin.service,Transcode,0,Quick Sync,Quick Sync,Quick Sync,\
                 Quick Sync,H.264 → HEVC,GPU [#0]: Mock Graphics 630,"
            ),
            "{jellyfin}"
        );
        assert!(
            jellyfin.contains(",Video 35.0; Video Enhance 12.0; Render 8.0,"),
            "{jellyfin}"
        );
        assert!(jellyfin.ends_with(",35.0,4.0,754,0"), "{jellyfin}");
        let handbrake = lines.iter().find(|l| l.contains(",HandBrakeCLI,")).unwrap();
        assert!(
            handbrake.contains(",Software,Software,Software,,→ HEVC,,,,"),
            "{handbrake}"
        );
        assert!(
            lines[6].starts_with("2026-10-20T23:59:03.000Z,5.000,"),
            "{}",
            lines[6]
        );
        // Sessions that had ended before logging started are not logged.
        assert_eq!(status.sessions, 0);
        assert!(status.sessions_path.is_none());
    }

    #[test]
    fn sessions_that_end_are_logged_once_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut table = mock::table(0.0);
        let mut ended = table.sessions.clone();
        table.sessions.clear();
        table.rows.clear();
        let mut log = VideoLog::new(spec(dir.path(), Duration::ZERO), &table);
        let now = Instant::now();
        let wall = late_evening();

        // Two sessions end in one tick, a third later.
        table.sessions = ended.split_off(1);
        log.record(&table, now, wall);
        log.record(&table, now + Duration::from_secs(1), wall);
        table.sessions.insert(0, ended.remove(0));
        log.record(&table, now + Duration::from_secs(2), wall);

        let status = log.status().clone();
        assert_eq!(status.sessions, 3);
        assert_eq!(status.rows, 0);
        assert!(status.activity_path.is_none(), "no video work, no file");
        let lines = lines(&status.sessions_path.unwrap());
        assert_eq!(lines[0], SESSION_COLUMNS.join(","));
        let pids: Vec<&str> = lines[1..]
            .iter()
            .map(|l| l.split(',').nth(3).unwrap())
            .collect();
        assert_eq!(pids, ["1312", "1650", "1904"]);
        assert!(
            lines[3].contains(",1904,totem,Videos,,Decode,VA-API,H.264,GPU [#0]: Mock Graphics 630,6.1,12.0,0.9,2.2,"),
            "{}",
            lines[3]
        );
        assert!(lines[3].starts_with(&iso_utc(table.sessions[0].started)));
        assert!(
            lines[3].contains(&format!(",{:.1},", 47.0 * 60.0)),
            "47 minutes"
        );
    }

    #[test]
    fn a_new_day_starts_new_files_and_an_error_stops_logging() {
        let dir = tempfile::tempdir().unwrap();
        let table = mock::table(0.0);
        let mut log = VideoLog::new(spec(dir.path(), Duration::ZERO), &table);
        let now = Instant::now();
        log.record(&table, now, late_evening());
        let first = log.status().activity_path.clone().unwrap();
        log.record(
            &table,
            now + Duration::from_secs(3),
            late_evening() + Duration::from_secs(3),
        );
        let second = log.status().activity_path.clone().unwrap();
        assert_ne!(first, second);
        assert!(
            second.ends_with("kwinfo-video-20261021-000001.csv"),
            "{}",
            second.display()
        );

        let blocked = dir.path().join("file");
        fs::write(&blocked, "").unwrap();
        let mut log = VideoLog::new(spec(&blocked.join("logs"), Duration::ZERO), &table);
        log.record(&table, now, late_evening());
        let status = log.status();
        assert!(!status.active);
        assert!(status.error.is_some());
    }
}
