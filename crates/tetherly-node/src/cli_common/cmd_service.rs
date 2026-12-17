// SPDX-License-Identifier: Apache-2.0 OR MIT
//! `tetherly service`: install/uninstall/report the OS-level autostart entry
//! for the daemon (production 2026-11-25: a Mac reboot left only the shell
//! autostarted — the daemon had no registration path at all, so every paired
//! peer went offline until someone ran `tetherly run` by hand).
//!
//! Platform targets:
//! - **macOS**: a LaunchAgent plist under `~/Library/LaunchAgents` with
//!   `RunAtLoad` + `KeepAlive`, loaded via `launchctl bootstrap gui/<uid>`.
//!   `KeepAlive {SuccessfulExit=false}` respawns crashes only (a clean exit —
//!   API shutdown, or a duplicate losing `instance_lock` — stays down);
//!   `RunAtLoad` covers login; `ProcessType=Interactive` avoids launchd's
//!   Background CPU/IO throttling.
//! - **Windows**: a per-user scheduled task (`Register-ScheduledTask`,
//!   logon trigger + restart-on-failure) — the same shape as the manual
//!   `TetherlySystemLauncher` task the deploy chain assumed, but registered
//!   by the software instead of by hand (the manual task does not survive
//!   reinstalls or a new machine).

use super::*;
use clap::Subcommand;
#[cfg(target_os = "macos")]
use std::path::Path;

#[derive(Subcommand, Debug, Clone, Copy)]
pub enum ServiceAction {
    /// Install the daemon autostart entry (idempotent; migrates legacy manual entries).
    Install,
    /// Remove the daemon autostart entry.
    Uninstall,
    /// Print whether the autostart entry is installed and what it runs.
    Status,
}

/// `tetherly service` -- Service arm of the top-level dispatch.
pub async fn service(action: ServiceAction, json: bool) -> Result<()> {
    match action {
        ServiceAction::Install => install(json)?,
        ServiceAction::Uninstall => uninstall(json)?,
        ServiceAction::Status => status(json)?,
    }
    Ok(())
}

// ---- shared helpers ----

/// The label/file name of the managed autostart entry. One name on both
/// platforms keeps `status` trivial.
#[cfg(target_os = "macos")]
pub const SERVICE_LABEL: &str = "dev.tetherly.tetherly";
#[cfg(any(windows, test))]
const WINDOWS_TASK_NAME: &str = "TetherlyDaemon";
#[cfg(windows)]
pub const SERVICE_TASK_NAME: &str = WINDOWS_TASK_NAME;

/// The daemon executable this process is running from. The LaunchAgent /
/// scheduled task points HERE, so a dev build registers its own debug
/// binary and a packaged build registers the .app binary — no path
/// guessing (`lifecycle.rs` uses the same trick for self-restart).
#[cfg(any(target_os = "macos", windows))]
fn daemon_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| anyhow::anyhow!("current_exe: {e}"))?;
    if exe
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("tetherly-cli"))
    {
        let sibling_name = if cfg!(windows) {
            "tetherly.exe"
        } else {
            "tetherly"
        };
        let sibling = exe.with_file_name(sibling_name);
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    Ok(exe)
}

/// The hand-built production chain on home-win: a SYSTEM logon task
/// that launches the daemon into the console session (UAC/elevated
/// window injection needs SYSTEM). When it exists it IS the autostart;
/// a second, per-user task would race it on the same data dir
/// (v0.2.98 regression).
#[cfg(any(windows, test))]
pub const SYSTEM_LAUNCHER_TASK: &str = "TetherlySystemLauncher";

/// PowerShell for non-elevated `install`; prints `system-launcher` or `installed`
/// along with `execute=<path>` showing the task's actual Execute target.
#[cfg(any(windows, test))]
pub fn install_script(exe: &str) -> String {
    format!(
        r#"$sys = Get-ScheduledTask -TaskName '{sys}' -ErrorAction SilentlyContinue
if ($sys) {{
  if (Get-ScheduledTask -TaskName '{name}' -ErrorAction SilentlyContinue) {{
    Unregister-ScheduledTask -TaskName '{name}' -Confirm:$false
  }}
  $sysExe = ($sys.Actions | Select-Object -First 1 -ExpandProperty Execute)
  'system-launcher'
  if ($sysExe) {{ 'execute=' + $sysExe }}
}} else {{
  $a = New-ScheduledTaskAction -Execute '{exe}' -Argument 'run'
  $t = New-ScheduledTaskTrigger -AtLogOn
  $s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 5) -ExecutionTimeLimit ([TimeSpan]::Zero) -StartWhenAvailable
  Register-ScheduledTask -TaskName '{name}' -Action $a -Trigger $t -Settings $s -RunLevel Highest -Force | Out-Null
  'installed'
  'execute={exe}'
}}"#,
        exe = exe.replace('\'', "''"),
        name = WINDOWS_TASK_NAME,
        sys = SYSTEM_LAUNCHER_TASK,
    )
}

/// PowerShell for elevated `install`: registers/updates the self-contained
/// `TetherlySystemLauncher` (`NT AUTHORITY\SYSTEM`, `AtStartup` + `AtLogOn`,
/// battery-safe for laptops), configures WER LocalDumps for `tetherly.exe`,
/// and idempotently opens scoped Windows Defender Firewall rules for LAN +
/// EasyTier/CGNAT subnets.
#[cfg(any(windows, test))]
pub fn install_elevated_script(exe: &str) -> String {
    format!(
        r#"if (Get-ScheduledTask -TaskName '{name}' -ErrorAction SilentlyContinue) {{
  Unregister-ScheduledTask -TaskName '{name}' -Confirm:$false
}}
$a = New-ScheduledTaskAction -Execute '{exe}' -Argument 'run'
$t1 = New-ScheduledTaskTrigger -AtStartup
$t2 = New-ScheduledTaskTrigger -AtLogOn
$p = New-ScheduledTaskPrincipal -UserId 'NT AUTHORITY\SYSTEM' -LogonType ServiceAccount -RunLevel Highest
$s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero) -StartWhenAvailable -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName '{sys}' -Action $a -Trigger @($t1, $t2) -Principal $p -Settings $s -Force | Out-Null
Remove-NetFirewallRule -DisplayName 'Tetherly P2P TCP' -ErrorAction SilentlyContinue
New-NetFirewallRule -DisplayName 'Tetherly P2P TCP' -Direction Inbound -Action Allow -Protocol TCP -LocalPort '45717-45720' -RemoteAddress @('10.0.0.0/8','172.16.0.0/12','192.168.0.0/16','169.254.0.0/16','100.64.0.0/10') -Profile Any | Out-Null
Remove-NetFirewallRule -DisplayName 'Tetherly mDNS UDP' -ErrorAction SilentlyContinue
New-NetFirewallRule -DisplayName 'Tetherly mDNS UDP' -Direction Inbound -Action Allow -Protocol UDP -LocalPort 5353 -RemoteAddress @('LocalSubnet','10.0.0.0/8','172.16.0.0/12','192.168.0.0/16','169.254.0.0/16') -Profile Any | Out-Null
if ((Get-Item -LiteralPath $env:ProgramData -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {{ throw "Refusing reparse point at $env:ProgramData" }}
$sysRoot = Join-Path $env:ProgramData 'Tetherly'
if (-not (Test-Path -LiteralPath $sysRoot)) {{ New-Item -ItemType Directory -Force -Path $sysRoot | Out-Null }}
$rootItem = Get-Item -LiteralPath $sysRoot -Force
if (($rootItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -or -not $rootItem.PSIsContainer) {{ throw "Refusing non-directory or reparse point at $sysRoot" }}
$sysSid = New-Object System.Security.Principal.SecurityIdentifier('S-1-5-18')
$adminSid = New-Object System.Security.Principal.SecurityIdentifier('S-1-5-32-544')
$rootAcl = Get-Acl -LiteralPath $sysRoot
$rootOwner = $rootAcl.GetOwner([System.Security.Principal.SecurityIdentifier])
if ($rootOwner -ne $sysSid -and $rootOwner -ne $adminSid) {{ throw "Refusing untrusted owner on $sysRoot ($rootOwner)" }}
$rootDirty = $false
$writeMask = [int64]([System.Security.AccessControl.FileSystemRights]'Write,Delete,DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership') -bor [int64]0x50000000
foreach ($r in $rootAcl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])) {{
  if ($r.AccessControlType -eq [System.Security.AccessControl.AccessControlType]::Allow -and $r.IdentityReference -ne $sysSid -and $r.IdentityReference -ne $adminSid) {{
    if ((([int64]$r.FileSystemRights) -band $writeMask) -ne 0 -or ($r.InheritanceFlags -band [System.Security.AccessControl.InheritanceFlags]::ObjectInherit) -ne 0) {{
      $rootDirty = $true; break
    }}
  }}
}}
if ($rootDirty) {{
  $newRootAcl = New-Object System.Security.AccessControl.DirectorySecurity
  $newRootAcl.SetAccessRuleProtection($true, $false)
  $inh = [System.Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit'
  $prop = [System.Security.AccessControl.PropagationFlags]::None
  $alw = [System.Security.AccessControl.AccessControlType]::Allow
  $newRootAcl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($sysSid, 'FullControl', $inh, $prop, $alw)))
  $newRootAcl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($adminSid, 'FullControl', $inh, $prop, $alw)))
  Set-Acl -LiteralPath $sysRoot -AclObject $newRootAcl
}}
$updatesDir = Join-Path $sysRoot 'updates'
if (-not (Test-Path -LiteralPath $updatesDir)) {{ New-Item -ItemType Directory -Force -Path $updatesDir | Out-Null }}
$updItem = Get-Item -LiteralPath $updatesDir -Force
if (($updItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -or -not $updItem.PSIsContainer) {{ throw "Refusing non-directory or reparse point at $updatesDir" }}
$updOwner = (Get-Acl -LiteralPath $updatesDir).GetOwner([System.Security.Principal.SecurityIdentifier])
if ($updOwner -ne $sysSid -and $updOwner -ne $adminSid) {{ throw "Refusing untrusted owner on $updatesDir ($updOwner)" }}
$updAcl = New-Object System.Security.AccessControl.DirectorySecurity
$updAcl.SetAccessRuleProtection($true, $false)
$inh = [System.Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit'
$prop = [System.Security.AccessControl.PropagationFlags]::None
$alw = [System.Security.AccessControl.AccessControlType]::Allow
$updAcl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($sysSid, 'FullControl', $inh, $prop, $alw)))
$updAcl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($adminSid, 'FullControl', $inh, $prop, $alw)))
Set-Acl -LiteralPath $updatesDir -AclObject $updAcl
$dumpDir = Join-Path $sysRoot 'crashes'
New-Item -ItemType Directory -Force -Path $dumpDir | Out-Null
$werKey = 'Registry::HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps\tetherly.exe'
New-Item -Path $werKey -Force | Out-Null
New-ItemProperty -Path $werKey -Name 'DumpFolder' -Value $dumpDir -PropertyType ExpandString -Force | Out-Null
New-ItemProperty -Path $werKey -Name 'DumpType' -Value 1 -PropertyType DWord -Force | Out-Null
New-ItemProperty -Path $werKey -Name 'DumpCount' -Value 5 -PropertyType DWord -Force | Out-Null
'system-launcher'
'execute={exe}'"#,
        exe = exe.replace('\'', "''"),
        name = WINDOWS_TASK_NAME,
        sys = SYSTEM_LAUNCHER_TASK,
    )
}

#[cfg(test)]
mod windows_script_tests {
    use super::*;

    #[test]
    fn install_defers_to_system_launcher_and_removes_stray_task() {
        let ps = install_script(r"C:\Program Files\Tetherly\tetherly.exe");
        let sys_branch = ps.split("} else {").next().unwrap();
        assert!(sys_branch.contains("Get-ScheduledTask -TaskName 'TetherlySystemLauncher'"));
        assert!(sys_branch.contains("Unregister-ScheduledTask -TaskName 'TetherlyDaemon'"));
        assert!(!sys_branch.contains("Register-ScheduledTask -TaskName"));
        assert!(ps.contains("Register-ScheduledTask -TaskName 'TetherlyDaemon'"));
        assert!(ps.contains("-AllowStartIfOnBatteries -DontStopIfGoingOnBatteries"));
    }

    #[test]
    fn install_script_escapes_single_quotes() {
        let ps = install_script(r"C:\Users\o'brien\tetherly.exe");
        assert!(ps.contains("o''brien"));
    }

    #[test]
    fn elevated_install_registers_battery_safe_system_launcher_and_firewall() {
        let ps = install_elevated_script(r"C:\Program Files\Tetherly\tetherly.exe");
        assert!(ps.contains("Register-ScheduledTask -TaskName 'TetherlySystemLauncher'"));
        assert!(ps.contains("NT AUTHORITY\\SYSTEM"));
        assert!(ps.contains("-AllowStartIfOnBatteries -DontStopIfGoingOnBatteries"));
        assert!(ps.contains("Tetherly P2P TCP"));
        assert!(ps.contains("45717-45720"));
        assert!(ps.contains("Tetherly mDNS UDP"));
        assert!(ps.contains(r"LocalDumps\tetherly.exe"));
        assert!(ps.contains("DumpType"));
        assert!(ps.contains("DumpCount"));
        assert!(ps.contains("Join-Path $sysRoot 'updates'"));
        assert!(ps.contains("ReparsePoint"));
        assert!(ps.contains("0x50000000"));
        assert!(ps.contains("S-1-5-18"));
        assert!(ps.contains("S-1-5-32-544"));
        assert!(!ps.contains("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"));
        assert!(ps.contains("Refusing untrusted owner"));
        assert!(!ps.contains(".SetOwner("));
    }

    #[test]
    fn non_elevated_install_script_queries_system_launcher_execute_path() {
        let ps = install_script(r"C:\Program Files\Tetherly\tetherly.exe");
        let sys_branch = ps.split("} else {").next().unwrap();
        assert!(sys_branch.contains("Select-Object -First 1 -ExpandProperty Execute"));
        assert!(sys_branch.contains("execute="));
    }
}

// ---- macOS ----

#[cfg(target_os = "macos")]
mod macos {
    use super::*;

    const LAUNCH_AGENTS: &str = "Library/LaunchAgents";

    fn plist_path() -> Result<PathBuf> {
        let home = std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
        Ok(PathBuf::from(home)
            .join(LAUNCH_AGENTS)
            .join(format!("{SERVICE_LABEL}.plist")))
    }

    /// Render the managed plist body. Pure function so tests can pin the
    /// exact keys without touching the filesystem.
    fn render_plist(exe: &Path, log_path: &Path) -> String {
        let exe = exe.display();
        let log_path = log_path.display();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<!-- Installed by `tetherly service install`. Remove with `tetherly service uninstall`. -->
<dict>
    <key>Label</key>
    <string>{SERVICE_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>run</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>StandardOutPath</key>
    <string>{log_path}</string>
    <key>StandardErrorPath</key>
    <string>{log_path}</string>
</dict>
</plist>
"#
        )
    }

    /// True if `path` is a hand-made plist that runs a Tetherly daemon
    /// (`.../Tetherly[ ...] run`), i.e. a legacy entry to migrate. Managed
    /// entries (`dev.tetherly.tetherly.plist`) are never legacy.
    fn is_legacy_tetherly_plist(body: &str) -> bool {
        let managed = format!("<string>{SERVICE_LABEL}</string>");
        !body.contains(&managed) && body.contains("Tetherly") && body.contains(">run<")
    }

    fn launchctl(args: &[&str]) -> Result<String> {
        let out = std::process::Command::new("launchctl")
            .args(args)
            .output()
            .map_err(|e| anyhow::anyhow!("launchctl spawn failed: {e}"))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if !out.status.success() {
            anyhow::bail!("launchctl {:?} failed: {}", args, text.trim());
        }
        Ok(text)
    }

    fn gui_domain() -> Result<String> {
        let uid = unsafe { libc::getuid() };
        Ok(format!("gui/{uid}"))
    }

    pub fn install(json: bool) -> Result<()> {
        let exe = daemon_exe()?;
        let data_dir = crate::store::default_data_dir();
        std::fs::create_dir_all(&data_dir)?;
        let log_path = data_dir.join("launchd.log");
        let body = render_plist(&exe, &log_path);

        let path = plist_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Idempotent: identical content → only make sure the job is loaded.
        if path.is_file() {
            let existing = std::fs::read_to_string(&path)?;
            if existing == body {
                // Loaded-state repair: a plist that exists but is not
                // bootstrapped would never fire; bootstrap reports an error
                // when already loaded, which we treat as success.
                match launchctl(&["bootstrap", &gui_domain()?, &path.to_string_lossy()]) {
                    Ok(_) => {}
                    Err(e) if e.to_string().contains("already bootstrapped") => {}
                    // launchctl's "already loaded" shape (observed 2026-11-25:
                    // `Bootstrap failed: 5: Input/output error` on a live job).
                    Err(e) if e.to_string().contains("Input/output error") => {}
                    Err(e) => return Err(e),
                }
                report_status_line(json, "already-installed", &exe)?;
                return Ok(());
            }
        }

        // Migrate legacy hand-made daemon plists (e.g. `cn.mango.tetherly`
        // from the 2026-11-25 manual fix) so two KeepAlive agents do not
        // fight over the same `run` binary after the next login.
        let agents_dir =
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(LAUNCH_AGENTS);
        if let Ok(entries) = std::fs::read_dir(&agents_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p == path || !p.extension().is_some_and(|e| e == "plist") {
                    continue;
                }
                if let Ok(other) = std::fs::read_to_string(&p) {
                    if is_legacy_tetherly_plist(&other) {
                        let name = p
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        // Bootout by label when the file's Label matches its name.
                        let legacy_label = name.trim_end_matches(".plist");
                        let _ =
                            launchctl(&["bootout", &format!("{}/{}", gui_domain()?, legacy_label)]);
                        std::fs::remove_file(&p).map_err(|e| {
                            anyhow::anyhow!("cannot remove legacy plist {}: {e}", p.display())
                        })?;
                        if !json {
                            println!("migrated legacy autostart entry: {name}");
                        }
                    }
                }
            }
        }

        // Write + reload. launchd caches ProgramArguments: overwriting the
        // plist and ignoring "already loaded" leaves the OLD executable
        // running forever (production 2026-11-25: debug daemon survived the
        // CI deployment). Bootout the cached job before loading the new one.
        // The tmp+rename keeps a crash mid-write from leaving a truncated plist.
        let tmp = path.with_extension("plist.tmp");
        std::fs::write(&tmp, &body)?;
        std::fs::rename(&tmp, &path)?;
        let domain = gui_domain()?;
        let _ = launchctl(&["bootout", &format!("{domain}/{SERVICE_LABEL}")]);
        launchctl(&["bootstrap", &domain, &path.to_string_lossy()])?;
        report_status_line(json, "installed", &exe)
    }

    pub fn uninstall(json: bool) -> Result<()> {
        let path = plist_path()?;
        if !path.is_file() {
            if !json {
                println!("not installed ({})", path.display());
            }
            return Ok(());
        }
        // Not currently loaded is fine — the goal is that it stops firing.
        let _ = launchctl(&["bootout", &format!("{}/{}", gui_domain()?, SERVICE_LABEL)]);
        std::fs::remove_file(&path)?;
        report_status_line(json, "uninstalled", &daemon_exe()?)
    }

    pub fn status(json: bool) -> Result<()> {
        let path = plist_path()?;
        let installed = path.is_file();
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "platform": "macos",
                    "label": SERVICE_LABEL,
                    "installed": installed,
                    "plist": path.display().to_string(),
                    "exe": daemon_exe()?.display().to_string(),
                })
            );
            return Ok(());
        }
        if installed {
            let body = std::fs::read_to_string(&path).unwrap_or_default();
            let exe = body
                .lines()
                .skip_while(|l| !l.contains("ProgramArguments"))
                .skip(2)
                .find_map(|l| l.trim().strip_prefix("<string>"))
                .map(|s| s.trim_end_matches("</string>").to_string())
                .unwrap_or_default();
            println!("installed: {}", path.display());
            println!("runs: {exe} run");
        } else {
            println!("not installed ({})", path.display());
        }
        Ok(())
    }

    fn report_status_line(json: bool, what: &str, exe: &Path) -> Result<()> {
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "platform": "macos",
                    "result": what,
                    "plist": plist_path()?.display().to_string(),
                    "exe": exe.display().to_string(),
                })
            );
        } else {
            let path = plist_path()?;
            println!("{what}: {}", path.display());
            println!("runs: {} run (RunAtLoad + KeepAlive)", exe.display());
        }
        Ok(())
    }

    // ---- tests ----
    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn plist_has_keepalive_and_run_args() {
            let body = render_plist(
                Path::new("/Applications/Tetherly.app/Contents/MacOS/Tetherly"),
                Path::new("/tmp/launchd.log"),
            );
            assert!(body
                .contains("<string>/Applications/Tetherly.app/Contents/MacOS/Tetherly</string>"));
            assert!(body.contains("<string>run</string>"));
            assert!(body.contains("<key>KeepAlive</key>"));
            assert!(body.contains("<key>RunAtLoad</key>"));
            // Crash-only respawn: a clean exit (API shutdown during deploy,
            // or a duplicate losing the instance lock) must stay down.
            assert!(body.contains("<key>SuccessfulExit</key>\n        <false/>"));
            // Background jobs get CPU/IO throttled by launchd — wrong for
            // an input-forwarding daemon.
            assert!(body.contains("<string>Interactive</string>"));
            assert!(!body.contains("<string>Background</string>"));
        }

        #[test]
        fn legacy_detection_matches_manual_entry() {
            // The 2026-11-25 hand-made entry shape.
            let manual = r#"<key>Label</key><string>cn.mango.tetherly</string>
<key>ProgramArguments</key><array><string>/Applications/Tetherly.app/Contents/MacOS/Tetherly</string><string>run</string></array>"#;
            assert!(is_legacy_tetherly_plist(manual));
            // Managed entries are never legacy.
            assert!(!is_legacy_tetherly_plist(&format!(
                "<string>{SERVICE_LABEL}</string><string>run</string>"
            )));
            // The shell's autostart plist runs no bare `run` argument.
            let shell = r#"<key>ProgramArguments</key><array><string>/Applications/Tetherly Client.app/Contents/MacOS/tetherly-shell</string></array>"#;
            assert!(!is_legacy_tetherly_plist(shell));
        }
    }
}

#[cfg(target_os = "macos")]
use macos::{install, status, uninstall};

// ---- Windows ----

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::os::windows::process::CommandExt; // `.creation_flags(CREATE_NO_WINDOW)`
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn powershell(script: &str) -> Result<String> {
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| anyhow::anyhow!("powershell spawn failed: {e}"))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if !out.status.success() {
            anyhow::bail!("powershell failed: {}", text.trim());
        }
        Ok(text)
    }

    /// Register the autostart task. When running elevated (Administrator / SYSTEM),
    /// registers the self-contained `TetherlySystemLauncher` (`NT AUTHORITY\SYSTEM`,
    /// `AtStartup` + `AtLogOn`, battery-safe) and scoped Windows Defender Firewall
    /// rules; when non-elevated, defers to `TetherlySystemLauncher` if present or
    /// installs the per-user `TetherlyDaemon` logon task.
    pub fn install(json: bool) -> Result<()> {
        let exe = daemon_exe()?;
        let exe_str = exe.display().to_string();
        let script = if crate::cred::is_process_elevated() {
            install_elevated_script(&exe_str)
        } else {
            install_script(&exe_str)
        };
        let out = powershell(&script)?;
        let result = if out.contains("system-launcher") {
            "system-launcher"
        } else {
            "installed"
        };
        let task_name = if result == "system-launcher" {
            SYSTEM_LAUNCHER_TASK
        } else {
            SERVICE_TASK_NAME
        };
        let registered_exe = out
            .lines()
            .find_map(|l| l.trim().strip_prefix("execute="))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let reported_exe = registered_exe.clone().unwrap_or_else(|| exe_str.clone());
        let exe_mismatch = registered_exe.as_ref().is_some_and(|reg| {
            !reg.trim_matches('"')
                .eq_ignore_ascii_case(exe_str.trim_matches('"'))
        });
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "platform": "windows",
                    "result": result,
                    "task": task_name,
                    "exe": reported_exe,
                    "daemon_exe": exe_str,
                    "exe_mismatch": exe_mismatch,
                })
            );
        } else if result == "system-launcher" {
            println!("autostart provided by scheduled task '{SYSTEM_LAUNCHER_TASK}' (SYSTEM); '{SERVICE_TASK_NAME}' not registered");
            println!("runs: {reported_exe} run");
            if exe_mismatch {
                println!("WARNING: '{SYSTEM_LAUNCHER_TASK}' Execute ({reported_exe}) differs from current daemon_exe ({exe_str}); re-run elevated `tetherly service install` to update it");
            }
        } else {
            println!("installed: scheduled task '{SERVICE_TASK_NAME}' (logon trigger, restart on failure)");
            println!("runs: {reported_exe} run");
        }
        Ok(())
    }

    pub fn uninstall(json: bool) -> Result<()> {
        let script = if crate::cred::is_process_elevated() {
            format!(
                "Unregister-ScheduledTask -TaskName '{SERVICE_TASK_NAME}' -Confirm:$false -ErrorAction SilentlyContinue; \
                 Unregister-ScheduledTask -TaskName '{SYSTEM_LAUNCHER_TASK}' -Confirm:$false -ErrorAction SilentlyContinue; \
                 Remove-NetFirewallRule -DisplayName 'Tetherly P2P TCP' -ErrorAction SilentlyContinue; \
                 Remove-NetFirewallRule -DisplayName 'Tetherly mDNS UDP' -ErrorAction SilentlyContinue"
            )
        } else {
            format!(
                "Unregister-ScheduledTask -TaskName '{SERVICE_TASK_NAME}' -Confirm:$false -ErrorAction SilentlyContinue"
            )
        };
        powershell(&script)?;
        if !json {
            println!("uninstalled: {SERVICE_TASK_NAME}");
        }
        Ok(())
    }

    pub fn status(json: bool) -> Result<()> {
        let info = powershell(&format!(
            "$s = Get-ScheduledTask -TaskName '{SYSTEM_LAUNCHER_TASK}' -ErrorAction SilentlyContinue; \
             $t = Get-ScheduledTask -TaskName '{SERVICE_TASK_NAME}' -ErrorAction SilentlyContinue; \
             if ($t) {{ $t.State }} elseif ($s) {{ 'SystemLauncher' }} else {{ 'NotFound' }}"
        ))?;
        let state = info.trim().to_string();
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "platform": "windows",
                    "task": SERVICE_TASK_NAME,
                    "state": state,
                })
            );
        } else if state == "NotFound" {
            println!("not installed ({SERVICE_TASK_NAME})");
        } else if state == "SystemLauncher" {
            println!("installed: {SYSTEM_LAUNCHER_TASK} (SYSTEM launcher chain)");
        } else {
            println!("installed: {SERVICE_TASK_NAME} (state: {state})");
        }
        Ok(())
    }
}

#[cfg(windows)]
use windows_impl::{install, status, uninstall};

// ---- other platforms: honest refusal, no silent fake ----

#[cfg(not(any(target_os = "macos", windows)))]
mod unsupported {
    use super::*;
    pub fn install(_json: bool) -> Result<()> {
        anyhow::bail!("`tetherly service install` is not implemented for this platform; use a user session manager (e.g. systemd user units)")
    }
    pub fn uninstall(_json: bool) -> Result<()> {
        anyhow::bail!("`tetherly service uninstall` is not implemented for this platform")
    }
    pub fn status(_json: bool) -> Result<()> {
        anyhow::bail!("`tetherly service status` is not implemented for this platform")
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
use unsupported::{install, status, uninstall};
