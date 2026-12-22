use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use regex::Regex;
use thiserror::Error;

use crate::sync::lock;
use crate::time::UtcTimestamp;

#[cfg(test)]
mod observability_tests;

pub const LOG_LOGGER_NAME: &str = "vibe";
pub const LOG_RELATIVE_FILE: &str = "logs/vibe.log";
const LOG_DIRECTORY: &str = "logs";
const LOG_FILE_NAME: &str = "vibe.log";
pub const LOG_DEFAULT_MAX_BYTES: i64 = 10 * 1024 * 1024;
pub const LOG_BACKUP_COUNT: u64 = 0;
pub const LOG_FIELD_ORDER: [&str; 5] = ["timestamp", "ppid", "pid", "level", "message"];
pub const LOG_FIELD_SEPARATOR: &str = " ";
pub const LOG_POLL_INTERVAL_SECONDS: f64 = 0.5;
pub const LOG_READ_CHUNK_SIZE: usize = 8_192;
pub const LOG_DEFAULT_PAGE_LIMIT: usize = 100;
pub const LOG_LEVEL_VARIABLE: &str = "LOG_LEVEL";
pub const DEBUG_MODE_VARIABLE: &str = "DEBUG_MODE";
pub const DEBUG_MODE_ENABLED: &str = "true";
pub const LOG_MAX_BYTES_VARIABLE: &str = "LOG_MAX_BYTES";

pub const LOG_LINE_PATTERN: &str = concat!(
    r"^(?<timestamp>\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d+(?:[+-]\d{2}:\d{2})?)\s+",
    r"(?<ppid>\d+)\s+(?<pid>\d+)\s+",
    r"(?<level>DEBUG|INFO|WARNING|ERROR|CRITICAL)\s+",
    r"(?<message>.+)$",
);

fn log_line_pattern() -> Option<&'static Regex> {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    PATTERN
        .get_or_init(|| Regex::new(LOG_LINE_PATTERN).ok())
        .as_ref()
}

#[must_use]
pub fn log_pattern_groups() -> usize {
    log_line_pattern().map_or(0, |pattern| pattern.captures_len().saturating_sub(1))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Debug,
    Info,
    Warning,
    Error,
    Critical,
}

impl LogLevel {
    pub const ALL: [Self; 5] = [
        Self::Debug,
        Self::Info,
        Self::Warning,
        Self::Error,
        Self::Critical,
    ];
    pub const DEFAULT: Self = Self::Warning;

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
            Self::Critical => "CRITICAL",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let upper = value.to_ascii_uppercase();
        Self::ALL.into_iter().find(|level| level.as_str() == upper)
    }
}

impl Default for LogLevel {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[must_use]
pub fn encode_log_message(message: &str) -> String {
    message.replace('\\', "\\\\").replace('\n', "\\n")
}

#[must_use]
pub fn decode_log_message(encoded: &str) -> String {
    let mut decoded = String::with_capacity(encoded.len());
    let mut characters = encoded.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            decoded.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => decoded.push('\n'),
            Some(escaped) => decoded.push(escaped),
            None => decoded.push('\\'),
        }
    }
    decoded
}

#[must_use]
pub fn format_log_line(
    timestamp: UtcTimestamp,
    ppid: u32,
    pid: u32,
    level: LogLevel,
    message: &str,
    exception: Option<&str>,
) -> String {
    let mut line = format!(
        "{}{LOG_FIELD_SEPARATOR}{ppid}{LOG_FIELD_SEPARATOR}{pid}{LOG_FIELD_SEPARATOR}{}{LOG_FIELD_SEPARATOR}{}",
        timestamp.to_iso8601(),
        level.as_str(),
        encode_log_message(message)
    );
    if let Some(exception) = exception {
        line.push_str(LOG_FIELD_SEPARATOR);
        line.push_str(&encode_log_message(exception));
    }
    line
}

#[must_use]
pub fn process_identifiers() -> (u32, u32) {
    #[cfg(unix)]
    let parent = std::os::unix::process::parent_id();
    #[cfg(not(unix))]
    let parent = 0;
    (parent, std::process::id())
}

#[must_use]
pub fn entry_identity(raw_line: &str) -> String {
    crate::text::sha256_hex(raw_line.as_bytes())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogSettings {
    pub level: LogLevel,
    pub max_bytes: i64,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            level: LogLevel::DEFAULT,
            max_bytes: LOG_DEFAULT_MAX_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{LOG_MAX_BYTES_VARIABLE} is not a whole number of bytes: `{value}`")]
pub struct LogSettingsError {
    pub value: String,
}

impl LogSettings {
    pub fn resolve(read: &dyn Fn(&str) -> Option<String>) -> Result<Self, LogSettingsError> {
        let max_bytes = match read(LOG_MAX_BYTES_VARIABLE) {
            None => LOG_DEFAULT_MAX_BYTES,
            Some(value) => value
                .trim()
                .parse::<i64>()
                .map_err(|_| LogSettingsError { value })?,
        };
        let level = env_log_level(read).unwrap_or_default();
        Ok(Self { level, max_bytes })
    }

    pub fn from_environment() -> Result<Self, LogSettingsError> {
        Self::resolve(&|name| std::env::var(name).ok())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileLog {
    path: PathBuf,
    settings: LogSettings,
}

impl FileLog {
    #[must_use]
    pub fn new(path: impl Into<PathBuf>, settings: LogSettings) -> Self {
        Self {
            path: path.into(),
            settings,
        }
    }

    #[must_use]
    pub fn in_home(vibe_home: &Path, settings: LogSettings) -> Self {
        Self::new(vibe_home.join(LOG_DIRECTORY).join(LOG_FILE_NAME), settings)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub const fn settings(&self) -> LogSettings {
        self.settings
    }

    #[must_use]
    pub fn reader(&self) -> LogReader {
        LogReader::new(self.path.clone())
    }

    pub fn write(
        &self,
        level: LogLevel,
        message: &str,
        exception: Option<&str>,
    ) -> Result<(), io::Error> {
        if level < self.threshold() {
            return Ok(());
        }
        let (ppid, pid) = process_identifiers();
        let line = format_log_line(UtcTimestamp::now(), ppid, pid, level, message, exception);
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = if self.rotates_before(&line) {
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.path)?
        } else {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?
        };
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")
    }

    fn threshold(&self) -> LogLevel {
        let chain = log_level_chain();
        if chain.session.is_none() && chain.config.is_none() {
            return self.settings.level;
        }
        chain.effective
    }

    fn rotates_before(&self, line: &str) -> bool {
        let Ok(ceiling) = u64::try_from(self.settings.max_bytes) else {
            return false;
        };
        if ceiling == 0 {
            return false;
        }
        let size = fs::metadata(&self.path).map_or(0, |metadata| metadata.len());
        let written = u64::try_from(line.len())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        size.saturating_add(written) >= ceiling
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogLevelChain {
    pub session: Option<LogLevel>,
    pub env: Option<LogLevel>,
    pub config: Option<LogLevel>,
    pub effective: LogLevel,
}

impl LogLevelChain {
    #[must_use]
    pub fn resolve(
        session: Option<LogLevel>,
        env: Option<LogLevel>,
        config: Option<LogLevel>,
    ) -> Self {
        Self {
            session,
            env,
            config,
            effective: session.or(env).or(config).unwrap_or(LogLevel::DEFAULT),
        }
    }
}

#[must_use]
pub fn env_log_level(read: &dyn Fn(&str) -> Option<String>) -> Option<LogLevel> {
    if read(DEBUG_MODE_VARIABLE).as_deref() == Some(DEBUG_MODE_ENABLED) {
        return Some(LogLevel::Debug);
    }
    read(LOG_LEVEL_VARIABLE)
        .as_deref()
        .and_then(LogLevel::parse)
}

static LEVEL_STATE: Mutex<(Option<LogLevel>, Option<LogLevel>)> = Mutex::new((None, None));

fn level_state() -> (Option<LogLevel>, Option<LogLevel>) {
    *lock(&LEVEL_STATE)
}

#[must_use]
pub fn log_level_chain() -> LogLevelChain {
    let (session, config) = level_state();
    LogLevelChain::resolve(
        session,
        env_log_level(&|name| std::env::var(name).ok()),
        config,
    )
}

pub fn set_session_log_level(level: Option<LogLevel>) {
    lock(&LEVEL_STATE).0 = level;
}

pub fn set_config_log_level(level: Option<LogLevel>) {
    lock(&LEVEL_STATE).1 = level;
}

static INSTALLED: OnceLock<FileLog> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogInstallation {
    Installed,
    AlreadyInstalled,
}

#[derive(Debug, Error)]
pub enum LogInitError {
    #[error("the log directory `{path}` could not be created: {source}")]
    Directory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the log file `{path}` could not be opened: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Settings(#[from] LogSettingsError),
}

pub fn init_file_logging(
    path: &Path,
    read: &dyn Fn(&str) -> Option<String>,
) -> Result<LogInstallation, LogInitError> {
    if INSTALLED.get().is_some() {
        return Ok(LogInstallation::AlreadyInstalled);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| LogInitError::Directory {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let settings = LogSettings::resolve(read)?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|source| LogInitError::Open {
            path: path.to_path_buf(),
            source,
        })?;
    if INSTALLED.set(FileLog::new(path, settings)).is_err() {
        return Ok(LogInstallation::AlreadyInstalled);
    }
    Ok(LogInstallation::Installed)
}

#[must_use]
pub fn installed_log() -> Option<&'static FileLog> {
    INSTALLED.get()
}

pub fn log(level: LogLevel, message: &str) {
    if let Some(file) = INSTALLED.get() {
        drop(file.write(level, message, None));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub timestamp: String,
    pub ppid: i64,
    pub pid: i64,
    pub level: String,
    pub message: String,
    pub raw_line: String,
    pub line_number: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogPage {
    pub entries: Vec<LogEntry>,
    pub has_more: bool,
    pub cursor: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogReader {
    path: PathBuf,
}

impl LogReader {
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    #[must_use]
    pub fn get_logs(&self, limit: usize, offset: usize) -> LogPage {
        let mut entries: Vec<LogEntry> = Vec::new();
        let mut skipped = 0usize;
        let mut relative = 0i64;
        let filled = |entries: &Vec<LogEntry>| entries.len() >= limit;
        let Ok(mut file) = File::open(&self.path) else {
            return LogPage::default();
        };
        let Ok(mut position) = file.seek(SeekFrom::End(0)) else {
            return LogPage::default();
        };
        let mut remainder: Vec<u8> = Vec::new();
        while position > 0 {
            let read_size = u64::try_from(LOG_READ_CHUNK_SIZE)
                .unwrap_or(u64::MAX)
                .min(position);
            position -= read_size;
            if file.seek(SeekFrom::Start(position)).is_err() {
                break;
            }
            let Ok(size) = usize::try_from(read_size) else {
                break;
            };
            let mut chunk = vec![0u8; size];
            if file.read_exact(&mut chunk).is_err() {
                break;
            }
            chunk.extend_from_slice(&remainder);
            let mut lines = chunk.split(|byte| *byte == b'\n').collect::<Vec<_>>();
            remainder = lines.first().map(|line| line.to_vec()).unwrap_or_default();
            if !lines.is_empty() {
                lines.remove(0);
            }
            for line in lines.iter().rev() {
                if line.is_empty() {
                    continue;
                }
                if skipped < offset {
                    skipped = skipped.saturating_add(1);
                    continue;
                }
                relative = relative.saturating_add(1);
                if let Some(entry) = parse_log_line(&String::from_utf8_lossy(line), relative) {
                    entries.push(entry);
                    if filled(&entries) {
                        return Self::truncated(entries, offset);
                    }
                }
            }
        }
        if !remainder.is_empty() {
            if skipped < offset {
                return LogPage {
                    entries,
                    has_more: false,
                    cursor: None,
                };
            }
            relative = relative.saturating_add(1);
            if let Some(entry) = parse_log_line(&String::from_utf8_lossy(&remainder), relative) {
                entries.push(entry);
                if filled(&entries) {
                    return Self::truncated(entries, offset);
                }
            }
        }
        LogPage {
            entries,
            has_more: false,
            cursor: None,
        }
    }

    fn truncated(entries: Vec<LogEntry>, offset: usize) -> LogPage {
        let cursor = i64::try_from(offset.saturating_add(entries.len())).unwrap_or(i64::MAX);
        LogPage {
            entries,
            has_more: true,
            cursor: Some(cursor),
        }
    }
}

#[must_use]
pub fn parse_log_line(line: &str, line_number: i64) -> Option<LogEntry> {
    let captures = log_line_pattern()?.captures(line)?;
    let timestamp = normalized_timestamp(captures.name("timestamp")?.as_str())?;
    Some(LogEntry {
        timestamp,
        ppid: captures.name("ppid")?.as_str().parse().ok()?,
        pid: captures.name("pid")?.as_str().parse().ok()?,
        level: captures.name("level")?.as_str().to_owned(),
        message: captures.name("message")?.as_str().to_owned(),
        raw_line: line.to_owned(),
        line_number,
    })
}

fn normalized_timestamp(raw: &str) -> Option<String> {
    UtcTimestamp::parse_iso8601(raw)?;
    let (body, offset) = split_offset(raw);
    let seconds = body.get(..19)?;
    let micros = fraction_micros(body.get(20..)?)?;
    if micros == 0 {
        Some(format!("{seconds}{offset}"))
    } else {
        Some(format!("{seconds}.{micros:06}{offset}"))
    }
}

fn split_offset(raw: &str) -> (&str, &str) {
    let Some(start) = raw.len().checked_sub(6) else {
        return (raw, "");
    };
    match raw.get(start..) {
        Some(suffix) if suffix.starts_with('+') || suffix.starts_with('-') => {
            (raw.get(..start).unwrap_or(raw), suffix)
        }
        _ => (raw, ""),
    }
}

fn fraction_micros(digits: &str) -> Option<i64> {
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    format!("{digits:0<6}").get(..6)?.parse().ok()
}
