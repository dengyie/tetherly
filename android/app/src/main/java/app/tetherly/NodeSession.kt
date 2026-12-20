package app.tetherly

import android.content.Context
import android.os.SystemClock
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import java.io.File
import java.util.ArrayDeque
import java.util.concurrent.ConcurrentHashMap

/**
 * Android session controller: hands the persisted identity + target addresses
 * to the native layer, which owns the TCP/Noise loops and reconnects
 * internally. This class bridges lifecycle, multi-host persistence, clipboard,
 * and reverse-mirror pull requests.
 *
 * The identity is a real Ed25519 keypair generated and persisted by Rust in
 * app-private storage (`filesDir/tetherly/identity.bin`); Kotlin never handles
 * secret bytes, and never opens a raw TCP itself.
 */
class NodeSession(ctx: Context) {
    private val app = ctx.applicationContext
    private val prefs = Prefs(app)
    private val dataDir = File(app.filesDir, "tetherly").also { it.mkdirs() }
    private val networkMonitor = NetworkTransitionMonitor(app)
    private val ioScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val outboundStagedCache = OutboundStagedCacheTracker()
    val outboundStagedPaths: ConcurrentHashMap<String, String> = ConcurrentHashMap()

    @Volatile
    private var deviceId: String = ""

    init {
        try {
            val resolved = NativeBridge.localDeviceId(dataDir.absolutePath)
            if (resolved.isNotEmpty()) {
                deviceId = resolved
            }
            NativeBridge.setRdAudioEnabled(prefs.rdAudioEnabled)
        } catch (_: Throwable) {
        }
    }

    private val lifecycleLock = Any()

    @Volatile
    private var started: Boolean = false

    val clipboardSyncGuard: ClipboardSyncGuard = ClipboardSyncGuard()

    private val queueLock = Any()
    private val bufferedPullRequests = ArrayDeque<PullMirrorRequest>()
    private val bufferedReceivedFiles = ArrayDeque<ReceivedFile>()
    private val inboundCoordinator = DesktopInboundCoordinator()

    private val _receivedHandoffs = MutableStateFlow<List<ReceivedHandoff>>(emptyList())
    val receivedHandoffs: StateFlow<List<ReceivedHandoff>> = _receivedHandoffs.asStateFlow()

    private val _mediaState = MutableStateFlow<RemoteMediaState?>(null)
    val mediaState: StateFlow<RemoteMediaState?> = _mediaState.asStateFlow()

    private val _activeLocateAlert = MutableStateFlow<LocateAlertState?>(null)
    val activeLocateAlert: StateFlow<LocateAlertState?> = _activeLocateAlert.asStateFlow()

    /** Local device_id, or "unavailable" before the first successful attach. */
    val identity: String
        get() = if (deviceId.isEmpty()) "unavailable" else deviceId

    /**
     * True once the native layer has persisted an identity for this install:
     * a restart can then re-attach without the first-time PIN.
     */
    fun pairedBefore(): Boolean = AutoConnectPolicy.identityPersisted(dataDir)

    /**
     * attach() replaces any previous session internally, but a redundant
     * attach still tears down and redials; callers that may race the
     * listener/foreground path use this idempotent form instead.
     */
    fun ensureStarted() {
        synchronized(lifecycleLock) {
            if (started) return
            start()
        }
    }

    fun start() {
        synchronized(lifecycleLock) {
            if (!NativeBridge.ensureLoaded()) return
            val autoHost = listHosts().firstOrNull { it.autoConnect }
            if (autoHost != null) {
                attachHost(autoHost, prefs.pin)
                return
            }
            val addr = NativeBridge.splitAddr(prefs.desktopAddr) ?: return
            // attach() replaces any previous session internally (the old handle is
            // stopped). device_id is stable across restarts.
            onAttachResult(
                NativeBridge.attach(dataDir.absolutePath, addr.first, addr.second, prefs.pin),
            )
        }
    }

    fun attachHost(host: SavedHost, pin: String = ""): String {
        synchronized(lifecycleLock) {
            if (!NativeBridge.ensureLoaded()) return "libtetherly_android.so 未加载(需 cargo-ndk 构建)"
            return onAttachResult(NativeBridge.attachHost(dataDir.absolutePath, host, pin))
        }
    }

    fun startMulti(addrs: List<String>, port: Int, pin: String): String {
        synchronized(lifecycleLock) {
            if (!NativeBridge.ensureLoaded()) return "libtetherly_android.so 未加载(需 cargo-ndk 构建)"
            return onAttachResult(NativeBridge.attachMulti(dataDir.absolutePath, addrs, port, pin))
        }
    }

    private fun onAttachResult(err: String): String {
        if (err.isEmpty()) {
            deviceId = NativeBridge.deviceId()
            started = true
            publishInboundSnapshot(inboundCoordinator.clearMediaState())
            networkMonitor.start()
        }
        return err
    }

    private fun publishInboundSnapshot(snap: DesktopInboundCoordinator.InboundSnapshot) {
        _receivedHandoffs.value = snap.handoffs
        _mediaState.value = snap.mediaState
        _activeLocateAlert.value = snap.activeLocateAlert
    }

    /**
     * Polls inbound Desktop -> Mobile URL handoffs, media state, and locate events,
     * updates session StateFlows, and deduplicates foreground `auto_open` per handoff ID.
     */
    fun pollInboundDesktopParity(
        inForeground: Boolean,
        nowElapsedMs: Long = SystemClock.elapsedRealtime(),
    ): DesktopInboundCoordinator.InboundPollResult {
        val connected = state() == 2
        val handoffs = NativeBridge.takeHandoffs()
        val media = if (connected) NativeBridge.mediaState() else null
        val locateEvents = NativeBridge.takeLocateEvents()
        val outcome = inboundCoordinator.ingestPoll(
            handoffs = handoffs,
            mediaState = media,
            locateEvents = locateEvents,
            sessionConnected = connected,
            allowAutoOpenInForeground = inForeground,
            nowElapsedMs = nowElapsedMs,
        )
        publishInboundSnapshot(outcome.snapshot)
        return outcome
    }

    fun dismissHandoff(id: String) {
        publishInboundSnapshot(inboundCoordinator.dismissHandoff(id))
    }

    fun clearAllHandoffs() {
        publishInboundSnapshot(inboundCoordinator.clearAllHandoffs())
    }

    fun dismissLocateAlert(requestId: String? = null): Boolean {
        val (cleared, snap) = inboundCoordinator.dismissLocateAlert(requestId)
        publishInboundSnapshot(snap)
        return cleared
    }

    fun listHosts(): List<SavedHost> = NativeBridge.listHosts(dataDir.absolutePath)

    fun saveHost(host: SavedHost): String = NativeBridge.saveHost(dataDir.absolutePath, host)

    fun deleteHost(id: String): String = NativeBridge.deleteHost(dataDir.absolutePath, id)

    fun parsePairUri(uri: String): PairUriResult = NativeBridge.parsePairUri(uri)

    fun shouldSendLocalClip(text: String): Boolean =
        clipboardSyncGuard.shouldSendLocal(text)

    fun tryMarkRemoteClipApplied(text: String): Boolean =
        clipboardSyncGuard.tryBeginRemoteApply(text)

    fun markRemoteClipApplied(text: String) {
        clipboardSyncGuard.recordRemoteApplied(text)
    }

    fun sendClip(text: String): Boolean {
        if (text.isEmpty()) return false
        val sent = NativeBridge.sendClip(text)
        if (sent) {
            clipboardSyncGuard.recordConfirmedSend(text)
        }
        return sent
    }

    fun takeClips(): List<String> = NativeBridge.takeClips()

    fun takePullMirrorRequests(): List<PullMirrorRequest> {
        val native = NativeBridge.takePullMirrorRequests()
        synchronized(queueLock) {
            if (native.isNotEmpty()) {
                for (req in native) {
                    if (bufferedPullRequests.none { it.sessionId == req.sessionId }) {
                        bufferedPullRequests.addLast(req)
                    }
                }
            }
            val out = ArrayList<PullMirrorRequest>(bufferedPullRequests.size)
            while (true) {
                val item = bufferedPullRequests.pollFirst() ?: break
                out.add(item)
            }
            return out
        }
    }

    fun enqueuePullMirrorRequests(reqs: List<PullMirrorRequest>) {
        if (reqs.isEmpty()) return
        synchronized(queueLock) {
            for (req in reqs) {
                if (bufferedPullRequests.none { it.sessionId == req.sessionId }) {
                    bufferedPullRequests.addLast(req)
                }
            }
        }
    }

    fun rejectPullMirror(sessionId: String, reason: String = "rejected"): Boolean =
        NativeBridge.rejectPullMirror(sessionId, reason)

    fun takeReceivedFiles(): List<ReceivedFile> {
        val native = NativeBridge.takeReceivedFiles()
        synchronized(queueLock) {
            if (native.isNotEmpty()) {
                for (file in native) {
                    if (bufferedReceivedFiles.none { it.id == file.id }) {
                        bufferedReceivedFiles.addLast(file)
                    }
                }
            }
            val out = ArrayList<ReceivedFile>(bufferedReceivedFiles.size)
            while (true) {
                val item = bufferedReceivedFiles.pollFirst() ?: break
                out.add(item)
            }
            return out
        }
    }

    fun enqueueReceivedFiles(files: List<ReceivedFile>) {
        if (files.isEmpty()) return
        synchronized(queueLock) {
            for (file in files) {
                if (bufferedReceivedFiles.none { it.id == file.id }) {
                    bufferedReceivedFiles.addLast(file)
                }
            }
        }
    }

    fun peerPlatform(): String = NativeBridge.peerPlatform()

    fun activeAddr(): String = NativeBridge.activeAddr()

    fun routeKind(): String = NativeBridge.routeKind()

    fun rttMs(): Int = NativeBridge.rttMs()

    fun fileTransfers(): List<FileTransferStatus> = NativeBridge.fileTransfers()

    fun activeOutboundStagedPaths(): Set<String> = outboundStagedCache.activePathsSnapshot()

    fun trackOutboundStagedPath(transferId: String, stagedPath: String) {
        val cleanId = transferId.trim()
        val cleanPath = stagedPath.trim()
        if (cleanId.isNotEmpty() && cleanPath.isNotEmpty() &&
            ShareIntentPolicy.isInsideOutboundCache(app.cacheDir, cleanPath)
        ) {
            outboundStagedCache.track(cleanId, cleanPath)
            outboundStagedPaths[cleanId] = cleanPath
        }
    }

    fun reconcileOutboundStagedTransfers(
        transfers: List<FileTransferStatus>,
        protectedQueuePaths: Set<String> = emptySet(),
    ): Int {
        val expired = outboundStagedCache.reconcileTransfers(
            transfers = transfers,
            sessionActive = started,
        )
        syncOutboundPathsMap()
        if (expired.isEmpty()) return 0
        val deletable = expired.filter { it !in protectedQueuePaths }
        return ShareIntentPolicy.deleteOutboundFiles(app.cacheDir, deletable)
    }

    fun deleteOutboundStagedFile(path: String) {
        if (!ShareIntentPolicy.isInsideOutboundCache(app.cacheDir, path)) return
        if (path in outboundStagedCache.activePathsSnapshot()) return
        ioScope.launch {
            ShareIntentPolicy.deleteOutboundFiles(app.cacheDir, listOf(path))
        }
    }

    private fun syncOutboundPathsMap() {
        val current = outboundStagedCache.activeMappingSnapshot()
        outboundStagedPaths.keys.retainAll(current.keys)
        outboundStagedPaths.putAll(current)
    }

    fun cancelFileTransfer(transferId: String): Boolean = NativeBridge.cancelFileTransfer(transferId)

    fun sendFile(path: String, displayName: String = ""): SendFileResult {
        val res = NativeBridge.sendFile(path, displayName)
        if (res.ok && res.transferId.isNotBlank()) {
            trackOutboundStagedPath(res.transferId, path)
        }
        return res
    }

    fun sendHandoff(url: String, title: String = ""): Boolean =
        NativeBridge.sendHandoff(url, title)

    fun sendMediaCommand(command: String): Boolean =
        NativeBridge.sendMediaCommand(command)

    fun setRdAudioEnabled(enabled: Boolean) {
        NativeBridge.setRdAudioEnabled(enabled)
    }

    fun rdStart(preset: String = "smooth", audioEnabled: Boolean = prefs.rdAudioEnabled): String {
        if (!NativeBridge.ensureLoaded()) return "libtetherly_android.so 未加载"
        NativeBridge.setRdAudioEnabled(audioEnabled)
        return NativeBridge.rdStart(preset)
    }

    fun stop() {
        synchronized(lifecycleLock) {
            started = false
            clipboardSyncGuard.reset()
            networkMonitor.stop()
            NativeBridge.stop()
            publishInboundSnapshot(inboundCoordinator.resetTransientState())
            ForegroundKeep.stopLocate(app, null)
            val leftover = outboundStagedCache.clearAll()
            outboundStagedPaths.clear()
            if (leftover.isNotEmpty()) {
                ioScope.launch {
                    ShareIntentPolicy.deleteOutboundFiles(app.cacheDir, leftover)
                }
            }
        }
    }

    /** Cold-start gate: reconnect automatically only after a prior pairing. */
    fun shouldAutoStart(): Boolean =
        AutoConnectPolicy.shouldAutoStart(prefs.desktopAddr, pairedBefore()) ||
            (pairedBefore() && listHosts().any { it.autoConnect })

    fun state(): Int = NativeBridge.state()

    fun lastError(): String = NativeBridge.lastError()

    fun enqueueNotify(n: PhoneNotify) {
        NativeBridge.sendNotify(n)
    }

    /** Quick replies typed on the desktop, drained exactly once. */
    fun takeReplies(): List<PhoneReply> = NativeBridge.takeReplies()
}

/**
 * Thread-safe single-snapshot clipboard echo guard.
 *
 * Tracks only the most recently applied remote clipboard text or confirmed-sent
 * local clipboard text. Because there is a single shared snapshot rather than
 * separate `lastSent` / `lastRemote` fields, an `A -> B -> A` transition in
 * either direction propagates cleanly, and failed local sends leave the
 * snapshot unchanged so subsequent retries succeed.
 */
class ClipboardSyncGuard {
    private val lock = Any()
    private var lastSyncedText: String = ""

    fun currentSnapshot(): String = synchronized(lock) { lastSyncedText }

    fun shouldSendLocal(text: String): Boolean {
        if (text.isEmpty()) return false
        synchronized(lock) {
            return text != lastSyncedText
        }
    }

    fun recordConfirmedSend(text: String) {
        if (text.isEmpty()) return
        synchronized(lock) {
            lastSyncedText = text
        }
    }

    fun shouldApplyRemote(text: String): Boolean {
        if (text.isEmpty()) return false
        synchronized(lock) {
            return text != lastSyncedText
        }
    }

    fun recordRemoteApplied(text: String) {
        if (text.isEmpty()) return
        synchronized(lock) {
            lastSyncedText = text
        }
    }

    fun tryBeginRemoteApply(text: String): Boolean {
        if (text.isEmpty()) return false
        synchronized(lock) {
            if (text == lastSyncedText) return false
            lastSyncedText = text
            return true
        }
    }

    fun reset() {
        synchronized(lock) {
            lastSyncedText = ""
        }
    }
}
