//! Windows half of [`super::open_client_or_dashboard`].
//!
//! Two Windows-specific facts shape this file. First, both `cmd /C start`
//! and `ShellExecute` report *success* for a URL scheme nobody handles:
//! the shell pops the "You'll need a new app to open this tetherly link"
//! dialog and returns 0, so the deep link has to be gated on the scheme
//! actually being registered (`HKCR\tetherly\shell\open\command`, which
//! merges the per-user and machine class hives the Tauri bundler writes
//! to). Second, the tray panel child runs with `CREATE_NO_WINDOW`, so
//! spawning `cmd` from it would flash a console; `ShellExecuteW` launches
//! the handler or the default browser directly.

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CLASSES_ROOT, HKEY_USERS, KEY_READ,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn is_valid_sid(sid: &str) -> bool {
    sid.strip_prefix("S-1-").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn user_scheme_subkey(sid: &str) -> Option<String> {
    is_valid_sid(sid).then(|| format!(r"{sid}\Software\Classes\tetherly\shell\open\command"))
}

fn reg_key_exists(root: HKEY, subkey: &str) -> bool {
    let sub = wide(subkey);
    let mut key: HKEY = std::ptr::null_mut();
    let rc = unsafe { RegOpenKeyExW(root, sub.as_ptr(), 0, KEY_READ, &mut key) };
    if rc != ERROR_SUCCESS {
        return false;
    }
    unsafe {
        RegCloseKey(key);
    }
    true
}

/// Whether a `tetherly://` handler is registered for the calling user (or,
/// when the daemon runs as LocalSystem, for the active console user whose
/// per-user `HKCU\Software\Classes` hive is not merged into SYSTEM's `HKCR`).
pub(super) fn client_scheme_registered() -> bool {
    if reg_key_exists(HKEY_CLASSES_ROOT, r"tetherly\shell\open\command") {
        return true;
    }
    if crate::cred::process_runs_as_local_system() {
        if let Some(subkey) = crate::cred::console_user_sid()
            .as_deref()
            .and_then(user_scheme_subkey)
        {
            return reg_key_exists(HKEY_USERS, &subkey);
        }
    }
    false
}

/// `ShellExecuteW("open", target)`: a deep link or an `http://` URL. The
/// API contract is "greater than 32 means the shell accepted it".
/// When called from a LocalSystem daemon, always de-escalates to the active
/// interactive console user so browsers and client shells never run as SYSTEM.
pub(super) fn shell_open(target: &str) -> bool {
    if crate::cred::process_runs_as_local_system() {
        return crate::platform::open_as_console_user(target).is_ok();
    }
    let verb = wide("open");
    let target = wide(target);
    let h = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    (h as isize) > 32
}

#[cfg(test)]
mod tests {
    use super::user_scheme_subkey;

    #[test]
    fn user_scheme_subkey_formats_valid_sid() {
        assert_eq!(
            user_scheme_subkey("S-1-5-21-111-222-333-1001").as_deref(),
            Some(r"S-1-5-21-111-222-333-1001\Software\Classes\tetherly\shell\open\command")
        );
        assert_eq!(
            user_scheme_subkey("S-1-5-18").as_deref(),
            Some(r"S-1-5-18\Software\Classes\tetherly\shell\open\command")
        );
    }

    #[test]
    fn user_scheme_subkey_rejects_malformed_or_traversal_sids() {
        for bad in [
            "",
            "S-1-",
            "S-1-5--1001",
            "S-1-5-21-abc",
            "S-2-5-21-1001",
            r"S-1-5-21-1\..\Evil",
            "S-1-5-21-1\0extra",
            "Administrator",
        ] {
            assert_eq!(user_scheme_subkey(bad), None, "{bad:?}");
        }
    }
}
