// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

/// Dispatches native OS notification banners (macOS Notification Center /
/// Windows balloon & toast / Linux notify-send).
/// Escape text for embedding inside an AppleScript string literal. Backslash
/// MUST be escaped first: AppleScript treats `\` as the escape character, so
/// a payload ending in `\"` (e.g. a peer-supplied inbound file name) would
/// otherwise survive quote-escaping as `\\` + terminator and let the rest of
/// the string run as script. Newlines are dropped — osascript takes the
/// script as one argv element.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn applescript_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', " ")
}

pub struct SystemNotifier;

impl Notifier for SystemNotifier {
    fn notify(&self, payload: &NotificationPayload) -> Result<(), CoreError> {
        let title = applescript_escape(&payload.title);
        let body = applescript_escape(&payload.body);

        let mut cmd = if cfg!(target_os = "macos") {
            let script = if payload.sound {
                format!(
                    "display notification \"{}\" with title \"{}\" sound name \"default\"",
                    body, title
                )
            } else {
                format!("display notification \"{}\" with title \"{}\"", body, title)
            };
            let mut c = std::process::Command::new("osascript");
            c.arg("-e").arg(script);
            c
        } else if cfg!(target_os = "windows") {
            let ps_script = format!(
                "[reflection.assembly]::loadwithpartialname('System.Windows.Forms') | Out-Null; \
                 $notify = new-object system.windows.forms.notifyicon; \
                 $notify.icon = [system.drawing.systemicons]::information; \
                 $notify.visible = $true; \
                 $notify.showballoontip(5000, '{}', '{}', [system.windows.forms.tooltipicon]::Info); \
                 Start-Sleep -Milliseconds 5200; \
                 $notify.Dispose()",
                title.replace('\'', "''"),
                body.replace('\'', "''")
            );
            #[cfg(windows)]
            if crate::cred::process_runs_as_local_system() {
                use base64::Engine as _;
                let utf16le: Vec<u8> = ps_script
                    .encode_utf16()
                    .flat_map(|u| u.to_le_bytes())
                    .collect();
                let b64 = base64::engine::general_purpose::STANDARD.encode(&utf16le);
                let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
                let ps_exe = format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe");
                let line = format!(
                    "\"{ps_exe}\" -NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand {b64}"
                );
                let child = spawn_as_console_user(&ps_exe, &line, &[])?;
                unsafe {
                    windows_sys::Win32::Foundation::CloseHandle(child.thread);
                    windows_sys::Win32::Foundation::CloseHandle(child.process);
                }
                return Ok(());
            }
            let mut c = std::process::Command::new("powershell.exe");
            c.arg("-NoProfile")
                .arg("-NonInteractive")
                .arg("-WindowStyle")
                .arg("Hidden")
                .arg("-Command")
                .arg(ps_script);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                c.creation_flags(0x0800_0000);
            }
            c
        } else {
            let mut c = std::process::Command::new("notify-send");
            if let Some(app) = &payload.app_name {
                c.arg("-a").arg(app);
            }
            let urgency_str = match payload.urgency {
                NotificationUrgency::Low => "low",
                NotificationUrgency::Normal => "normal",
                NotificationUrgency::Critical => "critical",
            };
            c.arg("-u").arg(urgency_str);
            c.arg(&title).arg(&body);
            c
        };

        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());

        match cmd.spawn() {
            Ok(_) => Ok(()),
            Err(e) => {
                tracing::warn!(err = %e, "system notifier spawn failed");
                Err(CoreError::Json(format!("system notify failed: {e}")))
            }
        }
    }
}

/// Dispatches a non-intrusive system toast notification asynchronously without blocking caller.
pub fn show_system_toast(title: &str, body: &str) {
    let mut payload = NotificationPayload::new(title, body);
    payload.app_name = Some("Tetherly".into());
    payload.sound = false;
    std::thread::spawn(move || {
        let _ = SystemNotifier.notify(&payload);
    });
}

/// In-memory notification sink for headless CI, unit tests and assertions.
#[derive(Clone, Default)]
pub struct MemoryNotifier {
    records: Arc<Mutex<Vec<NotificationPayload>>>,
}

impl MemoryNotifier {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn notifications(&self) -> Vec<NotificationPayload> {
        self.records.lock().expect("notifier").clone()
    }

    pub fn records(&self) -> Vec<NotificationPayload> {
        self.records.lock().expect("notifier").clone()
    }

    pub fn count(&self) -> usize {
        self.records.lock().expect("notifier").len()
    }

    pub fn latest(&self) -> Option<NotificationPayload> {
        self.records.lock().expect("notifier").last().cloned()
    }

    pub fn clear(&self) {
        self.records.lock().expect("notifier").clear();
    }
}

impl Notifier for MemoryNotifier {
    fn notify(&self, payload: &NotificationPayload) -> Result<(), CoreError> {
        self.records.lock().expect("notifier").push(payload.clone());
        Ok(())
    }

    fn show(&self, title: &str, body_len: usize, score: i32) -> Result<(), CoreError> {
        let payload =
            NotificationPayload::new(title, format!("<len:{body_len}>")).with_sound(score > 0);
        self.records.lock().expect("notifier").push(payload);
        Ok(())
    }
}

/// Probe a field then apply `insertion::plan`. Never blind-types into the
/// foreground without a current-value probe.
pub fn insert_with_probe(
    current: Option<&str>,
    code: &str,
    read_only: bool,
    write: impl FnOnce(&str) -> Result<(), CoreError>,
) -> Result<InsertionPlan, CoreError> {
    let plan = insertion_plan(current, Some(code), read_only);
    if !plan.should_write() {
        return Err(CoreError::InsertRefused(plan.reason.clone()));
    }
    let typed = plan.typed.clone().unwrap_or_default();
    write(&typed)?;
    Ok(plan)
}

#[cfg(windows)]
pub fn insert_foreground(code: &str) -> Result<InsertionPlan, CoreError> {
    windows_insert(code)
}

#[cfg(not(windows))]
pub fn insert_foreground(code: &str) -> Result<InsertionPlan, CoreError> {
    let _ = code;
    Err(CoreError::InsertRefused(
        "foreground insert is Windows-only in Phase 1; mac next iteration".into(),
    ))
}

#[cfg(windows)]
pub(super) fn windows_insert(code: &str) -> Result<InsertionPlan, CoreError> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetForegroundWindow, GetWindowLongW, IsWindow, SendMessageTimeoutW,
        GWL_STYLE, SMTO_ABORTIFHUNG, WM_SETTEXT,
    };

    const ES_READONLY: i32 = 0x0800;
    const WM_GETTEXTLENGTH: u32 = 0x000E;
    const WM_GETTEXT: u32 = 0x000D;
    const MSG_TIMEOUT_MS: u32 = 200;
    let edit_class: [u16; 5] = [b'E' as u16, b'd' as u16, b'i' as u16, b't' as u16, 0];

    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() || IsWindow(fg) == 0 {
            return Err(CoreError::InsertRefused("no foreground window".into()));
        }
        let mut hwnd = FindWindowExW(
            fg,
            std::ptr::null_mut(),
            edit_class.as_ptr(),
            std::ptr::null(),
        );
        if hwnd.is_null() {
            hwnd = fg;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let read_only = (style & ES_READONLY) != 0;
        let mut len_res: usize = 0;
        let len_ok = SendMessageTimeoutW(
            hwnd,
            WM_GETTEXTLENGTH,
            0,
            0,
            SMTO_ABORTIFHUNG,
            MSG_TIMEOUT_MS,
            &mut len_res,
        );
        let current = if len_ok != 0 && len_res > 0 {
            let cap = len_res.min(1024 * 1024) + 2;
            let mut buf = vec![0u16; cap];
            let mut n: usize = 0;
            let got = SendMessageTimeoutW(
                hwnd,
                WM_GETTEXT,
                buf.len(),
                buf.as_mut_ptr() as isize,
                SMTO_ABORTIFHUNG,
                MSG_TIMEOUT_MS,
                &mut n,
            );
            if got != 0 && n > 0 {
                let bounded = n.min(buf.len());
                let end = buf[..bounded]
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(bounded);
                String::from_utf16_lossy(&buf[..end])
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        insert_with_probe(Some(current.as_str()), code, read_only, |typed| {
            let full = insertion_plan(Some(current.as_str()), Some(code), false)
                .value
                .unwrap_or_else(|| typed.to_string());
            let mut wide: Vec<u16> = full.encode_utf16().chain(std::iter::once(0)).collect();
            let mut set_res: usize = 0;
            if SendMessageTimeoutW(
                hwnd,
                WM_SETTEXT,
                0,
                wide.as_mut_ptr() as isize,
                SMTO_ABORTIFHUNG,
                MSG_TIMEOUT_MS,
                &mut set_res,
            ) == 0
            {
                return Err(CoreError::InsertRefused(
                    "foreground window did not respond to WM_SETTEXT".into(),
                ));
            }
            Ok(())
        })
    }
}
