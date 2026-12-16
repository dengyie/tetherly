package app.tetherly

import android.content.Context
import java.io.File
import java.util.ArrayDeque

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

    @Volatile
    private var deviceId: String = ""

    init {
        try {
            val resolved = NativeBridge.localDeviceId(dataDir.absolutePath)
            if (resolved.isNotEmpty()) {
                deviceId = resolved
            }
        } catch (_: Throwable) {
        }
    }

    @Volatile
    private var started: Boolean = false

    @Volatile
    var lastRemoteClipText: String = ""

    @Volatile
    var lastSentClipText: String = ""

    private val queueLock = Any()
    private val bufferedPullRequests = ArrayDeque<PullMirrorRequest>()
    private val bufferedReceivedFiles = ArrayDeque<ReceivedFile>()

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
        if (started) return
        start()
    }

    fun start() {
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

    fun attachHost(host: SavedHost, pin: String = ""): String {
        if (!NativeBridge.ensureLoaded()) return "libtetherly_android.so 未加载(需 cargo-ndk 构建)"
        return onAttachResult(NativeBridge.attachHost(dataDir.absolutePath, host, pin))
    }

    fun startMulti(addrs: List<String>, port: Int, pin: String): String {
        if (!NativeBridge.ensureLoaded()) return "libtetherly_android.so 未加载(需 cargo-ndk 构建)"
        return onAttachResult(NativeBridge.attachMulti(dataDir.absolutePath, addrs, port, pin))
    }

    private fun onAttachResult(err: String): String {
        if (err.isEmpty()) {
            deviceId = NativeBridge.deviceId()
            started = true
            networkMonitor.start()
        }
        return err
    }

    fun listHosts(): List<SavedHost> = NativeBridge.listHosts(dataDir.absolutePath)

    fun saveHost(host: SavedHost): String = NativeBridge.saveHost(dataDir.absolutePath, host)

    fun deleteHost(id: String): String = NativeBridge.deleteHost(dataDir.absolutePath, id)

    fun parsePairUri(uri: String): PairUriResult = NativeBridge.parsePairUri(uri)

    fun sendClip(text: String): Boolean {
        if (text.isEmpty()) return false
        lastSentClipText = text
        return NativeBridge.sendClip(text)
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

    fun cancelFileTransfer(transferId: String): Boolean = NativeBridge.cancelFileTransfer(transferId)

    fun stop() {
        started = false
        networkMonitor.stop()
        NativeBridge.stop()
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
