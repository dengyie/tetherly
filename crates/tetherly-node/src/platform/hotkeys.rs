// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Cross-platform global hotkey parsing, validation, and lock-free matching.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

pub const MOD_BIT_CTRL: u8 = 1 << 0;
pub const MOD_BIT_ALT: u8 = 1 << 1;
pub const MOD_BIT_SHIFT: u8 = 1 << 2;
pub const MOD_BIT_META: u8 = 1 << 3;

pub const HOTKEY_ID_TOGGLE_LOCK: u16 = 1;
pub const HOTKEY_ID_EMERGENCY_RECLAIM: u16 = 2;
pub const HOTKEY_ID_SWITCH_NEXT_PEER: u16 = 3;
pub const HOTKEY_ID_SYNC_CLIPBOARD: u16 = 4;
pub const HOTKEY_ID_PEER_JUMP_BASE: u16 = 100;

pub const MAX_GLOBAL_HOTKEYS: usize = 32;
pub const MAX_HOTKEY_SUSPEND_MS: u64 = 15_000;

/// Canonical parsed hotkey chord using Win32 virtual-key codes for the primary key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ParsedChord {
    pub mods: u8,
    pub vk: u16,
}

/// Active hotkey table entry passed to platform hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledHotkey {
    pub action_id: u16,
    pub action_name: String,
    pub chord_str: String,
    pub parsed: ParsedChord,
}

/// Recorded OS registration conflict (e.g., Win32 `RegisterHotKey` collision).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyRegConflict {
    pub action_id: u16,
    pub action: String,
    pub chord: String,
    pub reason: String,
}

static HOTKEY_SLOTS: [AtomicU64; MAX_GLOBAL_HOTKEYS] =
    [const { AtomicU64::new(0) }; MAX_GLOBAL_HOTKEYS];
static HOTKEYS_SUSPENDED_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static HOTKEY_RELEASE_ENABLED: AtomicBool = AtomicBool::new(true);
static HOTKEY_SLOT_SNAPSHOT: Mutex<Vec<CompiledHotkey>> = Mutex::new(Vec::new());
static HOTKEY_CONFLICTS: Mutex<Vec<HotkeyRegConflict>> = Mutex::new(Vec::new());

const SLOT_ACTIVE_BIT: u64 = 1u64 << 63;

#[inline]
pub const fn pack_hotkey_slot(action_id: u16, mods: u8, vk: u16) -> u64 {
    SLOT_ACTIVE_BIT | ((action_id as u64) << 24) | ((mods as u64) << 16) | (vk as u64)
}

#[inline]
pub const fn unpack_hotkey_slot(raw: u64) -> Option<(u16, u8, u16)> {
    if raw & SLOT_ACTIVE_BIT == 0 {
        return None;
    }
    let action_id = ((raw >> 24) & 0xFFFF) as u16;
    let mods = ((raw >> 16) & 0xFF) as u8;
    let vk = (raw & 0xFFFF) as u16;
    if action_id == 0 || vk == 0 {
        return None;
    }
    Some((action_id, mods, vk))
}

pub fn set_hotkey_release_enabled(enabled: bool) {
    HOTKEY_RELEASE_ENABLED.store(enabled, Ordering::Release);
}

pub fn is_hotkey_release_enabled() -> bool {
    HOTKEY_RELEASE_ENABLED.load(Ordering::Acquire)
}

fn hotkey_mono_ms() -> u64 {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    ORIGIN
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// Temporarily suspend all global hotkey firing (for UI key recording) for up
/// to [`MAX_HOTKEY_SUSPEND_MS`]. `0` resumes immediately. Returns the monotonic
/// expiry timestamp when suspended, or `None` when resumed.
pub fn set_hotkeys_suspended_for(duration_ms: u64) -> Option<u64> {
    if duration_ms == 0 {
        HOTKEYS_SUSPENDED_UNTIL_MS.store(0, Ordering::Release);
        return None;
    }
    let clamped = duration_ms.min(MAX_HOTKEY_SUSPEND_MS);
    let until = hotkey_mono_ms().saturating_add(clamped).max(1);
    HOTKEYS_SUSPENDED_UNTIL_MS.store(until, Ordering::Release);
    Some(until)
}

#[inline]
pub fn is_hotkeys_suspended() -> bool {
    let until = HOTKEYS_SUSPENDED_UNTIL_MS.load(Ordering::Acquire);
    if until == 0 {
        return false;
    }
    if hotkey_mono_ms() < until {
        true
    } else {
        let _ = HOTKEYS_SUSPENDED_UNTIL_MS.compare_exchange(
            until,
            0,
            Ordering::SeqCst,
            Ordering::Relaxed,
        );
        false
    }
}

/// Update the lock-free global hotkey table read by Windows/macOS hooks.
pub fn update_global_hotkeys(entries: &[CompiledHotkey]) {
    let count = entries.len().min(MAX_GLOBAL_HOTKEYS);
    for (idx, slot) in HOTKEY_SLOTS.iter().enumerate() {
        if idx < count {
            let e = &entries[idx];
            slot.store(
                pack_hotkey_slot(e.action_id, e.parsed.mods, e.parsed.vk),
                Ordering::Release,
            );
        } else {
            slot.store(0, Ordering::Release);
        }
    }
    if let Ok(mut snap) = HOTKEY_SLOT_SNAPSHOT.lock() {
        *snap = entries[..count].to_vec();
    }
}

/// Read the active compiled hotkeys snapshot (used off-hook on Windows pump reload).
pub fn active_compiled_hotkeys() -> Vec<CompiledHotkey> {
    HOTKEY_SLOT_SNAPSHOT
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default()
}

pub fn set_hotkey_registration_conflicts(conflicts: Vec<HotkeyRegConflict>) {
    if let Ok(mut guard) = HOTKEY_CONFLICTS.lock() {
        *guard = conflicts;
    }
}

pub fn hotkey_registration_conflicts() -> Vec<HotkeyRegConflict> {
    HOTKEY_CONFLICTS
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// O(1) bounded lock-free match called from low-level OS hook callbacks.
#[inline]
pub fn match_hotkey_lockfree(mods: u8, vk: u16) -> Option<u16> {
    if vk == 0 || is_hotkeys_suspended() {
        return None;
    }
    let release_ok = HOTKEY_RELEASE_ENABLED.load(Ordering::Acquire);
    for slot in &HOTKEY_SLOTS {
        let raw = slot.load(Ordering::Acquire);
        if raw == 0 {
            continue;
        }
        if let Some((action_id, slot_mods, slot_vk)) = unpack_hotkey_slot(raw) {
            if slot_vk == vk && slot_mods == mods {
                if action_id == HOTKEY_ID_EMERGENCY_RECLAIM && !release_ok {
                    continue;
                }
                return Some(action_id);
            }
        }
    }
    None
}

fn is_standalone_allowed_vk(vk: u16) -> bool {
    // Allow F1..F24 (0x70..=0x87), PrintScreen (0x2C), ScrollLock (0x91), Pause (0x13).
    (0x70..=0x87).contains(&vk) || matches!(vk, 0x13 | 0x2C | 0x91)
}

fn is_modifier_vk(vk: u16) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

/// Map a key token (case-insensitive) to a Win32 Virtual-Key code and canonical name.
pub fn parse_key_token(token: &str) -> Option<(u16, &'static str)> {
    let t = token.trim().to_ascii_lowercase();
    match t.as_str() {
        "a" => Some((0x41, "a")),
        "b" => Some((0x42, "b")),
        "c" => Some((0x43, "c")),
        "d" => Some((0x44, "d")),
        "e" => Some((0x45, "e")),
        "f" => Some((0x46, "f")),
        "g" => Some((0x47, "g")),
        "h" => Some((0x48, "h")),
        "i" => Some((0x49, "i")),
        "j" => Some((0x4A, "j")),
        "k" => Some((0x4B, "k")),
        "l" => Some((0x4C, "l")),
        "m" => Some((0x4D, "m")),
        "n" => Some((0x4E, "n")),
        "o" => Some((0x4F, "o")),
        "p" => Some((0x50, "p")),
        "q" => Some((0x51, "q")),
        "r" => Some((0x52, "r")),
        "s" => Some((0x53, "s")),
        "t" => Some((0x54, "t")),
        "u" => Some((0x55, "u")),
        "v" => Some((0x56, "v")),
        "w" => Some((0x57, "w")),
        "x" => Some((0x58, "x")),
        "y" => Some((0x59, "y")),
        "z" => Some((0x5A, "z")),
        "0" => Some((0x30, "0")),
        "1" => Some((0x31, "1")),
        "2" => Some((0x32, "2")),
        "3" => Some((0x33, "3")),
        "4" => Some((0x34, "4")),
        "5" => Some((0x35, "5")),
        "6" => Some((0x36, "6")),
        "7" => Some((0x37, "7")),
        "8" => Some((0x38, "8")),
        "9" => Some((0x39, "9")),
        "f1" => Some((0x70, "f1")),
        "f2" => Some((0x71, "f2")),
        "f3" => Some((0x72, "f3")),
        "f4" => Some((0x73, "f4")),
        "f5" => Some((0x74, "f5")),
        "f6" => Some((0x75, "f6")),
        "f7" => Some((0x76, "f7")),
        "f8" => Some((0x77, "f8")),
        "f9" => Some((0x78, "f9")),
        "f10" => Some((0x79, "f10")),
        "f11" => Some((0x7A, "f11")),
        "f12" => Some((0x7B, "f12")),
        "f13" => Some((0x7C, "f13")),
        "f14" => Some((0x7D, "f14")),
        "f15" => Some((0x7E, "f15")),
        "f16" => Some((0x7F, "f16")),
        "f17" => Some((0x80, "f17")),
        "f18" => Some((0x81, "f18")),
        "f19" => Some((0x82, "f19")),
        "f20" => Some((0x83, "f20")),
        "f21" => Some((0x84, "f21")),
        "f22" => Some((0x85, "f22")),
        "f23" => Some((0x86, "f23")),
        "f24" => Some((0x87, "f24")),
        "esc" | "escape" => Some((0x1B, "escape")),
        "tab" => Some((0x09, "tab")),
        "space" | "spacebar" => Some((0x20, "space")),
        "enter" | "return" => Some((0x0D, "enter")),
        "backspace" | "back" => Some((0x08, "backspace")),
        "del" | "delete" => Some((0x2E, "delete")),
        "ins" | "insert" => Some((0x2D, "insert")),
        "home" => Some((0x24, "home")),
        "end" => Some((0x23, "end")),
        "pageup" | "pgup" => Some((0x21, "pageup")),
        "pagedown" | "pgdn" => Some((0x22, "pagedown")),
        "up" | "arrowup" => Some((0x26, "up")),
        "down" | "arrowdown" => Some((0x28, "down")),
        "left" | "arrowleft" => Some((0x25, "left")),
        "right" | "arrowright" => Some((0x27, "right")),
        "scrolllock" | "scroll" => Some((0x91, "scrolllock")),
        "pause" | "break" => Some((0x13, "pause")),
        "printscreen" | "prtsc" | "snapshot" => Some((0x2C, "printscreen")),
        "-" | "minus" => Some((0xBD, "minus")),
        "=" | "equal" | "plus" => Some((0xBB, "equal")),
        "[" | "bracketleft" => Some((0xDB, "bracketleft")),
        "]" | "bracketright" => Some((0xDD, "bracketright")),
        "\\" | "backslash" => Some((0xDC, "backslash")),
        ";" | "semicolon" => Some((0xBA, "semicolon")),
        "'" | "quote" => Some((0xDE, "quote")),
        "," | "comma" => Some((0xBC, "comma")),
        "." | "period" => Some((0xBE, "period")),
        "/" | "slash" => Some((0xBF, "slash")),
        "`" | "backquote" => Some((0xC0, "backquote")),
        _ => None,
    }
}

pub fn vk_to_canonical_token(vk: u16) -> Option<&'static str> {
    match vk {
        0x41 => Some("a"),
        0x42 => Some("b"),
        0x43 => Some("c"),
        0x44 => Some("d"),
        0x45 => Some("e"),
        0x46 => Some("f"),
        0x47 => Some("g"),
        0x48 => Some("h"),
        0x49 => Some("i"),
        0x4A => Some("j"),
        0x4B => Some("k"),
        0x4C => Some("l"),
        0x4D => Some("m"),
        0x4E => Some("n"),
        0x4F => Some("o"),
        0x50 => Some("p"),
        0x51 => Some("q"),
        0x52 => Some("r"),
        0x53 => Some("s"),
        0x54 => Some("t"),
        0x55 => Some("u"),
        0x56 => Some("v"),
        0x57 => Some("w"),
        0x58 => Some("x"),
        0x59 => Some("y"),
        0x5A => Some("z"),
        0x30 => Some("0"),
        0x31 => Some("1"),
        0x32 => Some("2"),
        0x33 => Some("3"),
        0x34 => Some("4"),
        0x35 => Some("5"),
        0x36 => Some("6"),
        0x37 => Some("7"),
        0x38 => Some("8"),
        0x39 => Some("9"),
        0x70 => Some("f1"),
        0x71 => Some("f2"),
        0x72 => Some("f3"),
        0x73 => Some("f4"),
        0x74 => Some("f5"),
        0x75 => Some("f6"),
        0x76 => Some("f7"),
        0x77 => Some("f8"),
        0x78 => Some("f9"),
        0x79 => Some("f10"),
        0x7A => Some("f11"),
        0x7B => Some("f12"),
        0x7C => Some("f13"),
        0x7D => Some("f14"),
        0x7E => Some("f15"),
        0x7F => Some("f16"),
        0x80 => Some("f17"),
        0x81 => Some("f18"),
        0x82 => Some("f19"),
        0x83 => Some("f20"),
        0x84 => Some("f21"),
        0x85 => Some("f22"),
        0x86 => Some("f23"),
        0x87 => Some("f24"),
        0x1B => Some("escape"),
        0x09 => Some("tab"),
        0x20 => Some("space"),
        0x0D => Some("enter"),
        0x08 => Some("backspace"),
        0x2E => Some("delete"),
        0x2D => Some("insert"),
        0x24 => Some("home"),
        0x23 => Some("end"),
        0x21 => Some("pageup"),
        0x22 => Some("pagedown"),
        0x26 => Some("up"),
        0x28 => Some("down"),
        0x25 => Some("left"),
        0x27 => Some("right"),
        0x91 => Some("scrolllock"),
        0x13 => Some("pause"),
        0x2C => Some("printscreen"),
        0xBD => Some("minus"),
        0xBB => Some("equal"),
        0xDB => Some("bracketleft"),
        0xDD => Some("bracketright"),
        0xDC => Some("backslash"),
        0xBA => Some("semicolon"),
        0xDE => Some("quote"),
        0xBC => Some("comma"),
        0xBE => Some("period"),
        0xBF => Some("slash"),
        0xC0 => Some("backquote"),
        _ => None,
    }
}

/// Format a [`ParsedChord`] into its canonical lowercase storage string (e.g. `ctrl+alt+l`).
pub fn format_hotkey_chord(chord: ParsedChord) -> String {
    let mut parts: Vec<&'static str> = Vec::with_capacity(5);
    if chord.mods & MOD_BIT_CTRL != 0 {
        parts.push("ctrl");
    }
    if chord.mods & MOD_BIT_ALT != 0 {
        parts.push("alt");
    }
    if chord.mods & MOD_BIT_SHIFT != 0 {
        parts.push("shift");
    }
    if chord.mods & MOD_BIT_META != 0 {
        parts.push("meta");
    }
    if let Some(tok) = vk_to_canonical_token(chord.vk) {
        parts.push(tok);
    }
    parts.join("+")
}

/// Parse and validate a user-supplied chord string (e.g. `"Ctrl+Option+L"` -> `ParsedChord`).
pub fn parse_hotkey_chord(raw: &str) -> Result<ParsedChord, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("hotkey chord cannot be empty".to_string());
    }
    let mut mods = 0u8;
    let mut key_vk: Option<u16> = None;

    for part in trimmed.split('+') {
        let tok = part.trim().to_ascii_lowercase();
        if tok.is_empty() {
            return Err(format!("invalid hotkey chord '{trimmed}': empty token"));
        }
        match tok.as_str() {
            "ctrl" | "control" => mods |= MOD_BIT_CTRL,
            "alt" | "option" | "opt" => mods |= MOD_BIT_ALT,
            "shift" => mods |= MOD_BIT_SHIFT,
            "meta" | "win" | "super" | "cmd" | "command" => mods |= MOD_BIT_META,
            _ => {
                if key_vk.is_some() {
                    return Err(format!(
                        "invalid hotkey chord '{trimmed}': multiple non-modifier keys"
                    ));
                }
                let (vk, _) = parse_key_token(&tok)
                    .ok_or_else(|| format!("unsupported hotkey key '{tok}' in '{trimmed}'"))?;
                key_vk = Some(vk);
            }
        }
    }

    let vk = key_vk.ok_or_else(|| format!("hotkey '{trimmed}' requires a primary key"))?;
    if is_modifier_vk(vk) {
        return Err("modifier-only hotkeys are not allowed".to_string());
    }
    if (mods & (MOD_BIT_CTRL | MOD_BIT_ALT | MOD_BIT_META)) == 0 && !is_standalone_allowed_vk(vk) {
        return Err(format!(
            "hotkey '{trimmed}' must include Ctrl, Alt/Option, or Super/Cmd"
        ));
    }
    // Reject OS-reserved system security/lock chords: Ctrl+Alt+Delete and Win/Cmd+L.
    if (mods == (MOD_BIT_CTRL | MOD_BIT_ALT) && vk == 0x2E) || (mods == MOD_BIT_META && vk == 0x4C)
    {
        return Err(format!(
            "hotkey '{trimmed}' is reserved by the operating system"
        ));
    }
    Ok(ParsedChord { mods, vk })
}

#[cfg(test)]
pub(crate) static HOTKEY_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_format_chords_normalizes_platform_aliases() {
        let c = parse_hotkey_chord("Control + Option + L").unwrap();
        assert_eq!(c.mods, MOD_BIT_CTRL | MOD_BIT_ALT);
        assert_eq!(c.vk, 0x4C);
        assert_eq!(format_hotkey_chord(c), "ctrl+alt+l");

        let esc = parse_hotkey_chord("ctrl+alt+esc").unwrap();
        assert_eq!(format_hotkey_chord(esc), "ctrl+alt+escape");

        let scroll = parse_hotkey_chord("ScrollLock").unwrap();
        assert_eq!(format_hotkey_chord(scroll), "scrolllock");
    }

    #[test]
    fn reject_unsafe_or_reserved_hotkeys() {
        assert!(parse_hotkey_chord("").is_err());
        assert!(parse_hotkey_chord("ctrl").is_err());
        assert!(parse_hotkey_chord("l").is_err());
        assert!(parse_hotkey_chord("shift+a").is_err());
        assert!(parse_hotkey_chord("ctrl+alt+delete").is_err());
        assert!(parse_hotkey_chord("win+l").is_err());
    }

    #[test]
    fn lockfree_table_matches_and_respects_suspend_and_release_toggle() {
        let _guard = HOTKEY_TEST_LOCK.lock().unwrap();
        let c_lock = parse_hotkey_chord("ctrl+alt+l").unwrap();
        let c_rel = parse_hotkey_chord("ctrl+alt+escape").unwrap();
        update_global_hotkeys(&[
            CompiledHotkey {
                action_id: HOTKEY_ID_TOGGLE_LOCK,
                action_name: "toggle_lock".into(),
                chord_str: format_hotkey_chord(c_lock),
                parsed: c_lock,
            },
            CompiledHotkey {
                action_id: HOTKEY_ID_EMERGENCY_RECLAIM,
                action_name: "emergency_reclaim".into(),
                chord_str: format_hotkey_chord(c_rel),
                parsed: c_rel,
            },
        ]);
        set_hotkey_release_enabled(true);
        set_hotkeys_suspended_for(0);

        assert_eq!(
            match_hotkey_lockfree(MOD_BIT_CTRL | MOD_BIT_ALT, 0x4C),
            Some(HOTKEY_ID_TOGGLE_LOCK)
        );
        assert_eq!(
            match_hotkey_lockfree(MOD_BIT_CTRL | MOD_BIT_ALT, 0x1B),
            Some(HOTKEY_ID_EMERGENCY_RECLAIM)
        );

        set_hotkey_release_enabled(false);
        assert_eq!(
            match_hotkey_lockfree(MOD_BIT_CTRL | MOD_BIT_ALT, 0x1B),
            None
        );
        assert_eq!(
            match_hotkey_lockfree(MOD_BIT_CTRL | MOD_BIT_ALT, 0x4C),
            Some(HOTKEY_ID_TOGGLE_LOCK)
        );

        set_hotkeys_suspended_for(5_000);
        assert_eq!(
            match_hotkey_lockfree(MOD_BIT_CTRL | MOD_BIT_ALT, 0x4C),
            None
        );

        set_hotkeys_suspended_for(0);
        set_hotkey_release_enabled(true);
        update_global_hotkeys(&[]);
    }
}
