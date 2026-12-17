package app.tetherly

import java.util.LinkedHashMap
import java.util.LinkedHashSet
import java.util.Locale
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/** Inbound Desktop -> Mobile URL handoff item drained from `nativeTakeHandoffs`. */
data class ReceivedHandoff(
    val id: String,
    val url: String,
    val title: String = "",
    val autoOpen: Boolean = false,
    val receivedMs: Long = 0L,
)

/** Canonical playback states emitted by `nativeMediaState`. */
enum class MediaPlaybackState(val wireValue: String) {
    PLAYING("playing"),
    PAUSED("paused"),
    STOPPED("stopped"),
    ;

    companion object {
        fun fromWire(raw: String?): MediaPlaybackState? =
            when (raw?.trim()?.lowercase(Locale.ROOT)) {
                "playing" -> PLAYING
                "paused" -> PAUSED
                "stopped" -> STOPPED
                else -> null
            }
    }
}

/** Latest sanitized Desktop -> Mobile media playback snapshot from `nativeMediaState`. */
data class RemoteMediaState(
    val playerId: String,
    val title: String,
    val artist: String,
    val album: String,
    val state: MediaPlaybackState,
    val positionMs: Long = 0L,
    val durationMs: Long = 0L,
    val volumePercent: Int = 100,
    val muted: Boolean = false,
    val canPlayPause: Boolean = true,
    val canNext: Boolean = true,
    val canPrevious: Boolean = true,
    val canSeek: Boolean = false,
    val updatedMs: Long = 0L,
)

/** Inbound Desktop -> Mobile Find-My-Phone locate event drained from `nativeTakeLocateEvents`. */
sealed class LocateEvent {
    abstract val requestId: String
    abstract val receivedMs: Long

    data class Start(
        override val requestId: String,
        val durationSecs: Int,
        val overrideSilent: Boolean = false,
        val message: String = "",
        override val receivedMs: Long = 0L,
    ) : LocateEvent()

    data class Stop(
        override val requestId: String = "",
        override val receivedMs: Long = 0L,
    ) : LocateEvent()
}

/** Active UI / alarm state for an ongoing Find-My-Phone locate ring. */
data class LocateAlertState(
    val requestId: String,
    val durationSecs: Int,
    val overrideSilent: Boolean,
    val message: String,
    val receivedMs: Long,
    val startedAtElapsedMs: Long = 0L,
)

/**
 * Pure-JVM parsers, strict URL validator, duration/notification policies, and
 * state reducer for Desktop -> Mobile handoff, media state, and locate alerts.
 */
object DesktopParityPolicy {
    const val MIN_LOCATE_DURATION_SECS: Int = 1
    const val MAX_LOCATE_DURATION_SECS: Int = 60
    const val DEFAULT_LOCATE_DURATION_SECS: Int = 15
    const val MAX_LOCATE_MESSAGE_CHARS: Int = 128
    const val MAX_LOCATE_REQUEST_ID_CHARS: Int = 64
    const val MAX_MEDIA_PLAYER_ID_CHARS: Int = 64
    const val MAX_MEDIA_META_CHARS: Int = 128
    const val MAX_PENDING_HANDOFFS: Int = 12
    const val MAX_TRACKED_HANDOFF_IDS: Int = 256
    const val MAX_HANDOFF_NOTIFICATIONS: Int = 8

    // Mirror AudioManager.RINGER_MODE_* constants so pure JVM unit tests need no Android stubs.
    const val RINGER_MODE_SILENT: Int = 0
    const val RINGER_MODE_VIBRATE: Int = 1
    const val RINGER_MODE_NORMAL: Int = 2

    data class LocateReduction(
        val nextAlert: LocateAlertState?,
        val startedAlert: LocateAlertState?,
        val stopped: Boolean,
    )

    /**
     * Strictly validates an inbound URL for browser opening (`http://` or `https://` only).
     * Rejects `file://`, `javascript:`, `tetherly://`, `content://`, `intent://`, userinfo,
     * metadata endpoints, path traversal (`..`), backslashes, and ANY whitespace or control chars.
     */
    fun validateInboundHttpUrl(rawUrl: String?): String? {
        if (rawUrl.isNullOrEmpty()) return null
        for (ch in rawUrl) {
            if (ch.code <= 0x1F || ch.code == 0x7F || ch.isWhitespace() || ch == '\\' || Character.isISOControl(ch)) {
                return null
            }
        }
        return when (val res = ShareIntentPolicy.validateHandoffUrl(rawUrl)) {
            is ShareIntentPolicy.UrlValidationResult.Valid -> res.url
            is ShareIntentPolicy.UrlValidationResult.Invalid -> null
        }
    }

    fun isValidInboundHttpUrl(rawUrl: String?): Boolean = validateInboundHttpUrl(rawUrl) != null

    fun clampLocateDurationSecs(rawSecs: Int?): Int =
        rawSecs?.coerceIn(MIN_LOCATE_DURATION_SECS, MAX_LOCATE_DURATION_SECS)
            ?: DEFAULT_LOCATE_DURATION_SECS

    fun sanitizeText(raw: String?, maxChars: Int): String {
        if (raw.isNullOrBlank() || maxChars <= 0) return ""
        val sb = StringBuilder(minOf(raw.length, maxChars))
        for (ch in raw.trim()) {
            if (ch.code < 0x20 || ch.code == 0x7F || Character.isISOControl(ch)) continue
            sb.append(ch)
            if (sb.length >= maxChars) break
        }
        return sb.toString().trim()
    }

    fun parseHandoffsJson(json: String): List<ReceivedHandoff> {
        val trimmed = json.trim()
        if (trimmed.isEmpty() || trimmed == "[]") return emptyList()
        return try {
            val arr = JSONArray(trimmed)
            (0 until arr.length()).mapNotNull { idx ->
                val o = arr.optJSONObject(idx) ?: return@mapNotNull null
                val id = sanitizeText(optStrictString(o, "id"), 128)
                if (id.isEmpty()) return@mapNotNull null
                val rawUrl = optStrictString(o, "url") ?: return@mapNotNull null
                val validUrl = validateInboundHttpUrl(rawUrl) ?: return@mapNotNull null
                val title = ShareIntentPolicy.sanitizeHandoffTitle(optStrictString(o, "title"))
                val autoOpen = optStrictBoolean(o, "auto_open", false)
                val receivedMs = optNonNegativeLong(o, "received_ms", 0L)
                ReceivedHandoff(
                    id = id,
                    url = validUrl,
                    title = title,
                    autoOpen = autoOpen,
                    receivedMs = receivedMs,
                )
            }
        } catch (_: JSONException) {
            emptyList()
        }
    }

    fun parseMediaStateJson(json: String): RemoteMediaState? {
        val trimmed = json.trim()
        if (trimmed.isEmpty() || trimmed == "null" || trimmed == "{}" || trimmed == "[]") {
            return null
        }
        return try {
            val o = JSONObject(trimmed)
            val state = MediaPlaybackState.fromWire(optStrictString(o, "state")) ?: return null
            val playerId = sanitizeText(optStrictString(o, "player_id"), MAX_MEDIA_PLAYER_ID_CHARS)
            val title = ShareIntentPolicy.sanitizeHandoffTitle(optStrictString(o, "title"))
            val artist = sanitizeText(optStrictString(o, "artist"), MAX_MEDIA_META_CHARS)
            val album = sanitizeText(optStrictString(o, "album"), MAX_MEDIA_META_CHARS)
            val positionMs = optNonNegativeLong(o, "position_ms", 0L)
            val durationMs = optNonNegativeLong(o, "duration_ms", 0L)
            val volumePercent = (optNullableNumber(o, "volume_percent")?.toInt() ?: 100).coerceIn(0, 100)
            val muted = optStrictBoolean(o, "muted", false)
            val canPlayPause = optStrictBoolean(o, "can_play_pause", true)
            val canNext = optStrictBoolean(o, "can_next", true)
            val canPrevious = optStrictBoolean(o, "can_previous", true)
            val canSeek = optStrictBoolean(o, "can_seek", false)
            val updatedMs = optNonNegativeLong(o, "updated_ms", 0L)
            RemoteMediaState(
                playerId = playerId,
                title = title,
                artist = artist,
                album = album,
                state = state,
                positionMs = positionMs,
                durationMs = durationMs,
                volumePercent = volumePercent,
                muted = muted,
                canPlayPause = canPlayPause,
                canNext = canNext,
                canPrevious = canPrevious,
                canSeek = canSeek,
                updatedMs = updatedMs,
            )
        } catch (_: JSONException) {
            null
        }
    }

    fun parseLocateEventsJson(json: String): List<LocateEvent> {
        val trimmed = json.trim()
        if (trimmed.isEmpty() || trimmed == "[]") return emptyList()
        return try {
            val arr = JSONArray(trimmed)
            (0 until arr.length()).mapNotNull { idx ->
                val o = arr.optJSONObject(idx) ?: return@mapNotNull null
                when (optStrictString(o, "kind")?.trim()?.lowercase(Locale.ROOT)) {
                    "start" -> {
                        val requestId = sanitizeText(
                            optStrictString(o, "request_id"),
                            MAX_LOCATE_REQUEST_ID_CHARS,
                        )
                        if (requestId.isEmpty()) return@mapNotNull null
                        val durationSecs = clampLocateDurationSecs(
                            optNullableNumber(o, "duration_secs")?.toInt(),
                        )
                        val overrideSilent = optStrictBoolean(o, "override_silent", false)
                        val message = sanitizeText(
                            optStrictString(o, "message"),
                            MAX_LOCATE_MESSAGE_CHARS,
                        )
                        val receivedMs = optNonNegativeLong(o, "received_ms", 0L)
                        LocateEvent.Start(
                            requestId = requestId,
                            durationSecs = durationSecs,
                            overrideSilent = overrideSilent,
                            message = message,
                            receivedMs = receivedMs,
                        )
                    }
                    "stop" -> {
                        val requestId = sanitizeText(
                            optStrictString(o, "request_id"),
                            MAX_LOCATE_REQUEST_ID_CHARS,
                        )
                        val receivedMs = optNonNegativeLong(o, "received_ms", 0L)
                        LocateEvent.Stop(
                            requestId = requestId,
                            receivedMs = receivedMs,
                        )
                    }
                    else -> null
                }
            }
        } catch (_: JSONException) {
            emptyList()
        }
    }

    fun reduceLocateEvents(
        current: LocateAlertState?,
        events: List<LocateEvent>,
        nowElapsedMs: Long = 0L,
    ): LocateReduction {
        if (events.isEmpty()) {
            return LocateReduction(nextAlert = current, startedAlert = null, stopped = false)
        }
        var state = current
        var sawStartForFinalState = false
        for (ev in events) {
            when (ev) {
                is LocateEvent.Start -> {
                    state = LocateAlertState(
                        requestId = ev.requestId,
                        durationSecs = clampLocateDurationSecs(ev.durationSecs),
                        overrideSilent = ev.overrideSilent,
                        message = sanitizeText(ev.message, MAX_LOCATE_MESSAGE_CHARS),
                        receivedMs = ev.receivedMs,
                        startedAtElapsedMs = nowElapsedMs,
                    )
                    sawStartForFinalState = true
                }
                is LocateEvent.Stop -> {
                    val active = state
                    if (active != null && (ev.requestId.isBlank() || ev.requestId == active.requestId)) {
                        state = null
                        sawStartForFinalState = false
                    }
                }
            }
        }
        val startedAlert = if (sawStartForFinalState) state else null
        val stopped = current != null && state == null
        return LocateReduction(
            nextAlert = state,
            startedAlert = startedAlert,
            stopped = stopped,
        )
    }

    fun shouldPlayLocateAudio(overrideSilent: Boolean, ringerMode: Int?): Boolean =
        overrideSilent || ringerMode == null || ringerMode == RINGER_MODE_NORMAL

    fun shouldVibrateLocate(overrideSilent: Boolean, ringerMode: Int?): Boolean =
        overrideSilent || ringerMode == null || ringerMode != RINGER_MODE_SILENT

    fun formatMediaDurationMs(ms: Long): String {
        val totalSecs = (ms.coerceAtLeast(0L) / 1000L)
        val hours = totalSecs / 3600L
        val mins = (totalSecs % 3600L) / 60L
        val secs = totalSecs % 60L
        return if (hours > 0L) {
            String.format(Locale.ROOT, "%d:%02d:%02d", hours, mins, secs)
        } else {
            String.format(Locale.ROOT, "%d:%02d", mins, secs)
        }
    }

    fun formatMediaSubtitle(media: RemoteMediaState): String =
        listOf(media.artist.trim(), media.album.trim())
            .filter { it.isNotEmpty() }
            .joinToString(" · ")

    private fun optStrictString(o: JSONObject, key: String): String? {
        if (!o.has(key) || o.isNull(key)) return null
        return o.opt(key) as? String
    }

    private fun optStrictBoolean(o: JSONObject, key: String, fallback: Boolean): Boolean {
        if (!o.has(key) || o.isNull(key)) return fallback
        return o.opt(key) as? Boolean ?: fallback
    }

    private fun optNullableNumber(o: JSONObject, key: String): Number? {
        if (!o.has(key) || o.isNull(key)) return null
        return o.opt(key) as? Number
    }

    private fun optNonNegativeLong(o: JSONObject, key: String, fallback: Long): Long {
        val num = optNullableNumber(o, key) ?: return fallback
        return num.toLong().coerceAtLeast(0L)
    }
}

/**
 * Bounded LRU notification ID allocator so each handoff gets a distinct ID
 * within `[baseId, baseId + capacity)` without flooding Android's notification cap.
 */
class BoundedNotificationIdPool(
    private val baseId: Int,
    private val capacity: Int = DesktopParityPolicy.MAX_HANDOFF_NOTIFICATIONS,
) {
    init {
        require(capacity > 0) { "capacity must be positive" }
    }

    private val lock = Any()
    private val slotsByKey = LinkedHashMap<String, Int>(capacity, 0.75f, true)
    private var nextFreeSlot = 0

    fun allocate(key: String): Int {
        val cleanKey = key.trim().ifEmpty { "_" }
        synchronized(lock) {
            slotsByKey[cleanKey]?.let { existingSlot ->
                return baseId + existingSlot
            }
            val slot = if (nextFreeSlot < capacity) {
                nextFreeSlot++
            } else {
                val eldest = slotsByKey.entries.iterator().next()
                val reused = eldest.value
                slotsByKey.remove(eldest.key)
                reused
            }
            slotsByKey[cleanKey] = slot
            return baseId + slot
        }
    }

    fun clear() {
        synchronized(lock) {
            slotsByKey.clear()
            nextFreeSlot = 0
        }
    }
}

/**
 * Pure-Kotlin state coordinator backing `NodeSession`'s Desktop -> Mobile
 * handoff, media state, and Find-My-Phone locate alert flows.
 */
class DesktopInboundCoordinator {
    data class InboundSnapshot(
        val handoffs: List<ReceivedHandoff> = emptyList(),
        val mediaState: RemoteMediaState? = null,
        val activeLocateAlert: LocateAlertState? = null,
    )

    data class InboundPollResult(
        val snapshot: InboundSnapshot,
        val newHandoffs: List<ReceivedHandoff>,
        val autoOpenHandoffs: List<ReceivedHandoff>,
        val locateStarted: LocateAlertState?,
        val locateStopped: Boolean,
    )

    private val lock = Any()
    private val pendingHandoffs = ArrayList<ReceivedHandoff>()
    private val seenHandoffIds = LinkedHashSet<String>()
    private val autoOpenedHandoffIds = LinkedHashSet<String>()
    private var currentMediaState: RemoteMediaState? = null
    private var currentLocateAlert: LocateAlertState? = null

    fun snapshot(): InboundSnapshot = synchronized(lock) {
        InboundSnapshot(
            handoffs = pendingHandoffs.toList(),
            mediaState = currentMediaState,
            activeLocateAlert = currentLocateAlert,
        )
    }

    fun ingestPoll(
        handoffs: List<ReceivedHandoff>,
        mediaState: RemoteMediaState?,
        locateEvents: List<LocateEvent>,
        sessionConnected: Boolean,
        allowAutoOpenInForeground: Boolean,
        nowElapsedMs: Long = 0L,
    ): InboundPollResult = synchronized(lock) {
        val newlyAdded = ArrayList<ReceivedHandoff>()
        val autoOpenTargets = ArrayList<ReceivedHandoff>()

        for (raw in handoffs) {
            val cleanId = raw.id.trim()
            val validUrl = DesktopParityPolicy.validateInboundHttpUrl(raw.url)
            if (cleanId.isEmpty() || validUrl == null) continue
            if (cleanId in seenHandoffIds) continue

            rememberBounded(seenHandoffIds, cleanId, DesktopParityPolicy.MAX_TRACKED_HANDOFF_IDS)
            val sanitized = raw.copy(
                id = cleanId,
                url = validUrl,
                title = ShareIntentPolicy.sanitizeHandoffTitle(raw.title),
            )
            pendingHandoffs.removeAll { it.id == cleanId }
            pendingHandoffs.add(0, sanitized)
            while (pendingHandoffs.size > DesktopParityPolicy.MAX_PENDING_HANDOFFS) {
                pendingHandoffs.removeAt(pendingHandoffs.lastIndex)
            }
            newlyAdded.add(sanitized)

            if (allowAutoOpenInForeground && sanitized.autoOpen && cleanId !in autoOpenedHandoffIds) {
                rememberBounded(
                    autoOpenedHandoffIds,
                    cleanId,
                    DesktopParityPolicy.MAX_TRACKED_HANDOFF_IDS,
                )
                autoOpenTargets.add(sanitized)
            }
        }

        currentMediaState = if (sessionConnected) mediaState else null

        val locateReduction = DesktopParityPolicy.reduceLocateEvents(
            current = currentLocateAlert,
            events = locateEvents,
            nowElapsedMs = nowElapsedMs,
        )
        currentLocateAlert = locateReduction.nextAlert

        InboundPollResult(
            snapshot = InboundSnapshot(
                handoffs = pendingHandoffs.toList(),
                mediaState = currentMediaState,
                activeLocateAlert = currentLocateAlert,
            ),
            newHandoffs = newlyAdded,
            autoOpenHandoffs = autoOpenTargets,
            locateStarted = locateReduction.startedAlert,
            locateStopped = locateReduction.stopped,
        )
    }

    fun dismissHandoff(id: String): InboundSnapshot = synchronized(lock) {
        val cleanId = id.trim()
        if (cleanId.isNotEmpty()) {
            pendingHandoffs.removeAll { it.id == cleanId }
        }
        InboundSnapshot(
            handoffs = pendingHandoffs.toList(),
            mediaState = currentMediaState,
            activeLocateAlert = currentLocateAlert,
        )
    }

    fun clearAllHandoffs(): InboundSnapshot = synchronized(lock) {
        pendingHandoffs.clear()
        InboundSnapshot(
            handoffs = emptyList(),
            mediaState = currentMediaState,
            activeLocateAlert = currentLocateAlert,
        )
    }

    fun dismissLocateAlert(requestId: String? = null): Pair<Boolean, InboundSnapshot> = synchronized(lock) {
        val active = currentLocateAlert
        val cleanReqId = requestId?.trim().orEmpty()
        val cleared = active != null && (cleanReqId.isEmpty() || cleanReqId == active.requestId)
        if (cleared) {
            currentLocateAlert = null
        }
        cleared to InboundSnapshot(
            handoffs = pendingHandoffs.toList(),
            mediaState = currentMediaState,
            activeLocateAlert = currentLocateAlert,
        )
    }

    fun clearMediaState(): InboundSnapshot = synchronized(lock) {
        currentMediaState = null
        InboundSnapshot(
            handoffs = pendingHandoffs.toList(),
            mediaState = null,
            activeLocateAlert = currentLocateAlert,
        )
    }

    fun resetTransientState(): InboundSnapshot = synchronized(lock) {
        pendingHandoffs.clear()
        seenHandoffIds.clear()
        autoOpenedHandoffIds.clear()
        currentMediaState = null
        currentLocateAlert = null
        InboundSnapshot()
    }

    private fun rememberBounded(set: LinkedHashSet<String>, id: String, cap: Int) {
        if (set.contains(id)) return
        while (set.size >= cap) {
            val it = set.iterator()
            if (!it.hasNext()) break
            it.next()
            it.remove()
        }
        set.add(id)
    }
}
