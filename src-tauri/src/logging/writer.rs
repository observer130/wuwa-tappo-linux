//! Log line formatting, size rotation, and private file permissions.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

use super::{
    queue::{Entry, MAX_MESSAGE_CHARS},
    redaction::redact,
};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
pub(super) const LOG_FILE_NAME: &str = "app.log";
pub(super) const ROTATED_LOG_FILE_NAME: &str = "app.log.1";

pub(super) fn format_entry(entry: &Entry) -> String {
    let safe = redact(&entry.message);
    let safe: String = safe.chars().take(MAX_MESSAGE_CHARS).collect();
    format!("{} {} {}\n", entry.timestamp_ms, entry.level.as_str(), safe)
}

/// Append one already-formatted line, rotating the current file to
/// `app.log.1` first when the result would exceed `max_bytes`. The worker is
/// the only caller, so the metadata check and rename happen under a single
/// writer and cannot race with another logger writer.
pub(super) fn append_log_line(directory: &Path, line: &str, max_bytes: u64) -> Result<(), String> {
    let path = directory.join(LOG_FILE_NAME);
    match fs::metadata(&path) {
        Ok(metadata) if metadata.len() + line.len() as u64 > max_bytes => {
            fs::rename(&path, directory.join(ROTATED_LOG_FILE_NAME))
                .map_err(|error| error.to_string())?;
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(&path)
        .and_then(|mut file| file.write_all(line.as_bytes()))
        .map_err(|error| error.to_string())
}

pub(super) fn prepare_directory(directory: &Path) -> Result<(), String> {
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Run once at initialization, never on the hot path or per write.
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
        for name in [LOG_FILE_NAME, ROTATED_LOG_FILE_NAME] {
            let path = directory.join(name);
            match fs::metadata(&path) {
                Ok(metadata) => {
                    if metadata.permissions().mode() & 0o777 != 0o600 {
                        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                            .map_err(|error| error.to_string())?;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    Ok(())
}

pub(super) fn write_entry(directory: &Path, entry: &Entry) -> Result<(), String> {
    let line = format_entry(entry);
    append_log_line(directory, &line, MAX_LOG_BYTES)
}
