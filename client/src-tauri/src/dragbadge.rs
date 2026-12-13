//! Drag-carry badge: while a file drag from the peer is carried across this
//! screen, a small click-through window follows the cursor and names the
//! files, so the receiving side sees what it is about to drop.
//!
//! The daemon announces the carry as a `diagnostic` event
//! `{kind: "drag_carry", payload: {active, file_count, first_file_name}}`;
//! this module
//! parses it, shows/hides the badge and moves it with the cursor.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::{AppHandle, Manager, Runtime};

const LABEL: &str = "drag-badge";
const BADGE_W: f64 = 280.0;
const BADGE_H: f64 = 40.0;
/// Offset from the cursor hotspot (physical px) so the badge never sits
/// under the pointer.
const OFFSET: (f64, f64) = (18.0, 22.0);
const FOLLOW_EVERY: Duration = Duration::from_millis(16);
/// Safety net: a lost "inactive" frame must not leave the badge up forever.
const MAX_SHOWN: Duration = Duration::from_secs(60);
/// Destroy idle badge WebView after 30s hidden so one drag doesn't leak a
/// third WebView renderer process forever.
const BADGE_IDLE_RECLAIM: Duration = Duration::from_secs(30);

/// What the daemon said about the carried drag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Carry {
    Active {
        file_count: u32,
        first_file_name: String,
    },
    Inactive,
}

/// Parse one forwarded event frame; `None` when it is not a drag-carry event.
pub fn carry_from_frame(ty: &str, data: &serde_json::Value) -> Option<Carry> {
    if ty != "diagnostic" || data.get("kind").and_then(|k| k.as_str()) != Some("drag_carry") {
        return None;
    }
    // The wire frame is `{kind, payload}` (flattened DiagnosticFrame); the
    // payload carries the event's own fields.
    let data = data.get("payload").unwrap_or(data);
    if !data
        .get("active")
        .and_then(|a| a.as_bool())
        .unwrap_or(false)
    {
        return Some(Carry::Inactive);
    }
    let file_count = data
        .get("file_count")
        .and_then(|n| n.as_u64())
        .map(|n| n.min(u32::MAX as u64) as u32)
        .unwrap_or(0);
    let first_file_name = data
        .get("first_file_name")
        .and_then(|n| n.as_str())
        .unwrap_or_default()
        .to_string();
    Some(Carry::Active {
        file_count,
        first_file_name,
    })
}

/// The badge text: the file name, plus the count when there is more than one.
pub fn badge_label(file_count: u32, first_file_name: &str) -> String {
    let name = if first_file_name.is_empty() {
        "文件"
    } else {
        first_file_name
    };
    if file_count > 1 {
        format!("{name} 等 {file_count} 个文件")
    } else {
        name.to_string()
    }
}

/// Percent-encode for a URL query value (RFC 3986 unreserved kept).
fn query_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Each show bumps the generation; a follow loop stops once it is stale.
static GENERATION: AtomicU64 = AtomicU64::new(0);
static BADGE_CREATING: AtomicBool = AtomicBool::new(false);
static COORD_STATE: Mutex<BadgeCoordState> = Mutex::new(BadgeCoordState {
    creating: false,
    desired: None,
    generation: 0,
});

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BadgeCoordState {
    pub creating: bool,
    pub desired: Option<Carry>,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyAction {
    DeferredToInflightBuild,
    ShowOrFollow { generation: u64, label: String },
    HideAndReclaim { generation: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostBuildAction {
    HideAndReclaim { generation: u64 },
    ShowAndFollow { generation: u64, label: String },
}

/// Pure state transition when a new `Carry` update arrives.
pub fn apply_transition(
    state: &mut BadgeCoordState,
    carry: Carry,
    window_exists: bool,
) -> ApplyAction {
    state.generation += 1;
    let generation = state.generation;
    state.desired = Some(carry.clone());
    if state.creating {
        return ApplyAction::DeferredToInflightBuild;
    }
    match carry {
        Carry::Inactive => ApplyAction::HideAndReclaim { generation },
        Carry::Active {
            file_count,
            first_file_name,
        } => {
            if !window_exists {
                state.creating = true;
            }
            ApplyAction::ShowOrFollow {
                generation,
                label: badge_label(file_count, &first_file_name),
            }
        }
    }
}

/// Pure state transition when an in-flight WebView build completes.
pub fn post_build_transition(
    state: &mut BadgeCoordState,
    build_ok: bool,
) -> Option<PostBuildAction> {
    state.creating = false;
    if !build_ok {
        return None;
    }
    let generation = state.generation;
    match &state.desired {
        Some(Carry::Active {
            file_count,
            first_file_name,
        }) => Some(PostBuildAction::ShowAndFollow {
            generation,
            label: badge_label(*file_count, first_file_name),
        }),
        Some(Carry::Inactive) | None => Some(PostBuildAction::HideAndReclaim { generation }),
    }
}

/// Pure gate for whether the main-thread initial show should present the badge.
pub fn should_show_on_main(state: &BadgeCoordState, generation: u64) -> bool {
    state.generation == generation && matches!(state.desired, Some(Carry::Active { .. }))
}

/// Pure state transition when an idle reclaim timer fires on the main thread.
pub fn reclaim_transition(state: &mut BadgeCoordState, generation: u64, is_visible: bool) -> bool {
    if is_visible
        || state.creating
        || state.generation != generation
        || matches!(state.desired, Some(Carry::Active { .. }))
    {
        return false;
    }
    state.desired = None;
    true
}

/// Pure state transition when the follow-loop safety timeout fires.
pub fn safety_timeout_transition(state: &mut BadgeCoordState, generation: u64) -> Option<u64> {
    if state.creating
        || state.generation != generation
        || !matches!(state.desired, Some(Carry::Active { .. }))
    {
        return None;
    }
    state.generation += 1;
    state.desired = Some(Carry::Inactive);
    Some(state.generation)
}

fn schedule_badge_reclaim<R: Runtime>(app: AppHandle<R>, generation: u64) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(BADGE_IDLE_RECLAIM).await;
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        let inner = app.clone();
        let _ = app.run_on_main_thread(move || {
            if GENERATION.load(Ordering::SeqCst) != generation {
                return;
            }
            let Some(w) = inner.get_webview_window(LABEL) else {
                return;
            };
            let visible = w.is_visible().unwrap_or(false);
            let should_destroy = {
                let mut state = COORD_STATE.lock().unwrap_or_else(|e| e.into_inner());
                reclaim_transition(&mut state, generation, visible)
            };
            if should_destroy && GENERATION.load(Ordering::SeqCst) == generation {
                tracing::info!("drag badge: idle reclaim -> destroy");
                let _ = w.destroy();
            }
        });
    });
}

fn hide_and_schedule_reclaim<R: Runtime>(app: &AppHandle<R>, generation: u64) {
    let app_m = app.clone();
    let _ = app.run_on_main_thread(move || {
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Some(w) = app_m.get_webview_window(LABEL) {
            let _ = w.hide();
            schedule_badge_reclaim(app_m, generation);
        }
    });
}

fn set_badge_label<R: Runtime>(w: &tauri::WebviewWindow<R>, label: &str) {
    let text = serde_json::to_string(label).unwrap_or_else(|_| "\"\"".into());
    let _ = w.eval(format!("window.__setBadge && window.__setBadge({text})"));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FollowExit {
    Done,
    MissingWindow,
}

enum InitialShowOutcome {
    Shown(Option<(i32, i32)>),
    Aborted,
    MissingWindow,
}

async fn run_follow_loop<R: Runtime>(
    app_h: AppHandle<R>,
    w: tauri::WebviewWindow<R>,
    generation: u64,
) -> FollowExit {
    if GENERATION.load(Ordering::SeqCst) != generation {
        return FollowExit::Done;
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let app_m = app_h.clone();
    let w_m = w.clone();
    if app_h
        .run_on_main_thread(move || {
            let can_show = {
                let state = COORD_STATE.lock().unwrap_or_else(|e| e.into_inner());
                GENERATION.load(Ordering::SeqCst) == generation
                    && should_show_on_main(&state, generation)
            };
            if !can_show {
                let _ = tx.send(InitialShowOutcome::Aborted);
                return;
            }
            if app_m.get_webview_window(LABEL).is_none() {
                let _ = tx.send(InitialShowOutcome::MissingWindow);
                return;
            }
            let pos = place(&app_m, &w_m, None);
            let show_res = w_m.show();
            if show_res.is_err() && app_m.get_webview_window(LABEL).is_none() {
                let _ = tx.send(InitialShowOutcome::MissingWindow);
                return;
            }
            if GENERATION.load(Ordering::SeqCst) != generation {
                let keep_visible = {
                    let state = COORD_STATE.lock().unwrap_or_else(|e| e.into_inner());
                    should_show_on_main(&state, state.generation)
                };
                if !keep_visible {
                    let _ = w_m.hide();
                }
                let _ = tx.send(InitialShowOutcome::Aborted);
                return;
            }
            let _ = tx.send(InitialShowOutcome::Shown(pos));
        })
        .is_err()
    {
        return FollowExit::Done;
    }
    let mut last = match rx.await {
        Ok(InitialShowOutcome::Shown(pos)) => pos,
        Ok(InitialShowOutcome::MissingWindow) => return FollowExit::MissingWindow,
        Ok(InitialShowOutcome::Aborted) | Err(_) => return FollowExit::Done,
    };
    let started = std::time::Instant::now();
    while GENERATION.load(Ordering::SeqCst) == generation {
        if started.elapsed() >= MAX_SHOWN {
            tracing::info!("drag badge: safety timeout -> hide");
            let timed_out_gen = {
                let mut state = COORD_STATE.lock().unwrap_or_else(|e| e.into_inner());
                let next_gen = safety_timeout_transition(&mut state, generation);
                if let Some(g) = next_gen {
                    GENERATION.store(g, Ordering::SeqCst);
                }
                next_gen
            };
            if let Some(g) = timed_out_gen {
                hide_and_schedule_reclaim(&app_h, g);
            }
            break;
        }
        last = place(&app_h, &w, last);
        tokio::time::sleep(FOLLOW_EVERY).await;
    }
    FollowExit::Done
}

async fn finish_badge_build<R: Runtime>(app_h: AppHandle<R>, initial_label: String) {
    let built = build_badge_window(&app_h, &initial_label);
    let post = {
        let mut state = COORD_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let post = post_build_transition(&mut state, built.is_some());
        BADGE_CREATING.store(state.creating, Ordering::SeqCst);
        post
    };
    if let (Some(w), Some(post)) = (built, post) {
        match post {
            PostBuildAction::HideAndReclaim { generation: gen_id } => {
                hide_and_schedule_reclaim(&app_h, gen_id);
            }
            PostBuildAction::ShowAndFollow {
                generation: gen_id,
                label: latest_label,
            } => {
                if latest_label != initial_label {
                    set_badge_label(&w, &latest_label);
                }
                let _ = run_follow_loop(app_h, w, gen_id).await;
            }
        }
    }
}

/// Apply one carry update without blocking the SSE reader task.
pub fn apply<R: Runtime>(app: &AppHandle<R>, carry: Carry) {
    let window_exists = app.get_webview_window(LABEL).is_some();
    let action = {
        let mut state = COORD_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let action = apply_transition(&mut state, carry, window_exists);
        GENERATION.store(state.generation, Ordering::SeqCst);
        BADGE_CREATING.store(state.creating, Ordering::SeqCst);
        action
    };
    let app_h = app.clone();
    match action {
        ApplyAction::DeferredToInflightBuild => {}
        ApplyAction::HideAndReclaim { generation } => {
            hide_and_schedule_reclaim(&app_h, generation);
        }
        ApplyAction::ShowOrFollow { generation, label } => {
            if window_exists {
                tauri::async_runtime::spawn(async move {
                    let exit = if let Some(w) = app_h.get_webview_window(LABEL) {
                        if GENERATION.load(Ordering::SeqCst) != generation {
                            return;
                        }
                        set_badge_label(&w, &label);
                        run_follow_loop(app_h.clone(), w, generation).await
                    } else {
                        FollowExit::MissingWindow
                    };
                    if exit == FollowExit::MissingWindow {
                        let should_build = {
                            let mut state = COORD_STATE.lock().unwrap_or_else(|e| e.into_inner());
                            if should_show_on_main(&state, generation) && !state.creating {
                                state.creating = true;
                                BADGE_CREATING.store(true, Ordering::SeqCst);
                                true
                            } else {
                                false
                            }
                        };
                        if should_build {
                            finish_badge_build(app_h, label).await;
                        }
                    }
                });
            } else {
                tauri::async_runtime::spawn(async move {
                    let initial_label = {
                        let state = COORD_STATE.lock().unwrap_or_else(|e| e.into_inner());
                        match &state.desired {
                            Some(Carry::Active {
                                file_count,
                                first_file_name,
                            }) => badge_label(*file_count, first_file_name),
                            _ => label,
                        }
                    };
                    finish_badge_build(app_h, initial_label).await;
                });
            }
        }
    }
}

/// Move the badge next to the cursor; returns where it now is. A resting
/// cursor costs no window move (each one is a main-thread round trip and a
/// compositor update — 60/s of them made the carry feel sluggish).
fn place<R: Runtime>(
    app: &AppHandle<R>,
    w: &tauri::WebviewWindow<R>,
    last: Option<(i32, i32)>,
) -> Option<(i32, i32)> {
    let Ok(p) = app.cursor_position() else {
        return last;
    };
    let at = badge_origin(p.x, p.y);
    if last != Some(at) {
        let _ = w.set_position(tauri::PhysicalPosition::new(at.0, at.1));
    }
    Some(at)
}

fn badge_origin(x: f64, y: f64) -> (i32, i32) {
    ((x + OFFSET.0).round() as i32, (y + OFFSET.1).round() as i32)
}

/// Build the badge window on first use with `label` preloaded (the page may
/// not have loaded yet), relabelled via `__setBadge` afterwards.
fn build_badge_window<R: Runtime>(
    app: &AppHandle<R>,
    label: &str,
) -> Option<tauri::WebviewWindow<R>> {
    if let Some(w) = app.get_webview_window(LABEL) {
        set_badge_label(&w, label);
        return Some(w);
    }
    let url = format!("drag-badge.html?t={}", query_encode(label));
    let b = tauri::WebviewWindowBuilder::new(app, LABEL, tauri::WebviewUrl::App(url.into()))
        .title("Tetherly drag")
        .decorations(false)
        .resizable(false)
        .skip_taskbar(true)
        .shadow(false)
        .always_on_top(true)
        .focused(false)
        .focusable(false)
        .visible_on_all_workspaces(true)
        .visible(false)
        .inner_size(BADGE_W, BADGE_H);
    let b = b.transparent(true);
    match b.build() {
        Ok(w) => {
            let _ = w.set_ignore_cursor_events(true);
            Some(w)
        }
        Err(e) => {
            tracing::warn!("drag badge build failed: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn active_carry_frame_is_parsed() {
        let data = json!({"kind": "drag_carry", "payload": {"kind": "drag_carry", "active": true, "file_count": 3, "first_file_name": "报告.pdf"}});
        assert_eq!(
            carry_from_frame("diagnostic", &data),
            Some(Carry::Active {
                file_count: 3,
                first_file_name: "报告.pdf".into()
            })
        );
    }

    #[test]
    fn inactive_carry_frame_hides() {
        let data =
            json!({"kind": "drag_carry", "active": false, "file_count": 0, "first_file_name": ""});
        assert_eq!(carry_from_frame("diagnostic", &data), Some(Carry::Inactive));
    }

    #[test]
    fn other_frames_are_ignored() {
        assert_eq!(
            carry_from_frame("diagnostic", &json!({"kind": "cursor_edge_crossed"})),
            None
        );
        assert_eq!(
            carry_from_frame("seat", &json!({"kind": "drag_carry", "active": true})),
            None
        );
    }

    #[test]
    fn label_names_the_file_and_counts_extras() {
        assert_eq!(badge_label(1, "a.txt"), "a.txt");
        assert_eq!(badge_label(4, "a.txt"), "a.txt 等 4 个文件");
        assert_eq!(badge_label(1, ""), "文件");
    }

    #[test]
    fn badge_origin_is_stable_for_a_resting_cursor() {
        assert_eq!(badge_origin(100.2, 50.4), badge_origin(100.4, 50.2));
        assert_eq!(badge_origin(100.0, 50.0), (118, 72));
    }

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(query_encode("a b&c"), "a%20b%26c");
        assert_eq!(query_encode("文"), "%E6%96%87");
    }

    #[test]
    fn active_to_inactive_during_build_schedules_reclaim() {
        let mut state = BadgeCoordState::default();
        let a1 = apply_transition(
            &mut state,
            Carry::Active {
                file_count: 1,
                first_file_name: "a.txt".into(),
            },
            false,
        );
        assert_eq!(
            a1,
            ApplyAction::ShowOrFollow {
                generation: 1,
                label: "a.txt".into()
            }
        );
        assert!(state.creating);

        // Inactive arrives while WebView is still building: deferred to post-build.
        let a2 = apply_transition(&mut state, Carry::Inactive, false);
        assert_eq!(a2, ApplyAction::DeferredToInflightBuild);
        assert!(state.creating);
        assert_eq!(state.generation, 2);

        // Build completes -> must hide and schedule reclaim for generation 2.
        let post = post_build_transition(&mut state, true);
        assert!(!state.creating);
        assert_eq!(
            post,
            Some(PostBuildAction::HideAndReclaim { generation: 2 })
        );
    }

    #[test]
    fn rapid_active_to_active_during_build_applies_latest_label_without_duplicate_build() {
        let mut state = BadgeCoordState::default();
        let a1 = apply_transition(
            &mut state,
            Carry::Active {
                file_count: 1,
                first_file_name: "first.txt".into(),
            },
            false,
        );
        assert!(matches!(
            a1,
            ApplyAction::ShowOrFollow { generation: 1, .. }
        ));
        assert!(state.creating);

        // Rapid second Active while building must NOT spawn a duplicate build.
        let a2 = apply_transition(
            &mut state,
            Carry::Active {
                file_count: 3,
                first_file_name: "latest.pdf".into(),
            },
            false,
        );
        assert_eq!(a2, ApplyAction::DeferredToInflightBuild);

        let post = post_build_transition(&mut state, true);
        assert!(!state.creating);
        assert_eq!(
            post,
            Some(PostBuildAction::ShowAndFollow {
                generation: 2,
                label: "latest.pdf 等 3 个文件".into(),
            })
        );
    }

    #[test]
    fn generation_gating_rejects_stale_or_inactive_show() {
        let mut state = BadgeCoordState::default();
        let a1 = apply_transition(
            &mut state,
            Carry::Active {
                file_count: 1,
                first_file_name: "a.txt".into(),
            },
            true,
        );
        let gen1 = match a1 {
            ApplyAction::ShowOrFollow { generation, .. } => generation,
            other => panic!("expected ShowOrFollow, got {other:?}"),
        };
        assert!(should_show_on_main(&state, gen1));
        assert!(!should_show_on_main(&state, gen1 + 1));

        // Carry::Inactive advances generation so queued gen1 main-thread show aborts.
        let a2 = apply_transition(&mut state, Carry::Inactive, true);
        let gen2 = match a2 {
            ApplyAction::HideAndReclaim { generation } => generation,
            other => panic!("expected HideAndReclaim, got {other:?}"),
        };
        assert!(!should_show_on_main(&state, gen1));
        assert!(!should_show_on_main(&state, gen2));

        // Subsequent Active allows only its own generation.
        let a3 = apply_transition(
            &mut state,
            Carry::Active {
                file_count: 2,
                first_file_name: "b.txt".into(),
            },
            true,
        );
        let gen3 = match a3 {
            ApplyAction::ShowOrFollow { generation, .. } => generation,
            other => panic!("expected ShowOrFollow, got {other:?}"),
        };
        assert!(!should_show_on_main(&state, gen1));
        assert!(should_show_on_main(&state, gen3));
    }

    #[test]
    fn reclaim_transition_coordinates_coord_state_and_safety_timeout() {
        let mut state = BadgeCoordState::default();
        let _ = apply_transition(
            &mut state,
            Carry::Active {
                file_count: 1,
                first_file_name: "a.txt".into(),
            },
            true,
        );
        let active_gen = state.generation;
        // Never reclaim while Active or visible or generation mismatches.
        assert!(!reclaim_transition(&mut state, active_gen, false));
        assert!(!reclaim_transition(&mut state, active_gen, true));

        // Safety timeout bumps generation and transitions desired -> Inactive.
        assert_eq!(safety_timeout_transition(&mut state, active_gen + 1), None);
        let timeout_gen = safety_timeout_transition(&mut state, active_gen).unwrap();
        assert_eq!(timeout_gen, active_gen + 1);
        assert_eq!(state.desired, Some(Carry::Inactive));
        assert!(!should_show_on_main(&state, active_gen));

        // Reclaim refuses visible window, creating state, or wrong generation.
        assert!(!reclaim_transition(&mut state, timeout_gen, true));
        assert!(!reclaim_transition(&mut state, active_gen, false));
        state.creating = true;
        assert!(!reclaim_transition(&mut state, timeout_gen, false));
        state.creating = false;

        // Hidden + matching generation + non-active desired -> reclaim succeeds once.
        assert!(reclaim_transition(&mut state, timeout_gen, false));
        assert_eq!(state.desired, None);
    }
}
