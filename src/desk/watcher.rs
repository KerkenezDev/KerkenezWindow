use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT,
    WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_KERKENEZ_DESK_UPDATED: u32 = WM_APP + 61;
const DEBOUNCE_MS: u64 = 150;
const MISSING_DIR_POLL_MS: u32 = 2000;

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}
unsafe impl Sync for SendHandle {}

pub struct DeskWatcher {
    stop_flag: Arc<AtomicBool>,
    stop_event: SendHandle,
    thread: Option<JoinHandle<()>>,
}

impl DeskWatcher {
    pub fn start<F>(target_file: PathBuf, on_change: F) -> Self
    where
        F: Fn() + Send + 'static,
    {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_event_raw = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .unwrap_or(HANDLE::default());
        let stop_event = SendHandle(stop_event_raw);
        let stop_event_worker = SendHandle(stop_event_raw);
        let stop_flag_worker = Arc::clone(&stop_flag);

        let thread = thread::spawn(move || {
            let stop_event_handle = stop_event_worker;
            watcher_loop(target_file, stop_flag_worker, stop_event_handle.0, on_change);
        });

        Self {
            stop_flag,
            stop_event,
            thread: Some(thread),
        }
    }

    pub fn start_for_hwnd(target_file: PathBuf, notify_hwnd: HWND) -> Self {
        let hwnd_raw = notify_hwnd.0 as isize;
        Self::start(target_file, move || unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            if !hwnd.0.is_null() {
                let _ = PostMessageW(Some(hwnd), WM_KERKENEZ_DESK_UPDATED, WPARAM(0), LPARAM(0));
            }
        })
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        unsafe {
            if !self.stop_event.0.0.is_null() {
                let _ = SetEvent(self.stop_event.0);
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        unsafe {
            if !self.stop_event.0.0.is_null() {
                let _ = CloseHandle(self.stop_event.0);
                self.stop_event.0 = HANDLE::default();
            }
        }
    }
}

impl Drop for DeskWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn watcher_loop<F>(target_file: PathBuf, stop_flag: Arc<AtomicBool>, stop_event: HANDLE, on_change: F)
where
    F: Fn() + Send + 'static,
{
    let target_name_upper = target_file
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_uppercase())
        .unwrap_or_else(|| "DESK.V1.JSON".to_string());
    let Some(parent_dir) = target_file.parent().map(|p| p.to_path_buf()) else {
        return;
    };

    let io_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .unwrap_or(HANDLE::default());
    if io_event.0.is_null() {
        return;
    }

    let mut buffer = vec![0u8; 8192];

    while !stop_flag.load(Ordering::SeqCst) {
        if !parent_dir.exists() {
            unsafe {
                let _ = WaitForSingleObject(stop_event, MISSING_DIR_POLL_MS);
            }
            continue;
        }

        let dir_w = to_wide_null(&parent_dir.to_string_lossy());
        let dir_handle = unsafe {
            CreateFileW(
                PCWSTR(dir_w.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        };
        let Ok(dir_handle) = dir_handle else {
            unsafe {
                let _ = WaitForSingleObject(stop_event, MISSING_DIR_POLL_MS);
            }
            continue;
        };

        let mut pending_deadline: Option<Instant> = None;

        'inner: while !stop_flag.load(Ordering::SeqCst) {
            let mut overlapped = OVERLAPPED {
                hEvent: io_event,
                ..Default::default()
            };
            unsafe {
                let _ = ResetEvent(io_event);
            }

            let issued = unsafe {
                ReadDirectoryChangesW(
                    dir_handle,
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    false,
                    FILE_NOTIFY_CHANGE_LAST_WRITE
                        | FILE_NOTIFY_CHANGE_FILE_NAME
                        | FILE_NOTIFY_CHANGE_SIZE,
                    None,
                    Some(&mut overlapped),
                    None,
                )
            };
            if issued.is_err() {
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    break 'inner;
                }
            }

            // Wait for either directory change, stop signal, or debounce expiry.
            loop {
                let timeout_ms = match pending_deadline {
                    Some(dl) => {
                        let now = Instant::now();
                        if now >= dl {
                            pending_deadline = None;
                            on_change();
                            u32::MAX
                        } else {
                            dl.duration_since(now).as_millis().min(DEBOUNCE_MS as u128) as u32
                        }
                    }
                    None => u32::MAX,
                };

                let handles = [io_event, stop_event];
                let wait = unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) };
                if wait == WAIT_OBJECT_0 {
                    let mut bytes_transferred = 0u32;
                    let ok = unsafe {
                        GetOverlappedResult(dir_handle, &overlapped, &mut bytes_transferred, false)
                    };
                    if ok.is_err() {
                        // Directory likely deleted or invalidated; break to reopen outer loop.
                        if !stop_flag.load(Ordering::SeqCst) {
                            unsafe {
                                let _ = WaitForSingleObject(stop_event, MISSING_DIR_POLL_MS);
                            }
                        }
                        break 'inner;
                    }
                    if bytes_transferred == 0
                        || notify_buffer_mentions_target(&buffer[..bytes_transferred as usize], &target_name_upper)
                    {
                        pending_deadline = Some(Instant::now() + Duration::from_millis(DEBOUNCE_MS));
                    }
                    break;
                } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                    unsafe {
                        let _ = CancelIoEx(dir_handle, Some(&overlapped));
                        let mut dummy = 0u32;
                        let _ = GetOverlappedResult(dir_handle, &overlapped, &mut dummy, true);
                    }
                    break 'inner;
                } else if wait == WAIT_TIMEOUT {
                    if let Some(dl) = pending_deadline {
                        if Instant::now() >= dl {
                            pending_deadline = None;
                            on_change();
                        }
                    }
                    continue;
                } else {
                    unsafe {
                        let _ = CancelIoEx(dir_handle, Some(&overlapped));
                    }
                    break 'inner;
                }
            }
        }

        unsafe {
            let _ = CloseHandle(dir_handle);
        }
    }

    unsafe {
        let _ = CloseHandle(io_event);
    }
}

fn notify_buffer_mentions_target(buf: &[u8], target_name_upper: &str) -> bool {
    let mut offset = 0usize;
    while offset + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() <= buf.len() {
        let info = unsafe { &*(buf.as_ptr().add(offset) as *const FILE_NOTIFY_INFORMATION) };
        let name_bytes = info.FileNameLength as usize;
        let name_units = name_bytes / 2;
        let name_ptr = unsafe { buf.as_ptr().add(offset + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName)) } as *const u16;
        if offset + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName) + name_bytes <= buf.len() {
            let slice = unsafe { std::slice::from_raw_parts(name_ptr, name_units) };
            let name = String::from_utf16_lossy(slice);
            if name.eq_ignore_ascii_case(target_name_upper) {
                return true;
            }
        }
        if info.NextEntryOffset == 0 {
            break;
        }
        offset += info.NextEntryOffset as usize;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::mpsc;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn watcher_detects_atomic_temp_swap_and_stops_cleanly() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "kerkenez_watch_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("desk.v1.json");
        let tmp = dir.join("desk.v1.json.tmp");
        fs::write(&target, "{}").unwrap();

        let (tx, rx) = mpsc::channel();
        let mut watcher = DeskWatcher::start(target.clone(), move || {
            let _ = tx.send(Instant::now());
        });

        // Give watcher thread a brief moment to arm ReadDirectoryChangesW.
        thread::sleep(Duration::from_millis(60));
        let start = Instant::now();
        fs::write(&tmp, "{\"schemaVersion\":1}").unwrap();
        fs::rename(&tmp, &target).unwrap();

        let fired_at = rx
            .recv_timeout(Duration::from_millis(1200))
            .expect("watcher should fire after atomic rename");
        let elapsed = fired_at.duration_since(start);
        assert!(
            elapsed < Duration::from_millis(800),
            "expected prompt debounced reload, took {elapsed:?}"
        );

        let stop_start = Instant::now();
        watcher.stop();
        assert!(stop_start.elapsed() < Duration::from_millis(1000));
        let _ = fs::remove_dir_all(&dir);
    }
}
