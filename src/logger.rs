use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_IN_MEMORY_LOGS: usize = 400;
const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
    Debug,
}

impl LogLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            LogLevel::Info => "INFO",
            LogLevel::Warn => "WARN",
            LogLevel::Error => "ERR ",
            LogLevel::Debug => "DBG ",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: LogLevel,
    pub component: String,
    pub message: String,
}

struct LoggerState {
    entries: VecDeque<LogEntry>,
    log_path: PathBuf,
    file: Option<File>,
}

static LOGGER: OnceLock<Mutex<LoggerState>> = OnceLock::new();

pub fn app_data_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        PathBuf::from(appdata).join("KBridge")
    } else if let Ok(local) = std::env::var("LOCALAPPDATA") {
        PathBuf::from(local).join("KBridge")
    } else {
        PathBuf::from(".")
    }
}

pub fn logs_dir() -> PathBuf {
    app_data_dir().join("logs")
}

pub fn main_log_path() -> PathBuf {
    logs_dir().join("kbridge.log")
}

fn format_timestamp_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Civil time conversion (UTC) without external dependencies
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, m, d, hh, mm, ss)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

fn open_rotated_log(path: &PathBuf) -> Option<File> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() >= MAX_LOG_FILE_BYTES {
            let backup = path.with_extension("log.1");
            let _ = fs::remove_file(&backup);
            let _ = fs::rename(path, backup);
        }
    }
    OpenOptions::new().create(true).append(true).open(path).ok()
}

fn get_logger() -> &'static Mutex<LoggerState> {
    LOGGER.get_or_init(|| {
        let log_path = main_log_path();
        let file = open_rotated_log(&log_path);
        Mutex::new(LoggerState {
            entries: VecDeque::with_capacity(MAX_IN_MEMORY_LOGS),
            log_path,
            file,
        })
    })
}

pub fn init_logger() {
    let _ = get_logger();
}

pub fn log_msg(level: LogLevel, component: &str, msg: impl Into<String>) {
    let message = msg.into();
    let ts = format_timestamp_hms();
    let line = format!("[{}] [{}] [{}] {}", ts, level.as_str(), component, message);

    if let Ok(mut state) = get_logger().lock() {
        if state.entries.len() >= MAX_IN_MEMORY_LOGS {
            state.entries.pop_front();
        }
        state.entries.push_back(LogEntry {
            timestamp: ts,
            level: level.clone(),
            component: component.to_string(),
            message,
        });

        if state.file.is_none() {
            state.file = open_rotated_log(&state.log_path);
        }
        if let Some(ref mut f) = state.file {
            let _ = writeln!(f, "{}", line);
        }
    }
}

pub fn info(component: &str, msg: impl Into<String>) {
    log_msg(LogLevel::Info, component, msg);
}

pub fn warn(component: &str, msg: impl Into<String>) {
    log_msg(LogLevel::Warn, component, msg);
}

pub fn error(component: &str, msg: impl Into<String>) {
    log_msg(LogLevel::Error, component, msg);
}

#[allow(dead_code)]
pub fn debug(component: &str, msg: impl Into<String>) {
    log_msg(LogLevel::Debug, component, msg);
}

pub fn snapshot_entries() -> Vec<LogEntry> {
    if let Ok(state) = get_logger().lock() {
        state.entries.iter().cloned().collect()
    } else {
        Vec::new()
    }
}

pub fn read_tail_from_disk(max_lines: usize) -> Vec<String> {
    let path = main_log_path();
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut lines: Vec<String> = content
        .lines()
        .rev()
        .take(max_lines)
        .map(|s| s.to_string())
        .collect();
    lines.reverse();
    lines
}

pub fn clear_logs() {
    if let Ok(mut state) = get_logger().lock() {
        state.entries.clear();
        state.file = None;
        let _ = fs::write(&state.log_path, "");
        state.file = open_rotated_log(&state.log_path);
    }
}
