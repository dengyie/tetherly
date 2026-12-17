/* SPDX-License-Identifier: Apache-2.0 OR MIT */
/* Canonical C-ABI header contract for tetherly-mobile (iOS / Swift FFI). */

#ifndef TETHERLY_MOBILE_H
#define TETHERLY_MOBILE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/** Session connection states returned by tetherly_state(). */
enum {
    TETHERLY_STATE_IDLE = 0,
    TETHERLY_STATE_CONNECTING = 1,
    TETHERLY_STATE_CONNECTED = 2,
    TETHERLY_STATE_ERROR = 3
};

/** Remote desktop viewer states returned by tetherly_rd_state(). */
enum {
    TETHERLY_RD_IDLE = 0,
    TETHERLY_RD_CONNECTING = 1,
    TETHERLY_RD_STREAMING = 2,
    TETHERLY_RD_CONTROLLING = 3,
    TETHERLY_RD_ERROR = 4
};

/** Reverse screen mirror states returned by tetherly_mirror_state(). */
enum {
    TETHERLY_MIRROR_IDLE = 0,
    TETHERLY_MIRROR_CONNECTING = 1,
    TETHERLY_MIRROR_STREAMING = 2,
    TETHERLY_MIRROR_ERROR = 3
};

/** Mouse button masks for tetherly_rd_send_button(). */
enum {
    TETHERLY_BTN_LEFT = 1,
    TETHERLY_BTN_RIGHT = 2,
    TETHERLY_BTN_MIDDLE = 4
};

/** Keyboard modifier bitmasks for tetherly_rd_send_key(). */
enum {
    TETHERLY_MOD_SHIFT = 1,
    TETHERLY_MOD_CTRL = 2,
    TETHERLY_MOD_ALT = 4,
    TETHERLY_MOD_WIN = 8
};

/** Owned byte buffer returned by FFI calls; release with tetherly_bytes_free(). */
typedef struct TetherlyBytes {
    uint8_t *ptr;
    size_t len;
} TetherlyBytes;

/** Free a NUL-terminated UTF-8 string returned by any tetherly_* function. Safe on NULL. */
void tetherly_string_free(char *s);

/** Free a TetherlyBytes buffer returned by tetherly_rd_poll_h264(). Safe when ptr is NULL. */
void tetherly_bytes_free(TetherlyBytes bytes);

/**
 * Initialize mobile client persistence and identity metadata.
 * Returns "" on success, or a human-readable error message. Caller must free with tetherly_string_free().
 */
char *tetherly_init(const char *data_dir, const char *device_name, const char *platform);

/**
 * Return the persisted local mobile device ID ("tdev_..."), or "" before tetherly_init().
 * Caller must free with tetherly_string_free().
 */
char *tetherly_local_device_id(void);

/**
 * Parse a pairing URI (`tetherly://pair?...`) into JSON:
 * {"ok":bool,"addrs":[...],"port":u16,"pin":"...","name":"...","relay_server":"...","relay_token":"...","has_relay_token":bool,"relay_is_tls":bool,"device_id":"...","error":"..."}.
 * Caller must free with tetherly_string_free().
 */
char *tetherly_parse_pair_uri(const char *uri);

/**
 * Return persisted hosts as a JSON array of SavedHost objects.
 * Caller must free with tetherly_string_free().
 */
char *tetherly_list_hosts(void);

/**
 * Upsert one SavedHost serialized as JSON.
 * Returns "" on success, or an error string. Caller must free with tetherly_string_free().
 */
char *tetherly_save_host(const char *host_json);

/**
 * Delete a persisted host by ID.
 * Returns "" on success, or an error string. Caller must free with tetherly_string_free().
 */
char *tetherly_delete_host(const char *host_id);

/**
 * Start or restart a session targeting the SavedHost JSON (with optional 8-digit PIN for initial pairing).
 * Returns "" on success, or an error string. Caller must free with tetherly_string_free().
 */
char *tetherly_attach_host(const char *host_json, const char *pin);

/** Stop the active session and any active remote-desktop / mirror subchannels. */
void tetherly_detach(void);

/** Current connection state (TETHERLY_STATE_*). */
int32_t tetherly_state(void);

/** Connected peer identifier/name, or "" when disconnected. Caller must free with tetherly_string_free(). */
char *tetherly_connected_peer(void);

/** Last session error message, or "". Never contains secrets. Caller must free with tetherly_string_free(). */
char *tetherly_last_error(void);

/** Active connected socket/relay address, or "". Caller must free with tetherly_string_free(). */
char *tetherly_active_addr(void);

/** Active route kind ("LAN", "EasyTier", "Relay", or ""). Caller must free with tetherly_string_free(). */
char *tetherly_route_kind(void);

/** Connected peer platform ("windows", "macos", "linux", or ""). Caller must free with tetherly_string_free(). */
char *tetherly_peer_platform(void);

/** Current session round-trip time in milliseconds, or -1 when unavailable. */
int32_t tetherly_rtt_ms(void);

/** Notify the active mobile session that device network interfaces or reachability changed. */
void tetherly_on_network_changed(void);

/**
 * Snapshot active and recent inbound/outbound file transfers as a JSON array:
 * [{"transfer_id":String,"direction":"inbound"|"outbound","file_name":String,"bytes_received":u64,"bytes_transferred":u64,"total_bytes":u64,"state":String,"error":String|null}]
 * Returns "[]" when empty. Caller must free with tetherly_string_free().
 */
char *tetherly_file_transfers_json(void);

/**
 * Cancel an active inbound or outbound file transfer by transfer_id and remove incomplete partial state.
 * Returns true if an active transfer was found and cancelled.
 */
bool tetherly_cancel_file_transfer(const char *transfer_id);

/** Queue a clipboard text update to the connected peer. Returns true if queued. */
bool tetherly_send_clip(const char *text);

/**
 * Drain inbound clipboard text items as a JSON string array, or "" when empty.
 * Caller must free with tetherly_string_free().
 */
char *tetherly_take_clips_json(void);

/**
 * Drain desktop-initiated PullMirror requests as a JSON array, or "" when empty.
 * Caller must free with tetherly_string_free().
 */
char *tetherly_take_pull_mirror_requests_json(void);

/**
 * Reject a desktop-initiated PullMirror request (accepted = false).
 * Returns true if queued onto the active control session.
 */
bool tetherly_reject_pull_mirror(const char *session_id, const char *reason);

/**
 * Drain completed inbound files/APKs as a JSON array:
 * [{"id":String,"name":String,"path":String,"size":u64,"is_apk":bool}]
 * or "" when empty. Caller must free with tetherly_string_free().
 */
char *tetherly_take_received_files_json(void);

/**
 * Start the Phone -> Desktop remote desktop viewer using the given preset
 * ("auto" | "ultra_smooth" | "smooth" | "balanced" | "sharp" | "lossless").
 * Returns "" on success, or an error string. Caller must free with tetherly_string_free().
 */
char *tetherly_rd_start(const char *preset);

/** Stop the active remote desktop viewer. */
void tetherly_rd_stop(void);

/** Current remote desktop viewer state (TETHERLY_RD_*). */
int32_t tetherly_rd_state(void);

/** Last remote desktop error, or "". Caller must free with tetherly_string_free(). */
char *tetherly_rd_last_error(void);

/** Packed remote desktop resolution: high 32 bits = width, low 32 bits = height. */
uint64_t tetherly_rd_screen_size(void);

/**
 * Remote display list snapshot JSON:
 * {"active_display_id":u8,"displays":[{"id":u8,"name":String,"width":u32,"height":u32,"scale_pct":u32,"is_primary":bool,"is_virtual":bool}]}
 * or "" before received. Caller must free with tetherly_string_free().
 */
char *tetherly_rd_displays_json(void);

/** Switch active remote display by ID. */
void tetherly_rd_switch_display(uint8_t display_id);

/** Update streaming quality preset on the fly. */
void tetherly_rd_set_preset(const char *preset);

/** Request an immediate H.264 IDR keyframe from the remote desktop. */
void tetherly_rd_request_keyframe(void);

/**
 * Block up to timeout_ms for the next H.264 Annex-B access unit with gen > after_gen.
 * Returns empty TetherlyBytes (len == 0) on timeout/stop, else 28-byte LE header
 * [gen:u64][seq:u64][w:u32][h:u32][flags:u32] + Annex-B payload.
 * flags: bit0 = is_idr (1), bit1 = is_h264 (2), bit2 = discontinuity (4).
 * Caller must release with tetherly_bytes_free().
 */
TetherlyBytes tetherly_rd_poll_h264(uint64_t after_gen, uint32_t timeout_ms);

/** Send normalized pointer position in 0..=10000 coordinates. */
void tetherly_rd_send_move(int32_t x, int32_t y);

/** Send mouse button press/release (TETHERLY_BTN_*). */
void tetherly_rd_send_button(uint8_t mask, bool down);

/** Send mouse scroll wheel deltas. */
void tetherly_rd_send_wheel(int16_t dx, int16_t dy);

/** Send virtual key event with TETHERLY_MOD_* bitmask. */
void tetherly_rd_send_key(uint16_t vk_code, bool down, uint8_t mods);

/** Forward UTF-8 Unicode text to the remote desktop. */
void tetherly_rd_send_text(const char *text);

/**
 * Start Phone -> Desktop reverse screen mirror host.
 * pull_session_id may be NULL or "" for user-initiated push mirroring.
 * Returns "" on success, or an error string. Caller must free with tetherly_string_free().
 */
char *tetherly_mirror_start(uint32_t width, uint32_t height, bool allow_control, const char *pull_session_id);

/** Stop the active reverse screen mirror host. */
void tetherly_mirror_stop(void);

/** Current reverse screen mirror state (TETHERLY_MIRROR_*). */
int32_t tetherly_mirror_state(void);

/** Last reverse screen mirror error, or "". Caller must free with tetherly_string_free(). */
char *tetherly_mirror_last_error(void);

/** Push one H.264 Annex-B frame from ReplayKit/VideoToolbox to the connected desktop. */
bool tetherly_mirror_push_h264(
    uint32_t width,
    uint32_t height,
    bool is_idr,
    const uint8_t *annex_b_ptr,
    size_t annex_b_len
);

/**
 * Drain pending encoder directive JSON:
 * {"request_idr":bool,"bitrate_kbps":u32|null,"fps":u8|null,"scale_pct":u8|null,"stop":bool}
 * or "" when none are pending. Caller must free with tetherly_string_free().
 */
char *tetherly_mirror_take_directive_json(void);

/**
 * Drain inbound reverse-control input events as a JSON array, or "" when empty.
 * Caller must free with tetherly_string_free().
 */
char *tetherly_mirror_take_inputs_json(void);

/**
 * Block up to timeout_ms for the next PCM S16LE audio chunk with gen > after_gen.
 * Returns empty TetherlyBytes (len == 0) on timeout/stop, else 13-byte LE header
 * [gen:u64][sample_rate:u32][channels:u8] + PCM S16LE payload.
 * Caller must release with tetherly_bytes_free().
 */
TetherlyBytes tetherly_rd_poll_audio(uint64_t after_gen, uint64_t timeout_ms);

/** Push one PCM S16LE audio chunk from ReplayKit/AudioRecord to the connected desktop. */
bool tetherly_mirror_push_audio(
    uint64_t pts_us,
    uint32_t sample_rate,
    uint8_t channels,
    const uint8_t *pcm_ptr,
    size_t pcm_len
);

/**
 * Start a Mobile -> Desktop file transfer from local `path`.
 * `display_name` may be NULL or "".
 * Returns JSON {"ok":true,"transfer_id":"tr_...","error":""} or
 * {"ok":false,"transfer_id":"","error":"..."}. Caller must free with tetherly_string_free().
 */
char *tetherly_send_file(const char *path, const char *display_name);

/** Send an HTTP/HTTPS URL handoff request to the connected peer. */
bool tetherly_send_handoff(const char *url, const char *title);

/** Send a remote media playback/volume command to the connected peer. */
bool tetherly_send_media_command(const char *command);

/** Enable or disable remote-desktop audio capability on subsequent RD sessions. */
void tetherly_rd_set_audio_enabled(bool enabled);

/**
 * Drain inbound Desktop -> Mobile HTTP/HTTPS URL handoff requests as a JSON array:
 * [{"id":String,"url":String,"title":String,"auto_open":bool,"received_ms":u64}]
 * Returns "[]" when empty. Caller must free with tetherly_string_free().
 */
char *tetherly_take_handoffs_json(void);

/**
 * Return the latest sanitized Desktop -> Mobile media playback snapshot as JSON:
 * {"player_id":String,"title":String,"artist":String,"album":String,"state":"playing"|"paused"|"stopped","position_ms":u64,"duration_ms":u64,"volume_percent":u8,"muted":bool,"can_play_pause":bool,"can_next":bool,"can_previous":bool,"can_seek":bool,"updated_ms":u64}
 * Returns "" when unavailable. Caller must free with tetherly_string_free().
 */
char *tetherly_media_state_json(void);

/**
 * Drain inbound Desktop -> Mobile locate request/stop events as a JSON array:
 * [{"kind":"start","request_id":String,"duration_secs":u16,"override_silent":bool,"message":String,"received_ms":u64}]
 * or {"kind":"stop","request_id":String,"received_ms":u64}.
 * Returns "[]" when empty. Caller must free with tetherly_string_free().
 */
char *tetherly_take_locate_events_json(void);

#ifdef __cplusplus
}
#endif

#endif /* TETHERLY_MOBILE_H */
