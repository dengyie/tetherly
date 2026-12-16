package app.tetherly

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Handler
import android.os.Looper
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.ArrayDeque

data class DiscoveredHost(val name: String, val host: String, val port: Int)

/**
 * Strips brackets and IPv6 interface scope suffixes (`fe80::1%wlan0` -> `fe80::1`)
 * so resolved LAN addresses can be parsed directly by the Rust endpoint parser.
 */
internal fun sanitizeHostAddress(raw: String?): String? {
    val trimmed = raw?.trim().orEmpty()
    if (trimmed.isEmpty()) return null
    val noBrackets = if (trimmed.startsWith('[') && trimmed.endsWith(']') && trimmed.length > 2) {
        trimmed.substring(1, trimmed.length - 1).trim()
    } else {
        trimmed
    }
    val clean = noBrackets.substringBefore('%').trim()
    return clean.takeIf { it.isNotEmpty() }
}

/**
 * Pure-Kotlin serialized resolve queue with deduplication, service-lost pruning,
 * and token-fenced timeout/completion handling.
 */
internal class LanResolveQueue<T> {
    data class ResolveDispatch<T>(
        val token: Long,
        val key: String,
        val item: T,
    )

    private data class QueuedEntry<T>(
        val key: String,
        var item: T,
    )

    private val pending = ArrayDeque<QueuedEntry<T>>()
    private var nextToken: Long = 1L
    private var inFlightToken: Long? = null
    private var inFlightKey: String? = null
    private var inFlightInvalidated: Boolean = false

    fun inFlightKey(): String? = inFlightKey

    fun isInFlightToken(token: Long): Boolean = inFlightToken == token

    fun pendingKeys(): List<String> = pending.map { it.key }

    fun enqueue(key: String, item: T): ResolveDispatch<T>? {
        val cleanKey = key.trim()
        if (cleanKey.isEmpty()) return null

        if (inFlightKey == cleanKey) {
            if (inFlightInvalidated) {
                // Re-found while old resolve is still draining: queue fresh entry once.
                val existing = pending.firstOrNull { it.key == cleanKey }
                if (existing != null) {
                    existing.item = item
                } else {
                    pending.addLast(QueuedEntry(cleanKey, item))
                }
            }
            return null
        }

        val existing = pending.firstOrNull { it.key == cleanKey }
        if (existing != null) {
            existing.item = item
            return null
        }

        if (inFlightToken == null) {
            val token = nextToken++
            inFlightToken = token
            inFlightKey = cleanKey
            inFlightInvalidated = false
            return ResolveDispatch(token = token, key = cleanKey, item = item)
        }

        pending.addLast(QueuedEntry(cleanKey, item))
        return null
    }

    fun onServiceLost(key: String) {
        val cleanKey = key.trim()
        if (cleanKey.isEmpty()) return
        val it = pending.iterator()
        while (it.hasNext()) {
            if (it.next().key == cleanKey) {
                it.remove()
            }
        }
        if (inFlightKey == cleanKey) {
            inFlightInvalidated = true
        }
    }

    fun shouldAcceptResult(token: Long, key: String): Boolean =
        inFlightToken == token && !inFlightInvalidated && inFlightKey == key.trim()

    fun complete(token: Long): ResolveDispatch<T>? {
        if (inFlightToken != token) return null
        inFlightToken = null
        inFlightKey = null
        inFlightInvalidated = false
        val next = pending.pollFirst() ?: return null
        val newToken = nextToken++
        inFlightToken = newToken
        inFlightKey = next.key
        inFlightInvalidated = false
        return ResolveDispatch(token = newToken, key = next.key, item = next.item)
    }

    fun onTimeout(token: Long): ResolveDispatch<T>? = complete(token)

    fun clear() {
        pending.clear()
        inFlightToken = null
        inFlightKey = null
        inFlightInvalidated = false
    }
}

/**
 * Discovers Tetherly desktop peers advertising `_tetherly._tcp.` on the local
 * LAN via Android [NsdManager].
 *
 * Resolve requests are serialized because [NsdManager.resolveService] on API
 * 26-35 allows only one in-flight resolve at a time on many devices, guarded by
 * a 5-second watchdog so stalled resolves cannot starve the queue.
 */
class LanDiscovery(ctx: Context) {
    private val nsdManager =
        ctx.applicationContext.getSystemService(Context.NSD_SERVICE) as NsdManager
    private val timeoutHandler = Handler(Looper.getMainLooper())

    private val _peers = MutableStateFlow<List<DiscoveredHost>>(emptyList())
    val peers: StateFlow<List<DiscoveredHost>> = _peers.asStateFlow()

    private val lock = Any()
    private val discoveredByName = LinkedHashMap<String, DiscoveredHost>()
    private val resolveQueue = LanResolveQueue<NsdServiceInfo>()
    private var activeTimeoutRunnable: Runnable? = null
    private var activeListener: NsdManager.DiscoveryListener? = null

    fun start() {
        synchronized(lock) {
            if (activeListener != null) return
            val listener = object : NsdManager.DiscoveryListener {
                override fun onStartDiscoveryFailed(serviceType: String?, errorCode: Int) {
                    synchronized(lock) {
                        if (activeListener === this) {
                            activeListener = null
                        }
                    }
                }

                override fun onStopDiscoveryFailed(serviceType: String?, errorCode: Int) {
                    synchronized(lock) {
                        if (activeListener === this) {
                            activeListener = null
                        }
                    }
                }

                override fun onDiscoveryStarted(serviceType: String?) {}

                override fun onDiscoveryStopped(serviceType: String?) {
                    synchronized(lock) {
                        if (activeListener === this) {
                            activeListener = null
                        }
                    }
                }

                override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                    if (!serviceInfo.serviceType.contains(SERVICE_TYPE_PREFIX)) return
                    enqueueResolve(serviceInfo)
                }

                override fun onServiceLost(serviceInfo: NsdServiceInfo) {
                    val key = serviceInfo.serviceName ?: return
                    synchronized(lock) {
                        resolveQueue.onServiceLost(key)
                        if (discoveredByName.remove(key) != null) {
                            _peers.value = discoveredByName.values.toList()
                        }
                    }
                }
            }
            activeListener = listener
            try {
                nsdManager.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, listener)
            } catch (_: Throwable) {
                activeListener = null
            }
        }
    }

    fun stop() {
        val listener: NsdManager.DiscoveryListener?
        synchronized(lock) {
            listener = activeListener
            activeListener = null
            resolveQueue.clear()
            cancelTimeoutLocked()
        }
        if (listener != null) {
            try {
                nsdManager.stopServiceDiscovery(listener)
            } catch (_: Throwable) {
                // Ignore if discovery already stopped or failed to start.
            }
        }
    }

    private fun enqueueResolve(serviceInfo: NsdServiceInfo) {
        val key = serviceInfo.serviceName?.trim().orEmpty()
        if (key.isEmpty()) return
        val dispatch: LanResolveQueue.ResolveDispatch<NsdServiceInfo>?
        synchronized(lock) {
            if (activeListener == null) return
            dispatch = resolveQueue.enqueue(key, serviceInfo)
        }
        if (dispatch != null) {
            resolveNext(dispatch)
        }
    }

    @Suppress("DEPRECATION")
    private fun resolveNext(dispatch: LanResolveQueue.ResolveDispatch<NsdServiceInfo>) {
        val watchdog = Runnable {
            advanceResolveQueue(dispatch.token)
        }
        synchronized(lock) {
            if (activeListener == null) {
                resolveQueue.clear()
                return
            }
            cancelTimeoutLocked()
            activeTimeoutRunnable = watchdog
            timeoutHandler.postDelayed(watchdog, RESOLVE_TIMEOUT_MS)
        }
        try {
            nsdManager.resolveService(
                dispatch.item,
                object : NsdManager.ResolveListener {
                    override fun onResolveFailed(info: NsdServiceInfo?, errorCode: Int) {
                        advanceResolveQueue(dispatch.token)
                    }

                    override fun onServiceResolved(info: NsdServiceInfo) {
                        val hostAddr = sanitizeHostAddress(info.host?.hostAddress)
                        val port = info.port
                        val name = info.serviceName ?: dispatch.key
                        if (!hostAddr.isNullOrBlank() && port in 1..65535 && name.isNotBlank()) {
                            synchronized(lock) {
                                if (activeListener != null && resolveQueue.shouldAcceptResult(dispatch.token, name)) {
                                    discoveredByName[name] = DiscoveredHost(
                                        name = name,
                                        host = hostAddr,
                                        port = port,
                                    )
                                    _peers.value = discoveredByName.values.toList()
                                }
                            }
                        }
                        advanceResolveQueue(dispatch.token)
                    }
                },
            )
        } catch (_: Throwable) {
            advanceResolveQueue(dispatch.token)
        }
    }

    private fun advanceResolveQueue(token: Long) {
        val next: LanResolveQueue.ResolveDispatch<NsdServiceInfo>? = synchronized(lock) {
            if (activeListener == null) {
                resolveQueue.clear()
                cancelTimeoutLocked()
                null
            } else if (!resolveQueue.isInFlightToken(token)) {
                null
            } else {
                cancelTimeoutLocked()
                resolveQueue.complete(token)
            }
        }
        if (next != null) {
            resolveNext(next)
        }
    }

    private fun cancelTimeoutLocked() {
        val existing = activeTimeoutRunnable
        activeTimeoutRunnable = null
        if (existing != null) {
            timeoutHandler.removeCallbacks(existing)
        }
    }

    companion object {
        const val SERVICE_TYPE = "_tetherly._tcp."
        private const val SERVICE_TYPE_PREFIX = "_tetherly._tcp"
        internal const val RESOLVE_TIMEOUT_MS = 5_000L
    }
}
