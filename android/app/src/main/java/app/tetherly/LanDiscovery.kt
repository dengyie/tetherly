package app.tetherly

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.ArrayDeque

data class DiscoveredHost(val name: String, val host: String, val port: Int)

/**
 * Discovers Tetherly desktop peers advertising `_tetherly._tcp.` on the local
 * LAN via Android [NsdManager].
 *
 * Resolve requests are serialized because [NsdManager.resolveService] on API
 * 26-35 allows only one in-flight resolve at a time on many devices.
 */
class LanDiscovery(ctx: Context) {
    private val nsdManager =
        ctx.applicationContext.getSystemService(Context.NSD_SERVICE) as NsdManager

    private val _peers = MutableStateFlow<List<DiscoveredHost>>(emptyList())
    val peers: StateFlow<List<DiscoveredHost>> = _peers.asStateFlow()

    private val lock = Any()
    private val discoveredByName = LinkedHashMap<String, DiscoveredHost>()
    private val pendingResolve = ArrayDeque<NsdServiceInfo>()
    private var resolving = false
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
            pendingResolve.clear()
            resolving = false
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
        val next: NsdServiceInfo?
        synchronized(lock) {
            if (activeListener == null) return
            pendingResolve.addLast(serviceInfo)
            if (resolving) return
            resolving = true
            next = pendingResolve.removeFirstOrNull()
        }
        if (next != null) {
            resolveNext(next)
        }
    }

    @Suppress("DEPRECATION")
    private fun resolveNext(serviceInfo: NsdServiceInfo) {
        try {
            nsdManager.resolveService(
                serviceInfo,
                object : NsdManager.ResolveListener {
                    override fun onResolveFailed(info: NsdServiceInfo?, errorCode: Int) {
                        advanceResolveQueue()
                    }

                    override fun onServiceResolved(info: NsdServiceInfo) {
                        val hostAddr = info.host?.hostAddress
                        val port = info.port
                        val name = info.serviceName ?: ""
                        if (!hostAddr.isNullOrBlank() && port in 1..65535 && name.isNotBlank()) {
                            synchronized(lock) {
                                if (activeListener != null) {
                                    discoveredByName[name] = DiscoveredHost(
                                        name = name,
                                        host = hostAddr,
                                        port = port,
                                    )
                                    _peers.value = discoveredByName.values.toList()
                                }
                            }
                        }
                        advanceResolveQueue()
                    }
                },
            )
        } catch (_: Throwable) {
            advanceResolveQueue()
        }
    }

    private fun advanceResolveQueue() {
        val next: NsdServiceInfo?
        synchronized(lock) {
            if (activeListener == null) {
                pendingResolve.clear()
                resolving = false
                return
            }
            next = pendingResolve.removeFirstOrNull()
            if (next == null) {
                resolving = false
            }
        }
        if (next != null) {
            resolveNext(next)
        }
    }

    companion object {
        const val SERVICE_TYPE = "_tetherly._tcp."
        private const val SERVICE_TYPE_PREFIX = "_tetherly._tcp"
    }
}
