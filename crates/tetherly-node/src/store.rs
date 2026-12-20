// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Identity and trust persistence. Temp file + rename. Unix 0600; Windows
//! lives under %LOCALAPPDATA% (user ACL) with an explicit read grant for
//! LocalSystem/Administrators so a SYSTEM-launched daemon loads the same
//! identity (`cred::load_or_create_identity` dual-store). Never logs secret
//! bytes.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
pub use tetherly_core::battery::{BatteryStateFrame, BatteryValidator, PowerSource};
pub use tetherly_core::focus::{FocusMode, FocusStateFrame, FocusSyncReqFrame, FocusValidator};
pub use tetherly_core::gesture_map::GestureId;
pub use tetherly_core::media::{MediaCommand, MediaControlMode, MediaStateFrame, PlaybackState};
pub use tetherly_core::topology::{
    DisplayEdge, DisplayRect, EdgeCrossingConfig, EdgeNeighbor, TopologyStateFrame,
    TopologySyncReqFrame, TopologyValidator,
};
use tetherly_core::{ClipSyncMode, MemoryTrustStore, TrustFile};
pub use tetherly_core::{HandoffAction, HandoffEntry, HandoffStatus};
use tetherly_crypto::Identity;
use tracing::info;

pub const IDENTITY_FILE: &str = "identity.bin";
pub const TRUST_FILE: &str = "trusted.json";
pub const NODE_NAME_FILE: &str = "node_name.json";
pub const ROUTES_FILE: &str = "routes.json";
pub const BLOCKED_FILE: &str = "blocked.json";
pub const PROFILES_FILE: &str = "profiles.json";
pub const AUTO_ACCEPT_POLICY_FILE: &str = "auto_accept.json";
pub const CLIPBOARD_POLICY_FILE: &str = "clipboard_policy.json";
pub const HANDOFF_POLICY_FILE: &str = "handoff_policy.json";
pub const HANDOFF_INBOX_FILE: &str = "handoff_inbox.json";
pub const MEDIA_POLICY_FILE: &str = "media_policy.json";
pub const BATTERY_POLICY_FILE: &str = "battery_policy.json";
pub const LOCATOR_POLICY_FILE: &str = "locator_policy.json";
pub const ACTIONS_FILE: &str = "actions.json";
pub const ACTION_POLICY_FILE: &str = "action_policy.json";
pub const FOCUS_POLICY_FILE: &str = "focus_policy.json";
pub const TOPOLOGY_LAYOUT_FILE: &str = "topology_layout.json";
pub const TOPOLOGY_POLICY_FILE: &str = "topology_policy.json";
pub const INPUT_POLICY_FILE: &str = "input_policy.json";
pub const HOTKEYS_FILE: &str = "hotkeys.json";
pub const VIRTUAL_DISPLAY_POLICY_FILE: &str = "virtual_display_policy.json";
pub const AUDIO_ROUTING_POLICY_FILE: &str = "audio_routing_policy.json";
pub const CAMERA_POLICY_FILE: &str = "camera_policy.json";
pub const MICROPHONE_POLICY_FILE: &str = "microphone_policy.json";
pub const BENCH_POLICY_FILE: &str = "bench_policy.json";
pub const BANDWIDTH_PROFILES_FILE: &str = "bandwidth_profiles.json";
pub const GESTURE_MAP_FILE: &str = "gesture_map.json";
pub const PEER_NAMES_FILE: &str = "peer_names.json";
pub const RELAY_CONFIG_FILE: &str = "relay_config.json";
pub const UPDATE_CONFIG_FILE: &str = "update_config.json";
pub const SEND_STAGING_DIR: &str = "send";
pub const DEFAULT_UPDATE_CHECK_INTERVAL_SECS: u64 = 21_600;
pub const MIN_UPDATE_CHECK_INTERVAL_SECS: u64 = 300;
pub const MAX_UPDATE_CHECK_INTERVAL_SECS: u64 = 604_800;
pub const DEFAULT_MAX_HANDOFF_INBOX_ENTRIES: usize = 100;

pub fn send_staging_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(SEND_STAGING_DIR)
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(p) = std::env::var("TETHERLY_DATA_DIR") {
        return PathBuf::from(p);
    }
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(base).join("tetherly");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".local/share/tetherly");
    }
    PathBuf::from(".tetherly")
}

pub fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    restrict_user_only(dir);
    Ok(())
}

/// Create a daemon-owned private directory and reject symlink/reparse roots.
/// On Windows, install a protected DACL for the current owner, SYSTEM and
/// Administrators; on Unix, restrict access to the owner.
pub fn ensure_private_dir(dir: &Path) -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    verify_windows_existing_ancestors_no_reparse(dir)?;
    fs::create_dir_all(dir)?;
    #[cfg(windows)]
    verify_windows_no_reparse_ancestors(dir)?;
    let metadata = fs::symlink_metadata(dir)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "private directory must be a real directory",
        ));
    }
    #[cfg(windows)]
    if is_windows_reparse_point(dir)? {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "private directory must not be a reparse point",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    set_private_directory_acl(dir)?;
    fs::canonicalize(dir)
}

/// Resolve the daemon's update staging directory.
///
/// On Windows when running as `NT AUTHORITY\SYSTEM` (`LocalSystem`), self-update
/// assets must never be staged inside a user-owned `%LOCALAPPDATA%\tetherly\updates`
/// tree; stage under `%ProgramData%\Tetherly\updates` instead. Elsewhere, use
/// `<data_dir>/updates`.
pub fn resolve_system_updates_dir(data_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let program_data = std::env::var_os("ProgramData").map(PathBuf::from);
        resolve_system_updates_dir_with(
            data_dir,
            program_data.as_deref(),
            crate::cred::process_runs_as_local_system(),
        )
    }
    #[cfg(not(windows))]
    {
        resolve_system_updates_dir_with(data_dir, None, false)
    }
}

pub(crate) fn resolve_system_updates_dir_with(
    data_dir: &Path,
    program_data: Option<&Path>,
    as_local_system: bool,
) -> PathBuf {
    if as_local_system {
        let base = program_data
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        base.join("Tetherly").join("updates")
    } else {
        data_dir.join("updates")
    }
}

/// Ensure the update staging root exists with strict ownership/DACL guarantees.
/// When running as `LocalSystem` on Windows, creates/verifies
/// `%ProgramData%\Tetherly\updates` with `SYSTEM` + `Administrators` ownership
/// and protected DACL (rejecting reparse points or user-owned trees).
pub fn ensure_updates_dir(data_dir: &Path) -> std::io::Result<PathBuf> {
    let dir = resolve_system_updates_dir(data_dir);
    #[cfg(windows)]
    if crate::cred::process_runs_as_local_system() {
        return ensure_system_owned_updates_dir(&dir);
    }
    ensure_private_dir(&dir)
}

/// Ensure a subdirectory inside the update staging root exists with SYSTEM-only
/// protection when running as `LocalSystem` on Windows, or private owner-only
/// permissions otherwise.
pub fn ensure_system_or_private_dir(dir: &Path) -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    if crate::cred::process_runs_as_local_system() {
        ensure_system_owned_dir(dir)?;
        return fs::canonicalize(dir);
    }
    ensure_private_dir(dir)
}

/// Verify directory/file security when running as `LocalSystem` on Windows.
/// No-op (apart from rejecting symlinks on existing paths) when not running as
/// `LocalSystem` on Windows.
pub fn verify_system_security_if_needed(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    if crate::cred::process_runs_as_local_system() {
        return verify_windows_system_security(path);
    }
    #[cfg(not(windows))]
    {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "privileged path must not be a symlink",
            ));
        }
    }
    #[cfg(windows)]
    {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || is_windows_reparse_point(path)? {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "privileged path must not be a symlink or reparse point",
            ));
        }
    }
    Ok(())
}

#[cfg(windows)]
const SYSTEM_ONLY_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

#[cfg(windows)]
const TRUSTED_INSTALLER_SID: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

#[cfg(windows)]
struct OwnedWinHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            unsafe {
                let _ = windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
struct LocalAllocSd(windows_sys::Win32::Security::PSECURITY_DESCRIPTOR);

#[cfg(windows)]
impl Drop for LocalAllocSd {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = windows_sys::Win32::Foundation::LocalFree(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn to_wide_nul(path: &Path) -> std::io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    if wide
        .iter()
        .take(wide.len().saturating_sub(1))
        .any(|&w| w == 0)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path contains embedded NUL",
        ));
    }
    Ok(wide)
}

/// Return true if `path` itself has `FILE_ATTRIBUTE_REPARSE_POINT` (without
/// following junctions or symlinks).
#[cfg(windows)]
pub fn is_windows_reparse_point(path: &Path) -> std::io::Result<bool> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, FILE_ATTRIBUTE_REPARSE_POINT, INVALID_FILE_ATTRIBUTES,
    };
    let wide = to_wide_nul(path)?;
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return Err(std::io::Error::last_os_error());
    }
    Ok((attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
}

/// Reject `..` components and check every currently existing ancestor along `path`
/// before calling `fs::create_dir_all`, stopping cleanly once a missing segment
/// is reached.
#[cfg(windows)]
fn verify_windows_existing_ancestors_no_reparse(path: &Path) -> std::io::Result<()> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut cur = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::ParentDir => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "path traversal '..' is not permitted in privileged path",
                ));
            }
            std::path::Component::CurDir => continue,
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                cur.push(comp.as_os_str());
            }
            std::path::Component::Normal(seg) => {
                cur.push(seg);
                match is_windows_reparse_point(&cur) {
                    Ok(true) => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            format!(
                                "refusing reparse point/junction ancestor at {}",
                                cur.display()
                            ),
                        ));
                    }
                    Ok(false) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(())
}

/// Reject `..` components and confirm no existing component along `path` from
/// its root down is a Windows reparse point / junction / symlink.
#[cfg(windows)]
pub fn verify_windows_no_reparse_ancestors(path: &Path) -> std::io::Result<()> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut cur = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::ParentDir => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "path traversal '..' is not permitted in privileged path",
                ));
            }
            std::path::Component::CurDir => continue,
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                cur.push(comp.as_os_str());
            }
            std::path::Component::Normal(seg) => {
                cur.push(seg);
                if is_windows_reparse_point(&cur)? {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("refusing reparse point/junction at {}", cur.display()),
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
#[derive(Clone, Copy)]
enum WindowsDaclPolicy {
    /// No non-privileged SID may hold any write/modify/delete/DAC/owner right.
    StrictNoUnprivilegedWrite,
    /// Allow `BUILTIN\Users` container-inherit (`(CI)(WD,AD,...)`) inherited from
    /// `%ProgramData%` on the `%ProgramData%\Tetherly` parent (created by
    /// `tetherly service install`), while still forbidding `DELETE`,
    /// `FILE_DELETE_CHILD`, `WRITE_DAC`, `WRITE_OWNER`, or object-inherit writes.
    ProgramDataTetherlyParent,
}

/// Verify on Windows that `path` (directory or regular file) has no reparse
/// point/junction in its path chain, is owned by `LocalSystem` (`S-1-5-18`) or
/// `BUILTIN\Administrators` (`S-1-5-32-544`), and grants no unprivileged write
/// permissions in its DACL.
#[cfg(windows)]
pub fn verify_windows_system_security(path: &Path) -> std::io::Result<()> {
    verify_windows_security_with_policy(path, false, WindowsDaclPolicy::StrictNoUnprivilegedWrite)
}

/// Verify a Windows trusted install root such as `%ProgramFiles%`, allowing
/// `NT SERVICE\TrustedInstaller` ownership alongside `SYSTEM`/`Administrators`,
/// while still rejecting reparse points and any unprivileged write ACEs.
#[cfg(windows)]
pub fn verify_windows_trusted_root_security(path: &Path) -> std::io::Result<()> {
    verify_windows_security_with_policy(path, true, WindowsDaclPolicy::StrictNoUnprivilegedWrite)
}

#[cfg(windows)]
fn verify_windows_security_with_policy(
    path: &Path,
    allow_trusted_installer_owner: bool,
    dacl_policy: WindowsDaclPolicy,
) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{
        ERROR_SUCCESS, GENERIC_ALL, GENERIC_WRITE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        AclSizeInformation, EqualSid, GetAce, GetAclInformation, IsValidSid, ACCESS_ALLOWED_ACE,
        ACE_HEADER, ACL, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION, INHERIT_ONLY_ACE,
        OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE,
        FILE_APPEND_DATA, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
        FILE_WRITE_DATA, FILE_WRITE_EA, OPEN_EXISTING, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    };

    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    const ACCESS_DENIED_ACE_TYPE: u8 = 1;
    const SYSTEM_AUDIT_ACE_TYPE: u8 = 2;
    const ACCESS_DENIED_OBJECT_ACE_TYPE: u8 = 6;
    const ACCESS_DENIED_CALLBACK_ACE_TYPE: u8 = 10;
    const ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE: u8 = 12;

    verify_windows_no_reparse_ancestors(path)?;

    let wide = to_wide_nul(path)?;
    // Open with FILE_FLAG_OPEN_REPARSE_POINT so we inspect the target object
    // directly without traversing any late-swapped symlink/junction.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            READ_CONTROL | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let _handle_guard = OwnedWinHandle(handle);

    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("refusing reparse point at {}", path.display()),
        ));
    }

    let mut owner_sid: PSID = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let rc = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner_sid,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    let _sd_guard = LocalAllocSd(sd);
    if rc != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(rc as i32));
    }

    let mut system_sid = sid_from_string("S-1-5-18");
    let mut admins_sid = sid_from_string("S-1-5-32-544");
    let mut ti_sid = sid_from_string(TRUSTED_INSTALLER_SID);
    let mut owner_rights_sid = sid_from_string("S-1-3-4");
    if system_sid.is_empty()
        || admins_sid.is_empty()
        || ti_sid.is_empty()
        || owner_rights_sid.is_empty()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid builtin SID",
        ));
    }

    if owner_sid.is_null() || unsafe { IsValidSid(owner_sid) } == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "missing or invalid NTFS owner SID",
        ));
    }
    let owner_ok = unsafe {
        EqualSid(owner_sid, system_sid.as_mut_ptr() as PSID) != 0
            || EqualSid(owner_sid, admins_sid.as_mut_ptr() as PSID) != 0
            || (allow_trusted_installer_owner
                && EqualSid(owner_sid, ti_sid.as_mut_ptr() as PSID) != 0)
    };
    if !owner_ok {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "untrusted NTFS owner on {} (expected SYSTEM or Administrators)",
                path.display()
            ),
        ));
    }

    if dacl.is_null() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("refusing null DACL on {}", path.display()),
        ));
    }

    let mut acl_size: ACL_SIZE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe {
        GetAclInformation(
            dacl,
            (&mut acl_size as *mut ACL_SIZE_INFORMATION).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }

    let write_bits = FILE_WRITE_DATA
        | FILE_APPEND_DATA
        | FILE_WRITE_EA
        | FILE_DELETE_CHILD
        | FILE_WRITE_ATTRIBUTES
        | DELETE
        | WRITE_DAC
        | WRITE_OWNER
        | GENERIC_WRITE
        | GENERIC_ALL;
    let critical_parent_bits =
        DELETE | FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER | GENERIC_WRITE | GENERIC_ALL;

    for idx in 0..acl_size.AceCount {
        let mut ace_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        if unsafe { GetAce(dacl, idx, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let header = unsafe { *(ace_ptr as *const ACE_HEADER) };
        if (header.AceFlags & INHERIT_ONLY_ACE as u8) != 0 {
            continue;
        }
        match header.AceType {
            ACCESS_DENIED_ACE_TYPE
            | SYSTEM_AUDIT_ACE_TYPE
            | ACCESS_DENIED_OBJECT_ACE_TYPE
            | ACCESS_DENIED_CALLBACK_ACE_TYPE
            | ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE => continue,
            ACCESS_ALLOWED_ACE_TYPE => {}
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "unsupported ACE type {} in DACL on {}",
                        header.AceType,
                        path.display()
                    ),
                ));
            }
        }
        let ace = unsafe { &*(ace_ptr as *const ACCESS_ALLOWED_ACE) };
        if (ace.Mask & write_bits) == 0 {
            continue;
        }
        let ace_sid = (&ace.SidStart as *const u32) as PSID;
        if unsafe { IsValidSid(ace_sid) } == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("invalid SID in DACL on {}", path.display()),
            ));
        }
        let privileged_sid = unsafe {
            EqualSid(ace_sid, system_sid.as_mut_ptr() as PSID) != 0
                || EqualSid(ace_sid, admins_sid.as_mut_ptr() as PSID) != 0
                || EqualSid(ace_sid, ti_sid.as_mut_ptr() as PSID) != 0
                || EqualSid(ace_sid, owner_rights_sid.as_mut_ptr() as PSID) != 0
        };
        if privileged_sid {
            continue;
        }
        match dacl_policy {
            WindowsDaclPolicy::StrictNoUnprivilegedWrite => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "unprivileged write ACE present in DACL on {}",
                        path.display()
                    ),
                ));
            }
            WindowsDaclPolicy::ProgramDataTetherlyParent => {
                // Allow only non-object-inheriting container creation rights from %ProgramData%
                // when %ProgramData%\Tetherly was created by `tetherly service install`.
                if (ace.Mask & critical_parent_bits) != 0
                    || (header.AceFlags & OBJECT_INHERIT_ACE as u8) != 0
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!(
                            "unprivileged control/inherit write ACE on {}",
                            path.display()
                        ),
                    ));
                }
            }
        }
    }

    Ok(())
}

#[cfg(windows)]
fn create_system_dir_with_dacl(path: &Path, sddl: &str) -> std::io::Result<bool> {
    use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;

    let sddl_w: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_w.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let _sd_guard = LocalAllocSd(sd);
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    let path_w = to_wide_nul(path)?;
    let created = unsafe { CreateDirectoryW(path_w.as_ptr(), &sa) };
    if created != 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) {
        return Ok(false);
    }
    Err(err)
}

#[cfg(windows)]
fn is_privileged_windows_owner(
    owner_sid: windows_sys::Win32::Security::PSID,
    allow_trusted_installer_owner: bool,
) -> std::io::Result<bool> {
    use windows_sys::Win32::Security::{EqualSid, IsValidSid, PSID};

    let mut system_sid = sid_from_string("S-1-5-18");
    let mut admins_sid = sid_from_string("S-1-5-32-544");
    let mut ti_sid = sid_from_string(TRUSTED_INSTALLER_SID);
    if system_sid.is_empty() || admins_sid.is_empty() || ti_sid.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid builtin SID",
        ));
    }
    if owner_sid.is_null() || unsafe { IsValidSid(owner_sid) } == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "missing or invalid NTFS owner SID",
        ));
    }
    Ok(unsafe {
        EqualSid(owner_sid, system_sid.as_mut_ptr() as PSID) != 0
            || EqualSid(owner_sid, admins_sid.as_mut_ptr() as PSID) != 0
            || (allow_trusted_installer_owner
                && EqualSid(owner_sid, ti_sid.as_mut_ptr() as PSID) != 0)
    })
}

/// Safely strip legacy inherited `%ProgramData%` ACEs in place by replacing the
/// DACL with a protected `SYSTEM` + `Administrators` ACL on an already
/// privileged-owned, non-reparse directory handle. Never takes ownership of a
/// user-owned directory.
#[cfg(windows)]
fn harden_privileged_dir_dacl_in_place(path: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::Authorization::{
        GetSecurityInfo, SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, SET_ACCESS,
        SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        ACL, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SUB_CONTAINERS_AND_OBJECTS_INHERIT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ALL_ACCESS,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
    };

    const DACL_SECURITY_INFORMATION: u32 = 4;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;

    verify_windows_no_reparse_ancestors(path)?;

    let path_w = to_wide_nul(path)?;
    let handle = unsafe {
        CreateFileW(
            path_w.as_ptr(),
            READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let _handle_guard = OwnedWinHandle(handle);

    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing non-directory or reparse point at {}",
                path.display()
            ),
        ));
    }

    let mut owner_sid: PSID = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let rc = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner_sid,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    let _sd_guard = LocalAllocSd(sd);
    if rc != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(rc as i32));
    }
    if !is_privileged_windows_owner(owner_sid, false)? {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing in-place DACL hardening on untrusted owner directory {}",
                path.display()
            ),
        ));
    }

    let system_sid = sid_from_string("S-1-5-18");
    let admins_sid = sid_from_string("S-1-5-32-544");
    if system_sid.is_empty() || admins_sid.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid builtin SID",
        ));
    }
    let mut sids: Vec<Vec<u64>> = vec![system_sid, admins_sid];
    let mut entries = Vec::with_capacity(sids.len());
    for sid in &mut sids {
        entries.push(EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_ALL_ACCESS,
            grfAccessMode: SET_ACCESS,
            grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: std::ptr::null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: 0,
                ptstrName: sid.as_mut_ptr() as *mut u16,
            },
        });
    }
    let mut acl: *mut ACL = std::ptr::null_mut();
    let rc = unsafe {
        SetEntriesInAclW(
            entries.len() as u32,
            entries.as_ptr(),
            std::ptr::null_mut(),
            &mut acl,
        )
    };
    if rc != ERROR_SUCCESS || acl.is_null() {
        return Err(std::io::Error::from_raw_os_error(rc as i32));
    }
    let rc = unsafe {
        SetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            acl,
            std::ptr::null_mut(),
        )
    };
    unsafe {
        let _ = LocalFree(acl as *mut _);
    }
    if rc != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(rc as i32));
    }
    Ok(())
}

#[cfg(windows)]
fn ensure_system_owned_dir(dir: &Path) -> std::io::Result<()> {
    let created = create_system_dir_with_dacl(dir, SYSTEM_ONLY_DIR_SDDL)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "system directory {} must be a real directory",
                dir.display()
            ),
        ));
    }
    if let Err(err) = verify_windows_system_security(dir) {
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            harden_privileged_dir_dacl_in_place(dir)?;
            verify_windows_system_security(dir)?;
        } else {
            return Err(err);
        }
    }
    let _ = created;
    Ok(())
}

#[cfg(windows)]
fn ensure_system_owned_updates_dir(dir: &Path) -> std::io::Result<PathBuf> {
    let Some(tetherly_dir) = dir.parent() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid system updates directory path",
        ));
    };
    let Some(program_data_dir) = tetherly_dir.parent() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid ProgramData parent for system updates directory",
        ));
    };

    verify_windows_no_reparse_ancestors(program_data_dir)?;
    let pd_meta = fs::symlink_metadata(program_data_dir)?;
    if !pd_meta.is_dir() || pd_meta.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "ProgramData root must be a real directory",
        ));
    }

    let _ = create_system_dir_with_dacl(tetherly_dir, SYSTEM_ONLY_DIR_SDDL)?;
    let parent_meta = fs::symlink_metadata(tetherly_dir)?;
    if !parent_meta.is_dir() || parent_meta.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "system parent directory {} must be a real directory",
                tetherly_dir.display()
            ),
        ));
    }
    if let Err(err) = verify_windows_security_with_policy(
        tetherly_dir,
        false,
        WindowsDaclPolicy::ProgramDataTetherlyParent,
    ) {
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            harden_privileged_dir_dacl_in_place(tetherly_dir)?;
            verify_windows_security_with_policy(
                tetherly_dir,
                false,
                WindowsDaclPolicy::ProgramDataTetherlyParent,
            )?;
        } else {
            return Err(err);
        }
    }

    ensure_system_owned_dir(dir)?;
    fs::canonicalize(dir)
}

#[cfg(windows)]
fn set_private_directory_acl(path: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS, INVALID_HANDLE_VALUE};
    // ACE inheritance flags live on the Security root, not the Authorization
    // submodule (windows-sys 0.59).
    use windows_sys::Win32::Security::Authorization::{
        SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, SET_ACCESS, SE_FILE_OBJECT,
        TRUSTEE_IS_SID, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{ACL, SUB_CONTAINERS_AND_OBJECTS_INHERIT};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ALL_ACCESS,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
    };

    const DACL_SECURITY_INFORMATION: u32 = 4;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
    let path_w = to_wide_nul(path)?;
    // Open the target handle with FILE_FLAG_OPEN_REPARSE_POINT and verify it is a
    // real non-reparse directory before calling handle-based SetSecurityInfo so
    // path swaps cannot redirect ACL application onto another NTFS object.
    let handle = unsafe {
        CreateFileW(
            path_w.as_ptr(),
            WRITE_DAC | READ_CONTROL | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let _handle_guard = OwnedWinHandle(handle);

    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing non-directory or reparse point at {}",
                path.display()
            ),
        ));
    }

    let current_sid = current_user_sid()?;
    let system_sid = sid_from_string("S-1-5-18");
    let admins_sid = sid_from_string("S-1-5-32-544");
    if std::mem::size_of_val(system_sid.as_slice()) < 8
        || std::mem::size_of_val(admins_sid.as_slice()) < 8
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid builtin SID",
        ));
    }
    let mut sids: Vec<Vec<u64>> = vec![system_sid, admins_sid];
    if !sids.iter().any(|existing| existing == &current_sid) {
        sids.push(current_sid);
    }
    let mut entries = Vec::with_capacity(sids.len());
    for sid in &mut sids {
        entries.push(EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_ALL_ACCESS,
            grfAccessMode: SET_ACCESS,
            grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: std::ptr::null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: 0,
                ptstrName: sid.as_mut_ptr() as *mut u16,
            },
        });
    }
    let mut acl: *mut ACL = std::ptr::null_mut();
    // A null old ACL plus SET_ACCESS creates a DACL containing only the listed
    // principals; protected DACL prevents inheritance from a user-writable parent.
    let rc = unsafe {
        SetEntriesInAclW(
            entries.len() as u32,
            entries.as_ptr(),
            std::ptr::null_mut(),
            &mut acl,
        )
    };
    if rc != ERROR_SUCCESS || acl.is_null() {
        return Err(std::io::Error::from_raw_os_error(rc as i32));
    }
    let rc = unsafe {
        SetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            acl,
            std::ptr::null_mut(),
        )
    };
    unsafe {
        let _ = LocalFree(acl as *mut _);
    }
    if rc != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(rc as i32));
    }
    Ok(())
}

#[cfg(windows)]
fn current_user_sid() -> std::io::Result<Vec<u64>> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{
        GetLengthSid, GetTokenInformation, IsValidSid, TokenUser, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut needed = 0u32;
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
    if (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
        let err = std::io::Error::last_os_error();
        unsafe {
            let _ = CloseHandle(token);
        }
        return Err(if err.raw_os_error().unwrap_or(0) != 0 {
            err
        } else {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "TokenUser buffer size invalid",
            )
        });
    }
    let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
    let mut buffer = vec![0u64; words];
    let buf_bytes = (words * std::mem::size_of::<u64>()) as u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr() as *mut _,
            buf_bytes,
            &mut needed,
        )
    };
    let get_err = if ok == 0 {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    unsafe {
        let _ = CloseHandle(token);
    }
    if let Some(e) = get_err {
        return Err(e);
    }
    if (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "TokenUser size underflow",
        ));
    }
    let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    let sid = user.User.Sid;
    if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid current SID",
        ));
    }
    let len = unsafe { GetLengthSid(sid) } as usize;
    if len < 8 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid current SID length",
        ));
    }
    let sid_words = len.div_ceil(std::mem::size_of::<u64>());
    let mut out = vec![0u64; sid_words];
    unsafe {
        std::ptr::copy_nonoverlapping(sid as *const u8, out.as_mut_ptr() as *mut u8, len);
    }
    Ok(out)
}

fn restrict_user_only(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            let mut p = meta.permissions();
            p.set_mode(0o700);
            let _ = fs::set_permissions(path, p);
        }
    }
    let _ = path;
}

fn restrict_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            let mut p = meta.permissions();
            p.set_mode(0o600);
            let _ = fs::set_permissions(path, p);
        }
    }
    #[cfg(windows)]
    if path.file_name().and_then(|n| n.to_str()) == Some(IDENTITY_FILE) {
        grant_identity_file_system_read(path);
    }
    let _ = path;
}

/// Grant `NT AUTHORITY\SYSTEM` and `BUILTIN\Administrators` read access on
/// `path` (Windows only), preserving the existing DACL.
///
/// The daemon runs under two privilege chains that must load the same
/// identity (production 2026-11-12): the interactive user's scheduled tasks
/// (vault-readable, file co-held) and the SYSTEM `TetherlySystemLauncher`
/// task (vault invisible by design — Credential Manager is per-logon-session
/// — so the file side is its only store). Without this grant the SYSTEM
/// process hits "access denied" on the user-profile file and, with the vault
/// opt-out in `cred::vault_enabled_for`, has no fallback: the service chain
/// would refuse to start or (before the `VaultUnavailable` guard) silently
/// mint a new identity and destroy every pairing.
///
/// Idempotent and best effort: on any Win32 error the file keeps its current
/// ACL; the interactive-user chain still works and the failure is visible as
/// a SYSTEM-side startup error, not a corruption.
#[cfg(windows)]
fn grant_identity_file_system_read(path: &Path) {
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Security::Authorization::{
        GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W,
        SET_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::ACL;

    // Canonical FILE_GENERIC_READ: READ_CONTROL | FILE_READ_DATA |
    // FILE_READ_ATTRIBUTES | FILE_READ_EA | SYNCHRONIZE.
    const FILE_GENERIC_READ: u32 =
        0x0002_0000 | 0x0000_0001 | 0x0000_0080 | 0x0000_0008 | 0x0010_0000;
    const DACL_SECURITY_INFORMATION: u32 = 4;

    let Some(path_str) = path.to_str() else {
        return;
    };
    let mut path_w: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

    // SID strings avoid name-lookup flakiness on non-English Windows.
    let mut system_sid = sid_from_string("S-1-5-18");
    let mut admins_sid = sid_from_string("S-1-5-32-544");
    if std::mem::size_of_val(system_sid.as_slice()) < 8
        || std::mem::size_of_val(admins_sid.as_slice()) < 8
    {
        return;
    }

    // Read the CURRENT DACL first: SetEntriesInAclW merges the explicit
    // entries into the given old ACL, and passing NULL would REPLACE the
    // whole DACL — dropping the owner's own access on the identity file.
    //
    // GetNamedSecurityInfoW contract: the returned pDacl points INSIDE the
    // SECURITY_DESCRIPTOR it also allocates. Freeing the DACL pointer itself
    // (an interior pointer) corrupts the heap — production 0xc0000374 crash
    // three seconds after the v0.2.20 hot-restart, once atomic_write began
    // hitting this path on every state file. Only the descriptor out-param
    // may go to LocalFree.
    let mut old_acl: *mut ACL = std::ptr::null_mut();
    let mut old_sd: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: path_w is NUL-terminated; the returned descriptor is freed via
    // LocalFree on every exit path below, never the interior DACL pointer.
    let rc = unsafe {
        GetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut old_acl,
            std::ptr::null_mut(),
            &mut old_sd,
        )
    };
    if rc != ERROR_SUCCESS {
        tracing::warn!(rc = rc, "reading identity file DACL failed");
        return;
    }

    let system_trustee = TRUSTEE_W {
        pMultipleTrustee: std::ptr::null_mut(),
        MultipleTrusteeOperation: 0,
        TrusteeForm: TRUSTEE_IS_SID,
        TrusteeType: 0,
        ptstrName: system_sid.as_mut_ptr() as *mut u16,
    };
    let admins_trustee = TRUSTEE_W {
        pMultipleTrustee: std::ptr::null_mut(),
        MultipleTrusteeOperation: 0,
        TrusteeForm: TRUSTEE_IS_SID,
        TrusteeType: 0,
        ptstrName: admins_sid.as_mut_ptr() as *mut u16,
    };
    let entries = [
        EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_GENERIC_READ,
            grfAccessMode: SET_ACCESS,
            grfInheritance: 0,
            Trustee: system_trustee,
        },
        EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_GENERIC_READ,
            grfAccessMode: SET_ACCESS,
            grfInheritance: 0,
            Trustee: admins_trustee,
        },
    ];
    let mut new_acl: *mut ACL = std::ptr::null_mut();
    // SAFETY: entries is a valid array of two EXPLICIT_ACCESS_W; old_acl is
    // the DACL fetched above (possibly NULL when the file had none) and the
    // merged result is allocated by the API.
    let rc = unsafe { SetEntriesInAclW(2, entries.as_ptr(), old_acl, &mut new_acl) };
    if rc != ERROR_SUCCESS || new_acl.is_null() {
        // SAFETY: on SetEntriesInAclW failure there is nothing new to free;
        // the descriptor from GetNamedSecurityInfoW must still be freed.
        unsafe {
            let _ = LocalFree(old_sd as *mut _);
        }
        tracing::warn!(rc = rc, "merging SYSTEM read ACEs failed");
        return;
    }
    // SAFETY: path_w is NUL-terminated; new_acl is a valid ACL from
    // SetEntriesInAclW; owner/group/SACL params are unused (null).
    let rc2 = unsafe {
        SetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            new_acl,
            std::ptr::null_mut(),
        )
    };
    // SAFETY: new_acl was allocated by SetEntriesInAclW (its own heap block,
    // LocalFree per its contract); old_sd was allocated by
    // GetNamedSecurityInfoW and frees the DACL that lives inside it.
    unsafe {
        let _ = LocalFree(new_acl as *mut _);
        let _ = LocalFree(old_sd as *mut _);
    }
    if rc2 != ERROR_SUCCESS {
        tracing::warn!(rc = rc2, "SYSTEM read grant on identity file failed");
    }
}

/// Parse a minimal `S-1-5-<a>` style SID string into an 8-byte aligned binary
/// buffer. Returns an empty vec on malformed input. Only authority value 5 (NT)
/// is supported — that covers LocalSystem (S-1-5-18) and builtin groups.
#[cfg(windows)]
fn sid_from_string(s: &str) -> Vec<u64> {
    let parts: Vec<&str> = s.split('-').collect();
    // S-1-<authority>-<sub>...
    if parts.len() < 4 || parts[0] != "S" || parts[1] != "1" {
        return Vec::new();
    }
    let authority: u64 = match parts[2].parse() {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    if authority > u32::MAX as u64 {
        return Vec::new();
    }
    let mut subs = Vec::new();
    for p in &parts[3..] {
        match p.parse::<u32>() {
            Ok(v) => subs.push(v),
            Err(_) => return Vec::new(),
        }
    }
    if subs.is_empty() || subs.len() > 15 {
        return Vec::new();
    }
    let byte_len = 8 + 4 * subs.len();
    let mut raw = [0u8; 68];
    raw[0] = 1; // revision
    raw[1] = subs.len() as u8;
    // IdentifierAuthority is a 48-bit (6-byte) big-endian field; u64::to_be_bytes
    // yields 8, so drop the two leading zero bytes. Writing all 8 shifts every
    // following byte and produces an invalid SID (production 2026-11-12: the
    // granted ACEs showed up as unresolvable S-1-0-* trustees).
    raw[2..8].copy_from_slice(&authority.to_be_bytes()[2..]);
    for (idx, sub) in subs.into_iter().enumerate() {
        let start = 8 + idx * 4;
        raw[start..start + 4].copy_from_slice(&sub.to_le_bytes());
    }
    raw[..byte_len]
        .chunks(8)
        .map(|chunk| {
            let mut buf = [0u8; 8];
            buf[..chunk.len()].copy_from_slice(chunk);
            u64::from_ne_bytes(buf)
        })
        .collect()
}

static ATOMIC_WRITE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static ROUTES_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure_dir(parent)?;
    }
    let seq = ATOMIC_WRITE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("state");
    let tmp_name = format!(".{file_name}.{}.{seq}.tmp", std::process::id());
    let tmp = match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    };
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Private files (especially identity.bin) must never briefly exist
        // with relaxed umask permissions before rename + restrict_file.
        opts.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        // Explicitly close the write handle before renaming so Windows never
        // keeps an open handle across the rename.
        drop(f);
        fs::rename(&tmp, path)?;
        #[cfg(unix)]
        {
            let sync_dir = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            if let Ok(dir_file) = fs::File::open(sync_dir) {
                let _ = dir_file.sync_all();
            }
        }
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    restrict_file(path);
    Ok(())
}

pub fn load_or_create_identity(dir: &Path) -> Result<Identity, NodeStoreError> {
    ensure_dir(dir)?;
    let path = dir.join(IDENTITY_FILE);
    if path.exists() {
        let bytes = fs::read(&path)?;
        let id = Identity::from_bytes(&bytes).map_err(|_| NodeStoreError::Corrupt)?;
        info!(device_id = %id.device_id(), "loaded identity");
        return Ok(id);
    }
    let id = Identity::generate().map_err(|_| NodeStoreError::Rng)?;
    atomic_write(&path, &*id.to_bytes())?;
    info!(device_id = %id.device_id(), "created identity");
    Ok(id)
}

pub fn load_trust(dir: &Path) -> Result<MemoryTrustStore, NodeStoreError> {
    let path = dir.join(TRUST_FILE);
    let mut store = MemoryTrustStore::default();
    if !path.exists() {
        return Ok(store);
    }
    let bytes = fs::read(&path)?;
    let file: TrustFile = serde_json::from_slice(&bytes)?;
    store.load(file.into_peers()?);
    Ok(store)
}

pub fn save_trust(dir: &Path, store: &MemoryTrustStore) -> Result<(), NodeStoreError> {
    let file = TrustFile::from_peers(&store.all());
    let bytes = serde_json::to_vec_pretty(&file)?;
    atomic_write(&dir.join(TRUST_FILE), &bytes)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NodeNameFile {
    name: String,
}

/// Load persisted self node display name if valid; returns `None` when absent or invalid.
pub fn load_node_name(dir: &Path) -> Option<String> {
    let path = dir.join(NODE_NAME_FILE);
    let bytes = fs::read(&path).ok()?;
    let parsed: NodeNameFile = serde_json::from_slice(&bytes).ok()?;
    let trimmed = parsed.name.trim();
    if trimmed.is_empty() || trimmed.len() > 64 || trimmed.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Persist the self node display name atomically under `<data_dir>/node_name.json`.
pub fn save_node_name(dir: &Path, name: &str) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    let bytes = serde_json::to_vec_pretty(&NodeNameFile {
        name: name.trim().to_string(),
    })?;
    atomic_write(&dir.join(NODE_NAME_FILE), &bytes)?;
    Ok(())
}

/// Load persisted last-known peer display names (`device_id -> hostname`).
pub fn load_peer_names(dir: &Path) -> HashMap<String, String> {
    let path = dir.join(PEER_NAMES_FILE);
    let Ok(bytes) = fs::read(&path) else {
        return HashMap::new();
    };
    let Ok(raw) = serde_json::from_slice::<HashMap<String, String>>(&bytes) else {
        return HashMap::new();
    };
    raw.into_iter()
        .filter_map(|(k, v)| {
            let trimmed = v.trim();
            if trimmed.is_empty() || trimmed.len() > 64 || trimmed.chars().any(|c| c.is_control()) {
                None
            } else {
                Some((k, trimmed.to_string()))
            }
        })
        .collect()
}

/// Persist last-known peer display names atomically under `<data_dir>/peer_names.json`.
pub fn save_peer_names(dir: &Path, names: &HashMap<String, String>) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    let bytes = serde_json::to_vec_pretty(names)?;
    atomic_write(&dir.join(PEER_NAMES_FILE), &bytes)?;
    Ok(())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct RouteTable {
    pub routes: Vec<Route>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Route {
    pub device_id: String,
    pub addr: String,
}

pub fn try_load_routes(dir: &Path) -> Result<RouteTable, NodeStoreError> {
    let path = dir.join(ROUTES_FILE);
    match fs::read(&path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(RouteTable::default()),
        Err(e) => Err(NodeStoreError::Io(e)),
    }
}

pub fn load_routes(dir: &Path) -> RouteTable {
    match try_load_routes(dir) {
        Ok(table) => table,
        Err(e) => {
            tracing::warn!(error = %e, "failed to load routes.json; returning empty view");
            RouteTable::default()
        }
    }
}

fn save_routes_locked(dir: &Path, table: &RouteTable) -> Result<(), NodeStoreError> {
    atomic_write(&dir.join(ROUTES_FILE), &serde_json::to_vec_pretty(table)?)?;
    Ok(())
}

pub fn save_routes(dir: &Path, table: &RouteTable) -> Result<(), NodeStoreError> {
    let _guard = ROUTES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    save_routes_locked(dir, table)
}

pub fn remember_route(dir: &Path, device_id: &str, addr: &str) -> Result<bool, NodeStoreError> {
    let _guard = ROUTES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut table = try_load_routes(dir)?;
    let is_update = if let Some(r) = table.routes.iter_mut().find(|r| r.device_id == device_id) {
        r.addr = addr.to_string();
        true
    } else {
        table.routes.push(Route {
            device_id: device_id.to_string(),
            addr: addr.to_string(),
        });
        false
    };
    save_routes_locked(dir, &table)?;
    Ok(is_update)
}

pub fn forget_route(dir: &Path, device_id: &str) -> Result<bool, NodeStoreError> {
    let _guard = ROUTES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut table = try_load_routes(dir)?;
    let initial_len = table.routes.len();
    table.routes.retain(|r| r.device_id != device_id);
    let removed = table.routes.len() < initial_len;
    if removed {
        save_routes_locked(dir, &table)?;
    }
    Ok(removed)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct BlockedPeer {
    pub device_id: String,
    pub reason: Option<String>,
    pub blocked_at: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default, PartialEq, Eq)]
pub struct BlockedTable {
    pub peers: Vec<BlockedPeer>,
}

pub fn load_blocked(dir: &Path) -> BlockedTable {
    let path = dir.join(BLOCKED_FILE);
    let Ok(raw) = fs::read(&path) else {
        return BlockedTable::default();
    };
    match serde_json::from_slice(&raw) {
        Ok(t) => t,
        Err(e) => {
            // Fail closed: a damaged blocklist must not silently unblock
            // everyone (and the next `add_blocked_peer` would then persist
            // that). Keep the original bytes and salvage every device id.
            let backup = dir.join(format!("{BLOCKED_FILE}.corrupt"));
            if !backup.exists() {
                let _ = fs::write(&backup, &raw);
            }
            let table = salvage_blocked(&raw);
            tracing::error!(
                error = %e,
                salvaged = table.peers.len(),
                "blocked.json is corrupt; kept a .corrupt copy and salvaged device ids"
            );
            table
        }
    }
}

/// Every well-formed `tdev_…` id found anywhere in `raw`, de-duplicated in
/// order of appearance.
fn salvage_blocked(raw: &[u8]) -> BlockedTable {
    let text = String::from_utf8_lossy(raw);
    let mut peers: Vec<BlockedPeer> = Vec::new();
    for tok in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if tetherly_core::DeviceId::parse(tok).is_ok() && !peers.iter().any(|p| p.device_id == tok)
        {
            peers.push(BlockedPeer {
                device_id: tok.to_string(),
                reason: Some("recovered from corrupt blocked.json".into()),
                blocked_at: 0,
            });
        }
    }
    BlockedTable { peers }
}

pub fn save_blocked(dir: &Path, table: &BlockedTable) -> Result<(), NodeStoreError> {
    atomic_write(&dir.join(BLOCKED_FILE), &serde_json::to_vec_pretty(table)?)?;
    Ok(())
}

pub fn add_blocked_peer(
    dir: &Path,
    device_id: &str,
    reason: Option<&str>,
    now_ms: u64,
) -> Result<bool, NodeStoreError> {
    let mut table = load_blocked(dir);
    let is_update = if let Some(p) = table.peers.iter_mut().find(|p| p.device_id == device_id) {
        p.reason = reason.map(ToString::to_string);
        p.blocked_at = now_ms;
        true
    } else {
        table.peers.push(BlockedPeer {
            device_id: device_id.to_string(),
            reason: reason.map(ToString::to_string),
            blocked_at: now_ms,
        });
        false
    };
    save_blocked(dir, &table)?;
    Ok(is_update)
}

pub fn remove_blocked_peer(dir: &Path, device_id: &str) -> Result<bool, NodeStoreError> {
    let mut table = load_blocked(dir);
    let initial_len = table.peers.len();
    table.peers.retain(|p| p.device_id != device_id);
    let removed = table.peers.len() < initial_len;
    if removed {
        save_blocked(dir, &table)?;
    }
    Ok(removed)
}

pub fn is_peer_blocked(dir: &Path, device_id: &str) -> bool {
    let table = load_blocked(dir);
    table.peers.iter().any(|p| p.device_id == device_id)
}

/// Device classification / form-factor enumeration.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum DeviceType {
    Desktop,
    Laptop,
    Phone,
    Tablet,
    Server,
    Cloud,
    #[default]
    Other,
}

impl DeviceType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Laptop => "laptop",
            Self::Phone => "phone",
            Self::Tablet => "tablet",
            Self::Server => "server",
            Self::Cloud => "cloud",
            Self::Other => "other",
        }
    }

    pub fn icon(&self) -> &'static str {
        match self {
            Self::Desktop => "💻",
            Self::Laptop => "💻",
            Self::Phone => "📱",
            Self::Tablet => "📱",
            Self::Server => "🖥️",
            Self::Cloud => "☁️",
            Self::Other => "📟",
        }
    }
}

impl std::str::FromStr for DeviceType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "desktop" => Ok(Self::Desktop),
            "laptop" => Ok(Self::Laptop),
            "phone" | "mobile" => Ok(Self::Phone),
            "tablet" | "pad" => Ok(Self::Tablet),
            "server" | "nas" => Ok(Self::Server),
            "cloud" | "vps" => Ok(Self::Cloud),
            "other" | "" => Ok(Self::Other),
            unknown => Err(format!(
                "invalid device type '{unknown}': expected desktop, laptop, phone, tablet, server, cloud, or other"
            )),
        }
    }
}

/// Rich metadata profile for a mesh peer device.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PeerProfile {
    pub device_id: String,
    #[serde(default)]
    pub device_type: DeviceType,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub updated_ms: u64,
}

/// Persistent table containing all known peer profiles.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default, PartialEq, Eq)]
pub struct ProfileTable {
    #[serde(default)]
    pub profiles: Vec<PeerProfile>,
}

pub fn load_profiles(dir: &Path) -> ProfileTable {
    let path = dir.join(PROFILES_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_profiles(dir: &Path, table: &ProfileTable) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(&dir.join(PROFILES_FILE), &serde_json::to_vec_pretty(table)?)?;
    Ok(())
}

/// Routing destination selector for targeted dispatch (single peer, tag multicast, group multicast, device-type fan-out, or all online peers).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetSelector {
    /// Direct single peer target by device ID, hex prefix, or alias.
    Peer(String),
    /// Multicast to all peers matching a specific tag (e.g., "lab", "backup").
    Tag(String),
    /// Multicast to all peers belonging to an organizational group (e.g., "office", "homelab").
    Group(String),
    /// Fan-out to all peers matching a device form-factor type (e.g., Server, Desktop).
    Type(DeviceType),
    /// Broadcast to all currently connected/online live peers.
    AllOnline,
}

impl TargetSelector {
    pub fn as_label(&self) -> String {
        match self {
            Self::Peer(p) => format!("peer:{p}"),
            Self::Tag(t) => format!("tag:{t}"),
            Self::Group(g) => format!("group:{g}"),
            Self::Type(dt) => format!("type:{}", dt.as_str()),
            Self::AllOnline => "all_online".to_string(),
        }
    }

    pub fn from_query(
        peer: Option<&str>,
        tag: Option<&str>,
        group: Option<&str>,
        dev_type: Option<&str>,
        all: bool,
    ) -> Result<Self, String> {
        if all {
            return Ok(Self::AllOnline);
        }
        if let Some(t) = tag.filter(|s| !s.trim().is_empty()) {
            return Ok(Self::Tag(t.trim().to_string()));
        }
        if let Some(g) = group.filter(|s| !s.trim().is_empty()) {
            return Ok(Self::Group(g.trim().to_string()));
        }
        if let Some(dt_str) = dev_type.filter(|s| !s.trim().is_empty()) {
            let dt = dt_str.parse::<DeviceType>()?;
            return Ok(Self::Type(dt));
        }
        if let Some(p) = peer.filter(|s| !s.trim().is_empty()) {
            return Ok(Self::Peer(p.trim().to_string()));
        }
        Err("missing target destination: specify peer, tag, group, type, or all".to_string())
    }
}

pub const AUTO_ACCEPT_FILE: &str = "auto_accept.json";

/// Granular scoped auto-accept policy for inbound file transfer offers.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct AutoAcceptPolicy {
    /// Global master toggle for auto-accepting file transfers.
    pub enabled: bool,
    /// List of organizational group names whose members are permitted to auto-accept without interactive confirmation.
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    /// List of peer profile tags whose members are permitted to auto-accept.
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    /// List of device form factors allowed to auto-accept.
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
    /// Optional maximum file size in bytes eligible for automatic acceptance (None = no size limit up to FILE_MAX).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_file_size: Option<u64>,
}

impl AutoAcceptPolicy {
    /// Evaluates whether an incoming file offer from a peer matching `profile` and of size `file_size`
    /// should be automatically accepted according to policy rules.
    pub fn is_eligible(&self, profile: &PeerProfile, file_size: u64) -> bool {
        if !self.enabled {
            return false;
        }
        if let Some(max_sz) = self.max_file_size {
            if file_size > max_sz {
                return false;
            }
        }
        // If no specific group/tag/type filters are configured, policy applies to all trusted peers
        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        // Match group
        if let Some(ref grp) = profile.group {
            let grp_lower = grp.to_ascii_lowercase();
            if self
                .allowed_groups
                .iter()
                .any(|g| g.to_ascii_lowercase() == grp_lower)
            {
                return true;
            }
        }

        // Match tags
        for t in &profile.tags {
            let t_lower = t.to_ascii_lowercase();
            if self
                .allowed_tags
                .iter()
                .any(|rule_tag| rule_tag.to_ascii_lowercase() == t_lower)
            {
                return true;
            }
        }

        // Match device type
        self.allowed_types.contains(&profile.device_type)
    }
}

pub fn load_auto_accept_policy(dir: &Path) -> AutoAcceptPolicy {
    let path = dir.join(AUTO_ACCEPT_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_auto_accept_policy(
    dir: &Path,
    policy: &AutoAcceptPolicy,
) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(AUTO_ACCEPT_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

pub const DEFAULT_MAX_CLIP_AUTO_SYNC_BYTES: usize = 65536; // 64 KiB

fn default_true() -> bool {
    true
}

fn default_max_clip_auto_sync_bytes() -> usize {
    DEFAULT_MAX_CLIP_AUTO_SYNC_BYTES
}

/// Granular scoped auto-sync policy for cross-device clipboard distribution.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ClipboardPolicy {
    /// Operating synchronization mode (Manual, BidirectionalAuto, SendOnly, ReceiveOnly).
    #[serde(default)]
    pub mode: ClipSyncMode,
    /// Whether the Zero-Plaintext sensitive leak guard is enabled (rejecting private keys, API tokens, JWTs, etc.).
    #[serde(default = "default_true")]
    pub sensitive_guard: bool,
    /// List of organizational group names whose members are permitted for automatic sync (empty = all trusted).
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    /// List of peer profile tags whose members are permitted for automatic sync (empty = all trusted).
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    /// List of device form factors allowed for automatic sync (empty = all trusted).
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
    /// Maximum payload size in bytes permitted for automatic synchronization (default: 64 KiB).
    #[serde(default = "default_max_clip_auto_sync_bytes")]
    pub max_payload_bytes: usize,
    /// Optional auto-clear countdown in seconds for local clipboard after receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_clear_timeout_secs: Option<u64>,
    /// Policy-file schema version. `None` marks a legacy (pre-0.1.92) file,
    /// whose `mode` defaulted to `manual`; `load_clipboard_policy` migrates
    /// exactly that shape to the current default once. Files written by this
    /// version always carry `Some(CLIPBOARD_POLICY_VERSION)`, so a manual
    /// mode set explicitly afterwards is never re-migrated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<u32>,
}

/// Current `ClipboardPolicy` schema version. v1 = the unversioned pre-0.1.92
/// era (mode defaulted to `manual`); v2 = `bidirectional_auto` product
/// default with one-time legacy migration.
pub const CLIPBOARD_POLICY_VERSION: u32 = 2;

impl Default for ClipboardPolicy {
    fn default() -> Self {
        Self {
            // Bidirectional auto-sync is the product default (ADR: cross-device
            // clipboard must "just work" on copy). Manual is an explicit opt-out
            // persisted via /api/clip/policy. Previously defaulted to Manual,
            // which silently disabled passive clipboard watching on fresh
            // installs — the "one side copied, other side no effect" bug.
            mode: ClipSyncMode::BidirectionalAuto,
            sensitive_guard: true,
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
            max_payload_bytes: DEFAULT_MAX_CLIP_AUTO_SYNC_BYTES,
            auto_clear_timeout_secs: None,
            policy_version: Some(CLIPBOARD_POLICY_VERSION),
        }
    }
}

impl ClipboardPolicy {
    /// Evaluates whether an outbound or inbound clipboard synchronization is permitted for the given peer profile.
    pub fn is_peer_eligible(&self, profile: &PeerProfile) -> bool {
        // If no specific group/tag/type filters are configured, policy applies to all trusted peers
        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        // Match group
        if let Some(ref grp) = profile.group {
            let grp_lower = grp.to_ascii_lowercase();
            if self
                .allowed_groups
                .iter()
                .any(|g| g.to_ascii_lowercase() == grp_lower)
            {
                return true;
            }
        }

        // Match tags
        for t in &profile.tags {
            let t_lower = t.to_ascii_lowercase();
            if self
                .allowed_tags
                .iter()
                .any(|rule_tag| rule_tag.to_ascii_lowercase() == t_lower)
            {
                return true;
            }
        }

        // Match device type
        self.allowed_types.contains(&profile.device_type)
    }
}

pub fn load_clipboard_policy(dir: &Path) -> ClipboardPolicy {
    let path = dir.join(CLIPBOARD_POLICY_FILE);
    let parsed = fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<ClipboardPolicy>(&b).ok());
    match parsed {
        None => ClipboardPolicy::default(),
        Some(mut policy) => {
            let legacy = policy.policy_version.is_none();
            if legacy {
                // One-time migration of a pre-0.1.92 policy file: its `mode`
                // field defaulted to `manual` (the old product default), so a
                // persisted `manual` there is the old default, not a choice
                // made under the bidirectional_auto regime. Migrate it so the
                // "one side copied, other side no effect" root fix actually
                // reaches upgraded installs; stamp the version so a manual
                // mode set explicitly from now on is respected forever.
                if policy.mode == ClipSyncMode::Manual {
                    policy.mode = ClipSyncMode::BidirectionalAuto;
                }
                policy.policy_version = Some(CLIPBOARD_POLICY_VERSION);
                if save_clipboard_policy(dir, &policy).is_err() {
                    // Migration is best-effort: keep serving the migrated
                    // policy even if the write-back fails (e.g. read-only dir);
                    // the next explicit save stamps the version anyway.
                }
            }
            policy
        }
    }
}

pub fn save_clipboard_policy(dir: &Path, policy: &ClipboardPolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    let mut stamped = policy.clone();
    stamped.policy_version = Some(CLIPBOARD_POLICY_VERSION);
    atomic_write(
        &dir.join(CLIPBOARD_POLICY_FILE),
        &serde_json::to_vec_pretty(&stamped)?,
    )?;
    Ok(())
}

fn default_handoff_action() -> HandoffAction {
    HandoffAction::PromptOnly
}

fn default_max_handoff_inbox_entries() -> usize {
    DEFAULT_MAX_HANDOFF_INBOX_ENTRIES
}

/// Node policy governing inbound resource and URL handoff execution and profile scoping.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HandoffPolicy {
    #[serde(default = "default_handoff_action")]
    pub action: HandoffAction,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
    #[serde(default = "default_max_handoff_inbox_entries")]
    pub max_inbox_entries: usize,
}

impl Default for HandoffPolicy {
    fn default() -> Self {
        Self {
            action: HandoffAction::PromptOnly,
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
            max_inbox_entries: DEFAULT_MAX_HANDOFF_INBOX_ENTRIES,
        }
    }
}

impl HandoffPolicy {
    /// Checks whether an inbound handoff is permitted to automatically open based on peer profile.
    pub fn is_peer_eligible_for_auto_open(&self, profile: &PeerProfile) -> bool {
        if !self.action.allows_auto_open() {
            return false;
        }

        // If no filter is configured, all trusted peers with AutoOpen policy are eligible
        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        // Match group
        if let Some(ref grp) = profile.group {
            let grp_lower = grp.to_ascii_lowercase();
            if self
                .allowed_groups
                .iter()
                .any(|g| g.to_ascii_lowercase() == grp_lower)
            {
                return true;
            }
        }

        // Match tags
        for t in &profile.tags {
            let t_lower = t.to_ascii_lowercase();
            if self
                .allowed_tags
                .iter()
                .any(|rule_tag| rule_tag.to_ascii_lowercase() == t_lower)
            {
                return true;
            }
        }

        // Match device type
        self.allowed_types.contains(&profile.device_type)
    }
}

pub fn load_handoff_policy(dir: &Path) -> HandoffPolicy {
    let path = dir.join(HANDOFF_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_handoff_policy(dir: &Path, policy: &HandoffPolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(HANDOFF_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

/// In-memory and persisted handoff inbox table.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct HandoffInboxTable {
    #[serde(default)]
    pub entries: Vec<HandoffEntry>,
}

impl HandoffInboxTable {
    pub fn add(&mut self, entry: HandoffEntry, max_entries: usize) {
        // Prepend new entry
        self.entries.insert(0, entry);
        if max_entries > 0 && self.entries.len() > max_entries {
            self.entries.truncate(max_entries);
        }
    }

    pub fn find(&self, id: &str) -> Option<&HandoffEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut HandoffEntry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    pub fn remove(&mut self, id: &str) -> Option<HandoffEntry> {
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            Some(self.entries.remove(pos))
        } else {
            None
        }
    }

    pub fn clear(&mut self) -> usize {
        let count = self.entries.len();
        self.entries.clear();
        count
    }
}

pub fn load_handoff_inbox(dir: &Path) -> HandoffInboxTable {
    let path = dir.join(HANDOFF_INBOX_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_handoff_inbox(dir: &Path, table: &HandoffInboxTable) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(HANDOFF_INBOX_FILE),
        &serde_json::to_vec_pretty(table)?,
    )?;
    Ok(())
}

fn default_media_control_mode() -> MediaControlMode {
    MediaControlMode::Allow
}

fn default_max_volume_limit() -> u8 {
    100
}

/// Node policy governing inbound media control commands and profile scoping.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaControlPolicy {
    #[serde(default = "default_media_control_mode")]
    pub mode: MediaControlMode,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
    #[serde(default = "default_max_volume_limit")]
    pub max_volume_limit: u8,
    #[serde(default = "default_true")]
    pub allow_seek: bool,
}

impl Default for MediaControlPolicy {
    fn default() -> Self {
        Self {
            mode: MediaControlMode::Allow,
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
            max_volume_limit: 100,
            allow_seek: true,
        }
    }
}

impl MediaControlPolicy {
    /// Checks whether an inbound media command is eligible to be processed based on peer profile.
    pub fn is_peer_eligible(&self, profile: &PeerProfile) -> bool {
        if self.mode == MediaControlMode::Disabled {
            return false;
        }

        // If no filter is configured, all trusted peers are eligible
        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        // Match group
        if let Some(ref grp) = profile.group {
            let grp_lower = grp.to_ascii_lowercase();
            if self
                .allowed_groups
                .iter()
                .any(|g| g.to_ascii_lowercase() == grp_lower)
            {
                return true;
            }
        }

        // Match tags
        for t in &profile.tags {
            let t_lower = t.to_ascii_lowercase();
            if self
                .allowed_tags
                .iter()
                .any(|at| at.to_ascii_lowercase() == t_lower)
            {
                return true;
            }
        }

        // Match device type
        self.allowed_types.contains(&profile.device_type)
    }

    /// Clamps command volume to policy limit.
    pub fn clamp_volume(&self, requested_vol: u8) -> u8 {
        requested_vol.min(self.max_volume_limit).min(100)
    }
}

pub fn load_media_policy(dir: &Path) -> MediaControlPolicy {
    let path = dir.join(MEDIA_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_media_policy(dir: &Path, policy: &MediaControlPolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(MEDIA_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

fn default_low_battery_threshold() -> u8 {
    20
}

fn default_critical_battery_threshold() -> u8 {
    10
}

/// Node policy governing cross-device battery monitoring and low-power alerting.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatteryPolicy {
    #[serde(default = "default_low_battery_threshold")]
    pub low_battery_threshold: u8,
    #[serde(default = "default_critical_battery_threshold")]
    pub critical_battery_threshold: u8,
    #[serde(default = "default_true")]
    pub alert_on_low_battery: bool,
    #[serde(default)]
    pub auto_throttle_on_battery_saver: bool,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
}

impl Default for BatteryPolicy {
    fn default() -> Self {
        Self {
            low_battery_threshold: 20,
            critical_battery_threshold: 10,
            alert_on_low_battery: true,
            auto_throttle_on_battery_saver: false,
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
        }
    }
}

impl BatteryPolicy {
    /// Checks whether an inbound battery update is eligible to be processed/alerted based on peer profile.
    pub fn is_peer_eligible(&self, profile: &PeerProfile) -> bool {
        // If no filter is configured, all trusted peers are eligible
        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        if let Some(group) = &profile.group {
            if self.allowed_groups.iter().any(|g| g == group) {
                return true;
            }
        }

        if profile.tags.iter().any(|t| self.allowed_tags.contains(t)) {
            return true;
        }

        if self.allowed_types.contains(&profile.device_type) {
            return true;
        }

        false
    }

    /// Sanitizes thresholds to valid ranges.
    pub fn sanitize(&mut self) {
        self.low_battery_threshold = self.low_battery_threshold.min(100);
        self.critical_battery_threshold = self
            .critical_battery_threshold
            .min(self.low_battery_threshold);
    }
}

pub fn load_battery_policy(dir: &Path) -> BatteryPolicy {
    let path = dir.join(BATTERY_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_battery_policy(dir: &Path, policy: &BatteryPolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(BATTERY_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

fn default_locator_max_duration() -> u32 {
    60
}

/// Node policy governing cross-device device locator and acoustic ringing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocatorPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub allow_override_silent: bool,
    #[serde(default = "default_locator_max_duration")]
    pub max_duration_secs: u32,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
}

impl Default for LocatorPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_override_silent: true,
            max_duration_secs: 60,
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
        }
    }
}

impl LocatorPolicy {
    /// Checks whether an inbound locate/ring request is eligible based on peer profile.
    pub fn is_peer_eligible(&self, profile: &PeerProfile) -> bool {
        if !self.enabled {
            return false;
        }

        // If no filter is configured, all trusted peers are eligible
        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        if let Some(group) = &profile.group {
            if self.allowed_groups.iter().any(|g| g == group) {
                return true;
            }
        }

        if profile.tags.iter().any(|t| self.allowed_tags.contains(t)) {
            return true;
        }

        if self.allowed_types.contains(&profile.device_type) {
            return true;
        }

        false
    }

    /// Sanitizes duration to valid limits (1..=60).
    pub fn sanitize(&mut self) {
        self.max_duration_secs = self.max_duration_secs.clamp(1, 60);
    }
}

pub fn load_locator_policy(dir: &Path) -> LocatorPolicy {
    let path = dir.join(LOCATOR_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_locator_policy(dir: &Path, policy: &LocatorPolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(LOCATOR_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

fn default_action_timeout() -> u32 {
    10
}

/// Local definition of an executable action.
///
/// Under the ADR-008 security invariant, the actual command string and arguments
/// are strictly private to this node's local storage and are NEVER transmitted over the wire.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalActionDefinition {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_action_timeout")]
    pub timeout_secs: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl LocalActionDefinition {
    pub fn sanitize(&mut self) {
        self.id = tetherly_core::ActionValidator::clean_identifier(
            &self.id,
            tetherly_core::MAX_ACTION_ID_LEN,
        );
        self.name = tetherly_core::ActionValidator::sanitize_text(
            &self.name,
            tetherly_core::MAX_ACTION_NAME_LEN,
        );
        if let Some(desc) = &self.description {
            self.description = Some(tetherly_core::ActionValidator::sanitize_text(
                desc,
                tetherly_core::MAX_ACTION_DESC_LEN,
            ));
        }
        if let Some(icon) = &self.icon {
            self.icon = Some(tetherly_core::ActionValidator::sanitize_text(
                icon,
                tetherly_core::MAX_ACTION_ICON_LEN,
            ));
        }
        self.timeout_secs = tetherly_core::ActionValidator::clamp_timeout(self.timeout_secs);
    }

    /// Converts this local definition into a safe public metadata ActionItem to advertise to peers.
    pub fn to_item(&self) -> tetherly_core::ActionItem {
        tetherly_core::ActionItem {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            icon: self.icon.clone(),
        }
    }
}

/// Mode governing inbound remote action trigger requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ActionAccessMode {
    #[default]
    Allow,
    PromptOnly,
    Disabled,
}

impl ActionAccessMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::PromptOnly => "prompt_only",
            Self::Disabled => "disabled",
        }
    }
}

impl std::fmt::Display for ActionAccessMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl std::str::FromStr for ActionAccessMode {
    type Err = tetherly_core::CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" | "enabled" | "yes" => Ok(Self::Allow),
            "prompt_only" | "prompt" | "ask" => Ok(Self::PromptOnly),
            "disabled" | "deny" | "off" | "no" => Ok(Self::Disabled),
            other => Err(tetherly_core::CoreError::InvalidPayload(format!(
                "invalid action access mode: '{other}', expected allow, prompt_only, or disabled"
            ))),
        }
    }
}

/// Inbound access control and scoping policy for predefined quick actions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActionPolicy {
    #[serde(default)]
    pub mode: ActionAccessMode,
    #[serde(default = "default_action_timeout")]
    pub max_timeout_secs: u32,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
    #[serde(default = "default_true")]
    pub expose_action_list: bool,
}

impl Default for ActionPolicy {
    fn default() -> Self {
        Self {
            mode: ActionAccessMode::Allow,
            max_timeout_secs: 10,
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
            expose_action_list: true,
        }
    }
}

impl ActionPolicy {
    /// Evaluates if an inbound action request or list query from a peer is eligible.
    pub fn is_peer_eligible(&self, profile: &PeerProfile) -> bool {
        if self.mode == ActionAccessMode::Disabled {
            return false;
        }

        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        if let Some(group) = &profile.group {
            if self.allowed_groups.iter().any(|g| g == group) {
                return true;
            }
        }

        if profile.tags.iter().any(|t| self.allowed_tags.contains(t)) {
            return true;
        }

        if self.allowed_types.contains(&profile.device_type) {
            return true;
        }

        false
    }

    pub fn sanitize(&mut self) {
        self.max_timeout_secs =
            tetherly_core::ActionValidator::clamp_timeout(self.max_timeout_secs);
    }
}

pub fn load_local_actions(dir: &Path) -> Vec<LocalActionDefinition> {
    let path = dir.join(ACTIONS_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_local_actions(
    dir: &Path,
    actions: &[LocalActionDefinition],
) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(ACTIONS_FILE),
        &serde_json::to_vec_pretty(actions)?,
    )?;
    Ok(())
}

pub fn load_action_policy(dir: &Path) -> ActionPolicy {
    let path = dir.join(ACTION_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_action_policy(dir: &Path, policy: &ActionPolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(ACTION_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

fn default_quiet_hours_start() -> u16 {
    1380 // 23:00 (23 * 60)
}

fn default_quiet_hours_end() -> u16 {
    420 // 07:00 (7 * 60)
}

/// Node policy governing cross-device focus mode synchronization, quiet hours, and urgency breakthroughs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub default_mode: FocusMode,
    #[serde(default)]
    pub mirror_inbound_focus: bool,
    #[serde(default = "default_true")]
    pub allow_emergency_breakthrough: bool,
    #[serde(default)]
    pub quiet_hours_enabled: bool,
    #[serde(default = "default_quiet_hours_start")]
    pub quiet_hours_start_minute: u16,
    #[serde(default = "default_quiet_hours_end")]
    pub quiet_hours_end_minute: u16,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
}

impl Default for FocusPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            default_mode: FocusMode::Dnd,
            mirror_inbound_focus: false,
            allow_emergency_breakthrough: true,
            quiet_hours_enabled: false,
            quiet_hours_start_minute: default_quiet_hours_start(),
            quiet_hours_end_minute: default_quiet_hours_end(),
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
        }
    }
}

impl FocusPolicy {
    /// Evaluates if an inbound focus broadcast from a peer is eligible for mirroring/tracking.
    pub fn is_peer_eligible(&self, profile: &PeerProfile) -> bool {
        if !self.enabled {
            return false;
        }

        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        if let Some(group) = &profile.group {
            if self.allowed_groups.iter().any(|g| g == group) {
                return true;
            }
        }

        if profile.tags.iter().any(|t| self.allowed_tags.contains(t)) {
            return true;
        }

        if self.allowed_types.contains(&profile.device_type) {
            return true;
        }

        false
    }

    /// Evaluates whether the given minute-of-day (0..=1439) falls within configured quiet hours.
    /// Handles both daytime intervals (e.g., 09:00 to 17:00, start < end) and overnight wrap-around (e.g., 23:00 to 07:00, start > end).
    pub fn is_quiet_hours_active(&self, minute_of_day: u16) -> bool {
        if !self.quiet_hours_enabled {
            return false;
        }
        let start = self.quiet_hours_start_minute % 1440;
        let end = self.quiet_hours_end_minute % 1440;
        let current = minute_of_day % 1440;

        if start == end {
            // Equal start and end when enabled means active all 24 hours
            true
        } else if start < end {
            // Normal range within same calendar day
            current >= start && current < end
        } else {
            // Crosses midnight (e.g., 23:00 to 07:00: >= 23:00 OR < 07:00)
            current >= start || current < end
        }
    }

    pub fn sanitize(&mut self) {
        self.quiet_hours_start_minute %= 1440;
        self.quiet_hours_end_minute %= 1440;
    }
}

pub fn load_focus_policy(dir: &Path) -> FocusPolicy {
    let path = dir.join(FOCUS_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_focus_policy(dir: &Path, policy: &FocusPolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(FOCUS_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

/// Local screen layout and multi-display edge neighbor arrangement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TopologyLayout {
    #[serde(default)]
    pub display: DisplayRect,
    /// `true` once the user pinned `display` through `PATCH /topology/config`
    /// (§221). While `false` the daemon refreshes `display` from the OS
    /// (`platform::local_display_probe`) at startup, on every layout read and
    /// before each topology broadcast, so the rectangle peers map cursor
    /// entries against is the real screen rather than the 1920×1080 default.
    #[serde(default)]
    pub display_manual: bool,
    #[serde(default)]
    pub neighbors: HashMap<DisplayEdge, EdgeNeighbor>,
    #[serde(default)]
    pub config: EdgeCrossingConfig,
    #[serde(default)]
    pub revision: u64,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub edge_versions: HashMap<String, tetherly_core::topology::PeerEdgeVersion>,
}

pub fn load_topology_layout(dir: &Path) -> TopologyLayout {
    let path = dir.join(TOPOLOGY_LAYOUT_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_topology_layout(dir: &Path, layout: &TopologyLayout) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(TOPOLOGY_LAYOUT_FILE),
        &serde_json::to_vec_pretty(layout)?,
    )?;
    Ok(())
}

/// Node policy governing cross-device spatial multi-display topology and cursor crossing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopologyPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub allow_inbound_control: bool,
    #[serde(default = "default_true")]
    pub auto_link_paired_peers: bool,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
}

impl Default for TopologyPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_inbound_control: true,
            auto_link_paired_peers: true,
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
        }
    }
}

impl TopologyPolicy {
    /// Checks whether an inbound topology request or cursor crossing is eligible based on peer profile.
    pub fn is_peer_eligible(&self, profile: &PeerProfile) -> bool {
        if !self.enabled {
            return false;
        }

        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        if let Some(group) = &profile.group {
            if self.allowed_groups.iter().any(|g| g == group) {
                return true;
            }
        }

        if profile.tags.iter().any(|t| self.allowed_tags.contains(t)) {
            return true;
        }

        if self.allowed_types.contains(&profile.device_type) {
            return true;
        }

        false
    }

    pub fn sanitize(&mut self) {
        self.allowed_groups.retain(|g| !g.trim().is_empty());
        self.allowed_groups.truncate(32);
        self.allowed_tags.retain(|t| !t.trim().is_empty());
        self.allowed_tags.truncate(32);
        self.allowed_types.truncate(16);
    }
}

pub fn load_topology_policy(dir: &Path) -> TopologyPolicy {
    let path = dir.join(TOPOLOGY_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_topology_policy(dir: &Path, policy: &TopologyPolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(TOPOLOGY_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

/// How locking input to the local screen treats incoming remote peers.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum InputLockMode {
    /// Block outgoing roaming to remote peers while still allowing incoming peers.
    #[default]
    OutboundOnly,
    /// Block both outgoing roaming and incoming remote control.
    Both,
}

impl InputLockMode {
    pub fn as_str(self) -> &'static str {
        match self {
            InputLockMode::OutboundOnly => "outbound_only",
            InputLockMode::Both => "both",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "outbound_only" | "outbound" => Ok(InputLockMode::OutboundOnly),
            "both" | "bidirectional" => Ok(InputLockMode::Both),
            other => Err(format!(
                "invalid lock_mode '{other}': expected outbound_only or both"
            )),
        }
    }
}

/// Optional modifier key that must be held while pushing a screen edge to cross.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CrossingModifier {
    #[default]
    None,
    Ctrl,
    Alt,
    Shift,
}

impl CrossingModifier {
    pub fn as_str(self) -> &'static str {
        match self {
            CrossingModifier::None => "none",
            CrossingModifier::Ctrl => "ctrl",
            CrossingModifier::Alt => "alt",
            CrossingModifier::Shift => "shift",
        }
    }

    pub const fn as_u8(self) -> u8 {
        match self {
            CrossingModifier::None => 0,
            CrossingModifier::Ctrl => 1,
            CrossingModifier::Alt => 2,
            CrossingModifier::Shift => 3,
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => CrossingModifier::Ctrl,
            2 => CrossingModifier::Alt,
            3 => CrossingModifier::Shift,
            _ => CrossingModifier::None,
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "none" | "off" => Ok(CrossingModifier::None),
            "ctrl" | "control" => Ok(CrossingModifier::Ctrl),
            "alt" | "option" | "opt" => Ok(CrossingModifier::Alt),
            "shift" => Ok(CrossingModifier::Shift),
            other => Err(format!(
                "invalid crossing_modifier '{other}': expected none, ctrl, alt, or shift"
            )),
        }
    }
}

/// Security and admission governance policy for cross-device virtual peripheral / input tunneling.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InputTunnelPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub allow_inbound_control: bool,
    #[serde(default = "default_true")]
    pub allow_keyboard: bool,
    #[serde(default = "default_true")]
    pub allow_mouse: bool,
    #[serde(default = "default_true")]
    pub hotkey_release_enabled: bool,
    #[serde(default = "default_input_tunnel_idle_timeout")]
    pub idle_timeout_secs: u32,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keymap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<String>,
    #[serde(default = "default_wheel_speed")]
    pub wheel_speed: f64,
    #[serde(default)]
    pub lock_mode: InputLockMode,
    #[serde(default)]
    pub crossing_modifier: CrossingModifier,
    #[serde(default)]
    pub auto_lock_fullscreen: bool,
}

pub fn default_wheel_speed() -> f64 {
    1.0
}

fn default_input_tunnel_idle_timeout() -> u32 {
    300
}

impl Default for InputTunnelPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_inbound_control: true,
            allow_keyboard: true,
            allow_mouse: true,
            hotkey_release_enabled: true,
            idle_timeout_secs: default_input_tunnel_idle_timeout(),
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
            keymap: None,
            edge: None,
            wheel_speed: default_wheel_speed(),
            lock_mode: InputLockMode::OutboundOnly,
            crossing_modifier: CrossingModifier::None,
            auto_lock_fullscreen: false,
        }
    }
}

impl InputTunnelPolicy {
    fn is_peer_in_allowlist(&self, profile: &PeerProfile) -> bool {
        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        if let Some(group) = &profile.group {
            if self.allowed_groups.iter().any(|g| g == group) {
                return true;
            }
        }

        if profile.tags.iter().any(|t| self.allowed_tags.contains(t)) {
            return true;
        }

        if self.allowed_types.contains(&profile.device_type) {
            return true;
        }

        false
    }

    pub fn is_peer_eligible(&self, profile: &PeerProfile) -> bool {
        if !self.enabled || !self.allow_inbound_control {
            return false;
        }
        self.is_peer_in_allowlist(profile)
    }

    pub fn is_outbound_peer_eligible(&self, profile: &PeerProfile) -> bool {
        if !self.enabled {
            return false;
        }
        self.is_peer_in_allowlist(profile)
    }

    pub fn sanitize(&mut self) {
        if self.idle_timeout_secs != 0 {
            self.idle_timeout_secs = self.idle_timeout_secs.clamp(10, 86400);
        }
        // Defense in depth for hand-edited policy files: the API layer
        // enforces (0, 20], but a corrupt or hostile `input_policy.json`
        // must not reach the injection path either (f64 can hold inf/NaN).
        self.wheel_speed = if self.wheel_speed.is_finite() && self.wheel_speed > 0.0 {
            self.wheel_speed.min(20.0)
        } else {
            1.0
        };
        self.allowed_groups.retain(|g| !g.trim().is_empty());
        self.allowed_groups.truncate(32);
        self.allowed_tags.retain(|t| !t.trim().is_empty());
        self.allowed_tags.truncate(32);
        self.allowed_types.truncate(16);
        if let Some(ref mut k) = self.keymap {
            *k = k.trim().to_lowercase().replace('-', "_");
            if k.is_empty() || k == "none" || k == "identity" || k == "off" {
                self.keymap = None;
            }
        }
        if let Some(ref mut e) = self.edge {
            *e = e.trim().to_lowercase();
            if e.is_empty()
                || e == "none"
                || e == "default"
                || e.parse::<tetherly_core::ScreenEdge>().is_err()
            {
                // Unknown edge strings would silently fall back to Right
                // downstream; drop them here so the UI reflects reality.
                self.edge = None;
            }
        }
    }

    /// Resolve active roaming edge according to this policy (defaults to Right for backward compatibility).
    pub fn resolved_edge(&self) -> tetherly_core::ScreenEdge {
        if let Some(ref e) = self.edge {
            if let Ok(edge) = e.parse::<tetherly_core::ScreenEdge>() {
                return edge;
            }
        }
        tetherly_core::ScreenEdge::Right
    }

    /// Resolve the active keymap profile according to this policy, the local
    /// platform and (for `auto`) the actual peer platform.
    ///
    /// `auto` compares platform families: a same-OS pair must stay `identity`
    /// (Win→Win Ctrl+C must remain Ctrl+C), a cross-OS pair remaps in the
    /// direction of the local host. An unknown peer falls back to the
    /// local-OS heuristic (assumes the peer is the other platform).
    pub fn resolved_keymap_profile(
        &self,
        peer_platform: Option<&str>,
    ) -> tetherly_core::KeyMapProfile {
        match self.keymap.as_deref() {
            Some("auto") => {
                let Some(peer_os) = peer_platform else {
                    // When the peer platform is temporarily unknown (e.g. a
                    // control-session reconnect while 45719 stays open), keep
                    // identity instead of guessing cross-OS and unexpectedly
                    // swapping Ctrl <-> Win on a Win<->Win pair.
                    return tetherly_core::KeyMapProfile::identity();
                };
                let local = std::env::consts::OS;
                let peer_fam = platform_family(peer_os);
                // Mobile targets (Android/iOS) have no desktop OS modifier swap;
                // stay identity so Ctrl/Meta pass through cleanly unless overridden.
                if peer_fam >= 3 || peer_fam == platform_family(local) {
                    return tetherly_core::KeyMapProfile::identity();
                }
                #[cfg(target_os = "macos")]
                {
                    tetherly_core::KeyMapProfile::mac_to_windows()
                }
                #[cfg(windows)]
                {
                    tetherly_core::KeyMapProfile::windows_to_mac()
                }
                #[cfg(not(any(windows, target_os = "macos")))]
                {
                    tetherly_core::KeyMapProfile::identity()
                }
            }
            Some(name) => tetherly_core::KeyMapProfile::from_preset(name)
                .unwrap_or_else(tetherly_core::KeyMapProfile::identity),
            None => tetherly_core::KeyMapProfile::identity(),
        }
    }
}

/// Collapse a platform string (hello `platform`, `std::env::consts::OS`, or a
/// marketing name) into a family bucket so `macos`/`darwin` compare equal,
/// `windows` stands alone, `android` / `ios` have distinct mobile buckets, and
/// everything else is "other".
fn platform_family(p: &str) -> u8 {
    let p = p.to_ascii_lowercase();
    if p.contains("android") {
        3
    } else if p.contains("ios") || p.contains("iphone") || p.contains("ipad") {
        4
    } else if p.contains("mac") || p.contains("darwin") {
        0
    } else if p.contains("win") {
        1
    } else {
        2
    }
}

pub fn load_input_policy(dir: &Path) -> InputTunnelPolicy {
    let path = dir.join(INPUT_POLICY_FILE);
    let mut policy: InputTunnelPolicy = fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    // Values loaded from disk never passed the API-layer validation.
    policy.sanitize();
    policy
}

pub fn save_input_policy(dir: &Path, policy: &InputTunnelPolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(INPUT_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

/// Direct hotkey binding jumping the local cursor directly to a paired peer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerHotkeyBinding {
    pub peer_id: String,
    pub chord: String,
}

fn default_hotkey_toggle_lock() -> Option<String> {
    Some("ctrl+alt+l".to_string())
}

fn default_hotkey_emergency_reclaim() -> Option<String> {
    Some("ctrl+alt+escape".to_string())
}

/// Persisted global hotkey bindings (`hotkeys.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HotkeysConfig {
    #[serde(default = "default_hotkey_toggle_lock")]
    pub toggle_lock: Option<String>,
    #[serde(default = "default_hotkey_emergency_reclaim")]
    pub emergency_reclaim: Option<String>,
    #[serde(default)]
    pub switch_next_peer: Option<String>,
    #[serde(default)]
    pub sync_clipboard: Option<String>,
    #[serde(default)]
    pub peer_jumps: Vec<PeerHotkeyBinding>,
}

impl Default for HotkeysConfig {
    fn default() -> Self {
        Self {
            toggle_lock: default_hotkey_toggle_lock(),
            emergency_reclaim: default_hotkey_emergency_reclaim(),
            switch_next_peer: None,
            sync_clipboard: None,
            peer_jumps: Vec::new(),
        }
    }
}

impl HotkeysConfig {
    /// Normalize all non-empty chords using the canonical hotkey parser and
    /// reject invalid or duplicate bindings.
    pub fn sanitize_and_validate(&mut self) -> Result<(), String> {
        use std::collections::HashSet;

        let mut seen: HashSet<(u8, u16)> = HashSet::new();
        let mut normalize_opt = |field: &mut Option<String>, name: &str| -> Result<(), String> {
            let Some(raw) = field.take() else {
                return Ok(());
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(());
            }
            let parsed = crate::platform::hotkeys::parse_hotkey_chord(trimmed)
                .map_err(|e| format!("{name}: {e}"))?;
            if !seen.insert((parsed.mods, parsed.vk)) {
                let canonical = crate::platform::hotkeys::format_hotkey_chord(parsed);
                return Err(format!("duplicate hotkey '{canonical}' assigned to {name}"));
            }
            *field = Some(crate::platform::hotkeys::format_hotkey_chord(parsed));
            Ok(())
        };

        normalize_opt(&mut self.toggle_lock, "toggle_lock")?;
        normalize_opt(&mut self.emergency_reclaim, "emergency_reclaim")?;
        normalize_opt(&mut self.switch_next_peer, "switch_next_peer")?;
        normalize_opt(&mut self.sync_clipboard, "sync_clipboard")?;

        let mut cleaned_jumps: Vec<PeerHotkeyBinding> = Vec::new();
        let mut seen_peers: HashSet<String> = HashSet::new();
        for binding in self.peer_jumps.drain(..) {
            let peer_id = binding.peer_id.trim().to_string();
            let chord_raw = binding.chord.trim();
            if peer_id.is_empty() || chord_raw.is_empty() {
                continue;
            }
            if !seen_peers.insert(peer_id.clone()) {
                return Err(format!("duplicate peer jump entry for '{peer_id}'"));
            }
            let parsed = crate::platform::hotkeys::parse_hotkey_chord(chord_raw)
                .map_err(|e| format!("peer_jump({peer_id}): {e}"))?;
            if !seen.insert((parsed.mods, parsed.vk)) {
                let canonical = crate::platform::hotkeys::format_hotkey_chord(parsed);
                return Err(format!(
                    "duplicate hotkey '{canonical}' assigned to peer '{peer_id}'"
                ));
            }
            cleaned_jumps.push(PeerHotkeyBinding {
                peer_id,
                chord: crate::platform::hotkeys::format_hotkey_chord(parsed),
            });
            if cleaned_jumps.len() >= 24 {
                break;
            }
        }
        self.peer_jumps = cleaned_jumps;
        Ok(())
    }
}

pub fn load_hotkeys_config(dir: &Path) -> HotkeysConfig {
    let path = dir.join(HOTKEYS_FILE);
    let mut cfg: HotkeysConfig = fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if cfg.sanitize_and_validate().is_err() {
        cfg = HotkeysConfig::default();
    }
    cfg
}

pub fn save_hotkeys_config(dir: &Path, cfg: &HotkeysConfig) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(&dir.join(HOTKEYS_FILE), &serde_json::to_vec_pretty(cfg)?)?;
    Ok(())
}

/// Load the gesture→intent table. A missing or unreadable file falls back
/// to the defaults silently — the table is an operator preference, and the
/// shipped defaults are always a valid configuration.
pub fn load_gesture_map(dir: &Path) -> tetherly_core::gesture_map::GestureMap {
    let path = dir.join(GESTURE_MAP_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Persist the gesture→intent table (atomic, same as every other policy).
pub fn save_gesture_map(
    dir: &Path,
    map: &tetherly_core::gesture_map::GestureMap,
) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(GESTURE_MAP_FILE),
        &serde_json::to_vec_pretty(map)?,
    )?;
    Ok(())
}

/// Governance policy for virtual secondary display hosting and client extension.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VirtualDisplayPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub allow_hosting: bool,
    #[serde(default = "default_true")]
    pub allow_remote_extend: bool,
    #[serde(default = "default_vdisp_max_width")]
    pub max_resolution_width: u32,
    #[serde(default = "default_vdisp_max_height")]
    pub max_resolution_height: u32,
    #[serde(default = "default_vdisp_max_fps")]
    pub max_fps: u32,
    #[serde(default = "default_vdisp_idle_timeout")]
    pub idle_timeout_secs: u32,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
}

fn default_vdisp_max_width() -> u32 {
    3840
}

fn default_vdisp_max_height() -> u32 {
    2160
}

fn default_vdisp_max_fps() -> u32 {
    60
}

fn default_vdisp_idle_timeout() -> u32 {
    300
}

impl Default for VirtualDisplayPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_hosting: true,
            allow_remote_extend: true,
            max_resolution_width: default_vdisp_max_width(),
            max_resolution_height: default_vdisp_max_height(),
            max_fps: default_vdisp_max_fps(),
            idle_timeout_secs: default_vdisp_idle_timeout(),
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
        }
    }
}

impl VirtualDisplayPolicy {
    pub fn is_peer_eligible(&self, profile: &PeerProfile, as_host: bool) -> bool {
        if !self.enabled {
            return false;
        }
        if as_host && !self.allow_hosting {
            return false;
        }
        if !as_host && !self.allow_remote_extend {
            return false;
        }

        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        if let Some(group) = &profile.group {
            if self.allowed_groups.iter().any(|g| g == group) {
                return true;
            }
        }

        if profile.tags.iter().any(|t| self.allowed_tags.contains(t)) {
            return true;
        }

        if self.allowed_types.contains(&profile.device_type) {
            return true;
        }

        false
    }

    pub fn sanitize(&mut self) {
        self.max_resolution_width = self.max_resolution_width.clamp(320, 7680);
        self.max_resolution_height = self.max_resolution_height.clamp(240, 4320);
        self.max_fps = self.max_fps.clamp(10, 120);
        self.idle_timeout_secs = self.idle_timeout_secs.clamp(10, 3600);
        self.allowed_groups.retain(|g| !g.trim().is_empty());
        self.allowed_groups.truncate(32);
        self.allowed_tags.retain(|t| !t.trim().is_empty());
        self.allowed_tags.truncate(32);
        self.allowed_types.truncate(16);
    }
}

pub fn load_virtual_display_policy(dir: &Path) -> VirtualDisplayPolicy {
    let path = dir.join(VIRTUAL_DISPLAY_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_virtual_display_policy(
    dir: &Path,
    policy: &VirtualDisplayPolicy,
) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(VIRTUAL_DISPLAY_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

fn default_audio_max_volume() -> u8 {
    100
}

fn default_audio_idle_timeout() -> u32 {
    300
}

/// Governance policy for cross-device spatial audio routing and sink playback.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AudioRoutingPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub allow_inbound_sink: bool,
    #[serde(default = "default_true")]
    pub allow_outbound_routing: bool,
    #[serde(default = "default_audio_max_volume")]
    pub max_volume_limit: u8,
    #[serde(default = "default_true")]
    pub allow_spatial_rendering: bool,
    #[serde(default = "default_audio_idle_timeout")]
    pub idle_timeout_secs: u32,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
}

impl Default for AudioRoutingPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_inbound_sink: true,
            allow_outbound_routing: true,
            max_volume_limit: default_audio_max_volume(),
            allow_spatial_rendering: true,
            idle_timeout_secs: default_audio_idle_timeout(),
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
        }
    }
}

impl AudioRoutingPolicy {
    pub fn is_peer_eligible(&self, profile: &PeerProfile, as_sink: bool) -> bool {
        if !self.enabled {
            return false;
        }
        if as_sink && !self.allow_inbound_sink {
            return false;
        }
        if !as_sink && !self.allow_outbound_routing {
            return false;
        }

        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        if let Some(group) = &profile.group {
            if self.allowed_groups.iter().any(|g| g == group) {
                return true;
            }
        }

        if profile.tags.iter().any(|t| self.allowed_tags.contains(t)) {
            return true;
        }

        if self.allowed_types.contains(&profile.device_type) {
            return true;
        }

        false
    }

    pub fn sanitize(&mut self) {
        self.max_volume_limit = self.max_volume_limit.min(100);
        self.idle_timeout_secs = self.idle_timeout_secs.clamp(10, 3600);
        self.allowed_groups.retain(|g| !g.trim().is_empty());
        self.allowed_groups.truncate(32);
        self.allowed_tags.retain(|t| !t.trim().is_empty());
        self.allowed_tags.truncate(32);
        self.allowed_types.truncate(16);
    }
}

pub fn load_audio_routing_policy(dir: &Path) -> AudioRoutingPolicy {
    let path = dir.join(AUDIO_ROUTING_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_audio_routing_policy(
    dir: &Path,
    policy: &AudioRoutingPolicy,
) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(AUDIO_ROUTING_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

fn default_camera_max_width() -> u32 {
    3840
}

fn default_camera_max_height() -> u32 {
    2160
}

fn default_camera_max_fps() -> u32 {
    60
}

fn default_camera_idle_timeout() -> u32 {
    300
}

/// Governance policy for cross-device virtual camera streaming and remote lens capture.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CameraPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub allow_inbound_stream: bool,
    #[serde(default = "default_true")]
    pub allow_remote_capture: bool,
    #[serde(default = "default_camera_max_width")]
    pub max_resolution_width: u32,
    #[serde(default = "default_camera_max_height")]
    pub max_resolution_height: u32,
    #[serde(default = "default_camera_max_fps")]
    pub max_fps: u32,
    #[serde(default = "default_true")]
    pub enforce_privacy_shutter_indicator: bool,
    #[serde(default = "default_camera_idle_timeout")]
    pub idle_timeout_secs: u32,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
}

impl Default for CameraPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_inbound_stream: true,
            allow_remote_capture: true,
            max_resolution_width: default_camera_max_width(),
            max_resolution_height: default_camera_max_height(),
            max_fps: default_camera_max_fps(),
            enforce_privacy_shutter_indicator: true,
            idle_timeout_secs: default_camera_idle_timeout(),
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
        }
    }
}

impl CameraPolicy {
    pub fn is_peer_eligible(&self, profile: &PeerProfile, as_host: bool) -> bool {
        if !self.enabled {
            return false;
        }
        if as_host && !self.allow_inbound_stream {
            return false;
        }
        if !as_host && !self.allow_remote_capture {
            return false;
        }

        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        if let Some(group) = &profile.group {
            if self.allowed_groups.iter().any(|g| g == group) {
                return true;
            }
        }

        if profile.tags.iter().any(|t| self.allowed_tags.contains(t)) {
            return true;
        }

        if self.allowed_types.contains(&profile.device_type) {
            return true;
        }

        false
    }

    pub fn sanitize(&mut self) {
        self.max_resolution_width = self.max_resolution_width.clamp(320, 7680);
        self.max_resolution_height = self.max_resolution_height.clamp(240, 4320);
        self.max_fps = self.max_fps.clamp(1, 60);
        self.idle_timeout_secs = self.idle_timeout_secs.clamp(10, 3600);
        self.allowed_groups.retain(|g| !g.trim().is_empty());
        self.allowed_groups.truncate(32);
        self.allowed_tags.retain(|t| !t.trim().is_empty());
        self.allowed_tags.truncate(32);
        self.allowed_types.truncate(16);
    }
}

pub fn load_camera_policy(dir: &Path) -> CameraPolicy {
    let path = dir.join(CAMERA_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_camera_policy(dir: &Path, policy: &CameraPolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(CAMERA_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

fn default_mic_max_sample_rate() -> u32 {
    48000
}

fn default_mic_idle_timeout() -> u32 {
    300
}

fn default_mic_max_duration() -> u32 {
    3600
}

/// Governance policy for cross-device virtual microphone streaming and voice intercom.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MicrophonePolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub allow_inbound_stream: bool,
    #[serde(default = "default_true")]
    pub allow_remote_capture: bool,
    #[serde(default = "default_true")]
    pub allow_intercom: bool,
    #[serde(default = "default_mic_max_sample_rate")]
    pub max_sample_rate: u32,
    #[serde(default = "default_mic_max_duration")]
    pub max_session_duration_secs: u32,
    #[serde(default = "default_true")]
    pub enforce_privacy_indicator: bool,
    #[serde(default)]
    pub default_muted: bool,
    #[serde(default = "default_mic_idle_timeout")]
    pub idle_timeout_secs: u32,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
}

impl Default for MicrophonePolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_inbound_stream: true,
            allow_remote_capture: true,
            allow_intercom: true,
            max_sample_rate: default_mic_max_sample_rate(),
            max_session_duration_secs: default_mic_max_duration(),
            enforce_privacy_indicator: true,
            default_muted: false,
            idle_timeout_secs: default_mic_idle_timeout(),
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
        }
    }
}

impl MicrophonePolicy {
    /// `as_host` selects between inbound consumption (this node plays remote mic feed)
    /// and remote capture (this node's physical microphone is streamed to a peer).
    pub fn is_peer_eligible(&self, profile: &PeerProfile, as_host: bool, intercom: bool) -> bool {
        if !self.enabled {
            return false;
        }
        if as_host && !self.allow_inbound_stream {
            return false;
        }
        if !as_host && !self.allow_remote_capture {
            return false;
        }
        if intercom && !self.allow_intercom {
            return false;
        }

        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        if let Some(group) = &profile.group {
            if self.allowed_groups.iter().any(|g| g == group) {
                return true;
            }
        }

        if profile.tags.iter().any(|t| self.allowed_tags.contains(t)) {
            return true;
        }

        if self.allowed_types.contains(&profile.device_type) {
            return true;
        }

        false
    }

    pub fn sanitize(&mut self) {
        self.max_sample_rate = self.max_sample_rate.clamp(8000, 192000);
        self.max_session_duration_secs = self.max_session_duration_secs.clamp(10, 86400);
        self.idle_timeout_secs = self.idle_timeout_secs.clamp(10, 3600);
        self.allowed_groups.retain(|g| !g.trim().is_empty());
        self.allowed_groups.truncate(32);
        self.allowed_tags.retain(|t| !t.trim().is_empty());
        self.allowed_tags.truncate(32);
        self.allowed_types.truncate(16);
    }
}

pub fn load_microphone_policy(dir: &Path) -> MicrophonePolicy {
    let path = dir.join(MICROPHONE_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_microphone_policy(dir: &Path, policy: &MicrophonePolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(MICROPHONE_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

fn default_bench_max_duration() -> u32 {
    30
}

fn default_bench_max_bandwidth() -> u32 {
    1000
}

/// Governance policy for cross-device link throughput benchmarking.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BenchPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub allow_inbound_bench: bool,
    #[serde(default = "default_bench_max_duration")]
    pub max_duration_secs: u32,
    /// Soft pacing ceiling (Mbps) applied to outbound benchmark traffic to keep
    /// the shared LAN link usable for coexisting streaming sessions.
    #[serde(default = "default_bench_max_bandwidth")]
    pub max_bandwidth_mbps: u32,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_types: Vec<DeviceType>,
}

impl Default for BenchPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_inbound_bench: true,
            max_duration_secs: default_bench_max_duration(),
            max_bandwidth_mbps: default_bench_max_bandwidth(),
            allowed_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_types: Vec::new(),
        }
    }
}

impl BenchPolicy {
    /// `as_initiator == false` means this node is the responder receiving an
    /// inbound benchmark request; that path additionally honors
    /// `allow_inbound_bench`. Initiating outbound is gated by `enabled` only.
    pub fn is_peer_eligible(&self, profile: &PeerProfile, as_initiator: bool) -> bool {
        if !self.enabled {
            return false;
        }
        if !as_initiator && !self.allow_inbound_bench {
            return false;
        }

        if self.allowed_groups.is_empty()
            && self.allowed_tags.is_empty()
            && self.allowed_types.is_empty()
        {
            return true;
        }

        if let Some(group) = &profile.group {
            if self.allowed_groups.iter().any(|g| g == group) {
                return true;
            }
        }

        if profile.tags.iter().any(|t| self.allowed_tags.contains(t)) {
            return true;
        }

        if self.allowed_types.contains(&profile.device_type) {
            return true;
        }

        false
    }

    pub fn sanitize(&mut self) {
        self.max_duration_secs = self.max_duration_secs.clamp(1, 60);
        self.max_bandwidth_mbps = self.max_bandwidth_mbps.clamp(1, 10000);
        self.allowed_groups.retain(|g| !g.trim().is_empty());
        self.allowed_groups.truncate(32);
        self.allowed_tags.retain(|t| !t.trim().is_empty());
        self.allowed_tags.truncate(32);
        self.allowed_types.truncate(16);
    }
}

pub fn load_bench_policy(dir: &Path) -> BenchPolicy {
    let path = dir.join(BENCH_POLICY_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_bench_policy(dir: &Path, policy: &BenchPolicy) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(BENCH_POLICY_FILE),
        &serde_json::to_vec_pretty(policy)?,
    )?;
    Ok(())
}

/// One receiver-side link measurement for a peer, feeding the streaming
/// parameter recommendation engine (ADR-078).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PeerBandwidthProfile {
    pub peer_id: String,
    pub measured_mbps: f64,
    pub direction: String,
    pub session_id: String,
    pub measured_at_ms: u64,
}

/// Persisted table of per-peer bandwidth profiles, keyed by `peer_id`.
/// Bounded at [`MAX_BANDWIDTH_PROFILES`] entries; the oldest measurement is
/// evicted first so the file stays a fixed, tiny footprint.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BandwidthProfileTable {
    #[serde(default)]
    pub peers: Vec<PeerBandwidthProfile>,
}

pub const MAX_BANDWIDTH_PROFILES: usize = 64;

impl BandwidthProfileTable {
    /// Upserts the latest measurement for `peer_id`, evicting the oldest
    /// entry when the table is full. O(n) over a bounded (<=64) table.
    pub fn upsert(&mut self, profile: PeerBandwidthProfile) {
        if let Some(slot) = self.peers.iter_mut().find(|p| p.peer_id == profile.peer_id) {
            *slot = profile;
            return;
        }
        if self.peers.len() >= MAX_BANDWIDTH_PROFILES {
            if let Some(oldest) = self
                .peers
                .iter()
                .enumerate()
                .min_by_key(|(_, p)| p.measured_at_ms)
                .map(|(i, _)| i)
            {
                self.peers.remove(oldest);
            }
        }
        self.peers.push(profile);
    }

    pub fn get(&self, peer_id: &str) -> Option<&PeerBandwidthProfile> {
        self.peers.iter().find(|p| p.peer_id == peer_id)
    }
}

pub fn load_bandwidth_profiles(dir: &Path) -> BandwidthProfileTable {
    let path = dir.join(BANDWIDTH_PROFILES_FILE);
    fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_bandwidth_profiles(
    dir: &Path,
    table: &BandwidthProfileTable,
) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    atomic_write(
        &dir.join(BANDWIDTH_PROFILES_FILE),
        &serde_json::to_vec_pretty(table)?,
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RelayConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub addr: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
}

pub fn load_relay_config(dir: &Path) -> RelayConfig {
    let path = dir.join(RELAY_CONFIG_FILE);
    let Ok(bytes) = fs::read(&path) else {
        return RelayConfig::default();
    };
    match serde_json::from_slice(&bytes) {
        Ok(cfg) => cfg,
        Err(e) => {
            tracing::warn!(error = %e, "failed to load relay_config.json; using defaults");
            RelayConfig::default()
        }
    }
}

pub fn save_relay_config(dir: &Path, cfg: &RelayConfig) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    let bytes = serde_json::to_vec_pretty(cfg)?;
    atomic_write(&dir.join(RELAY_CONFIG_FILE), &bytes)?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateConfig {
    #[serde(default = "default_update_auto_check")]
    pub auto_check: bool,
    #[serde(default = "default_update_auto_install")]
    pub auto_install: bool,
    #[serde(default = "default_update_check_interval_secs")]
    pub check_interval_secs: u64,
}

fn default_update_auto_check() -> bool {
    !cfg!(debug_assertions)
}

fn default_update_auto_install() -> bool {
    !cfg!(debug_assertions)
}

fn default_update_check_interval_secs() -> u64 {
    DEFAULT_UPDATE_CHECK_INTERVAL_SECS
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            auto_check: default_update_auto_check(),
            auto_install: default_update_auto_install(),
            check_interval_secs: DEFAULT_UPDATE_CHECK_INTERVAL_SECS,
        }
    }
}

pub fn clamp_update_check_interval_secs(secs: u64) -> u64 {
    secs.clamp(
        MIN_UPDATE_CHECK_INTERVAL_SECS,
        MAX_UPDATE_CHECK_INTERVAL_SECS,
    )
}

pub fn load_update_config(dir: &Path) -> UpdateConfig {
    let path = dir.join(UPDATE_CONFIG_FILE);
    let Ok(bytes) = fs::read(&path) else {
        return UpdateConfig::default();
    };
    match serde_json::from_slice::<UpdateConfig>(&bytes) {
        Ok(mut cfg) => {
            cfg.check_interval_secs = clamp_update_check_interval_secs(cfg.check_interval_secs);
            cfg
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to load update_config.json; using defaults");
            UpdateConfig::default()
        }
    }
}

pub fn save_update_config(dir: &Path, cfg: &UpdateConfig) -> Result<(), NodeStoreError> {
    ensure_dir(dir)?;
    let normalized = UpdateConfig {
        auto_check: cfg.auto_check,
        auto_install: cfg.auto_install,
        check_interval_secs: clamp_update_check_interval_secs(cfg.check_interval_secs),
    };
    let bytes = serde_json::to_vec_pretty(&normalized)?;
    atomic_write(&dir.join(UPDATE_CONFIG_FILE), &bytes)?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum NodeStoreError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("identity file corrupt")]
    Corrupt,
    #[error("credential vault unavailable but identity.ref present")]
    VaultUnavailable,
    #[error("rng failure")]
    Rng,
    #[error(transparent)]
    Core(#[from] tetherly_core::CoreError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use tetherly_core::{TrustStore, TrustedPeer};

    #[test]
    fn corrupt_blocked_file_keeps_blocked_peers_blocked() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-blocked-corrupt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        // A torn write: valid prefix, truncated mid-entry.
        let torn = br#"{"peers":[{"device_id":"tdev_aaaaaaaaaaaaaaaa","reason":null,"blocked_at":1},{"device_id":"tdev_bbbbbbbbbbbbbbbb","rea"#;
        fs::write(dir.join(BLOCKED_FILE), torn).unwrap();

        assert!(is_peer_blocked(&dir, "tdev_aaaaaaaaaaaaaaaa"));
        assert!(is_peer_blocked(&dir, "tdev_bbbbbbbbbbbbbbbb"));
        assert!(!is_peer_blocked(&dir, "tdev_cccccccccccccccc"));

        // Blocking another peer must not throw the salvaged entries away, and
        // the original bytes are kept for inspection.
        add_blocked_peer(&dir, "tdev_cccccccccccccccc", None, 2).unwrap();
        let t = load_blocked(&dir);
        assert_eq!(t.peers.len(), 3);
        assert_eq!(
            fs::read(dir.join(format!("{BLOCKED_FILE}.corrupt"))).unwrap(),
            torn.to_vec()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn identity_roundtrip() {
        let dir = std::env::temp_dir().join(format!("tetherly-id-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let a = load_or_create_identity(&dir).unwrap();
        let b = load_or_create_identity(&dir).unwrap();
        assert_eq!(a.device_id(), b.device_id());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn trust_roundtrip() {
        let dir = std::env::temp_dir().join(format!("tetherly-tr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();
        let mut store = MemoryTrustStore::default();
        store
            .put(TrustedPeer {
                device_id: tetherly_core::DeviceId::from_id_pk(&[1u8; 32]),
                id_pk: [1u8; 32],
                n_pk: [2u8; 32],
                alias: "p".into(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();
        save_trust(&dir, &store).unwrap();
        let loaded = load_trust(&dir).unwrap();
        assert_eq!(loaded.all().len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn trust_update_alias_roundtrip() {
        let dir = std::env::temp_dir().join(format!("tetherly-tr-alias-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();
        let mut store = MemoryTrustStore::default();
        let id = tetherly_core::DeviceId::from_id_pk(&[3u8; 32]);
        store
            .put(TrustedPeer {
                device_id: id.clone(),
                id_pk: [3u8; 32],
                n_pk: [4u8; 32],
                alias: "initial_name".into(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();
        save_trust(&dir, &store).unwrap();

        assert!(store.update_alias(&id, "My Laptop").unwrap());
        save_trust(&dir, &store).unwrap();

        let loaded = load_trust(&dir).unwrap();
        let peer = loaded.get(&id).expect("peer present");
        assert_eq!(peer.alias, "My Laptop");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn route_remember_and_forget_roundtrip() {
        let dir = std::env::temp_dir().join(format!("tetherly-route-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        remember_route(&dir, "tdev_peer1", "127.0.0.1:45717").unwrap();
        remember_route(&dir, "tdev_peer2", "127.0.0.1:45718").unwrap();
        let routes = load_routes(&dir);
        assert_eq!(routes.routes.len(), 2);

        forget_route(&dir, "tdev_peer1").unwrap();
        let routes2 = load_routes(&dir);
        assert_eq!(routes2.routes.len(), 1);
        assert_eq!(routes2.routes[0].device_id, "tdev_peer2");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn profile_persistence_roundtrip() {
        let dir = std::env::temp_dir().join(format!("tetherly-prof-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        let mut table = ProfileTable::default();
        table.profiles.push(PeerProfile {
            device_id: "tdev_test_1".into(),
            device_type: DeviceType::Server,
            tags: vec!["backup".into(), "nas".into()],
            group: Some("homelab".into()),
            notes: Some("Primary storage node".into()),
            updated_ms: 123456,
        });

        save_profiles(&dir, &table).unwrap();
        let loaded = load_profiles(&dir);
        assert_eq!(loaded.profiles.len(), 1);
        assert_eq!(loaded.profiles[0].device_type, DeviceType::Server);
        assert_eq!(loaded.profiles[0].tags, vec!["backup", "nas"]);
        assert_eq!(loaded.profiles[0].group.as_deref(), Some("homelab"));
        assert_eq!(
            loaded.profiles[0].notes.as_deref(),
            Some("Primary storage node")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_accept_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-autoacc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        let policy = AutoAcceptPolicy {
            enabled: true,
            allowed_groups: vec!["homelab".into()],
            allowed_tags: vec!["backup".into()],
            allowed_types: vec![DeviceType::Server],
            max_file_size: Some(10 * 1024 * 1024), // 10 MiB
        };

        save_auto_accept_policy(&dir, &policy).unwrap();
        let loaded = load_auto_accept_policy(&dir);
        assert_eq!(loaded, policy);

        // Test matching:
        let prof_server = PeerProfile {
            device_id: "dev1".into(),
            device_type: DeviceType::Server,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_eligible(&prof_server, 1024));
        assert!(!loaded.is_eligible(&prof_server, 20 * 1024 * 1024)); // oversized

        let prof_homelab = PeerProfile {
            device_id: "dev2".into(),
            device_type: DeviceType::Laptop,
            tags: vec![],
            group: Some("homelab".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_eligible(&prof_homelab, 1024));

        let prof_backup_tag = PeerProfile {
            device_id: "dev3".into(),
            device_type: DeviceType::Phone,
            tags: vec!["backup".into()],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_eligible(&prof_backup_tag, 1024));

        let prof_unmatched = PeerProfile {
            device_id: "dev4".into(),
            device_type: DeviceType::Other,
            tags: vec!["work".into()],
            group: Some("stranger".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_eligible(&prof_unmatched, 1024));

        // Disabled policy test
        let disabled_policy = AutoAcceptPolicy {
            enabled: false,
            ..policy
        };
        assert!(!disabled_policy.is_eligible(&prof_server, 1024));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn target_selector_query_parsing() {
        assert_eq!(
            TargetSelector::from_query(None, None, None, None, true).unwrap(),
            TargetSelector::AllOnline
        );
        assert_eq!(
            TargetSelector::from_query(None, Some("lab"), None, None, false).unwrap(),
            TargetSelector::Tag("lab".into())
        );
        assert_eq!(
            TargetSelector::from_query(None, None, Some("ops"), None, false).unwrap(),
            TargetSelector::Group("ops".into())
        );
        assert_eq!(
            TargetSelector::from_query(None, None, None, Some("server"), false).unwrap(),
            TargetSelector::Type(DeviceType::Server)
        );
        assert_eq!(
            TargetSelector::from_query(Some("tdev_p1"), None, None, None, false).unwrap(),
            TargetSelector::Peer("tdev_p1".into())
        );
        assert!(TargetSelector::from_query(None, None, None, None, false).is_err());
    }

    #[test]
    fn clipboard_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-clippol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Default policy check
        let def = load_clipboard_policy(&dir);
        assert_eq!(def.mode, ClipSyncMode::BidirectionalAuto);
        assert!(def.sensitive_guard);
        assert_eq!(def.max_payload_bytes, DEFAULT_MAX_CLIP_AUTO_SYNC_BYTES);
        assert!(def.allowed_groups.is_empty());
        assert!(def.allowed_tags.is_empty());
        assert!(def.allowed_types.is_empty());

        let prof_any = PeerProfile {
            device_id: "dev_any".into(),
            device_type: DeviceType::Desktop,
            tags: vec!["office".into()],
            group: Some("engineering".into()),
            notes: None,
            updated_ms: 0,
        };
        // Empty filters allow all trusted peers
        assert!(def.is_peer_eligible(&prof_any));

        // 2. Custom policy and atomic persistence
        let custom = ClipboardPolicy {
            mode: ClipSyncMode::BidirectionalAuto,
            sensitive_guard: true,
            allowed_groups: vec!["engineering".into()],
            allowed_tags: vec!["secure".into()],
            allowed_types: vec![DeviceType::Laptop, DeviceType::Tablet],
            max_payload_bytes: 32 * 1024,
            auto_clear_timeout_secs: Some(30),
            policy_version: Some(CLIPBOARD_POLICY_VERSION),
        };

        save_clipboard_policy(&dir, &custom).unwrap();
        let loaded = load_clipboard_policy(&dir);
        assert_eq!(loaded, custom);

        // Group match
        let prof_eng = PeerProfile {
            device_id: "dev_eng".into(),
            device_type: DeviceType::Other,
            tags: vec![],
            group: Some("ENGINEERING".into()), // case-insensitive
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_eng));

        // Tag match
        let prof_tag = PeerProfile {
            device_id: "dev_tag".into(),
            device_type: DeviceType::Phone,
            tags: vec!["SECURE".into()], // case-insensitive
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_tag));

        // Device type match
        let prof_type = PeerProfile {
            device_id: "dev_type".into(),
            device_type: DeviceType::Tablet,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_type));

        // Unmatched peer
        let prof_unmatched = PeerProfile {
            device_id: "dev_unmatched".into(),
            device_type: DeviceType::Server,
            tags: vec!["cloud".into()],
            group: Some("marketing".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_peer_eligible(&prof_unmatched));

        let _ = fs::remove_dir_all(&dir);
    }

    /// Regression lock: a fresh install (no clipboard_policy.json on disk) must
    /// default to passive auto-sync. Manual would silently disable the
    /// clipboard watcher — the "one side copied, other side no effect" bug.
    #[test]
    fn fresh_install_clipboard_policy_defaults_to_bidirectional_auto() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-clipdef-auto-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();
        assert!(!dir.join(CLIPBOARD_POLICY_FILE).exists());
        let def = load_clipboard_policy(&dir);
        assert_eq!(def.mode, ClipSyncMode::BidirectionalAuto);
        assert!(def.mode.can_send());
        assert!(def.mode.can_receive());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_manual_policy_file_migrates_to_bidirectional_auto_once() {
        // Pre-0.1.92 shape: no `policy_version`, mode burned in as the old
        // default `manual`. The loader must migrate it exactly once so the
        // passive-sync root fix reaches upgraded installs.
        let dir = std::env::temp_dir().join(format!(
            "tetherly-clipmig-legacy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();
        fs::write(
            dir.join(CLIPBOARD_POLICY_FILE),
            br#"{"mode":"manual","sensitive_guard":true,"allowed_groups":[],"allowed_tags":[],"allowed_types":[],"max_payload_bytes":65536}"#,
        )
        .unwrap();
        let loaded = load_clipboard_policy(&dir);
        assert_eq!(loaded.mode, ClipSyncMode::BidirectionalAuto);
        assert_eq!(loaded.policy_version, Some(CLIPBOARD_POLICY_VERSION));
        // Migration is persisted: a reload sees a versioned file.
        let reloaded = load_clipboard_policy(&dir);
        assert_eq!(reloaded.mode, ClipSyncMode::BidirectionalAuto);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn versioned_manual_policy_is_explicit_choice_and_survives() {
        // v2 file with `manual` = explicit opt-out under the new regime —
        // never re-migrated.
        let dir = std::env::temp_dir().join(format!(
            "tetherly-clipmig-manual-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();
        fs::write(
            dir.join(CLIPBOARD_POLICY_FILE),
            format!(
                r#"{{"mode":"manual","sensitive_guard":true,"allowed_groups":[],"allowed_tags":[],"allowed_types":[],"max_payload_bytes":65536,"policy_version":{CLIPBOARD_POLICY_VERSION}}}"#
            ),
        )
        .unwrap();
        let loaded = load_clipboard_policy(&dir);
        assert_eq!(loaded.mode, ClipSyncMode::Manual);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn policy_json_missing_mode_field_defaults_to_bidirectional_auto() {
        // `#[serde(default)]` resolves through `ClipSyncMode::default()` —
        // that enum default must agree with the struct default.
        let dir = std::env::temp_dir().join(format!(
            "tetherly-clipmig-nofield-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();
        fs::write(
            dir.join(CLIPBOARD_POLICY_FILE),
            br#"{"sensitive_guard":true,"allowed_groups":[],"allowed_tags":[],"allowed_types":[],"max_payload_bytes":65536}"#,
        )
        .unwrap();
        let loaded = load_clipboard_policy(&dir);
        assert_eq!(loaded.mode, ClipSyncMode::BidirectionalAuto);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_policy_and_inbox_roundtrip() {
        let dir = std::env::temp_dir().join(format!("tetherly-handoff-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Policy test
        let def = load_handoff_policy(&dir);
        assert_eq!(def.action, HandoffAction::PromptOnly);
        assert_eq!(def.max_inbox_entries, DEFAULT_MAX_HANDOFF_INBOX_ENTRIES);

        let custom_policy = HandoffPolicy {
            action: HandoffAction::AutoOpen,
            allowed_groups: vec!["office".into()],
            allowed_tags: vec!["trusted".into()],
            allowed_types: vec![DeviceType::Phone],
            max_inbox_entries: 50,
        };
        save_handoff_policy(&dir, &custom_policy).unwrap();
        let loaded_pol = load_handoff_policy(&dir);
        assert_eq!(loaded_pol, custom_policy);

        let prof_phone = PeerProfile {
            device_id: "phone1".into(),
            device_type: DeviceType::Phone,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded_pol.is_peer_eligible_for_auto_open(&prof_phone));

        let prof_server = PeerProfile {
            device_id: "srv1".into(),
            device_type: DeviceType::Server,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded_pol.is_peer_eligible_for_auto_open(&prof_server));

        // 2. Inbox table test
        let mut inbox = load_handoff_inbox(&dir);
        assert!(inbox.entries.is_empty());

        let e1 = HandoffEntry {
            id: "ho_1".into(),
            sender_id: "peer_a".into(),
            sender_alias: "Laptop".into(),
            url: "https://example.com/a".into(),
            title: "Example A".into(),
            status: HandoffStatus::Pending,
            received_ms: 1000,
            opened_ms: None,
        };
        let e2 = HandoffEntry {
            id: "ho_2".into(),
            sender_id: "peer_b".into(),
            sender_alias: "Phone".into(),
            url: "https://example.com/b".into(),
            title: "Example B".into(),
            status: HandoffStatus::Opened,
            received_ms: 2000,
            opened_ms: Some(2100),
        };

        inbox.add(e1, 10);
        inbox.add(e2, 10);
        assert_eq!(inbox.entries.len(), 2);
        assert_eq!(inbox.entries[0].id, "ho_2"); // latest prepended

        save_handoff_inbox(&dir, &inbox).unwrap();
        let loaded_inbox = load_handoff_inbox(&dir);
        assert_eq!(loaded_inbox.entries.len(), 2);
        assert_eq!(loaded_inbox.entries[0].id, "ho_2");
        assert_eq!(loaded_inbox.entries[1].id, "ho_1");

        // Truncation check
        let mut bounded = HandoffInboxTable::default();
        for i in 0..5 {
            bounded.add(
                HandoffEntry {
                    id: format!("ho_{i}"),
                    sender_id: "p".into(),
                    sender_alias: "P".into(),
                    url: format!("https://example.com/{i}"),
                    title: "".into(),
                    status: HandoffStatus::Pending,
                    received_ms: 0,
                    opened_ms: None,
                },
                3,
            );
        }
        assert_eq!(bounded.entries.len(), 3);
        assert_eq!(bounded.entries[0].id, "ho_4");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn media_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-media-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def = load_media_policy(&dir);
        assert_eq!(def.mode, MediaControlMode::Allow);
        assert_eq!(def.max_volume_limit, 100);
        assert!(def.allow_seek);

        // 2. Custom policy persistence
        let custom = MediaControlPolicy {
            mode: MediaControlMode::Allow,
            allowed_groups: vec!["living-room".into()],
            allowed_tags: vec!["speaker".into()],
            allowed_types: vec![DeviceType::Phone],
            max_volume_limit: 80,
            allow_seek: false,
        };
        save_media_policy(&dir, &custom).unwrap();
        let loaded = load_media_policy(&dir);
        assert_eq!(loaded, custom);

        // 3. Matching
        let prof_ok = PeerProfile {
            device_id: "phone_1".into(),
            device_type: DeviceType::Phone,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_ok));

        let prof_group = PeerProfile {
            device_id: "pc_1".into(),
            device_type: DeviceType::Desktop,
            tags: vec![],
            group: Some("LIVING-ROOM".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_group));

        let prof_tag = PeerProfile {
            device_id: "spk_1".into(),
            device_type: DeviceType::Other,
            tags: vec!["SPEAKER".into()],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_tag));

        let prof_unmatched = PeerProfile {
            device_id: "pc_2".into(),
            device_type: DeviceType::Desktop,
            tags: vec!["gaming".into()],
            group: Some("bedroom".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_peer_eligible(&prof_unmatched));

        // 4. Clamping
        assert_eq!(loaded.clamp_volume(95), 80);
        assert_eq!(loaded.clamp_volume(60), 60);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn battery_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-bat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def = load_battery_policy(&dir);
        assert_eq!(def.low_battery_threshold, 20);
        assert_eq!(def.critical_battery_threshold, 10);
        assert!(def.alert_on_low_battery);
        assert!(!def.auto_throttle_on_battery_saver);

        // 2. Custom policy persistence
        let mut custom = BatteryPolicy {
            low_battery_threshold: 30,
            critical_battery_threshold: 15,
            alert_on_low_battery: true,
            auto_throttle_on_battery_saver: true,
            allowed_groups: vec!["office".into()],
            allowed_tags: vec!["mobile".into()],
            allowed_types: vec![DeviceType::Phone],
        };
        custom.sanitize();
        save_battery_policy(&dir, &custom).unwrap();
        let loaded = load_battery_policy(&dir);
        assert_eq!(loaded, custom);

        // 3. Matching
        let prof_ok = PeerProfile {
            device_id: "phone_1".into(),
            device_type: DeviceType::Phone,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_ok));

        let prof_group = PeerProfile {
            device_id: "pc_1".into(),
            device_type: DeviceType::Desktop,
            tags: vec![],
            group: Some("office".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_group));

        let prof_tag = PeerProfile {
            device_id: "tab_1".into(),
            device_type: DeviceType::Other,
            tags: vec!["mobile".into()],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_tag));

        let prof_unmatched = PeerProfile {
            device_id: "pc_2".into(),
            device_type: DeviceType::Desktop,
            tags: vec!["server".into()],
            group: Some("datacenter".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_peer_eligible(&prof_unmatched));

        // 4. Sanitize invalid threshold clamp
        let mut invalid = BatteryPolicy {
            low_battery_threshold: 150,
            critical_battery_threshold: 80,
            ..Default::default()
        };
        invalid.sanitize();
        assert_eq!(invalid.low_battery_threshold, 100);
        assert_eq!(invalid.critical_battery_threshold, 80);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locator_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-loc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def = load_locator_policy(&dir);
        assert!(def.enabled);
        assert!(def.allow_override_silent);
        assert_eq!(def.max_duration_secs, 60);

        // 2. Custom policy persistence
        let mut custom = LocatorPolicy {
            enabled: true,
            allow_override_silent: false,
            max_duration_secs: 30,
            allowed_groups: vec!["family".into()],
            allowed_tags: vec!["phone".into()],
            allowed_types: vec![DeviceType::Phone],
        };
        custom.sanitize();
        save_locator_policy(&dir, &custom).unwrap();
        let loaded = load_locator_policy(&dir);
        assert_eq!(loaded, custom);

        // 3. Matching
        let prof_ok = PeerProfile {
            device_id: "phone_1".into(),
            device_type: DeviceType::Phone,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_ok));

        let prof_group = PeerProfile {
            device_id: "pc_1".into(),
            device_type: DeviceType::Desktop,
            tags: vec![],
            group: Some("family".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_group));

        let prof_unmatched = PeerProfile {
            device_id: "pc_2".into(),
            device_type: DeviceType::Desktop,
            tags: vec!["work".into()],
            group: Some("office".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_peer_eligible(&prof_unmatched));

        // 4. Disabled policy blocks all
        let disabled = LocatorPolicy {
            enabled: false,
            ..Default::default()
        };
        assert!(!disabled.is_peer_eligible(&prof_ok));

        // 5. Sanitize duration
        let mut invalid = LocatorPolicy {
            max_duration_secs: 120,
            ..Default::default()
        };
        invalid.sanitize();
        assert_eq!(invalid.max_duration_secs, 60);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_actions_and_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-act-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def_actions = load_local_actions(&dir);
        assert!(def_actions.is_empty());

        let def_pol = load_action_policy(&dir);
        assert_eq!(def_pol.mode, ActionAccessMode::Allow);
        assert_eq!(def_pol.max_timeout_secs, 10);
        assert!(def_pol.expose_action_list);

        // 2. Add local actions and save
        let mut actions = vec![
            LocalActionDefinition {
                id: "lock_screen".into(),
                name: "Lock Screen".into(),
                description: Some("Locks the desktop session".into()),
                icon: Some("lock".into()),
                command: "loginctl".into(),
                args: vec!["lock-session".into()],
                timeout_secs: 5,
                enabled: true,
            },
            LocalActionDefinition {
                id: "sleep_display".into(),
                name: "Sleep Display".into(),
                description: None,
                icon: None,
                command: "xset".into(),
                args: vec!["dpms".into(), "force".into(), "off".into()],
                timeout_secs: 10,
                enabled: false,
            },
        ];
        for a in &mut actions {
            a.sanitize();
        }
        save_local_actions(&dir, &actions).unwrap();

        let loaded_actions = load_local_actions(&dir);
        assert_eq!(loaded_actions.len(), 2);
        assert_eq!(loaded_actions[0].id, "lock_screen");
        assert_eq!(loaded_actions[1].id, "sleep_display");
        assert_eq!(loaded_actions[0].to_item().name, "Lock Screen");

        // 3. Custom policy persistence
        let mut custom_pol = ActionPolicy {
            mode: ActionAccessMode::PromptOnly,
            max_timeout_secs: 20,
            allowed_groups: vec!["admin".into()],
            allowed_tags: vec!["secure".into()],
            allowed_types: vec![DeviceType::Phone],
            expose_action_list: true,
        };
        custom_pol.sanitize();
        save_action_policy(&dir, &custom_pol).unwrap();

        let loaded_pol = load_action_policy(&dir);
        assert_eq!(loaded_pol, custom_pol);

        // 4. Matching
        let prof_ok = PeerProfile {
            device_id: "phone_1".into(),
            device_type: DeviceType::Phone,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded_pol.is_peer_eligible(&prof_ok));

        let prof_group = PeerProfile {
            device_id: "pc_1".into(),
            device_type: DeviceType::Desktop,
            tags: vec![],
            group: Some("admin".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded_pol.is_peer_eligible(&prof_group));

        let prof_unmatched = PeerProfile {
            device_id: "pc_2".into(),
            device_type: DeviceType::Desktop,
            tags: vec!["guest".into()],
            group: Some("visitor".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded_pol.is_peer_eligible(&prof_unmatched));

        // 5. Disabled mode blocks all
        let disabled_pol = ActionPolicy {
            mode: ActionAccessMode::Disabled,
            ..Default::default()
        };
        assert!(!disabled_pol.is_peer_eligible(&prof_ok));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn focus_policy_roundtrip_and_quiet_hours_calculation() {
        let dir = std::env::temp_dir().join(format!("tetherly-focus-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def = load_focus_policy(&dir);
        assert!(def.enabled);
        assert_eq!(def.default_mode, FocusMode::Dnd);
        assert!(!def.mirror_inbound_focus);
        assert!(def.allow_emergency_breakthrough);
        assert!(!def.quiet_hours_enabled);
        assert_eq!(def.quiet_hours_start_minute, 1380); // 23:00
        assert_eq!(def.quiet_hours_end_minute, 420); // 07:00
        assert!(def.allowed_groups.is_empty());
        assert!(def.allowed_tags.is_empty());
        assert!(def.allowed_types.is_empty());

        // Quiet hours inactive when quiet_hours_enabled == false
        assert!(!def.is_quiet_hours_active(1380));
        assert!(!def.is_quiet_hours_active(0));

        // 2. Custom policy persistence
        let mut custom = FocusPolicy {
            enabled: true,
            default_mode: FocusMode::Meeting,
            mirror_inbound_focus: true,
            allow_emergency_breakthrough: false,
            quiet_hours_enabled: true,
            quiet_hours_start_minute: 1380, // 23:00
            quiet_hours_end_minute: 420,    // 07:00
            allowed_groups: vec!["exec".into()],
            allowed_tags: vec!["vip".into()],
            allowed_types: vec![DeviceType::Phone],
        };
        custom.sanitize();
        save_focus_policy(&dir, &custom).unwrap();
        let loaded = load_focus_policy(&dir);
        assert_eq!(loaded, custom);

        // 3. Overnight quiet hours (23:00 to 07:00)
        assert!(!loaded.is_quiet_hours_active(1379)); // 22:59
        assert!(loaded.is_quiet_hours_active(1380)); // 23:00
        assert!(loaded.is_quiet_hours_active(1410)); // 23:30
        assert!(loaded.is_quiet_hours_active(0)); // 00:00
        assert!(loaded.is_quiet_hours_active(240)); // 04:00
        assert!(loaded.is_quiet_hours_active(419)); // 06:59
        assert!(!loaded.is_quiet_hours_active(420)); // 07:00
        assert!(!loaded.is_quiet_hours_active(720)); // 12:00

        // 4. Daytime quiet hours (09:00 to 17:00: 540 to 1020)
        let daytime = FocusPolicy {
            quiet_hours_enabled: true,
            quiet_hours_start_minute: 540,
            quiet_hours_end_minute: 1020,
            ..Default::default()
        };
        assert!(!daytime.is_quiet_hours_active(539)); // 08:59
        assert!(daytime.is_quiet_hours_active(540)); // 09:00
        assert!(daytime.is_quiet_hours_active(720)); // 12:00
        assert!(daytime.is_quiet_hours_active(1019)); // 16:59
        assert!(!daytime.is_quiet_hours_active(1020)); // 17:00
        assert!(!daytime.is_quiet_hours_active(0));

        // 5. Peer eligibility matching
        let prof_ok = PeerProfile {
            device_id: "phone_1".into(),
            device_type: DeviceType::Phone,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_ok));

        let prof_group = PeerProfile {
            device_id: "pc_1".into(),
            device_type: DeviceType::Desktop,
            tags: vec![],
            group: Some("exec".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_group));

        let prof_tag = PeerProfile {
            device_id: "tab_1".into(),
            device_type: DeviceType::Other,
            tags: vec!["vip".into()],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_tag));

        let prof_unmatched = PeerProfile {
            device_id: "pc_2".into(),
            device_type: DeviceType::Desktop,
            tags: vec!["guest".into()],
            group: Some("visitor".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_peer_eligible(&prof_unmatched));

        // Disabled policy blocks all
        let disabled_focus = FocusPolicy {
            enabled: false,
            ..Default::default()
        };
        assert!(!disabled_focus.is_peer_eligible(&prof_ok));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn topology_layout_and_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-topo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def_layout = load_topology_layout(&dir);
        assert_eq!(def_layout.display.width, 1920);
        assert_eq!(def_layout.display.height, 1080);
        assert!(def_layout.neighbors.is_empty());
        assert!(
            !def_layout.display_manual,
            "fresh layouts follow the OS display"
        );

        let def_policy = load_topology_policy(&dir);
        assert!(def_policy.enabled);
        assert!(def_policy.allow_inbound_control);
        assert!(def_policy.auto_link_paired_peers);
        assert!(def_policy.allowed_groups.is_empty());

        // 2. Custom layout persistence
        let mut neighbors = HashMap::new();
        neighbors.insert(
            DisplayEdge::Right,
            EdgeNeighbor {
                peer_id: "peer_right".into(),
                peer_edge: DisplayEdge::Left,
                offset: 50,
            },
        );
        let custom_layout = TopologyLayout {
            display: DisplayRect::new(2560, 1440, 1.25),
            display_manual: true,
            neighbors,
            config: EdgeCrossingConfig {
                resistance_px: 20,
                delay_ms: 150,
                corner_lock_size_px: 40,
                wrap_around: true,
                redundancy_band_px: 24,
                slow_dwell_ms: 120,
                fast_push_delta_px: 6,
                entry_return_grace_ms: 1000,
                remote_speed_percent: 100,
            },
            revision: 0,
            edge_versions: HashMap::new(),
        };
        save_topology_layout(&dir, &custom_layout).unwrap();
        let loaded_layout = load_topology_layout(&dir);
        assert_eq!(loaded_layout, custom_layout);

        // 3. Custom policy persistence
        let custom_policy = TopologyPolicy {
            enabled: true,
            allow_inbound_control: false,
            auto_link_paired_peers: false,
            allowed_groups: vec!["office".into()],
            allowed_tags: vec!["laptop".into()],
            allowed_types: vec![DeviceType::Desktop, DeviceType::Laptop],
        };
        save_topology_policy(&dir, &custom_policy).unwrap();
        let loaded_policy = load_topology_policy(&dir);
        assert_eq!(loaded_policy, custom_policy);

        // 4. Policy matching
        let prof_ok = PeerProfile {
            device_id: "lap_1".into(),
            device_type: DeviceType::Laptop,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded_policy.is_peer_eligible(&prof_ok));

        let prof_group = PeerProfile {
            device_id: "desk_1".into(),
            device_type: DeviceType::Other,
            tags: vec![],
            group: Some("office".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded_policy.is_peer_eligible(&prof_group));

        let prof_tag = PeerProfile {
            device_id: "other_1".into(),
            device_type: DeviceType::Other,
            tags: vec!["laptop".into()],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded_policy.is_peer_eligible(&prof_tag));

        let prof_unmatched = PeerProfile {
            device_id: "phone_1".into(),
            device_type: DeviceType::Phone,
            tags: vec!["mobile".into()],
            group: Some("home".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded_policy.is_peer_eligible(&prof_unmatched));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn input_tunnel_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-inp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def = load_input_policy(&dir);
        assert!(def.enabled);
        assert!(def.allow_inbound_control);
        assert!(def.allow_keyboard);
        assert!(def.allow_mouse);
        assert!(def.hotkey_release_enabled);
        assert_eq!(def.idle_timeout_secs, 300);

        // 2. Custom policy persistence
        let mut custom = InputTunnelPolicy {
            enabled: true,
            allow_inbound_control: true,
            allow_keyboard: false,
            allow_mouse: true,
            hotkey_release_enabled: true,
            idle_timeout_secs: 180,
            allowed_groups: vec!["studio".into()],
            allowed_tags: vec!["peripherals".into()],
            allowed_types: vec![DeviceType::Desktop, DeviceType::Laptop],
            keymap: Some("mac_to_windows".into()),
            edge: Some("top".into()),
            wheel_speed: 1.0,
            lock_mode: InputLockMode::Both,
            crossing_modifier: CrossingModifier::Ctrl,
            auto_lock_fullscreen: true,
        };
        custom.sanitize();
        save_input_policy(&dir, &custom).unwrap();
        let loaded = load_input_policy(&dir);
        assert_eq!(loaded, custom);
        assert_eq!(loaded.keymap, Some("mac_to_windows".into()));
        assert_eq!(loaded.edge, Some("top".into()));
        assert_eq!(loaded.resolved_edge(), tetherly_core::ScreenEdge::Top);
        assert_eq!(
            loaded.resolved_keymap_profile(Some("windows")),
            tetherly_core::KeyMapProfile::mac_to_windows()
        );

        // 2b. `auto` is peer-aware: same-OS pairs stay identity, cross-OS
        // pairs remap from the local host's direction, unknown peers fall
        // back to the local-OS heuristic.
        let mut auto_pol = custom.clone();
        auto_pol.keymap = Some("auto".into());
        auto_pol.sanitize();
        assert_eq!(auto_pol.keymap, Some("auto".into()));
        let resolved = auto_pol.resolved_keymap_profile(Some(std::env::consts::OS));
        assert_eq!(
            resolved,
            tetherly_core::KeyMapProfile::identity(),
            "auto with a same-OS peer must be identity"
        );
        // Cross-OS pairing remaps from the local host's direction; on Linux
        // (no input hooks) the cross-OS resolution is also identity.
        #[cfg(target_os = "macos")]
        let (cross, expected_cross) = ("windows", tetherly_core::KeyMapProfile::mac_to_windows());
        #[cfg(windows)]
        let (cross, expected_cross) = ("macos", tetherly_core::KeyMapProfile::windows_to_mac());
        #[cfg(not(any(windows, target_os = "macos")))]
        let (cross, expected_cross) = ("macos", tetherly_core::KeyMapProfile::identity());
        let resolved_cross = auto_pol.resolved_keymap_profile(Some(cross));
        assert_eq!(resolved_cross, expected_cross);
        // Unknown peer defaults safely to identity (never swaps Ctrl <-> Win on Win<->Win).
        assert_eq!(
            auto_pol.resolved_keymap_profile(None),
            tetherly_core::KeyMapProfile::identity()
        );
        // Mobile peers (Android / iOS) stay identity on both Windows and macOS hosts.
        assert_eq!(
            auto_pol.resolved_keymap_profile(Some("android")),
            tetherly_core::KeyMapProfile::identity()
        );
        assert_eq!(
            auto_pol.resolved_keymap_profile(Some("ios")),
            tetherly_core::KeyMapProfile::identity()
        );

        // 3. Matching
        let prof_ok = PeerProfile {
            device_id: "desk_1".into(),
            device_type: DeviceType::Desktop,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_ok));

        let prof_group = PeerProfile {
            device_id: "tab_1".into(),
            device_type: DeviceType::Other,
            tags: vec![],
            group: Some("studio".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_group));

        let prof_tag = PeerProfile {
            device_id: "phone_1".into(),
            device_type: DeviceType::Phone,
            tags: vec!["peripherals".into()],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_tag));

        let prof_unmatched = PeerProfile {
            device_id: "tv_1".into(),
            device_type: DeviceType::Other,
            tags: vec!["entertainment".into()],
            group: Some("living_room".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_peer_eligible(&prof_unmatched));

        // 4. Inbound disabled blocks inbound peer, but outbound stays allowed
        let disabled_inbound = InputTunnelPolicy {
            allow_inbound_control: false,
            ..Default::default()
        };
        assert!(!disabled_inbound.is_peer_eligible(&prof_ok));
        assert!(disabled_inbound.is_outbound_peer_eligible(&prof_ok));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotkeys_config_roundtrip_and_duplicate_validation() {
        let dir = std::env::temp_dir().join(format!("tetherly-hk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        let def = load_hotkeys_config(&dir);
        assert_eq!(def.toggle_lock.as_deref(), Some("ctrl+alt+l"));
        assert_eq!(def.emergency_reclaim.as_deref(), Some("ctrl+alt+escape"));

        let mut custom = HotkeysConfig {
            toggle_lock: Some("Ctrl+Option+K".into()),
            emergency_reclaim: Some("ctrl+alt+esc".into()),
            switch_next_peer: Some("ctrl+alt+n".into()),
            sync_clipboard: Some("ctrl+shift+v".into()),
            peer_jumps: vec![PeerHotkeyBinding {
                peer_id: "tdev_peer1".into(),
                chord: "Ctrl+Alt+1".into(),
            }],
        };
        custom.sanitize_and_validate().unwrap();
        assert_eq!(custom.toggle_lock.as_deref(), Some("ctrl+alt+k"));
        assert_eq!(custom.emergency_reclaim.as_deref(), Some("ctrl+alt+escape"));
        assert_eq!(custom.peer_jumps[0].chord, "ctrl+alt+1");

        save_hotkeys_config(&dir, &custom).unwrap();
        assert_eq!(load_hotkeys_config(&dir), custom);

        let mut dup = HotkeysConfig {
            toggle_lock: Some("ctrl+alt+l".into()),
            switch_next_peer: Some("Ctrl+Option+L".into()),
            ..Default::default()
        };
        assert!(dup.sanitize_and_validate().is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gesture_map_roundtrip_and_default_fallback() {
        let dir = std::env::temp_dir().join(format!("tetherly-gmap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Missing file = shipped defaults, silently.
        let def = load_gesture_map(&dir);
        assert_eq!(def, tetherly_core::gesture_map::GestureMap::default());

        // 2. Custom table persists verbatim.
        use tetherly_core::gesture_map::GestureAction;
        let custom = tetherly_core::gesture_map::GestureMap {
            swipe4_down: GestureAction::ShowDesktop,
            swipe4_left: GestureAction::None,
            ..tetherly_core::gesture_map::GestureMap::default()
        };
        save_gesture_map(&dir, &custom).unwrap();
        let loaded = load_gesture_map(&dir);
        assert_eq!(loaded, custom);
        assert_eq!(
            loaded.sequence_for(GestureId::Swipe4Down, "windows").len(),
            4,
            "Win+D is 4 key events"
        );
        assert!(
            loaded
                .sequence_for(GestureId::Swipe4Left, "windows")
                .is_empty(),
            "a none-mapped gesture yields no events"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn virtual_display_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-vdisp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def = load_virtual_display_policy(&dir);
        assert!(def.enabled);
        assert!(def.allow_hosting);
        assert!(def.allow_remote_extend);
        assert_eq!(def.max_resolution_width, 3840);
        assert_eq!(def.max_resolution_height, 2160);
        assert_eq!(def.max_fps, 60);
        assert_eq!(def.idle_timeout_secs, 300);

        // 2. Custom policy persistence
        let mut custom = VirtualDisplayPolicy {
            enabled: true,
            allow_hosting: true,
            allow_remote_extend: true,
            max_resolution_width: 2560,
            max_resolution_height: 1440,
            max_fps: 60,
            idle_timeout_secs: 180,
            allowed_groups: vec!["displays".into()],
            allowed_tags: vec!["4k".into()],
            allowed_types: vec![DeviceType::Desktop, DeviceType::Laptop],
        };
        custom.sanitize();
        save_virtual_display_policy(&dir, &custom).unwrap();
        let loaded = load_virtual_display_policy(&dir);
        assert_eq!(loaded, custom);

        // 3. Matching
        let prof_ok = PeerProfile {
            device_id: "tab_1".into(),
            device_type: DeviceType::Desktop,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_ok, true));
        assert!(loaded.is_peer_eligible(&prof_ok, false));

        let prof_group = PeerProfile {
            device_id: "phone_1".into(),
            device_type: DeviceType::Phone,
            tags: vec![],
            group: Some("displays".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_group, true));

        let prof_tag = PeerProfile {
            device_id: "monitor_1".into(),
            device_type: DeviceType::Other,
            tags: vec!["4k".into()],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_tag, true));

        let prof_unmatched = PeerProfile {
            device_id: "iot_1".into(),
            device_type: DeviceType::Other,
            tags: vec!["guest".into()],
            group: Some("visitor".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_peer_eligible(&prof_unmatched, true));

        // 4. Hosting / Extend toggles
        let hosting_disabled = VirtualDisplayPolicy {
            allow_hosting: false,
            ..Default::default()
        };
        assert!(!hosting_disabled.is_peer_eligible(&prof_ok, true));
        assert!(hosting_disabled.is_peer_eligible(&prof_ok, false));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_routing_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-audio-pol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def = load_audio_routing_policy(&dir);
        assert!(def.enabled);
        assert!(def.allow_inbound_sink);
        assert!(def.allow_outbound_routing);
        assert_eq!(def.max_volume_limit, 100);
        assert!(def.allow_spatial_rendering);
        assert_eq!(def.idle_timeout_secs, 300);

        // 2. Custom policy persistence
        let mut custom = AudioRoutingPolicy {
            enabled: true,
            allow_inbound_sink: true,
            allow_outbound_routing: true,
            max_volume_limit: 85,
            allow_spatial_rendering: true,
            idle_timeout_secs: 180,
            allowed_groups: vec!["sound".into()],
            allowed_tags: vec!["surround".into()],
            allowed_types: vec![DeviceType::Tablet, DeviceType::Desktop],
        };
        custom.sanitize();
        save_audio_routing_policy(&dir, &custom).unwrap();
        let loaded = load_audio_routing_policy(&dir);
        assert_eq!(loaded.max_volume_limit, 85);
        assert_eq!(loaded.idle_timeout_secs, 180);

        // 3. Matching
        let prof_ok = PeerProfile {
            device_id: "spk_1".into(),
            device_type: DeviceType::Tablet,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_ok, true));
        assert!(loaded.is_peer_eligible(&prof_ok, false));

        let prof_group = PeerProfile {
            device_id: "box_1".into(),
            device_type: DeviceType::Other,
            tags: vec![],
            group: Some("sound".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_group, true));

        let prof_tag = PeerProfile {
            device_id: "theater_1".into(),
            device_type: DeviceType::Other,
            tags: vec!["surround".into()],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_tag, true));

        let prof_unmatched = PeerProfile {
            device_id: "iot_1".into(),
            device_type: DeviceType::Other,
            tags: vec!["guest".into()],
            group: Some("visitor".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_peer_eligible(&prof_unmatched, true));

        // 4. Inbound Sink / Outbound Routing toggles
        let sink_disabled = AudioRoutingPolicy {
            allow_inbound_sink: false,
            ..Default::default()
        };
        assert!(!sink_disabled.is_peer_eligible(&prof_ok, true));
        assert!(sink_disabled.is_peer_eligible(&prof_ok, false));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn camera_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-cam-pol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def = load_camera_policy(&dir);
        assert!(def.enabled);
        assert!(def.allow_inbound_stream);
        assert!(def.allow_remote_capture);
        assert_eq!(def.max_resolution_width, 3840);
        assert_eq!(def.max_resolution_height, 2160);
        assert_eq!(def.max_fps, 60);
        assert!(def.enforce_privacy_shutter_indicator);
        assert_eq!(def.idle_timeout_secs, 300);

        // 2. Custom policy persistence
        let mut custom = CameraPolicy {
            enabled: true,
            allow_inbound_stream: true,
            allow_remote_capture: true,
            max_resolution_width: 1920,
            max_resolution_height: 1080,
            max_fps: 30,
            enforce_privacy_shutter_indicator: true,
            idle_timeout_secs: 120,
            allowed_groups: vec!["studio".into()],
            allowed_tags: vec!["webcam".into()],
            allowed_types: vec![DeviceType::Phone, DeviceType::Tablet],
        };
        custom.sanitize();
        save_camera_policy(&dir, &custom).unwrap();
        let loaded = load_camera_policy(&dir);
        assert_eq!(loaded.max_resolution_width, 1920);
        assert_eq!(loaded.max_fps, 30);
        assert_eq!(loaded.idle_timeout_secs, 120);

        // 3. Matching
        let prof_ok = PeerProfile {
            device_id: "phone_cam".into(),
            device_type: DeviceType::Phone,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_ok, true));
        assert!(loaded.is_peer_eligible(&prof_ok, false));

        let prof_group = PeerProfile {
            device_id: "cam_grp".into(),
            device_type: DeviceType::Other,
            tags: vec![],
            group: Some("studio".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_group, true));

        let prof_tag = PeerProfile {
            device_id: "cam_tag".into(),
            device_type: DeviceType::Other,
            tags: vec!["webcam".into()],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_tag, true));

        let prof_unmatched = PeerProfile {
            device_id: "iot_unmatched".into(),
            device_type: DeviceType::Other,
            tags: vec!["guest".into()],
            group: Some("visitor".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_peer_eligible(&prof_unmatched, true));

        // 4. Inbound Stream / Remote Capture toggles
        let stream_disabled = CameraPolicy {
            allow_inbound_stream: false,
            ..Default::default()
        };
        assert!(!stream_disabled.is_peer_eligible(&prof_ok, true));
        assert!(stream_disabled.is_peer_eligible(&prof_ok, false));

        let capture_disabled = CameraPolicy {
            allow_remote_capture: false,
            ..Default::default()
        };
        assert!(capture_disabled.is_peer_eligible(&prof_ok, true));
        assert!(!capture_disabled.is_peer_eligible(&prof_ok, false));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn microphone_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-mic-pol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def = load_microphone_policy(&dir);
        assert!(def.enabled);
        assert!(def.allow_inbound_stream);
        assert!(def.allow_remote_capture);
        assert!(def.allow_intercom);
        assert_eq!(def.max_sample_rate, 48000);
        assert!(def.enforce_privacy_indicator);
        assert!(!def.default_muted);
        assert_eq!(def.idle_timeout_secs, 300);

        // 2. Custom policy persistence
        let mut custom = MicrophonePolicy {
            enabled: true,
            allow_inbound_stream: true,
            allow_remote_capture: true,
            allow_intercom: true,
            max_sample_rate: 44100,
            max_session_duration_secs: 1800,
            enforce_privacy_indicator: true,
            default_muted: true,
            idle_timeout_secs: 120,
            allowed_groups: vec!["studio".into()],
            allowed_tags: vec!["intercom".into()],
            allowed_types: vec![DeviceType::Phone],
        };
        custom.sanitize();
        save_microphone_policy(&dir, &custom).unwrap();
        let loaded = load_microphone_policy(&dir);
        assert_eq!(loaded.max_sample_rate, 44100);
        assert_eq!(loaded.max_session_duration_secs, 1800);
        assert!(loaded.default_muted);
        assert_eq!(loaded.idle_timeout_secs, 120);

        // 3. Matching
        let prof_ok = PeerProfile {
            device_id: "phone_mic".into(),
            device_type: DeviceType::Phone,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_ok, true, false));
        assert!(loaded.is_peer_eligible(&prof_ok, false, false));
        assert!(loaded.is_peer_eligible(&prof_ok, true, true));

        let prof_group = PeerProfile {
            device_id: "mic_grp".into(),
            device_type: DeviceType::Other,
            tags: vec![],
            group: Some("studio".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_group, true, false));

        let prof_tag = PeerProfile {
            device_id: "mic_tag".into(),
            device_type: DeviceType::Other,
            tags: vec!["intercom".into()],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_tag, false, true));

        let prof_unmatched = PeerProfile {
            device_id: "iot_unmatched".into(),
            device_type: DeviceType::Other,
            tags: vec!["guest".into()],
            group: Some("visitor".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_peer_eligible(&prof_unmatched, true, false));

        // 4. Toggle gating
        let stream_disabled = MicrophonePolicy {
            allow_inbound_stream: false,
            ..Default::default()
        };
        assert!(!stream_disabled.is_peer_eligible(&prof_ok, true, false));
        assert!(stream_disabled.is_peer_eligible(&prof_ok, false, false));

        let capture_disabled = MicrophonePolicy {
            allow_remote_capture: false,
            ..Default::default()
        };
        assert!(capture_disabled.is_peer_eligible(&prof_ok, true, false));
        assert!(!capture_disabled.is_peer_eligible(&prof_ok, false, false));

        let intercom_disabled = MicrophonePolicy {
            allow_intercom: false,
            ..Default::default()
        };
        assert!(intercom_disabled.is_peer_eligible(&prof_ok, true, false));
        assert!(!intercom_disabled.is_peer_eligible(&prof_ok, true, true));

        let disabled_all = MicrophonePolicy {
            enabled: false,
            ..Default::default()
        };
        assert!(!disabled_all.is_peer_eligible(&prof_ok, true, false));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bench_policy_roundtrip_and_matching() {
        let dir = std::env::temp_dir().join(format!("tetherly-bench-pol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        // 1. Defaults
        let def = load_bench_policy(&dir);
        assert!(def.enabled);
        assert!(def.allow_inbound_bench);
        assert_eq!(def.max_duration_secs, 30);
        assert_eq!(def.max_bandwidth_mbps, 1000);

        // 2. Custom policy persistence
        let mut custom = BenchPolicy {
            enabled: true,
            allow_inbound_bench: false,
            max_duration_secs: 15,
            max_bandwidth_mbps: 500,
            allowed_groups: vec!["lab".into()],
            allowed_tags: vec!["bench".into()],
            allowed_types: vec![DeviceType::Laptop],
        };
        custom.sanitize();
        save_bench_policy(&dir, &custom).unwrap();
        let loaded = load_bench_policy(&dir);
        assert_eq!(loaded.max_duration_secs, 15);
        assert_eq!(loaded.max_bandwidth_mbps, 500);
        assert!(!loaded.allow_inbound_bench);

        // 3. Matching
        let prof_ok = PeerProfile {
            device_id: "laptop_bench".into(),
            device_type: DeviceType::Laptop,
            tags: vec![],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        // Inbound serving is refused while allow_inbound_bench is false.
        assert!(!loaded.is_peer_eligible(&prof_ok, false));
        // Initiating outbound is allowed under profile filter (Laptop type).
        assert!(loaded.is_peer_eligible(&prof_ok, true));

        let prof_group = PeerProfile {
            device_id: "bench_grp".into(),
            device_type: DeviceType::Other,
            tags: vec![],
            group: Some("lab".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_group, true));

        let prof_tag = PeerProfile {
            device_id: "bench_tag".into(),
            device_type: DeviceType::Other,
            tags: vec!["bench".into()],
            group: None,
            notes: None,
            updated_ms: 0,
        };
        assert!(loaded.is_peer_eligible(&prof_tag, true));

        let prof_unmatched = PeerProfile {
            device_id: "iot_unmatched".into(),
            device_type: DeviceType::Other,
            tags: vec!["guest".into()],
            group: Some("visitor".into()),
            notes: None,
            updated_ms: 0,
        };
        assert!(!loaded.is_peer_eligible(&prof_unmatched, true));

        // 4. Toggle gating
        let inbound_open = BenchPolicy {
            allow_inbound_bench: true,
            ..Default::default()
        };
        assert!(inbound_open.is_peer_eligible(&prof_ok, false));
        assert!(inbound_open.is_peer_eligible(&prof_ok, true));

        let disabled_all = BenchPolicy {
            enabled: false,
            ..Default::default()
        };
        assert!(!disabled_all.is_peer_eligible(&prof_ok, true));
        assert!(!disabled_all.is_peer_eligible(&prof_ok, false));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bandwidth_profile_table_upsert_persist_and_eviction() {
        let dir = std::env::temp_dir().join(format!("tetherly-bw-prof-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        let mut table = load_bandwidth_profiles(&dir);
        assert!(table.peers.is_empty());

        // Upsert + overwrite semantics
        table.upsert(PeerBandwidthProfile {
            peer_id: "tdev_a".into(),
            measured_mbps: 42.5,
            direction: "push".into(),
            session_id: "bench-sess-1".into(),
            measured_at_ms: 100,
        });
        table.upsert(PeerBandwidthProfile {
            peer_id: "tdev_a".into(),
            measured_mbps: 88.0,
            direction: "pull".into(),
            session_id: "bench-sess-2".into(),
            measured_at_ms: 200,
        });
        assert_eq!(table.peers.len(), 1);
        assert_eq!(table.get("tdev_a").unwrap().measured_mbps, 88.0);

        // Persistence roundtrip with 0o600
        save_bandwidth_profiles(&dir, &table).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::metadata(dir.join(BANDWIDTH_PROFILES_FILE))
                .unwrap()
                .permissions();
            assert_eq!(perms.mode() & 0o777, 0o600);
        }
        let loaded = load_bandwidth_profiles(&dir);
        assert_eq!(loaded, table);

        // Eviction: cap enforced, oldest entry dropped
        for i in 0..(MAX_BANDWIDTH_PROFILES + 4) {
            table.upsert(PeerBandwidthProfile {
                peer_id: format!("tdev_{i:03}"),
                measured_mbps: 10.0,
                direction: "push".into(),
                session_id: "s".into(),
                measured_at_ms: 1000 + i as u64,
            });
        }
        assert_eq!(table.peers.len(), MAX_BANDWIDTH_PROFILES);
        assert!(table.get("tdev_000").is_none(), "oldest must be evicted");
        assert!(table.get("tdev_003").is_none());
        assert!(table.get("tdev_004").is_some());
        assert!(table.get("tdev_067").is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_cleans_temp_file_on_error_and_sets_private_mode() {
        let dir = std::env::temp_dir().join(format!("tetherly-atomic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        let id_path = dir.join(IDENTITY_FILE);
        atomic_write(&id_path, b"secret-key-material").unwrap();
        assert_eq!(fs::read(&id_path).unwrap(), b"secret-key-material");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&id_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Force rename failure by writing onto an existing directory target and
        // ensure no `.tmp` artifact is left behind.
        let dir_target = dir.join("blocked_target");
        fs::create_dir_all(&dir_target).unwrap();
        assert!(atomic_write(&dir_target, b"should-fail").is_err());

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leaked temp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn node_name_persistence_roundtrip() {
        let dir = std::env::temp_dir().join(format!("tetherly-nodename-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        assert_eq!(load_node_name(&dir), None);
        save_node_name(&dir, "  家用台式机  ").unwrap();
        assert_eq!(load_node_name(&dir).as_deref(), Some("家用台式机"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_routes_file_propagates_error_and_is_preserved() {
        let dir = std::env::temp_dir().join(format!("tetherly-routes-err-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        let routes_path = dir.join(ROUTES_FILE);
        fs::write(&routes_path, b"{corrupt-json").unwrap();

        assert!(try_load_routes(&dir).is_err());
        assert!(remember_route(&dir, "tdev_peer1", "127.0.0.1:45717").is_err());
        assert!(forget_route(&dir, "tdev_peer1").is_err());
        assert_eq!(
            fs::read(&routes_path).unwrap(),
            b"{corrupt-json",
            "corrupt routes.json must not be wiped on error"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relay_config_persistence_roundtrip() {
        let dir = std::env::temp_dir().join(format!("tetherly-relay-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        assert_eq!(load_relay_config(&dir), RelayConfig::default());
        let cfg = RelayConfig {
            enabled: true,
            addr: Some("relay.example.com:45721".into()),
            token: Some("secret-tok".into()),
        };
        save_relay_config(&dir, &cfg).unwrap();
        assert_eq!(load_relay_config(&dir), cfg);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_system_updates_dir_routes_local_system_to_program_data() {
        let data_dir = Path::new(r"C:\Users\alice\AppData\Local\tetherly");
        assert_eq!(
            resolve_system_updates_dir_with(data_dir, Some(Path::new(r"D:\ProgramData")), false),
            data_dir.join("updates")
        );
        assert_eq!(
            resolve_system_updates_dir_with(data_dir, Some(Path::new(r"D:\ProgramData")), true),
            PathBuf::from(r"D:\ProgramData")
                .join("Tetherly")
                .join("updates")
        );
        assert_eq!(
            resolve_system_updates_dir_with(data_dir, Some(Path::new("")), true),
            PathBuf::from(r"C:\ProgramData")
                .join("Tetherly")
                .join("updates")
        );
    }

    #[test]
    fn atomic_write_overwrites_non_identity_state_files_without_leaking_tmp() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-atomic-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();

        let state_path = dir.join(NODE_NAME_FILE);
        atomic_write(&state_path, br#"{"name":"first"}"#).unwrap();
        atomic_write(&state_path, br#"{"name":"second"}"#).unwrap();
        assert_eq!(fs::read(&state_path).unwrap(), br#"{"name":"second"}"#);

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leaked temp files: {leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn verify_windows_system_security_rejects_unprivileged_user_owned_paths() {
        if crate::cred::process_runs_as_local_system() || crate::cred::is_process_elevated() {
            // Test specifically validates rejection of non-SYSTEM / non-Admin-owned paths.
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "tetherly-win-sec-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("payload.exe");
        fs::write(&f, b"mz").unwrap();

        let dir_err = verify_windows_system_security(&dir).unwrap_err();
        assert_eq!(dir_err.kind(), std::io::ErrorKind::PermissionDenied);
        let file_err = verify_windows_system_security(&f).unwrap_err();
        assert_eq!(file_err.kind(), std::io::ErrorKind::PermissionDenied);

        // Reparse point (NTFS junction) must be flagged and rejected cleanly.
        let target = dir.join("real_sub");
        let junction = dir.join("link_sub");
        fs::create_dir_all(&target).unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        if status.success() {
            assert!(is_windows_reparse_point(&junction).unwrap());
            assert_eq!(
                verify_windows_no_reparse_ancestors(&junction)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );
            assert_eq!(
                verify_windows_system_security(&junction)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );
            assert_eq!(
                ensure_private_dir(&junction).unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
            assert_eq!(
                ensure_private_dir(&junction.join("nested_send"))
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );
            assert!(
                !target.join("nested_send").exists(),
                "ensure_private_dir must refuse ancestor junctions before creating subdirectories"
            );
            assert_eq!(
                verify_system_security_if_needed(&junction)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );
            assert_eq!(
                harden_privileged_dir_dacl_in_place(&junction)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );
            let _ = fs::remove_dir(&junction);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn harden_privileged_dir_dacl_refuses_unprivileged_takeover_and_reparse() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-win-harden-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Regular file must be rejected as non-directory even if handle opens.
        let file = dir.join("not_a_dir.txt");
        fs::write(&file, b"hello").unwrap();
        assert_eq!(
            harden_privileged_dir_dacl_in_place(&file)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );

        // NTFS junction (reparse point) must never receive SetSecurityInfo.
        let target = dir.join("real_target");
        let junction = dir.join("link_target");
        fs::create_dir_all(&target).unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        if status.success() {
            assert_eq!(
                harden_privileged_dir_dacl_in_place(&junction)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );
            let _ = fs::remove_dir(&junction);
        }

        if !crate::cred::process_runs_as_local_system() && !crate::cred::is_process_elevated() {
            let user_parent = dir.join("Tetherly");
            let user_updates = user_parent.join("updates");
            fs::create_dir_all(&user_updates).unwrap();
            assert_eq!(
                harden_privileged_dir_dacl_in_place(&user_parent)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );
            assert_eq!(
                ensure_system_owned_dir(&user_updates).unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
            assert_eq!(
                ensure_system_owned_updates_dir(&user_updates)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
