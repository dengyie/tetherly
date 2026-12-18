// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Local screen cursor/keyboard lock, customizable global hotkeys, and direct peer jumping.

use super::*;
use crate::store::{
    save_hotkeys_config, save_input_policy, HotkeysConfig, InputLockMode, PeerHotkeyBinding,
};
use std::sync::atomic::Ordering;
use tetherly_api::{
    HotkeyConflictDto, HotkeysConfigDto, HotkeysConfigPatch, HotkeysSuspendReport, InputJumpReport,
    InputLockStatus, PeerHotkeyBindingDto,
};

/// Lightweight snapshot of local screen lock state projected onto `/api/v1/input`
/// and SSE `snapshot` / `input.changed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputLockSnapshot {
    pub locked: bool,
    pub manual_locked: bool,
    pub fullscreen_locked: bool,
    pub lock_mode: InputLockMode,
    pub lock_reason: Option<&'static str>,
    pub expires_at_ms: Option<u64>,
    pub remaining_secs: Option<u64>,
}

impl Node {
    /// Resolve `input_manual_lock_state`, atomically clearing an expired timed
    /// manual lock and emitting `input_seat_changed` + trace + toast once on the
    /// winning CAS caller.
    fn resolve_manual_lock_state(&self, now: u64) -> u64 {
        let state = self.shared.input_manual_lock_state.load(Ordering::Acquire);
        if state != 0 && state != u64::MAX && now >= state {
            if self
                .shared
                .input_manual_lock_state
                .compare_exchange(state, 0, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
            {
                let channel_open = self.input_channel_open_sync();
                let seat = self.input_seat_str().to_string();
                let peer = self
                    .shared
                    .input_peer
                    .lock()
                    .expect("input_peer")
                    .as_ref()
                    .map(|p| p.to_string());
                self.emit(UiEvent::input_seat_changed(seat, channel_open, peer));
                self.trace_input("lock_expired", "timed manual lock expired");
                if self.notify_config().banners_enabled {
                    crate::platform::show_system_toast("Tetherly", "定时锁定已到期，已恢复跨屏");
                }
                return 0;
            }
            return self.shared.input_manual_lock_state.load(Ordering::Acquire);
        }
        state
    }

    /// Best-effort `InputTunnelReleaseFrame` over the control plane to tell a
    /// controlling peer that this Target now blocks inbound input.
    pub(super) fn notify_controller_inbound_blocked(&self, peer_id: &DeviceId) {
        let now_ms = self.shared.clock.unix_ms();
        let session_id = {
            let guard = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            guard
                .as_ref()
                .filter(|s| {
                    s.role == tetherly_core::InputTunnelRole::Target
                        && s.peer_id == peer_id.as_str()
                })
                .map(|s| s.session_id.clone())
        };
        let Some(session_id) = session_id else {
            return;
        };
        let rel_frame = tetherly_core::InputTunnelReleaseFrame {
            session_id,
            exit_edge: None,
            return_x: None,
            return_y: None,
            reason: "target locked to local screen".to_string(),
            timestamp_ms: now_ms,
        };
        if let Ok(inner) = rel_frame.to_frame() {
            let rt = tokio::runtime::Handle::try_current()
                .ok()
                .or_else(|| self.shared.rt_handle.lock().expect("rt_handle").clone());
            if let Some(handle) = rt {
                let node = self.clone_handle();
                let peer = peer_id.clone();
                handle.spawn(async move {
                    let _ = node.send_to(&peer, inner).await;
                });
            }
        }
    }

    pub(super) fn notify_and_release_target_inbound_blocked(&self) {
        let target_peer = {
            let guard = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            guard
                .as_ref()
                .filter(|s| s.role == tetherly_core::InputTunnelRole::Target)
                .and_then(|s| DeviceId::parse(&s.peer_id).ok())
        };
        if let Some(peer_id) = target_peer {
            self.notify_controller_inbound_blocked(&peer_id);
            self.release_input_tunnel_local("inbound blocked");
        }
    }

    /// Read the active local input lock snapshot, clearing any expired timed manual lock.
    pub fn input_lock_snapshot(&self) -> InputLockSnapshot {
        let now = self.shared.clock.unix_ms();
        let state = self.resolve_manual_lock_state(now);
        let manual = state != 0;
        let expires = if state != 0 && state != u64::MAX {
            state
        } else {
            0
        };
        let fullscreen = self.shared.input_fullscreen_locked.load(Ordering::Acquire);
        let locked = manual || fullscreen;
        let lock_mode = if self.shared.input_lock_mode_both.load(Ordering::Acquire) {
            InputLockMode::Both
        } else {
            InputLockMode::OutboundOnly
        };
        let lock_reason = if manual {
            Some("manual")
        } else if fullscreen {
            Some("fullscreen")
        } else {
            None
        };
        let expires_at_ms = (manual && expires > 0).then_some(expires);
        let remaining_secs = expires_at_ms.map(|e| e.saturating_sub(now).div_ceil(1000));
        InputLockSnapshot {
            locked,
            manual_locked: manual,
            fullscreen_locked: fullscreen,
            lock_mode,
            lock_reason,
            expires_at_ms,
            remaining_secs,
        }
    }

    /// API-friendly status report for `GET /api/v1/input/lock`.
    pub fn input_lock_status(&self) -> InputLockStatus {
        let snap = self.input_lock_snapshot();
        InputLockStatus {
            locked: snap.locked,
            manual_locked: snap.manual_locked,
            fullscreen_locked: snap.fullscreen_locked,
            lock_mode: snap.lock_mode.as_str().to_string(),
            lock_reason: snap.lock_reason.map(str::to_string),
            expires_at_ms: snap.expires_at_ms,
            remaining_secs: snap.remaining_secs,
            timestamp_ms: self.shared.clock.unix_ms(),
        }
    }

    /// True whenever outgoing cursor crossing (Local -> Remote) is blocked by
    /// explicit local lock, fullscreen auto-lock, or disabled input/topology policy.
    #[inline]
    pub fn is_input_outbound_blocked(&self) -> bool {
        if !self.shared.input_policy_enabled.load(Ordering::Acquire)
            || !self.shared.topology_policy_enabled.load(Ordering::Acquire)
        {
            return true;
        }
        self.input_lock_snapshot().locked
    }

    /// True whenever incoming remote input/control is blocked by policy or `both`-mode lock.
    #[inline]
    pub fn is_input_inbound_blocked(&self) -> bool {
        if !self.shared.input_policy_enabled.load(Ordering::Acquire)
            || !self.shared.input_allow_inbound.load(Ordering::Acquire)
        {
            return true;
        }
        if self.shared.input_lock_mode_both.load(Ordering::Acquire) {
            return self.input_lock_snapshot().locked;
        }
        false
    }

    /// Explicitly lock, unlock, or update lock mode/timer for this local screen.
    pub fn set_input_lock(
        &self,
        locked: bool,
        mode: Option<InputLockMode>,
        duration_secs: Option<u64>,
        show_toast: bool,
    ) -> Result<InputLockStatus, CoreError> {
        let now = self.shared.clock.unix_ms();
        let was_inbound_blocked = self.is_input_inbound_blocked();

        if let Some(new_mode) = mode {
            let mut policy = self.input_policy();
            if policy.lock_mode != new_mode {
                policy.lock_mode = new_mode;
                save_input_policy(&self.shared.cfg.data_dir, &policy).map_err(|e| {
                    CoreError::File(format!("failed to save input_policy.json: {e}"))
                })?;
                *self.shared.input_policy.lock().expect("input_policy") = policy;
                self.shared
                    .input_lock_mode_both
                    .store(new_mode == InputLockMode::Both, Ordering::Release);
                self.shared
                    .input_policy_version
                    .fetch_add(1, Ordering::Release);
            }
        }

        let next_state = if locked {
            match duration_secs.filter(|&d| d > 0) {
                Some(secs) => now
                    .saturating_add(secs.min(86_400).saturating_mul(1000))
                    .clamp(1, u64::MAX - 1),
                None => u64::MAX,
            }
        } else {
            0
        };

        self.shared
            .input_manual_lock_state
            .store(next_state, Ordering::Release);
        if !locked {
            // Also clear an active fullscreen latch if the operator explicitly unlocked,
            // preventing confusing re-locks on the same transition.
            self.shared
                .input_fullscreen_locked
                .store(false, Ordering::Release);
        }

        if locked && self.input_engine_seat() == CursorSeat::Remote {
            let _ = self.rescue_seat_to_local(false);
        } else if !was_inbound_blocked
            && self.is_input_inbound_blocked()
            && self.active_tunnel_role() == Some(tetherly_core::InputTunnelRole::Target)
        {
            self.notify_and_release_target_inbound_blocked();
        } else {
            let channel_open = self.input_channel_open_sync();
            let seat = self.input_seat_str().to_string();
            let peer = self
                .shared
                .input_peer
                .lock()
                .expect("input_peer")
                .as_ref()
                .map(|p| p.to_string());
            self.emit(UiEvent::input_seat_changed(seat, channel_open, peer));
        }

        self.trace_input(
            if locked { "lock_on" } else { "lock_off" },
            format!(
                "manual={locked} mode={} duration_secs={duration_secs:?}",
                self.input_policy().lock_mode.as_str()
            ),
        );

        if show_toast && self.notify_config().banners_enabled {
            let body = if locked {
                if let Some(secs) = duration_secs.filter(|&d| d > 0) {
                    format!("已锁定键鼠在本机（{} 分钟后自动解锁）", secs.div_ceil(60))
                } else {
                    "已锁定键鼠在本机".to_string()
                }
            } else {
                "已解除键鼠锁定，恢复跨屏".to_string()
            };
            crate::platform::show_system_toast("Tetherly", &body);
        }

        Ok(self.input_lock_status())
    }

    pub fn toggle_input_lock(&self, show_toast: bool) -> Result<InputLockStatus, CoreError> {
        let cur = self.input_lock_snapshot();
        self.set_input_lock(!cur.locked, None, None, show_toast)
    }

    /// Periodic watcher check (500ms): expire timed locks and evaluate fullscreen auto-lock.
    pub fn check_lock_expiry_and_fullscreen(&self) {
        let now = self.shared.clock.unix_ms();

        // 1. Timed manual lock expiration.
        let manual_state = self.resolve_manual_lock_state(now);

        // 2. Fullscreen foreground window auto-lock.
        let was_inbound_blocked = self.is_input_inbound_blocked();
        let auto_fs = self
            .shared
            .input_policy
            .lock()
            .expect("input_policy")
            .auto_lock_fullscreen;
        let next_fs = if auto_fs {
            crate::platform::is_foreground_fullscreen()
        } else {
            false
        };
        let prev_fs = self
            .shared
            .input_fullscreen_locked
            .swap(next_fs, Ordering::SeqCst);
        if prev_fs != next_fs {
            if next_fs && self.input_engine_seat() == CursorSeat::Remote {
                let _ = self.rescue_seat_to_local(false);
            } else if !was_inbound_blocked
                && self.is_input_inbound_blocked()
                && self.active_tunnel_role() == Some(tetherly_core::InputTunnelRole::Target)
            {
                self.notify_and_release_target_inbound_blocked();
            } else {
                let channel_open = self.input_channel_open_sync();
                let seat = self.input_seat_str().to_string();
                let peer = self
                    .shared
                    .input_peer
                    .lock()
                    .expect("input_peer")
                    .as_ref()
                    .map(|p| p.to_string());
                self.emit(UiEvent::input_seat_changed(seat, channel_open, peer));
            }
            self.trace_input(
                "fullscreen_lock",
                if next_fs {
                    "foreground fullscreen active"
                } else {
                    "foreground fullscreen exited"
                },
            );
            if self.notify_config().banners_enabled && manual_state == 0 {
                let last_toast = self.shared.last_fullscreen_toast_ms.load(Ordering::Acquire);
                if now.saturating_sub(last_toast) >= 5_000 {
                    self.shared
                        .last_fullscreen_toast_ms
                        .store(now, Ordering::Release);
                    let msg = if next_fs {
                        "检测到全屏应用，已自动锁定键鼠在本机"
                    } else {
                        "已退出全屏，恢复跨屏"
                    };
                    crate::platform::show_system_toast("Tetherly", msg);
                }
            }
        }
    }

    pub fn has_configured_hotkeys(&self) -> bool {
        let cfg = self.shared.hotkeys_config.lock().expect("hotkeys_config");
        cfg.toggle_lock.is_some()
            || cfg.emergency_reclaim.is_some()
            || cfg.switch_next_peer.is_some()
            || cfg.sync_clipboard.is_some()
            || !cfg.peer_jumps.is_empty()
    }

    pub fn hotkeys_config(&self) -> HotkeysConfig {
        self.shared
            .hotkeys_config
            .lock()
            .expect("hotkeys_config")
            .clone()
    }

    /// Push this node's configured hotkey table to the platform lock-free table
    /// and trigger hook-thread reload (`RegisterHotKey` on Windows).
    pub fn sync_hotkeys_to_platform(&self) {
        use crate::platform::hotkeys::*;

        let release_enabled = self
            .shared
            .input_policy
            .lock()
            .expect("input_policy")
            .hotkey_release_enabled;
        set_hotkey_release_enabled(release_enabled);

        let cfg = self.hotkeys_config();
        let mut compiled: Vec<CompiledHotkey> = Vec::new();
        let mut push_opt = |id: u16, name: &str, opt: &Option<String>| {
            if let Some(raw) = opt {
                if let Ok(parsed) = parse_hotkey_chord(raw) {
                    compiled.push(CompiledHotkey {
                        action_id: id,
                        action_name: name.to_string(),
                        chord_str: format_hotkey_chord(parsed),
                        parsed,
                    });
                }
            }
        };

        push_opt(HOTKEY_ID_TOGGLE_LOCK, "toggle_lock", &cfg.toggle_lock);
        push_opt(
            HOTKEY_ID_EMERGENCY_RECLAIM,
            "emergency_reclaim",
            &cfg.emergency_reclaim,
        );
        push_opt(
            HOTKEY_ID_SWITCH_NEXT_PEER,
            "switch_next_peer",
            &cfg.switch_next_peer,
        );
        push_opt(
            HOTKEY_ID_SYNC_CLIPBOARD,
            "sync_clipboard",
            &cfg.sync_clipboard,
        );

        let mut peer_slots: Vec<String> = Vec::new();
        for binding in &cfg.peer_jumps {
            if compiled.len() >= MAX_GLOBAL_HOTKEYS {
                break;
            }
            if let Ok(parsed) = parse_hotkey_chord(&binding.chord) {
                let slot_idx = peer_slots.len();
                peer_slots.push(binding.peer_id.clone());
                compiled.push(CompiledHotkey {
                    action_id: HOTKEY_ID_PEER_JUMP_BASE + slot_idx as u16,
                    action_name: format!("peer_jump:{}", binding.peer_id),
                    chord_str: format_hotkey_chord(parsed),
                    parsed,
                });
            }
        }
        *self
            .shared
            .hotkey_peer_slots
            .lock()
            .expect("hotkey_peer_slots") = peer_slots;
        update_global_hotkeys(&compiled);

        if let Ok(guard) = self.shared.input_hook_control.lock() {
            if let Some(ref ctrl) = *guard {
                ctrl.reload_hotkeys();
            }
        }
    }

    pub fn hotkeys_config_dto(&self) -> HotkeysConfigDto {
        let cfg = self.hotkeys_config();
        let conflicts = crate::platform::hotkeys::hotkey_registration_conflicts()
            .into_iter()
            .map(|c| HotkeyConflictDto {
                action: c.action,
                chord: c.chord,
                reason: c.reason,
            })
            .collect();
        let secure_input_holder = crate::platform::secure_input_holder().map(|h| {
            if h.name.is_empty() {
                format!("pid {}", h.pid)
            } else {
                h.name
            }
        });
        HotkeysConfigDto {
            toggle_lock: cfg.toggle_lock,
            emergency_reclaim: cfg.emergency_reclaim,
            switch_next_peer: cfg.switch_next_peer,
            sync_clipboard: cfg.sync_clipboard,
            peer_jumps: cfg
                .peer_jumps
                .into_iter()
                .map(|b| PeerHotkeyBindingDto {
                    peer_id: b.peer_id,
                    chord: b.chord,
                })
                .collect(),
            conflicts,
            secure_input_holder,
            hooks_active: self.is_input_capture_active(),
        }
    }

    pub fn patch_hotkeys_config(
        &self,
        patch: HotkeysConfigPatch,
    ) -> Result<HotkeysConfigDto, CoreError> {
        let mut cfg = if patch.reset_defaults.unwrap_or(false) {
            HotkeysConfig::default()
        } else {
            self.hotkeys_config()
        };

        let apply_opt = |dst: &mut Option<String>, src: &Option<String>| {
            if let Some(val) = src {
                let trimmed = val.trim();
                if trimmed.is_empty() {
                    *dst = None;
                } else {
                    *dst = Some(trimmed.to_string());
                }
            }
        };

        apply_opt(&mut cfg.toggle_lock, &patch.toggle_lock);
        apply_opt(&mut cfg.emergency_reclaim, &patch.emergency_reclaim);
        apply_opt(&mut cfg.switch_next_peer, &patch.switch_next_peer);
        apply_opt(&mut cfg.sync_clipboard, &patch.sync_clipboard);
        if let Some(jumps) = patch.peer_jumps {
            cfg.peer_jumps = jumps
                .into_iter()
                .map(|b| PeerHotkeyBinding {
                    peer_id: b.peer_id,
                    chord: b.chord,
                })
                .collect();
        }

        cfg.sanitize_and_validate()
            .map_err(CoreError::InvalidPayload)?;
        save_hotkeys_config(&self.shared.cfg.data_dir, &cfg)
            .map_err(|e| CoreError::File(format!("failed to save hotkeys.json: {e}")))?;
        *self.shared.hotkeys_config.lock().expect("hotkeys_config") = cfg;
        self.sync_hotkeys_to_platform();

        if let Err(e) = self.ensure_input_capture() {
            tracing::debug!(%e, "hotkeys saved before input capture ready");
        }

        let policy = self.input_policy();
        let now = self.shared.clock.unix_ms();
        self.emit(UiEvent::input_tunnel_policy_changed(
            policy.enabled,
            policy.allow_inbound_control,
            policy.allow_keyboard,
            policy.allow_mouse,
            policy.hotkey_release_enabled,
            policy.idle_timeout_secs,
            policy.allowed_groups.clone(),
            policy.allowed_tags.clone(),
            policy
                .allowed_types
                .iter()
                .map(|t| t.as_str().to_string())
                .collect(),
            policy.keymap.clone(),
            policy.edge.clone(),
            policy.wheel_speed,
            now,
        ));
        Ok(self.hotkeys_config_dto())
    }

    pub fn suspend_hotkeys(&self, suspend_ms: u64) -> HotkeysSuspendReport {
        let clamped = suspend_ms.min(crate::platform::hotkeys::MAX_HOTKEY_SUSPEND_MS);
        let until_ms = crate::platform::hotkeys::set_hotkeys_suspended_for(clamped);
        if let Ok(guard) = self.shared.input_hook_control.lock() {
            if let Some(ref ctrl) = *guard {
                ctrl.reload_hotkeys();
            }
        }
        if clamped > 0 {
            let rt = tokio::runtime::Handle::try_current()
                .ok()
                .or_else(|| self.shared.rt_handle.lock().expect("rt_handle").clone());
            if let Some(handle) = rt {
                let node = self.clone_handle();
                handle.spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(clamped + 50)).await;
                    if !crate::platform::hotkeys::is_hotkeys_suspended() {
                        if let Ok(guard) = node.shared.input_hook_control.lock() {
                            if let Some(ref ctrl) = *guard {
                                ctrl.reload_hotkeys();
                            }
                        }
                    }
                });
            }
        }
        HotkeysSuspendReport {
            suspended: until_ms.is_some(),
            until_ms,
        }
    }

    /// Collect deterministic list of online, trusted, unblocked peers allowed for outbound jumping.
    fn eligible_jump_peers(&self) -> Vec<(DeviceId, String)> {
        let policy = self.input_policy();
        if !policy.enabled {
            return Vec::new();
        }
        let neighbor_order: Vec<(tetherly_core::DisplayEdge, String)> = {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            [
                tetherly_core::DisplayEdge::Left,
                tetherly_core::DisplayEdge::Right,
                tetherly_core::DisplayEdge::Top,
                tetherly_core::DisplayEdge::Bottom,
            ]
            .into_iter()
            .filter_map(|e| layout.neighbors.get(&e).map(|n| (e, n.peer_id.clone())))
            .collect()
        };

        let mut peers: Vec<(usize, DeviceId, String)> = self
            .live_peers()
            .into_iter()
            .filter(|p| {
                let pid_str = p.device_id.to_string();
                !self.is_blocked(&pid_str)
                    && policy.is_outbound_peer_eligible(&self.peer_profile(&p.device_id))
            })
            .map(|p| {
                let pid_str = p.device_id.to_string();
                let rank = neighbor_order
                    .iter()
                    .position(|(_, nid)| nid == &pid_str)
                    .unwrap_or(usize::MAX);
                let name = self.peer_display_name(&p.device_id);
                (rank, p.device_id, name)
            })
            .collect();

        peers.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.2.cmp(&b.2))
                .then(a.1.as_str().cmp(b.1.as_str()))
        });
        peers.into_iter().map(|(_, id, name)| (id, name)).collect()
    }

    /// Teleport cursor/keyboard focus directly to a peer's screen center (or toggle back to Local if already there).
    pub async fn jump_to_peer(&self, peer_spec: &str) -> Result<InputJumpReport, CoreError> {
        let now = self.shared.clock.unix_ms();
        if self.is_input_outbound_blocked() {
            return Err(CoreError::InvalidPayload(
                "input is locked to the local screen".to_string(),
            ));
        }
        let target_id = self.resolve_peer(peer_spec)?;
        if &target_id == self.shared.identity.device_id() {
            let _ = self.rescue_seat_to_local(false);
            return Ok(InputJumpReport {
                ok: true,
                action: "returned_local".to_string(),
                seat: "local".to_string(),
                peer: None,
                message: "returned cursor to local screen".to_string(),
                timestamp_ms: now,
            });
        }
        if !self.live_peers().iter().any(|p| p.device_id == target_id) {
            return Err(CoreError::PeerNotFound(format!(
                "peer {} is offline",
                target_id
            )));
        }

        let current_peer = self.shared.input_peer.lock().expect("input_peer").clone();
        if self.input_engine_seat() == CursorSeat::Remote
            && current_peer.as_ref() == Some(&target_id)
        {
            let _ = self.rescue_seat_to_local(false);
            if self.notify_config().banners_enabled {
                crate::platform::show_system_toast("Tetherly", "已切回本机控制");
            }
            return Ok(InputJumpReport {
                ok: true,
                action: "returned_local".to_string(),
                seat: "local".to_string(),
                peer: None,
                message: "returned cursor to local screen".to_string(),
                timestamp_ms: now,
            });
        }

        if self.input_engine_seat() == CursorSeat::Remote {
            let _ = self.rescue_seat_to_local(false);
        }

        let target_str = target_id.to_string();
        let already_controller_for_target = {
            let guard = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            guard
                .as_ref()
                .is_some_and(|s| s.role == InputTunnelRole::Controller && s.peer_id == target_str)
        };
        if !already_controller_for_target {
            self.input_tunnel_attach(&target_str, None, None, None)
                .await?;
        }
        if !self.input_channel_open().await
            || self
                .shared
                .input_out_peer
                .lock()
                .expect("input_out_peer")
                .as_ref()
                != Some(&target_id)
        {
            self.open_input_settled(&target_id)
                .await
                .map_err(|e| CoreError::Json(format!("open input channel failed: {e}")))?;
        }

        let (ret_mask, hop_mask, local_ret, remote_screen) = self.remote_topology_masks(&target_id);
        let entry_edge = {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            layout
                .neighbors
                .values()
                .find(|n| n.peer_id == target_str)
                .map(|n| tetherly_core::ScreenEdge::from(n.peer_edge))
                .unwrap_or(tetherly_core::ScreenEdge::Left)
        };
        let (_, _, vw, vh) = crate::platform::cached_virtual_desktop_bounds();
        let (pw, ph) = crate::platform::cached_screen_size();
        let enter_events = {
            let mut engine = self.shared.input_engine.lock().expect("engine");
            engine.resize(vw.max(1), vh.max(1));
            engine.enter_remote_center_roaming(
                entry_edge,
                remote_screen,
                ret_mask,
                hop_mask,
                local_ret,
            );
            engine.drain()
        };
        *self.shared.input_peer.lock().expect("input_peer") = Some(target_id.clone());
        *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Remote);
        *self.shared.input_wheel_rem.lock().expect("input_wheel_rem") = (0.0, 0.0);
        self.shared
            .roaming_own_crossing
            .store(true, Ordering::SeqCst);

        let (cx, cy) = (pw.max(1) / 2, ph.max(1) / 2);
        self.enter_remote_seat_capture(cx, cy, Self::CURSOR_HIDE_AROUND_WARPS);
        if let Err(e) = self.send_input_events(enter_events, "jump_to_peer") {
            tracing::warn!(peer = %target_str, %e, "jump_to_peer: failed to send enter events");
            self.rescue_seat_to_local(false);
            return Err(e);
        }
        self.emit(UiEvent::input_seat_changed(
            "remote",
            self.input_channel_open_sync(),
            Some(target_str.clone()),
        ));

        let peer_name = self.peer_display_name(&target_id);
        if self.notify_config().banners_enabled {
            crate::platform::show_system_toast("Tetherly", &format!("已切换到 {peer_name}"));
        }
        Ok(InputJumpReport {
            ok: true,
            action: "jumped".to_string(),
            seat: "remote".to_string(),
            peer: Some(target_str),
            message: format!("jumped cursor to {peer_name}"),
            timestamp_ms: now,
        })
    }

    /// Cycle cursor sequentially: Local -> peer[0] -> peer[1] -> ... -> Local.
    pub async fn cycle_next_peer(&self) -> Result<InputJumpReport, CoreError> {
        let now = self.shared.clock.unix_ms();
        if self.is_input_outbound_blocked() {
            return Err(CoreError::InvalidPayload(
                "input is locked to the local screen".to_string(),
            ));
        }
        let peers = self.eligible_jump_peers();
        if peers.is_empty() {
            if self.input_engine_seat() == CursorSeat::Remote {
                let _ = self.rescue_seat_to_local(false);
                return Ok(InputJumpReport {
                    ok: true,
                    action: "returned_local".to_string(),
                    seat: "local".to_string(),
                    peer: None,
                    message: "returned cursor to local screen".to_string(),
                    timestamp_ms: now,
                });
            }
            return Err(CoreError::PeerNotFound(
                "no eligible online peer".to_string(),
            ));
        }

        if self.input_engine_seat() == CursorSeat::Remote {
            let cur = self.shared.input_peer.lock().expect("input_peer").clone();
            if let Some(cur_id) = cur {
                if let Some(pos) = peers.iter().position(|(id, _)| id == &cur_id) {
                    if pos + 1 < peers.len() {
                        return self.jump_to_peer(&peers[pos + 1].0.to_string()).await;
                    }
                    let _ = self.rescue_seat_to_local(false);
                    if self.notify_config().banners_enabled {
                        crate::platform::show_system_toast("Tetherly", "已切回本机控制");
                    }
                    return Ok(InputJumpReport {
                        ok: true,
                        action: "returned_local".to_string(),
                        seat: "local".to_string(),
                        peer: None,
                        message: "cycled back to local screen".to_string(),
                        timestamp_ms: now,
                    });
                }
            }
        }

        self.jump_to_peer(&peers[0].0.to_string()).await
    }

    /// Handle a `RawInput::Hotkey { action_id }` inside the input capture worker.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    pub(super) fn handle_raw_hotkey(&self, action_id: u16) {
        use crate::platform::hotkeys::*;

        self.trace_input("hotkey", format!("action_id={action_id}"));
        match action_id {
            HOTKEY_ID_TOGGLE_LOCK => {
                let _ = self.toggle_input_lock(true);
            }
            HOTKEY_ID_SYNC_CLIPBOARD => {
                let rt = tokio::runtime::Handle::try_current()
                    .ok()
                    .or_else(|| self.shared.rt_handle.lock().expect("rt_handle").clone());
                if let Some(handle) = rt {
                    let node = self.clone_handle();
                    handle.spawn(async move {
                        let res = node.send_clipboard().await;
                        if node.notify_config().banners_enabled {
                            let msg = match res {
                                Ok(()) => "已同步剪贴板到在线设备",
                                Err(_) => "剪贴板同步失败或为空",
                            };
                            crate::platform::show_system_toast("Tetherly", msg);
                        }
                    });
                }
            }
            HOTKEY_ID_SWITCH_NEXT_PEER => {
                let rt = tokio::runtime::Handle::try_current()
                    .ok()
                    .or_else(|| self.shared.rt_handle.lock().expect("rt_handle").clone());
                if let Some(handle) = rt {
                    let node = self.clone_handle();
                    handle.spawn(async move {
                        if let Err(e) = node.cycle_next_peer().await {
                            tracing::debug!(%e, "cycle_next_peer skipped");
                        }
                    });
                }
            }
            id if id >= HOTKEY_ID_PEER_JUMP_BASE => {
                let idx = (id - HOTKEY_ID_PEER_JUMP_BASE) as usize;
                let peer_opt = self
                    .shared
                    .hotkey_peer_slots
                    .lock()
                    .expect("hotkey_peer_slots")
                    .get(idx)
                    .cloned();
                if let Some(peer_id) = peer_opt {
                    let rt = tokio::runtime::Handle::try_current()
                        .ok()
                        .or_else(|| self.shared.rt_handle.lock().expect("rt_handle").clone());
                    if let Some(handle) = rt {
                        let node = self.clone_handle();
                        handle.spawn(async move {
                            if let Err(e) = node.jump_to_peer(&peer_id).await {
                                tracing::debug!(%e, peer = %peer_id, "peer jump hotkey failed");
                            }
                        });
                    }
                }
            }
            _ => {}
        }
    }
}
