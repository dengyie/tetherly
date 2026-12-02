// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

pub struct SystemClip;

impl Clip for SystemClip {
    fn set_text(&self, text: &str) -> Result<(), CoreError> {
        let attempts = if cfg!(windows) { 5 } else { 1 };
        let mut last_err = None;
        for attempt in 0..attempts {
            match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text.to_string())) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = Some(e);
                    if attempt + 1 < attempts {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
            }
        }
        Err(clipboard_err(last_err.expect("at least one attempt")))
    }

    fn get_text(&self) -> Result<Option<String>, CoreError> {
        let attempts = if cfg!(windows) { 5 } else { 1 };
        let mut last_err = None;
        for attempt in 0..attempts {
            match arboard::Clipboard::new() {
                Ok(mut cb) => match cb.get_text() {
                    Ok(t) => return Ok(Some(t)),
                    Err(arboard::Error::ContentNotAvailable) => return Ok(None),
                    Err(e) => last_err = Some(e),
                },
                Err(e) => last_err = Some(e),
            }
            if attempt + 1 < attempts {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        Err(clipboard_err(last_err.expect("at least one attempt")))
    }

    fn change_token(&self) -> Option<u64> {
        system_clip_change_token()
    }
}

#[cfg(target_os = "macos")]
pub(super) fn system_clip_change_token() -> Option<u64> {
    // changeCount is a plain integer property, safe to read off the main
    // thread (arboard reads the same general pasteboard from tokio workers).
    let pb = objc2_app_kit::NSPasteboard::generalPasteboard();
    Some(pb.changeCount() as u64)
}

#[cfg(windows)]
pub(super) fn system_clip_change_token() -> Option<u64> {
    // 0 means the window station has no clipboard access (e.g. the SYSTEM
    // daemon outside the interactive session) — fall back to reading.
    match unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() } {
        0 => None,
        n => Some(u64::from(n)),
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(super) fn system_clip_change_token() -> Option<u64> {
    None
}

/// Map an OS clipboard failure to a labeled error: on hosts with no display
/// server (headless Linux) this is the expected arboard/X11 outcome, and the
/// label must not masquerade as a serialization problem.
pub(super) fn clipboard_err(e: arboard::Error) -> CoreError {
    CoreError::Clipboard(e.to_string())
}

/// In-memory clipboard for tests and headless CI.
#[derive(Clone, Default)]
pub struct MemoryClip {
    inner: Arc<Mutex<Option<String>>>,
    generation: Arc<std::sync::atomic::AtomicU64>,
}

impl MemoryClip {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Clip for MemoryClip {
    fn set_text(&self, text: &str) -> Result<(), CoreError> {
        *self.inner.lock().expect("clip") = Some(text.to_string());
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    fn get_text(&self) -> Result<Option<String>, CoreError> {
        Ok(self.inner.lock().expect("clip").clone())
    }

    fn change_token(&self) -> Option<u64> {
        Some(self.generation.load(std::sync::atomic::Ordering::SeqCst))
    }
}

pub struct MemoryInsertor {
    pub current: Arc<Mutex<String>>,
    pub read_only: bool,
    pub last: Arc<Mutex<Option<InsertionPlan>>>,
}

impl MemoryInsertor {
    pub fn new(current: impl Into<String>, read_only: bool) -> Self {
        Self {
            current: Arc::new(Mutex::new(current.into())),
            read_only,
            last: Arc::new(Mutex::new(None)),
        }
    }
}

impl Insertor for MemoryInsertor {
    fn insert(&self, value: &str) -> Result<(), CoreError> {
        let current = self.current.lock().expect("ins").clone();
        let plan = insertion_plan(Some(current.as_str()), Some(value), self.read_only);
        *self.last.lock().expect("ins") = Some(plan.clone());
        if !plan.should_write() {
            return Err(CoreError::InsertRefused(plan.reason));
        }
        if let Some(v) = plan.value {
            *self.current.lock().expect("ins") = v;
        }
        Ok(())
    }
}
