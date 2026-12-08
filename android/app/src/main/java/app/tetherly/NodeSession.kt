package app.tetherly

import android.content.Context
import java.io.File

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

    @Volatile
    private var deviceId: String = ""

    @Volatile
    private var started: Boolean = false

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
        val err = NativeBridge.attach(dataDir.absolutePath, addr.first, addr.second, prefs.pin)
        if (err.isEmpty()) {
            deviceId = NativeBridge.deviceId()
            started = true
        }
    }

    fun attachHost(host: SavedHost, pin: String = ""): String {
        if (!NativeBridge.ensureLoaded()) return "libtetherly_android.so 未加载(需 cargo-ndk 构建)"
        val err = NativeBridge.attachHost(dataDir.absolutePath, host, pin)
        if (err.isEmpty()) {
            deviceId = NativeBridge.deviceId()
            started = true
        }
        return err
    }

    fun startMulti(addrs: List<String>, port: Int, pin: String): String {
        if (!NativeBridge.ensureLoaded()) return "libtetherly_android.so 未加载(需 cargo-ndk 构建)"
        val err = NativeBridge.attachMulti(dataDir.absolutePath, addrs, port, pin)
        if (err.isEmpty()) {
            deviceId = NativeBridge.deviceId()
            started = true
        }
        return err
    }

    fun listHosts(): List<SavedHost> = NativeBridge.listHosts(dataDir.absolutePath)

    fun saveHost(host: SavedHost): String = NativeBridge.saveHost(dataDir.absolutePath, host)

    fun deleteHost(id: String): String = NativeBridge.deleteHost(dataDir.absolutePath, id)

    fun parsePairUri(uri: String): PairUriResult = NativeBridge.parsePairUri(uri)

    fun sendClip(text: String): Boolean = NativeBridge.sendClip(text)

    fun takeClips(): List<String> = NativeBridge.takeClips()

    fun takePullMirrorRequests(): List<PullMirrorRequest> = NativeBridge.takePullMirrorRequests()

    fun peerPlatform(): String = NativeBridge.peerPlatform()

    fun activeAddr(): String = NativeBridge.activeAddr()

    fun routeKind(): String = NativeBridge.routeKind()

    fun stop() {
        started = false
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
