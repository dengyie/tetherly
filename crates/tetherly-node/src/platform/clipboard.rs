// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

pub struct SystemClip;

/// Decode a bounded UTF-16 clipboard buffer up to the first NUL terminator
/// (stopping before any `GlobalSize` padding bytes after the NUL).
pub fn decode_utf16_clipboard_bounded(words: &[u16]) -> String {
    let end = words.iter().position(|&w| w == 0).unwrap_or(words.len());
    String::from_utf16_lossy(&words[..end])
}

impl Clip for SystemClip {
    fn set_text(&self, text: &str) -> Result<(), CoreError> {
        #[cfg(windows)]
        {
            win_clip::set_text(text)
        }
        #[cfg(not(windows))]
        {
            arboard::Clipboard::new()
                .and_then(|mut cb| cb.set_text(text.to_string()))
                .map_err(clipboard_err)
        }
    }

    fn get_text(&self) -> Result<Option<String>, CoreError> {
        #[cfg(windows)]
        {
            win_clip::get_text()
        }
        #[cfg(not(windows))]
        {
            match arboard::Clipboard::new() {
                Ok(mut cb) => match cb.get_text() {
                    Ok(t) => Ok(Some(t)),
                    Err(arboard::Error::ContentNotAvailable) => Ok(None),
                    Err(e) => Err(clipboard_err(e)),
                },
                Err(e) => Err(clipboard_err(e)),
            }
        }
    }

    fn change_token(&self) -> Option<u64> {
        system_clip_change_token()
    }
}

#[cfg(windows)]
mod win_clip {
    use super::{decode_utf16_clipboard_bounded, CoreError};
    use std::sync::{mpsc, OnceLock};
    use windows_sys::Win32::Foundation::{GlobalFree, HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, PeekMessageW, RegisterClassW,
        TranslateMessage, MSG, PM_REMOVE, WNDCLASSW,
    };

    const HWND_MESSAGE: HWND = -3isize as HWND;
    const CF_UNICODETEXT: u32 = 13;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(lpModuleName: *const u16) -> *mut core::ffi::c_void;
    }

    enum ClipCmd {
        GetText(mpsc::Sender<Result<Option<String>, CoreError>>),
        SetText(String, mpsc::Sender<Result<(), CoreError>>),
        ChangeToken(mpsc::Sender<Option<u64>>),
    }

    struct ClipboardOpenGuard;

    impl Drop for ClipboardOpenGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    unsafe extern "system" fn clip_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }))
        .unwrap_or(0)
    }

    fn open_clipboard_with_retry(hwnd: HWND) -> Result<ClipboardOpenGuard, CoreError> {
        let mut last_err = None;
        for attempt in 0..5 {
            if unsafe { OpenClipboard(hwnd) } != 0 {
                return Ok(ClipboardOpenGuard);
            }
            last_err = Some(std::io::Error::last_os_error());
            if attempt + 1 < 5 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        Err(CoreError::Clipboard(format!(
            "OpenClipboard: {}",
            last_err.map(|e| e.to_string()).unwrap_or_default()
        )))
    }

    fn get_text_with_hwnd(hwnd: HWND) -> Result<Option<String>, CoreError> {
        let _guard = open_clipboard_with_retry(hwnd)?;
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
                return Ok(None);
            }
            let h = GetClipboardData(CF_UNICODETEXT);
            if h.is_null() {
                return Ok(None);
            }
            let byte_len = GlobalSize(h);
            let word_cap = byte_len / std::mem::size_of::<u16>();
            if word_cap == 0 {
                return Ok(Some(String::new()));
            }
            let ptr = GlobalLock(h) as *const u16;
            if ptr.is_null() {
                return Err(CoreError::Clipboard(format!(
                    "GlobalLock: {}",
                    std::io::Error::last_os_error()
                )));
            }
            let words = std::slice::from_raw_parts(ptr, word_cap);
            let text = decode_utf16_clipboard_bounded(words);
            let _ = GlobalUnlock(h);
            Ok(Some(text))
        }
    }

    fn set_text_with_hwnd(hwnd: HWND, text: &str) -> Result<(), CoreError> {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let byte_len = wide.len() * std::mem::size_of::<u16>();
        let _guard = open_clipboard_with_retry(hwnd)?;
        unsafe {
            if EmptyClipboard() == 0 {
                return Err(CoreError::Clipboard(format!(
                    "EmptyClipboard: {}",
                    std::io::Error::last_os_error()
                )));
            }
            let h = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            if h.is_null() {
                return Err(CoreError::Clipboard(format!(
                    "GlobalAlloc: {}",
                    std::io::Error::last_os_error()
                )));
            }
            let ptr = GlobalLock(h) as *mut u16;
            if ptr.is_null() {
                let err = std::io::Error::last_os_error();
                let _ = GlobalFree(h);
                return Err(CoreError::Clipboard(format!("GlobalLock: {err}")));
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(h);
            if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                let err = std::io::Error::last_os_error();
                let _ = GlobalFree(h);
                return Err(CoreError::Clipboard(format!("SetClipboardData: {err}")));
            }
        }
        Ok(())
    }

    fn worker_tx() -> Result<&'static mpsc::Sender<ClipCmd>, CoreError> {
        static WORKER: OnceLock<Result<mpsc::Sender<ClipCmd>, String>> = OnceLock::new();
        let res = WORKER.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<ClipCmd>();
            let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
            let spawn_res = std::thread::Builder::new()
                .name("tetherly-clipboard".into())
                .spawn(move || unsafe {
                    let class_name: Vec<u16> = "TetherlyClipboardWindow\0".encode_utf16().collect();
                    let title: [u16; 1] = [0];
                    let hinst = GetModuleHandleW(std::ptr::null());
                    let wc = WNDCLASSW {
                        style: 0,
                        lpfnWndProc: Some(clip_wnd_proc),
                        cbClsExtra: 0,
                        cbWndExtra: 0,
                        hInstance: hinst,
                        hIcon: std::ptr::null_mut(),
                        hCursor: std::ptr::null_mut(),
                        hbrBackground: std::ptr::null_mut(),
                        lpszMenuName: std::ptr::null(),
                        lpszClassName: class_name.as_ptr(),
                    };
                    let _ = RegisterClassW(&wc);
                    let hwnd = CreateWindowExW(
                        0,
                        class_name.as_ptr(),
                        title.as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        std::ptr::null_mut(),
                        hinst,
                        std::ptr::null(),
                    );
                    if hwnd.is_null() {
                        let _ = ready_tx.send(Err(format!(
                            "CreateWindowExW(HWND_MESSAGE) failed: {}",
                            std::io::Error::last_os_error()
                        )));
                        return;
                    }
                    let _ = ready_tx.send(Ok(()));

                    let mut msg: MSG = std::mem::zeroed();
                    while let Ok(cmd) = rx.recv() {
                        while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                        match cmd {
                            ClipCmd::GetText(reply) => {
                                let _ = reply.send(get_text_with_hwnd(hwnd));
                            }
                            ClipCmd::SetText(text, reply) => {
                                let _ = reply.send(set_text_with_hwnd(hwnd, &text));
                            }
                            ClipCmd::ChangeToken(reply) => {
                                let seq = match GetClipboardSequenceNumber() {
                                    0 => None,
                                    n => Some(u64::from(n)),
                                };
                                let _ = reply.send(seq);
                            }
                        }
                    }
                });
            if let Err(e) = spawn_res {
                return Err(format!("spawn clipboard worker: {e}"));
            }
            match ready_rx.recv() {
                Ok(Ok(())) => Ok(tx),
                Ok(Err(e)) => Err(e),
                Err(e) => Err(format!("clipboard worker init failed: {e}")),
            }
        });
        res.as_ref().map_err(|e| CoreError::Clipboard(e.clone()))
    }

    pub(super) fn get_text() -> Result<Option<String>, CoreError> {
        let tx = worker_tx()?;
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(ClipCmd::GetText(reply_tx))
            .map_err(|_| CoreError::Clipboard("clipboard worker disconnected".into()))?;
        reply_rx
            .recv()
            .map_err(|_| CoreError::Clipboard("clipboard worker dropped reply".into()))?
    }

    pub(super) fn set_text(text: &str) -> Result<(), CoreError> {
        let tx = worker_tx()?;
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(ClipCmd::SetText(text.to_string(), reply_tx))
            .map_err(|_| CoreError::Clipboard("clipboard worker disconnected".into()))?;
        reply_rx
            .recv()
            .map_err(|_| CoreError::Clipboard("clipboard worker dropped reply".into()))?
    }

    pub(super) fn change_token() -> Option<u64> {
        let tx = worker_tx().ok()?;
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(ClipCmd::ChangeToken(reply_tx)).ok()?;
        reply_rx.recv().ok().flatten()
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
    win_clip::change_token()
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(super) fn system_clip_change_token() -> Option<u64> {
    None
}

/// Map an OS clipboard failure to a labeled error: on hosts with no display
/// server (headless Linux) this is the expected arboard/X11 outcome, and the
/// label must not masquerade as a serialization problem.
#[cfg(not(windows))]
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

#[cfg(test)]
mod tests {
    use super::decode_utf16_clipboard_bounded;

    #[test]
    fn decode_utf16_clipboard_bounded_stops_at_first_nul_and_respects_slice_bound() {
        let mut words: Vec<u16> = "hello 🌍".encode_utf16().collect();
        words.push(0);
        // Simulate GlobalSize/2 trailing garbage after NUL terminator.
        words.extend_from_slice(&[0x0041, 0x0042, 0xDEAD]);
        assert_eq!(decode_utf16_clipboard_bounded(&words), "hello 🌍");

        let unterminated: Vec<u16> = "abc".encode_utf16().collect();
        assert_eq!(decode_utf16_clipboard_bounded(&unterminated), "abc");

        assert_eq!(decode_utf16_clipboard_bounded(&[]), "");
        assert_eq!(decode_utf16_clipboard_bounded(&[0, b'x' as u16]), "");
    }
}
