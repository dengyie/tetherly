package app.tetherly

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import android.os.SystemClock

/**
 * Pure-Kotlin network-transition filter and debounce policy (JVM unit-testable).
 *
 * Filters out:
 * - The initial registration callback (`onAvailable` + its paired initial `onCapabilitiesChanged`)
 *   when the monitor starts while a default network is already active.
 * - Stale `onLost` callbacks for previously superseded network handles.
 * - Duplicate `onCapabilitiesChanged` events whose network handle and transport set are unchanged.
 * - Rapid burst flaps within [minIntervalMs] (except offline -> online recovery, which always wakes).
 */
internal class NetworkTransitionPolicy(
    private val minIntervalMs: Long = DEFAULT_MIN_INTERVAL_MS,
) {
    companion object {
        const val DEFAULT_MIN_INTERVAL_MS = 250L
    }

    private var initialized: Boolean = false
    private var activeNetworkHandle: Long? = null
    private var activeTransports: Set<Int>? = null
    private var activeLinkIdentity: String? = null
    private var lastNotifyMs: Long = -1L

    fun reset(initiallyOffline: Boolean = false) {
        initialized = initiallyOffline
        activeNetworkHandle = null
        activeTransports = null
        activeLinkIdentity = null
        lastNotifyMs = -1L
    }

    fun onAvailable(networkHandle: Long, nowMs: Long? = null): Boolean {
        if (!initialized) {
            initialized = true
            activeNetworkHandle = networkHandle
            activeTransports = null
            activeLinkIdentity = null
            return false
        }
        val prevHandle = activeNetworkHandle
        if (prevHandle == networkHandle) {
            return false
        }
        val recoveringFromOffline = prevHandle == null
        activeNetworkHandle = networkHandle
        activeTransports = null
        activeLinkIdentity = null
        if (!recoveringFromOffline && isWithinDebounce(nowMs)) {
            return false
        }
        recordNotified(nowMs)
        return true
    }

    fun onCapabilitiesChanged(
        networkHandle: Long,
        transports: Set<Int>,
        nowMs: Long? = null,
        linkIdentity: String? = null,
    ): Boolean {
        if (!initialized) {
            initialized = true
            activeNetworkHandle = networkHandle
            activeTransports = transports.toSet()
            activeLinkIdentity = linkIdentity
            return false
        }
        val prevHandle = activeNetworkHandle
        if (prevHandle == null) {
            activeNetworkHandle = networkHandle
            activeTransports = transports.toSet()
            activeLinkIdentity = linkIdentity
            recordNotified(nowMs)
            return true
        }
        if (prevHandle != networkHandle) {
            activeNetworkHandle = networkHandle
            activeTransports = transports.toSet()
            activeLinkIdentity = linkIdentity
            if (isWithinDebounce(nowMs)) {
                return false
            }
            recordNotified(nowMs)
            return true
        }
        val prevTransports = activeTransports
        if (prevTransports == null) {
            // First capabilities report for this handle after onAvailable; establish baseline.
            activeTransports = transports.toSet()
            activeLinkIdentity = linkIdentity
            return false
        }
        val prevLink = activeLinkIdentity
        val linkChanged = prevLink != null && linkIdentity != null && prevLink != linkIdentity
        if (prevTransports == transports && !linkChanged) {
            if (prevLink == null && linkIdentity != null) {
                activeLinkIdentity = linkIdentity
            }
            return false
        }
        if (!linkChanged && isBenignLanVpnToggle(prevTransports, transports)) {
            // Purely adding/removing TRANSPORT_VPN on an unchanged WIFI/ETHERNET handle and
            // link identity must not emit a destructive network reset that tears down LAN mirroring.
            activeTransports = transports.toSet()
            if (linkIdentity != null) {
                activeLinkIdentity = linkIdentity
            }
            return false
        }
        activeTransports = transports.toSet()
        if (linkIdentity != null) {
            activeLinkIdentity = linkIdentity
        }
        if (isWithinDebounce(nowMs)) {
            return false
        }
        recordNotified(nowMs)
        return true
    }

    fun onLost(networkHandle: Long, nowMs: Long? = null): Boolean {
        if (!initialized) {
            initialized = true
            activeNetworkHandle = null
            activeTransports = null
            activeLinkIdentity = null
            return false
        }
        if (activeNetworkHandle != networkHandle) {
            return false
        }
        return transitionOffline(nowMs)
    }

    fun onUnavailable(nowMs: Long? = null): Boolean {
        if (!initialized) {
            initialized = true
            activeNetworkHandle = null
            activeTransports = null
            activeLinkIdentity = null
            return false
        }
        if (activeNetworkHandle == null) {
            return false
        }
        return transitionOffline(nowMs)
    }

    private fun isBenignLanVpnToggle(
        prevTransports: Set<Int>,
        nextTransports: Set<Int>,
    ): Boolean {
        val prevBase = prevTransports - NetworkCapabilities.TRANSPORT_VPN
        val nextBase = nextTransports - NetworkCapabilities.TRANSPORT_VPN
        if (prevBase != nextBase) return false
        return NetworkCapabilities.TRANSPORT_WIFI in prevBase ||
            NetworkCapabilities.TRANSPORT_ETHERNET in prevBase
    }

    private fun transitionOffline(nowMs: Long?): Boolean {
        activeNetworkHandle = null
        activeTransports = null
        activeLinkIdentity = null
        if (isWithinDebounce(nowMs)) {
            return false
        }
        recordNotified(nowMs)
        return true
    }

    private fun isWithinDebounce(nowMs: Long?): Boolean {
        if (nowMs == null || minIntervalMs <= 0L || lastNotifyMs < 0L) return false
        val elapsed = nowMs - lastNotifyMs
        return elapsed in 0L until minIntervalMs
    }

    private fun recordNotified(nowMs: Long?) {
        if (nowMs != null) {
            lastNotifyMs = nowMs
        }
    }
}

/**
 * Monitors OS default-network transitions via `ConnectivityManager.registerDefaultNetworkCallback`
 * and notifies the active native session (`NativeBridge.onNetworkChanged()`) when connectivity
 * meaningfully changes, drops, or recovers.
 */
internal class NetworkTransitionMonitor(
    context: Context,
    private val onNetworkChanged: () -> Unit = { NativeBridge.onNetworkChanged() },
    private val policy: NetworkTransitionPolicy = NetworkTransitionPolicy(),
) {
    private val appContext = context.applicationContext
    private val lock = Any()
    private var connectivityManager: ConnectivityManager? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var registered: Boolean = false

    fun start() {
        val cm = appContext.getSystemService(ConnectivityManager::class.java) ?: return
        val activeNow = try {
            cm.activeNetwork
        } catch (_: Throwable) {
            null
        }
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                val shouldNotify = synchronized(lock) {
                    if (!registered) return
                    policy.onAvailable(network.networkHandle, SystemClock.elapsedRealtime())
                }
                if (shouldNotify) {
                    onNetworkChanged()
                }
            }

            override fun onCapabilitiesChanged(
                network: Network,
                networkCapabilities: NetworkCapabilities,
            ) {
                val currentActive = try {
                    cm.activeNetwork
                } catch (_: Throwable) {
                    null
                }
                if (currentActive != null && currentActive != network) {
                    return
                }
                val transports = extractTransports(networkCapabilities)
                val linkIdentity = extractLinkIdentity(cm, network)
                val shouldNotify = synchronized(lock) {
                    if (!registered) return
                    policy.onCapabilitiesChanged(
                        networkHandle = network.networkHandle,
                        transports = transports,
                        nowMs = SystemClock.elapsedRealtime(),
                        linkIdentity = linkIdentity,
                    )
                }
                if (shouldNotify) {
                    onNetworkChanged()
                }
            }

            override fun onLost(network: Network) {
                val shouldNotify = synchronized(lock) {
                    if (!registered) return
                    policy.onLost(network.networkHandle, SystemClock.elapsedRealtime())
                }
                if (shouldNotify) {
                    onNetworkChanged()
                }
            }

            override fun onUnavailable() {
                val shouldNotify = synchronized(lock) {
                    if (!registered) return
                    policy.onUnavailable(SystemClock.elapsedRealtime())
                }
                if (shouldNotify) {
                    onNetworkChanged()
                }
            }
        }
        synchronized(lock) {
            if (registered) return
            policy.reset(initiallyOffline = (activeNow == null))
            connectivityManager = cm
            networkCallback = cb
            registered = true
        }
        try {
            cm.registerDefaultNetworkCallback(cb)
        } catch (_: Throwable) {
            synchronized(lock) {
                if (networkCallback === cb) {
                    connectivityManager = null
                    networkCallback = null
                    registered = false
                }
            }
        }
    }

    fun stop() {
        val cm: ConnectivityManager?
        val cb: ConnectivityManager.NetworkCallback?
        synchronized(lock) {
            if (!registered) {
                policy.reset(initiallyOffline = false)
                return
            }
            cm = connectivityManager
            cb = networkCallback
            connectivityManager = null
            networkCallback = null
            registered = false
            policy.reset(initiallyOffline = false)
        }
        if (cm != null && cb != null) {
            try {
                cm.unregisterNetworkCallback(cb)
            } catch (_: Throwable) {
            }
        }
    }

    companion object {
        internal fun extractTransports(caps: NetworkCapabilities): Set<Int> {
            val out = LinkedHashSet<Int>(4)
            if (caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)) {
                out.add(NetworkCapabilities.TRANSPORT_CELLULAR)
            }
            if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) {
                out.add(NetworkCapabilities.TRANSPORT_WIFI)
            }
            if (caps.hasTransport(NetworkCapabilities.TRANSPORT_BLUETOOTH)) {
                out.add(NetworkCapabilities.TRANSPORT_BLUETOOTH)
            }
            if (caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)) {
                out.add(NetworkCapabilities.TRANSPORT_ETHERNET)
            }
            if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) {
                out.add(NetworkCapabilities.TRANSPORT_VPN)
            }
            if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI_AWARE)) {
                out.add(NetworkCapabilities.TRANSPORT_WIFI_AWARE)
            }
            if (Build.VERSION.SDK_INT >= 27 && caps.hasTransport(NetworkCapabilities.TRANSPORT_LOWPAN)) {
                out.add(NetworkCapabilities.TRANSPORT_LOWPAN)
            }
            if (Build.VERSION.SDK_INT >= 31 && caps.hasTransport(NetworkCapabilities.TRANSPORT_USB)) {
                out.add(NetworkCapabilities.TRANSPORT_USB)
            }
            return out
        }

        internal fun extractLinkIdentity(cm: ConnectivityManager, network: Network): String? {
            val lp = try {
                cm.getLinkProperties(network)
            } catch (_: Throwable) {
                null
            } ?: return null
            val iface = lp.interfaceName?.trim().orEmpty()
            val addrs = lp.linkAddresses
                .mapNotNull { la ->
                    val addr = la.address ?: return@mapNotNull null
                    if (addr.isLoopbackAddress) return@mapNotNull null
                    "${addr.hostAddress}/${la.prefixLength}"
                }
                .sorted()
                .joinToString(",")
            if (iface.isEmpty() && addrs.isEmpty()) return null
            return "$iface|$addrs"
        }
    }
}
