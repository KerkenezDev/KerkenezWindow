use crate::desk::schema::DeskDocument;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

/// Win32 `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`.
const FILE_SHARE_ALL: u32 = 0x0000_0001 | 0x0000_0002 | 0x0000_0004;
const MAX_RETRY_ATTEMPTS: usize = 5;
const MAX_MISSING_PARENT_EXISTS_RETRIES: usize = 2;

#[derive(Debug)]
pub enum DeskReadResult {
    Loaded(DeskDocument),
    Missing(PathBuf),
    InvalidSchema(String),
    ParseError(String),
}

pub fn resolve_desk_json_path(override_path: Option<&str>) -> PathBuf {
    if let Some(raw) = override_path {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata)
            .join("Kerkenez")
            .join("desk")
            .join("desk.v1.json");
    }
    PathBuf::from(".")
        .join("Kerkenez")
        .join("desk")
        .join("desk.v1.json")
}

pub fn read_desk_document(path: &Path) -> DeskReadResult {
    let mut last_error = String::new();
    let mut not_found_retries = 0usize;

    for attempt in 0..MAX_RETRY_ATTEMPTS {
        match read_file_shared(path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let trimmed = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
                match serde_json::from_str::<DeskDocument>(trimmed) {
                    Ok(doc) => match doc.validate() {
                        Ok(()) => return DeskReadResult::Loaded(doc),
                        Err(err) => return DeskReadResult::InvalidSchema(err),
                    },
                    Err(err) => {
                        last_error = format!("JSON parse error: {err}");
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let parent_exists = path.parent().is_some_and(|p| p.exists());
                if !parent_exists || not_found_retries >= MAX_MISSING_PARENT_EXISTS_RETRIES {
                    return DeskReadResult::Missing(path.to_path_buf());
                }
                not_found_retries += 1;
                last_error = format!("File temporarily missing during swap: {err}");
            }
            Err(err) => {
                last_error = format!("I/O error: {err}");
            }
        }

        if attempt + 1 < MAX_RETRY_ATTEMPTS {
            let delay_ms = 20 * (attempt as u64 + 1);
            thread::sleep(Duration::from_millis(delay_ms));
        }
    }

    DeskReadResult::ParseError(last_error)
}

fn read_file_shared(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_ALL)
        .open(path)?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    Ok(buf)
}
