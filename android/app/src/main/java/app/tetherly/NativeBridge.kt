package app.tetherly

import android.os.Build
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/**
 * Loads `libtetherly_android.so` (crates/tetherly-android, cargo-ndk arm64-v8a)
 * and forwards to it. Everything cryptographic — real Ed25519 identity from
 * persisted secrets, SPAKE2 pairing, Noise IK, `notify.push` framing, multi-host
 * routing, remote desktop, and reverse mirroring — happens in Rust.
 */
object NativeBridge {
    @Volatile
    var isLoaded: Boolean = false
        private set

    fun ensureLoaded(): Boolean {
        if (isLoaded) return true
        isLoaded = try {
            System.loadLibrary("tetherly_android")
            true
        } catch (_: UnsatisfiedLinkError) {
            false
        }
        return isLoaded
    }

    fun friendlyDeviceName(): String = cleanDeviceName(Build.MODEL)

    fun cleanDeviceName(model: String?): String =
        model?.trim()?.takeIf { it.isNotEmpty() } ?: "Android"

    fun localDeviceId(dataDir: String): String {
        if (!ensureLoaded()) return ""
        return safeString { nativeLocalDeviceId(dataDir) }
    }

    /** Start/replace the session. Returns "" on success, else an error string. */
    fun attach(dataDir: String, host: String, port: Int, pin: String): String {
        if (!ensureLoaded()) return "libtetherly_android.so 未加载(需 cargo-ndk 构建)"
        return try {
            nativeAttach(dataDir, host, port, pin, friendlyDeviceName())
        } catch (t: Throwable) {
            "native attach 失败:${t.message}"
        }
    }

    /** Start/replace session using a SavedHost (direct failover to blind relay). */
    fun attachHost(dataDir: String, host: SavedHost, pin: String = ""): String {
        if (!ensureLoaded()) return "libtetherly_android.so 未加载(需 cargo-ndk 构建)"
        return try {
            nativeAttachHost(dataDir, savedHostToJson(host), pin, friendlyDeviceName())
        } catch (t: Throwable) {
            "native attachHost 失败:${t.message}"
        }
    }

    /** Start/replace session trying multiple candidate addresses in priority order. */
    fun attachMulti(dataDir: String, addrs: List<String>, port: Int, pin: String): String {
        if (!ensureLoaded()) return "libtetherly_android.so 未加载(需 cargo-ndk 构建)"
        val addrsCsv = addrs.map { it.trim() }.filter { it.isNotEmpty() }.joinToString(",")
        return try {
            nativeAttachMulti(dataDir, addrsCsv, port, pin, friendlyDeviceName())
        } catch (t: Throwable) {
            "native attachMulti 失败:${t.message}"
        }
    }

    fun sendNotify(n: PhoneNotify) {
        if (!isLoaded) return
        try {
            nativeSendNotify(n.uid, n.appId, n.appName, n.title, n.body, n.ts)
        } catch (_: Throwable) {
            // dropped; the session loop will surface the state
        }
    }

    fun deviceId(): String = if (isLoaded) safeString { nativeDeviceId() } else ""
    fun idPk(): ByteArray = if (isLoaded) safeBytes { nativeIdPk() } else ByteArray(0)
    fun state(): Int = if (isLoaded) safeInt(-1) { nativeState() } else -1
    fun lastError(): String = if (isLoaded) safeString { nativeLastError() } else ""

    /**
     * Quick replies typed on the desktop since the last call, drained exactly
     * once. The `text` is user content: never log it. Parsing is best-effort —
     * a malformed payload yields an empty list rather than a crash.
     */
    fun takeReplies(): List<PhoneReply> {
        if (!isLoaded) return emptyList()
        val json = safeString { nativeTakeReplies() }
        if (json.isEmpty()) return emptyList()
        return try {
            val arr = JSONArray(json)
            (0 until arr.length()).map { i ->
                val o = arr.getJSONObject(i)
                PhoneReply(
                    uid = o.optString("uid"),
                    appId = o.optString("app_id"),
                    text = o.optString("text"),
                )
            }
        } catch (_: JSONException) {
            emptyList()
        }
    }

    fun stop() {
        if (isLoaded) {
            try {
                nativeStop()
            } catch (_: Throwable) {
            }
        }
    }

    fun parsePairUri(uri: String): PairUriResult {
        if (!ensureLoaded()) {
            return PairUriResult(
                ok = false,
                addrs = emptyList(),
                port = 45717,
                pin = "",
                name = "",
                error = "libtetherly_android.so 未加载",
            )
        }
        val json = safeString { nativeParsePairUri(uri) }
        if (json.isEmpty()) {
            return PairUriResult(
                ok = false,
                addrs = emptyList(),
                port = 45717,
                pin = "",
                name = "",
                error = "空解析结果",
            )
        }
        return try {
            val o = JSONObject(json)
            PairUriResult(
                ok = o.optBoolean("ok", false),
                addrs = jsonStringList(o.optJSONArray("addrs")),
                port = o.optInt("port", 45717),
                pin = o.optString("pin", ""),
                name = o.optString("name", ""),
                relayServer = optNullableString(o, "relay_server"),
                relayToken = optNullableString(o, "relay_token"),
                deviceId = optNullableString(o, "device_id"),
                error = o.optString("error", ""),
            )
        } catch (e: JSONException) {
            PairUriResult(
                ok = false,
                addrs = emptyList(),
                port = 45717,
                pin = "",
                name = "",
                error = e.message ?: "JSON 解析失败",
            )
        }
    }

    fun listHosts(dataDir: String): List<SavedHost> {
        if (!ensureLoaded()) return emptyList()
        val json = safeString { nativeListHosts(dataDir) }
        if (json.isEmpty()) return emptyList()
        return try {
            val arr = JSONArray(json)
            (0 until arr.length()).mapNotNull { i ->
                val o = arr.optJSONObject(i) ?: return@mapNotNull null
                SavedHost(
                    id = o.optString("id"),
                    name = o.optString("name"),
                    addrs = jsonStringList(o.optJSONArray("addrs")),
                    port = o.optInt("port", 45717),
                    lastAddr = optNullableString(o, "last_addr"),
                    deviceId = optNullableString(o, "device_id"),
                    autoConnect = o.optBoolean("auto_connect", true),
                    relayServer = optNullableString(o, "relay_server"),
                    relayToken = optNullableString(o, "relay_token"),
                )
            }
        } catch (_: JSONException) {
            emptyList()
        }
    }

    fun saveHost(dataDir: String, host: SavedHost): String {
        if (!ensureLoaded()) return "libtetherly_android.so 未加载"
        return try {
            nativeSaveHost(dataDir, savedHostToJson(host))
        } catch (t: Throwable) {
            t.message ?: "saveHost 失败"
        }
    }

    private fun savedHostToJson(host: SavedHost): String =
        JSONObject().apply {
            put("id", host.id)
            put("name", host.name)
            put("addrs", JSONArray(host.addrs))
            put("port", host.port)
            put("last_addr", host.lastAddr ?: JSONObject.NULL)
            put("device_id", host.deviceId ?: JSONObject.NULL)
            put("auto_connect", host.autoConnect)
            put("relay_server", host.relayServer ?: JSONObject.NULL)
            put("relay_token", host.relayToken ?: JSONObject.NULL)
        }.toString()

    fun deleteHost(dataDir: String, hostId: String): String {
        if (!ensureLoaded()) return "libtetherly_android.so 未加载"
        return try {
            nativeDeleteHost(dataDir, hostId)
        } catch (t: Throwable) {
            t.message ?: "deleteHost 失败"
        }
    }

    fun sendClip(text: String): Boolean {
        if (!isLoaded) return false
        return try {
            nativeSendClip(text)
        } catch (_: Throwable) {
            false
        }
    }

    /** Inbound clipboard items. Never log clipboard text. */
    fun takeClips(): List<String> {
        if (!isLoaded) return emptyList()
        val json = safeString { nativeTakeClips() }
        if (json.isEmpty()) return emptyList()
        return try {
            jsonStringList(JSONArray(json))
        } catch (_: JSONException) {
            emptyList()
        }
    }

    fun takePullMirrorRequests(): List<PullMirrorRequest> {
        if (!isLoaded) return emptyList()
        val json = safeString { nativeTakePullMirrorRequests() }
        if (json.isEmpty()) return emptyList()
        return try {
            val arr = JSONArray(json)
            (0 until arr.length()).mapNotNull { i ->
                val o = arr.optJSONObject(i) ?: return@mapNotNull null
                PullMirrorRequest(
                    sessionId = o.optString("session_id"),
                    clientDeviceId = o.optString("client_device_id"),
                    allowControl = o.optBoolean("allow_control", true),
                    timestampMs = o.optLong("timestamp_ms", 0L),
                )
            }
        } catch (_: JSONException) {
            emptyList()
        }
    }

    fun takeReceivedFiles(): List<ReceivedFile> {
        if (!isLoaded) return emptyList()
        val json = safeString { nativeTakeReceivedFiles() }
        if (json.isEmpty()) return emptyList()
        return try {
            val arr = JSONArray(json)
            (0 until arr.length()).mapNotNull { i ->
                val o = arr.optJSONObject(i) ?: return@mapNotNull null
                val path = o.optString("path")
                if (path.isEmpty()) return@mapNotNull null
                ReceivedFile(
                    id = o.optString("id"),
                    name = o.optString("name"),
                    path = path,
                    size = o.optLong("size", 0L),
                    isApk = o.optBoolean("is_apk", false),
                )
            }
        } catch (_: JSONException) {
            emptyList()
        }
    }

    fun rejectPullMirror(sessionId: String, reason: String = "rejected"): Boolean {
        if (!isLoaded) return false
        return try {
            nativeRejectPullMirror(sessionId, reason)
        } catch (_: Throwable) {
            false
        }
    }

    fun peerPlatform(): String = if (isLoaded) safeString { nativePeerPlatform() } else ""
    fun activeAddr(): String = if (isLoaded) safeString { nativeActiveAddr() } else ""
    fun routeKind(): String = if (isLoaded) safeString { nativeRouteKind() } else ""
    fun rttMs(): Int = if (isLoaded) safeInt(-1) { nativeRttMs() } else -1

    fun onNetworkChanged() {
        if (!isLoaded) return
        try {
            nativeOnNetworkChanged()
        } catch (_: Throwable) {
        }
    }

    fun fileTransfers(): List<FileTransferStatus> {
        if (!isLoaded) return emptyList()
        val json = safeString { nativeFileTransfersJson() }
        return InboxFilePolicy.parseFileTransfersJson(json)
    }

    fun cancelFileTransfer(transferId: String): Boolean {
        if (!isLoaded) return false
        val clean = transferId.trim()
        if (clean.isEmpty()) return false
        return try {
            nativeCancelFileTransfer(clean)
        } catch (_: Throwable) {
            false
        }
    }

    fun sendFile(path: String, displayName: String = ""): SendFileResult {
        if (!isLoaded) {
            return SendFileResult(
                ok = false,
                transferId = "",
                error = "native library not loaded",
            )
        }
        val cleanPath = path.trim()
        if (cleanPath.isEmpty()) {
            return SendFileResult(
                ok = false,
                transferId = "",
                error = "path must not be empty",
            )
        }
        return try {
            parseSendFileResultJson(nativeSendFile(cleanPath, displayName.trim()))
        } catch (t: Throwable) {
            SendFileResult(
                ok = false,
                transferId = "",
                error = t.message ?: "sendFile 失败",
            )
        }
    }

    internal fun parseSendFileResultJson(json: String): SendFileResult {
        val trimmed = json.trim()
        if (trimmed.isEmpty()) {
            return SendFileResult(ok = false, transferId = "", error = "empty native response")
        }
        return try {
            val o = JSONObject(trimmed)
            val ok = o.optBoolean("ok", false)
            val transferId = if (o.isNull("transfer_id")) "" else o.optString("transfer_id", "").trim()
            val error = if (o.isNull("error")) "" else o.optString("error", "").trim()
            if (ok) {
                SendFileResult(ok = true, transferId = transferId, error = error)
            } else {
                SendFileResult(
                    ok = false,
                    transferId = transferId,
                    error = error.ifEmpty { "sendFile failed" },
                )
            }
        } catch (e: JSONException) {
            SendFileResult(
                ok = false,
                transferId = "",
                error = e.message ?: "invalid JSON response",
            )
        }
    }

    fun sendHandoff(url: String, title: String = ""): Boolean {
        if (!isLoaded) return false
        val validUrl = when (val v = ShareIntentPolicy.validateHandoffUrl(url)) {
            is ShareIntentPolicy.UrlValidationResult.Valid -> v.url
            is ShareIntentPolicy.UrlValidationResult.Invalid -> return false
        }
        val cleanTitle = ShareIntentPolicy.sanitizeHandoffTitle(title)
        return try {
            nativeSendHandoff(validUrl, cleanTitle)
        } catch (_: Throwable) {
            false
        }
    }

    fun sendMediaCommand(command: String): Boolean {
        if (!isLoaded) return false
        val norm = ShareIntentPolicy.normalizeMediaCommand(command) ?: return false
        return try {
            nativeSendMediaCommand(norm)
        } catch (_: Throwable) {
            false
        }
    }

    fun takeHandoffsJson(): String {
        if (!isLoaded) return "[]"
        return safeString { nativeTakeHandoffs() }.ifBlank { "[]" }
    }

    fun takeHandoffs(): List<ReceivedHandoff> =
        DesktopParityPolicy.parseHandoffsJson(takeHandoffsJson())

    fun mediaStateJson(): String {
        if (!isLoaded) return ""
        return safeString { nativeMediaState() }
    }

    fun mediaState(): RemoteMediaState? =
        DesktopParityPolicy.parseMediaStateJson(mediaStateJson())

    fun takeLocateEventsJson(): String {
        if (!isLoaded) return "[]"
        return safeString { nativeTakeLocateEvents() }.ifBlank { "[]" }
    }

    fun takeLocateEvents(): List<LocateEvent> =
        DesktopParityPolicy.parseLocateEventsJson(takeLocateEventsJson())

    fun setRdAudioEnabled(enabled: Boolean) {
        if (!isLoaded) return
        try {
            nativeRdSetAudioEnabled(enabled)
        } catch (_: Throwable) {
        }
    }

    fun rdStart(preset: String = "smooth"): String {
        if (!ensureLoaded()) return "libtetherly_android.so 未加载"
        return try {
            nativeRdStart(preset)
        } catch (t: Throwable) {
            t.message ?: "rdStart 失败"
        }
    }

    fun rdStop() {
        if (isLoaded) {
            try {
                nativeRdStop()
            } catch (_: Throwable) {
            }
        }
    }

    fun rdState(): Int = if (isLoaded) safeInt(-1) { nativeRdState() } else -1
    fun rdLastError(): String = if (isLoaded) safeString { nativeRdLastError() } else ""

    fun rdScreenSize(): Pair<Int, Int> {
        if (!isLoaded) return 0 to 0
        val packed = try {
            nativeRdScreenSize()
        } catch (_: Throwable) {
            return 0 to 0
        }
        val w = (packed ushr 32).toInt()
        val h = (packed and 0xFFFF_FFFFL).toInt()
        return w to h
    }

    fun rdDisplays(): DisplaysSnapshot? {
        if (!isLoaded) return null
        val json = safeString { nativeRdDisplays() }
        if (json.isEmpty()) return null
        return try {
            val o = JSONObject(json)
            val arr = o.optJSONArray("displays") ?: JSONArray()
            val list = (0 until arr.length()).mapNotNull { i ->
                val d = arr.optJSONObject(i) ?: return@mapNotNull null
                DisplayInfo(
                    id = d.optInt("id", 0),
                    name = d.optString("name", ""),
                    width = d.optInt("width", 0),
                    height = d.optInt("height", 0),
                    scalePct = d.optInt("scale_pct", 100),
                    isPrimary = d.optBoolean("is_primary", false),
                    isVirtual = d.optBoolean("is_virtual", false),
                )
            }
            DisplaysSnapshot(
                activeDisplayId = o.optInt("active_display_id", 0),
                displays = list,
            )
        } catch (_: JSONException) {
            null
        }
    }

    fun rdPollH264(afterGen: Long, timeoutMs: Int): H264Packet? {
        if (!isLoaded) return null
        val raw = safeBytes { nativeRdPollH264(afterGen, timeoutMs) }
        if (raw.isEmpty()) return null
        return VideoCodecUtil.parseH264Packet(raw)
    }

    fun rdPollAudio(afterGen: Long, timeoutMs: Int): AudioPacket? {
        if (!isLoaded) return null
        val raw = try {
            nativeRdPollAudio(afterGen, timeoutMs)
        } catch (_: Throwable) {
            null
        } ?: return null
        if (raw.isEmpty()) return null
        return parseAudioPacket(raw)
    }

    fun rdSwitchDisplay(displayId: Int) {
        if (!isLoaded) return
        try {
            nativeRdSwitchDisplay(displayId)
        } catch (_: Throwable) {
        }
    }

    fun rdSetPreset(preset: String) {
        if (!isLoaded) return
        try {
            nativeRdSetPreset(preset)
        } catch (_: Throwable) {
        }
    }

    fun rdRequestKeyframe() {
        if (!isLoaded) return
        try {
            nativeRdRequestKeyframe()
        } catch (_: Throwable) {
        }
    }

    fun rdSendMove(x: Int, y: Int) {
        if (!isLoaded) return
        try {
            nativeRdSendMove(x, y)
        } catch (_: Throwable) {
        }
    }

    fun rdSendButton(mask: Int, down: Boolean) {
        if (!isLoaded) return
        try {
            nativeRdSendButton(mask, down)
        } catch (_: Throwable) {
        }
    }

    fun rdSendWheel(dx: Int, dy: Int) {
        if (!isLoaded) return
        try {
            nativeRdSendWheel(dx, dy)
        } catch (_: Throwable) {
        }
    }

    fun rdSendKey(vkCode: Int, down: Boolean, mods: Int) {
        if (!isLoaded) return
        try {
            nativeRdSendKey(vkCode, down, mods)
        } catch (_: Throwable) {
        }
    }

    /** Sends Unicode text to desktop. Never log `text`. */
    fun rdSendText(text: String) {
        if (!isLoaded) return
        try {
            nativeRdSendText(text)
        } catch (_: Throwable) {
        }
    }

    fun mirrorStart(
        width: Int,
        height: Int,
        allowControl: Boolean,
        pullSessionId: String = "",
    ): String {
        if (!ensureLoaded()) return "libtetherly_android.so 未加载"
        return try {
            nativeMirrorStart(width, height, allowControl, pullSessionId)
        } catch (t: Throwable) {
            t.message ?: "mirrorStart 失败"
        }
    }

    fun mirrorStop() {
        if (isLoaded) {
            try {
                nativeMirrorStop()
            } catch (_: Throwable) {
            }
        }
    }

    fun mirrorState(): Int = if (isLoaded) safeInt(-1) { nativeMirrorState() } else -1
    fun mirrorLastError(): String = if (isLoaded) safeString { nativeMirrorLastError() } else ""

    fun mirrorPushH264(width: Int, height: Int, isIdr: Boolean, annexB: ByteArray): Boolean {
        if (!isLoaded) return false
        return try {
            nativeMirrorPushH264(width, height, isIdr, annexB)
        } catch (_: Throwable) {
            false
        }
    }

    fun mirrorPushAudio(ptsUs: Long, sampleRate: Int, channels: Int, pcm: ByteArray): Boolean {
        if (!isLoaded || pcm.isEmpty()) return false
        return try {
            nativeMirrorPushAudio(ptsUs, sampleRate, channels, pcm)
        } catch (_: Throwable) {
            false
        }
    }

    fun mirrorTakeDirective(): EncoderDirective? {
        if (!isLoaded) return null
        val json = safeString { nativeMirrorTakeDirective() }
        if (json.isEmpty()) return null
        return try {
            val o = JSONObject(json)
            EncoderDirective(
                requestIdr = o.optBoolean("request_idr", false),
                bitrateKbps = optNullableInt(o, "bitrate_kbps"),
                fps = optNullableInt(o, "fps"),
                scalePct = optNullableInt(o, "scale_pct"),
                stop = o.optBoolean("stop", false),
            )
        } catch (_: JSONException) {
            null
        }
    }

    /** Drains reverse-control input events for Android injection. Never logs text/unicode. */
    fun mirrorTakeInputs(): List<RemoteInputCmd> {
        if (!isLoaded) return emptyList()
        val json = safeString { nativeMirrorTakeInputs() }
        if (json.isEmpty()) return emptyList()
        return try {
            val arr = JSONArray(json)
            (0 until arr.length()).mapNotNull { i ->
                val o = arr.optJSONObject(i) ?: return@mapNotNull null
                when (o.optString("kind")) {
                    "move" -> RemoteInputCmd.Move(
                        x = o.optInt("x", 0),
                        y = o.optInt("y", 0),
                    )
                    "button" -> RemoteInputCmd.Button(
                        mask = o.optInt("mask", 0),
                        down = o.optBoolean("down", false),
                    )
                    "wheel" -> RemoteInputCmd.Wheel(
                        dx = o.optInt("dx", 0),
                        dy = o.optInt("dy", 0),
                    )
                    "key" -> RemoteInputCmd.Key(
                        code = o.optInt("code", 0),
                        down = o.optBoolean("down", false),
                        mods = o.optInt("mods", 0),
                    )
                    "unicode" -> RemoteInputCmd.Unicode(
                        codepoint = o.optInt("codepoint", 0),
                    )
                    "touch" -> RemoteInputCmd.Touch(
                        pointerId = o.optInt("pointer_id", 0),
                        action = o.optInt("action", 0),
                        x = o.optInt("x", 0),
                        y = o.optInt("y", 0),
                        pressure = o.optInt("pressure", 0),
                    )
                    "device_action" -> RemoteInputCmd.DeviceAction(
                        action = o.optInt("action", 0),
                    )
                    "enter" -> RemoteInputCmd.Enter
                    "leave" -> RemoteInputCmd.Leave
                    else -> null
                }
            }
        } catch (_: JSONException) {
            emptyList()
        }
    }

    /** true when the peer address string parses; the Rust side validates too. */
    fun splitAddr(addr: String): Pair<String, Int>? {
        val i = addr.lastIndexOf(':')
        if (i <= 0) return null
        val host = addr.substring(0, i)
        val port = addr.substring(i + 1).toIntOrNull() ?: return null
        if (port !in 1..65535) return null
        return host to port
    }

    private fun jsonStringList(arr: JSONArray?): List<String> {
        if (arr == null) return emptyList()
        return (0 until arr.length()).mapNotNull { idx ->
            if (arr.isNull(idx)) null else arr.optString(idx)
        }
    }

    private fun optNullableString(o: JSONObject, key: String): String? {
        if (!o.has(key) || o.isNull(key)) return null
        return o.optString(key).takeIf { it.isNotEmpty() }
    }

    private fun optNullableInt(o: JSONObject, key: String): Int? {
        if (!o.has(key) || o.isNull(key)) return null
        return o.optInt(key)
    }

    private inline fun safeString(block: () -> String): String =
        try {
            block()
        } catch (_: Throwable) {
            ""
        }

    private inline fun safeBytes(block: () -> ByteArray): ByteArray =
        try {
            block()
        } catch (_: Throwable) {
            ByteArray(0)
        }

    private inline fun safeInt(fallback: Int, block: () -> Int): Int =
        try {
            block()
        } catch (_: Throwable) {
            fallback
        }

    private external fun nativeAttach(
        dataDir: String,
        host: String,
        port: Int,
        pin: String,
        deviceName: String,
    ): String

    private external fun nativeAttachMulti(
        dataDir: String,
        addrsCsv: String,
        port: Int,
        pin: String,
        deviceName: String,
    ): String

    private external fun nativeAttachHost(
        dataDir: String,
        hostJson: String,
        pin: String,
        deviceName: String,
    ): String

    private external fun nativeLocalDeviceId(dataDir: String): String

    private external fun nativeSendNotify(
        uid: String,
        appId: String,
        appName: String,
        title: String,
        body: String,
        ts: Long,
    )

    private external fun nativeDeviceId(): String
    private external fun nativeIdPk(): ByteArray
    private external fun nativeState(): Int
    private external fun nativeLastError(): String
    private external fun nativeTakeReplies(): String
    private external fun nativeStop()

    private external fun nativeParsePairUri(uri: String): String
    private external fun nativeListHosts(dataDir: String): String
    private external fun nativeSaveHost(dataDir: String, hostJson: String): String
    private external fun nativeDeleteHost(dataDir: String, hostId: String): String
    private external fun nativeSendClip(text: String): Boolean
    private external fun nativeTakeClips(): String
    private external fun nativeTakePullMirrorRequests(): String
    private external fun nativeTakeReceivedFiles(): String
    private external fun nativeRejectPullMirror(sessionId: String, reason: String): Boolean
    private external fun nativePeerPlatform(): String
    private external fun nativeActiveAddr(): String
    private external fun nativeRouteKind(): String
    private external fun nativeRttMs(): Int
    private external fun nativeOnNetworkChanged()
    private external fun nativeFileTransfersJson(): String
    private external fun nativeCancelFileTransfer(transferId: String): Boolean
    private external fun nativeSendFile(path: String, displayName: String): String
    private external fun nativeSendHandoff(url: String, title: String): Boolean
    private external fun nativeSendMediaCommand(command: String): Boolean
    private external fun nativeTakeHandoffs(): String
    private external fun nativeMediaState(): String
    private external fun nativeTakeLocateEvents(): String
    private external fun nativeRdSetAudioEnabled(enabled: Boolean)

    private external fun nativeRdStart(preset: String): String
    private external fun nativeRdStop()
    private external fun nativeRdState(): Int
    private external fun nativeRdLastError(): String
    private external fun nativeRdScreenSize(): Long
    private external fun nativeRdDisplays(): String
    private external fun nativeRdPollH264(afterGen: Long, timeoutMs: Int): ByteArray
    private external fun nativeRdPollAudio(afterGen: Long, timeoutMs: Int): ByteArray?
    private external fun nativeRdSwitchDisplay(displayId: Int)
    private external fun nativeRdSetPreset(preset: String)
    private external fun nativeRdRequestKeyframe()
    private external fun nativeRdSendMove(x: Int, y: Int)
    private external fun nativeRdSendButton(mask: Int, down: Boolean)
    private external fun nativeRdSendWheel(dx: Int, dy: Int)
    private external fun nativeRdSendKey(vkCode: Int, down: Boolean, mods: Int)
    private external fun nativeRdSendText(text: String)

    private external fun nativeMirrorStart(
        width: Int,
        height: Int,
        allowControl: Boolean,
        pullSessionId: String,
    ): String

    private external fun nativeMirrorStop()
    private external fun nativeMirrorState(): Int
    private external fun nativeMirrorLastError(): String
    private external fun nativeMirrorPushH264(
        width: Int,
        height: Int,
        isIdr: Boolean,
        annexB: ByteArray,
    ): Boolean

    private external fun nativeMirrorTakeDirective(): String
    private external fun nativeMirrorTakeInputs(): String
    private external fun nativeMirrorPushAudio(
        ptsUs: Long,
        sampleRate: Int,
        channels: Int,
        pcm: ByteArray,
    ): Boolean
}

data class PhoneNotify(
    val uid: String,
    val appId: String,
    val appName: String,
    val title: String,
    val body: String,
    val ts: Long,
)

/**
 * A quick reply typed on the desktop, addressed to one notification. `text` is
 * user content and must not be written to logs.
 */
data class PhoneReply(
    val uid: String,
    val appId: String,
    val text: String,
)

data class SavedHost(
    val id: String,
    val name: String,
    val addrs: List<String>,
    val port: Int,
    val lastAddr: String? = null,
    val deviceId: String? = null,
    val autoConnect: Boolean = true,
    val relayServer: String? = null,
    val relayToken: String? = null,
)

data class PairUriResult(
    val ok: Boolean,
    val addrs: List<String>,
    val port: Int,
    val pin: String,
    val name: String,
    val relayServer: String? = null,
    val relayToken: String? = null,
    val deviceId: String? = null,
    val error: String,
)

data class PullMirrorRequest(
    val sessionId: String,
    val clientDeviceId: String,
    val allowControl: Boolean,
    val timestampMs: Long,
)

data class ReceivedFile(
    val id: String,
    val name: String,
    val path: String,
    val size: Long,
    val isApk: Boolean,
)

data class SendFileResult(
    val ok: Boolean,
    val transferId: String,
    val error: String,
)

data class FileTransferStatus(
    val transferId: String,
    val fileName: String,
    val bytesReceived: Long,
    val totalBytes: Long,
    val state: String,
    val error: String? = null,
    val direction: String = "inbound",
    val bytesTransferred: Long = bytesReceived,
) {
    val isOutbound: Boolean
        get() = direction.equals("outbound", ignoreCase = true)

    val effectiveTransferredBytes: Long
        get() = maxOf(bytesTransferred, bytesReceived).coerceAtLeast(0L)
}

data class DisplayInfo(
    val id: Int,
    val name: String,
    val width: Int,
    val height: Int,
    val scalePct: Int,
    val isPrimary: Boolean,
    val isVirtual: Boolean,
)

data class DisplaysSnapshot(
    val activeDisplayId: Int,
    val displays: List<DisplayInfo>,
)

data class H264Packet(
    val gen: Long,
    val seq: Long,
    val width: Int,
    val height: Int,
    val isIdr: Boolean,
    val isH264: Boolean,
    val discontinuity: Boolean,
    val annexB: ByteArray,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is H264Packet) return false
        return gen == other.gen &&
            seq == other.seq &&
            width == other.width &&
            height == other.height &&
            isIdr == other.isIdr &&
            isH264 == other.isH264 &&
            discontinuity == other.discontinuity &&
            annexB.contentEquals(other.annexB)
    }

    override fun hashCode(): Int {
        var result = gen.hashCode()
        result = 31 * result + seq.hashCode()
        result = 31 * result + width
        result = 31 * result + height
        result = 31 * result + isIdr.hashCode()
        result = 31 * result + isH264.hashCode()
        result = 31 * result + discontinuity.hashCode()
        result = 31 * result + annexB.contentHashCode()
        return result
    }
}

data class EncoderDirective(
    val requestIdr: Boolean,
    val bitrateKbps: Int?,
    val fps: Int?,
    val scalePct: Int?,
    val stop: Boolean,
)

sealed class RemoteInputCmd {
    data class Move(val x: Int, val y: Int) : RemoteInputCmd()
    data class Button(val mask: Int, val down: Boolean) : RemoteInputCmd()
    data class Wheel(val dx: Int, val dy: Int) : RemoteInputCmd()
    data class Key(val code: Int, val down: Boolean, val mods: Int) : RemoteInputCmd()
    data class Unicode(val codepoint: Int) : RemoteInputCmd()
    data class Touch(
        val pointerId: Int,
        val action: Int,
        val x: Int,
        val y: Int,
        val pressure: Int,
    ) : RemoteInputCmd()

    data class DeviceAction(val action: Int) : RemoteInputCmd()
    data object Enter : RemoteInputCmd()
    data object Leave : RemoteInputCmd()
}
