package app.tetherly

import android.Manifest
import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.FileProvider
import java.io.File
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.util.UUID

private enum class MirrorResolution(
    val label: String,
    val maxLongSide: Int,
    val bitrateKbps: Int,
) {
    P720("720p", 1280, 2000),
    P1080("1080p", 1920, 3500),
    ORIGINAL("原画", 2560, 6000),
}

/**
 * Main control hub for Tetherly Android:
 * - Shows local device identity, active peer connection & LAN/EasyTier badge, and permission pills.
 * - Manages saved desktop hosts (connect, remote desktop control, screen projection, clipboard sync).
 * - Provides Add/Pair Host dialog with live LAN mDNS/UDP peer chips and `tetherly://pair?...` URI parsing.
 * - Handles foreground PullMirror prompts and bidirectional clipboard sync.
 */
class MainActivity : ComponentActivity() {
    private lateinit var prefs: Prefs
    private var incomingPairUriState by mutableStateOf<String?>(null)

    private val notifPermission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) {}

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        prefs = Prefs(this)
        handleIncomingIntent(intent)
        if (Build.VERSION.SDK_INT >= 33) {
            notifPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
        setContent {
            MaterialTheme {
                TetherlyMainScreen(
                    prefs = prefs,
                    appLifecycle = lifecycle,
                    incomingPairUri = incomingPairUriState,
                    onConsumeIncomingPairUri = { incomingPairUriState = null },
                )
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIncomingIntent(intent)
    }

    private fun handleIncomingIntent(intent: Intent?) {
        val data = intent?.data ?: return
        if (data.scheme.equals("tetherly", ignoreCase = true)) {
            incomingPairUriState = data.toString()
        }
    }
}

private fun stateBadge(session: NodeSession, routeKind: String): Pair<String, Color> {
    return when (session.state()) {
        0 -> "未连接" to Color(0xFF78909C)
        1 -> "连接中" to Color(0xFFFB8C00)
        2 -> when {
            routeKind.equals("Relay", ignoreCase = true) ->
                "中继 Relay" to Color(0xFFEF6C00)
            routeKind.equals("EasyTier", ignoreCase = true) ->
                "直连 · EasyTier" to Color(0xFF1565C0)
            else ->
                "直连" to Color(0xFF2E7D32)
        }
        3 -> {
            val err = session.lastError()
            (if (err.isNotEmpty()) "错误: $err" else "错误") to Color(0xFFC62828)
        }
        else -> "本机库未加载" to Color(0xFF6A1B9A)
    }
}

private fun classifyAddrTag(addr: String, routeKind: String): String {
    if (routeKind.equals("Relay", ignoreCase = true)) return "中继 Relay"
    if (routeKind.equals("EasyTier", ignoreCase = true)) return "EasyTier"
    if (routeKind.equals("LAN", ignoreCase = true)) return "LAN"
    val host = addr.substringBefore(':').trim().lowercase()
    if (host.isEmpty()) return ""
    return when {
        host.startsWith("10.126.") ||
            host.startsWith("10.144.") ||
            host.startsWith("100.") -> "EasyTier"
        host.startsWith("192.168.") ||
            host.startsWith("10.") ||
            host.startsWith("172.") ||
            host.endsWith(".local") -> "LAN"
        else -> "直连"
    }
}

private fun isNotificationListenerEnabled(ctx: Context): Boolean {
    val enabled = Settings.Secure.getString(
        ctx.contentResolver,
        "enabled_notification_listeners",
    ) ?: return false
    return enabled.contains(ctx.packageName)
}

private fun hasPostNotificationsPermission(ctx: Context): Boolean {
    if (Build.VERSION.SDK_INT < 33) return true
    return ContextCompat.checkSelfPermission(
        ctx,
        Manifest.permission.POST_NOTIFICATIONS,
    ) == PackageManager.PERMISSION_GRANTED
}

private fun hasRecordAudioPermission(ctx: Context): Boolean {
    if (Build.VERSION.SDK_INT < 29) return true
    return ContextCompat.checkSelfPermission(
        ctx,
        Manifest.permission.RECORD_AUDIO,
    ) == PackageManager.PERMISSION_GRANTED
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun TetherlyMainScreen(
    prefs: Prefs,
    appLifecycle: Lifecycle,
    incomingPairUri: String?,
    onConsumeIncomingPairUri: () -> Unit,
) {
    val context = LocalContext.current
    val session = TetherlyApp.instance.session
    val snackbarHostState = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()

    var isForeground by remember { mutableStateOf(true) }
    DisposableEffect(appLifecycle) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_START, Lifecycle.Event.ON_RESUME -> isForeground = true
                Lifecycle.Event.ON_PAUSE, Lifecycle.Event.ON_STOP -> isForeground = false
                else -> Unit
            }
        }
        appLifecycle.addObserver(observer)
        onDispose { appLifecycle.removeObserver(observer) }
    }

    val projectionRunning by ProjectionService.isRunning.collectAsState()
    val projectionStatus by ProjectionService.statusText.collectAsState()
    val accessibilityRunning by TetherlyInputService.isRunning.collectAsState()

    var connState by remember { mutableIntStateOf(session.state()) }
    var activeAddr by remember { mutableStateOf(session.activeAddr()) }
    var routeKind by remember { mutableStateOf(session.routeKind()) }
    var deviceId by remember { mutableStateOf(session.identity) }
    var notifEnabled by remember {
        mutableStateOf(isNotificationListenerEnabled(context) && hasPostNotificationsPermission(context))
    }
    var recordAudioGranted by remember { mutableStateOf(hasRecordAudioPermission(context)) }
    var proStatus by remember { mutableStateOf(AndroidProHelper.inspect(context)) }
    var savedHosts by remember { mutableStateOf(session.listHosts()) }

    var allowControl by remember { mutableStateOf(true) }
    var mutePhoneOnMirror by remember { mutableStateOf(prefs.mutePhoneOnMirror) }
    var selectedResolution by remember { mutableStateOf(MirrorResolution.P1080) }
    var remoteDesktopPreset by remember { mutableStateOf("smooth") }
    var recordAudioPromptedThisSession by remember { mutableStateOf(false) }
    var pendingProjectionAfterAudioPerm by remember { mutableStateOf(false) }

    var showAddHostDialog by remember { mutableStateOf(false) }
    var prefillPairUri by remember { mutableStateOf("") }
    var pendingPullRequest by remember { mutableStateOf<PullMirrorRequest?>(null) }
    var pendingApkFile by remember { mutableStateOf<ReceivedFile?>(null) }
    var showAccessibilityGuideDialog by remember { mutableStateOf(false) }

    LaunchedEffect(incomingPairUri) {
        val uri = incomingPairUri
        if (!uri.isNullOrBlank()) {
            prefillPairUri = uri
            showAddHostDialog = true
            onConsumeIncomingPairUri()
        }
    }

    // Pending MediaProjection trigger params (user-initiated or PullMirror).
    var pendingPullSessionId by remember { mutableStateOf("") }
    var pendingAllowControl by remember { mutableStateOf(true) }

    val mediaProjectionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val data = result.data
        if (result.resultCode == Activity.RESULT_OK && data != null) {
            ProjectionService.start(
                ctx = context,
                resultCode = result.resultCode,
                data = data,
                maxLongSide = selectedResolution.maxLongSide,
                fps = 30,
                bitrateKbps = selectedResolution.bitrateKbps,
                allowControl = pendingAllowControl,
                pullSessionId = pendingPullSessionId,
                mutePhoneSpeaker = mutePhoneOnMirror,
            )
            scope.launch { snackbarHostState.showSnackbar("已开始屏幕投屏") }
        } else {
            scope.launch { snackbarHostState.showSnackbar("已取消屏幕投屏授权") }
        }
        pendingPullSessionId = ""
    }

    fun launchMediaProjectionSystemPrompt() {
        val mpm = context.getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        mediaProjectionLauncher.launch(mpm.createScreenCaptureIntent())
    }

    val recordAudioLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted ->
        val hasAudio = granted || hasRecordAudioPermission(context)
        recordAudioGranted = hasAudio
        if (pendingProjectionAfterAudioPerm) {
            pendingProjectionAfterAudioPerm = false
            launchMediaProjectionSystemPrompt()
        } else {
            scope.launch {
                snackbarHostState.showSnackbar(
                    if (hasAudio) {
                        "已授予音频捕获权限，投屏时将由电脑播放音频"
                    } else {
                        "未授予音频捕获权限，投屏音频将保留在手机"
                    },
                )
            }
        }
    }

    fun requestMediaProjection(pullSessionId: String, allowCtrl: Boolean) {
        pendingPullSessionId = pullSessionId
        pendingAllowControl = allowCtrl
        if (Build.VERSION.SDK_INT >= 29 &&
            !hasRecordAudioPermission(context) &&
            !recordAudioPromptedThisSession
        ) {
            recordAudioPromptedThisSession = true
            pendingProjectionAfterAudioPerm = true
            recordAudioLauncher.launch(Manifest.permission.RECORD_AUDIO)
        } else {
            launchMediaProjectionSystemPrompt()
        }
    }

    fun refreshHosts() {
        savedHosts = session.listHosts()
    }

    // 1s status + PullMirror request poll.
    LaunchedEffect(Unit) {
        while (isActive) {
            connState = session.state()
            activeAddr = session.activeAddr()
            routeKind = session.routeKind()
            deviceId = session.identity
            notifEnabled = isNotificationListenerEnabled(context) && hasPostNotificationsPermission(context)
            recordAudioGranted = hasRecordAudioPermission(context)
            savedHosts = session.listHosts()

            if (isForeground && pendingPullRequest == null) {
                val requests = session.takePullMirrorRequests()
                if (requests.isNotEmpty()) {
                    pendingPullRequest = requests.last()
                }
            }
            if (isForeground) {
                val files = session.takeReceivedFiles()
                for (file in files) {
                    if (file.isApk) {
                        pendingApkFile = file
                    } else {
                        scope.launch {
                            snackbarHostState.showSnackbar("已接收文件: ${file.name}")
                        }
                    }
                }
            }
            delay(1_000)
        }
    }

    // 1.5s foreground clipboard poll + local clipboard change echo-guarded push.
    DisposableEffect(isForeground) {
        if (!isForeground) return@DisposableEffect onDispose {}
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        val listener = ClipboardManager.OnPrimaryClipChangedListener {
            if (session.state() != 2) return@OnPrimaryClipChangedListener
            val text = cm?.primaryClip
                ?.takeIf { it.itemCount > 0 }
                ?.getItemAt(0)
                ?.coerceToText(context)
                ?.toString()
                .orEmpty()
            if (text.isNotEmpty() &&
                text != session.lastRemoteClipText &&
                text != session.lastSentClipText
            ) {
                session.sendClip(text)
            }
        }
        cm?.addPrimaryClipChangedListener(listener)
        onDispose {
            cm?.removePrimaryClipChangedListener(listener)
        }
    }

    LaunchedEffect(isForeground) {
        if (!isForeground) return@LaunchedEffect
        proStatus = AndroidProHelper.inspect(context)
        while (isActive) {
            val clips = session.takeClips()
            val latest = clips.lastOrNull { it.isNotEmpty() }
            if (latest != null && latest != session.lastRemoteClipText) {
                session.lastRemoteClipText = latest
                val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                cm.setPrimaryClip(ClipData.newPlainText("Tetherly", latest))
                snackbarHostState.showSnackbar("已同步电脑剪贴板")
            }
            delay(1_500)
        }
    }

    Scaffold(
        snackbarHost = { SnackbarHost(snackbarHostState) },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            // Header
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column {
                    Text(
                        text = "Tetherly",
                        style = MaterialTheme.typography.headlineSmall,
                        fontWeight = FontWeight.Bold,
                    )
                    Text(
                        text = "通知转发 · 远控电脑 · 手机投屏 · 剪贴板同步",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                FilledTonalButton(onClick = { showAddHostDialog = true }) {
                    Text("添加电脑")
                }
            }

            // 1. Top Status Card
            val (badgeText, badgeColor) = remember(connState, activeAddr, routeKind) {
                stateBadge(session, routeKind)
            }
            val addrTag = remember(activeAddr, routeKind) {
                classifyAddrTag(activeAddr, routeKind)
            }
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(
                    containerColor = MaterialTheme.colorScheme.surfaceContainerLow,
                ),
            ) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = "本机设备 ID",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            Text(
                                text = deviceId,
                                style = MaterialTheme.typography.bodyMedium,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                        Surface(
                            shape = RoundedCornerShape(999.dp),
                            color = badgeColor.copy(alpha = 0.14f),
                            border = BorderStroke(1.dp, badgeColor.copy(alpha = 0.5f)),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Box(
                                    modifier = Modifier
                                        .size(8.dp)
                                        .background(badgeColor, CircleShape),
                                )
                                Text(
                                    text = badgeText,
                                    color = badgeColor,
                                    style = MaterialTheme.typography.labelMedium,
                                    fontWeight = FontWeight.SemiBold,
                                )
                            }
                        }
                    }

                    if (activeAddr.isNotBlank()) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text(
                                text = "当前链路: $activeAddr",
                                style = MaterialTheme.typography.bodySmall,
                                fontFamily = FontFamily.Monospace,
                            )
                            if (addrTag.isNotEmpty()) {
                                Surface(
                                    shape = RoundedCornerShape(6.dp),
                                    color = MaterialTheme.colorScheme.primaryContainer,
                                ) {
                                    Text(
                                        text = addrTag,
                                        color = MaterialTheme.colorScheme.onPrimaryContainer,
                                        style = MaterialTheme.typography.labelSmall,
                                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                                    )
                                }
                            }
                        }
                    }

                    FlowRow(
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        PermissionPill("通知", notifEnabled)
                        PermissionPill("无障碍", accessibilityRunning)
                        PermissionPill("投屏", projectionRunning)
                        PermissionPill("音频捕获", recordAudioGranted)
                        PermissionPill("PRO 免弹窗", proStatus.projectMediaAllowed)
                    }
                }
            }

            // 2. Saved Hosts List
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "已保存的电脑 (${savedHosts.size})",
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    listOf("smooth" to "流畅", "balanced" to "均衡", "sharp" to "高清").forEach { (key, label) ->
                        FilterChip(
                            selected = remoteDesktopPreset == key,
                            onClick = { remoteDesktopPreset = key },
                            label = { Text(label, fontSize = 11.sp) },
                        )
                    }
                }
            }

            if (savedHosts.isEmpty()) {
                Card(
                    modifier = Modifier.fillMaxWidth(),
                    colors = CardDefaults.cardColors(
                        containerColor = MaterialTheme.colorScheme.surfaceContainerLowest,
                    ),
                    border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(18.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = "尚未配对电脑",
                            style = MaterialTheme.typography.titleSmall,
                            fontWeight = FontWeight.Medium,
                        )
                        Text(
                            text = "点击「添加 / 配对电脑」，可自动发现局域网主机或粘贴桌面端的 tetherly://pair 配对链接。",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Button(onClick = { showAddHostDialog = true }) {
                            Text("添加 / 配对电脑")
                        }
                    }
                }
            } else {
                savedHosts.forEach { host ->
                    val hostMatchesActive = activeAddr.isNotBlank() && (
                        host.addrs.any { activeAddr.startsWith(it) } ||
                            (!host.relayServer.isNullOrBlank() && activeAddr == host.relayServer)
                        )
                    SavedHostCard(
                        host = host,
                        isCurrentActive = hostMatchesActive,
                        isConnected = connState == 2,
                        projectionRunning = projectionRunning,
                        onConnect = {
                            val err = session.attachHost(host, "")
                            refreshHosts()
                            scope.launch {
                                snackbarHostState.showSnackbar(
                                    if (err.isEmpty()) "正在连接 ${host.name}" else "连接失败: $err",
                                )
                            }
                        },
                        onRemoteControl = {
                            if (ProjectionService.isRunning.value || NativeBridge.mirrorState() != 0) {
                                ProjectionService.stop(context)
                                NativeBridge.mirrorStop()
                            }
                            if (connState != 2 && (host.addrs.isNotEmpty() || !host.relayServer.isNullOrBlank())) {
                                session.attachHost(host, "")
                            }
                            context.startActivity(
                                Intent(context, RemoteDesktopActivity::class.java).apply {
                                    putExtra(RemoteDesktopActivity.EXTRA_HOST_NAME, host.name)
                                    putExtra(RemoteDesktopActivity.EXTRA_PRESET, remoteDesktopPreset)
                                },
                            )
                        },
                        onStartProjection = {
                            if (projectionRunning) {
                                scope.launch {
                                    snackbarHostState.showSnackbar("投屏已在运行中")
                                }
                            } else {
                                if (NativeBridge.rdState() in 1..3) {
                                    NativeBridge.rdStop()
                                }
                                if (connState != 2 && (host.addrs.isNotEmpty() || !host.relayServer.isNullOrBlank())) {
                                    session.attachHost(host, "")
                                }
                                if (allowControl && !accessibilityRunning) {
                                    showAccessibilityGuideDialog = true
                                } else {
                                    requestMediaProjection(
                                        pullSessionId = "",
                                        allowCtrl = allowControl,
                                    )
                                }
                            }
                        },
                        onSyncClipboard = {
                            val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                            val text = cm.primaryClip
                                ?.takeIf { it.itemCount > 0 }
                                ?.getItemAt(0)
                                ?.coerceToText(context)
                                ?.toString()
                                .orEmpty()
                            if (text.isEmpty()) {
                                scope.launch { snackbarHostState.showSnackbar("手机剪贴板为空") }
                            } else {
                                val ok = session.sendClip(text)
                                scope.launch {
                                    snackbarHostState.showSnackbar(
                                        if (ok) "已发送手机剪贴板到电脑" else "发送失败：请先连接电脑",
                                    )
                                }
                            }
                        },
                        onRemove = {
                            val err = session.deleteHost(host.id)
                            refreshHosts()
                            scope.launch {
                                snackbarHostState.showSnackbar(
                                    if (err.isEmpty()) "已移除 ${host.name}" else "移除失败: $err",
                                )
                            }
                        },
                    )
                }
            }

            // 3. Projection & Permissions Card
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(
                    containerColor = MaterialTheme.colorScheme.surfaceContainerLow,
                ),
            ) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text(
                        text = "手机投屏与系统权限",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold,
                    )

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = "允许电脑反控手机",
                                style = MaterialTheme.typography.bodyMedium,
                                fontWeight = FontWeight.Medium,
                            )
                            Text(
                                text = "开启后需同时授予下方「无障碍服务」才能在电脑上点击和滑动手机",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        Spacer(Modifier.width(8.dp))
                        Switch(
                            checked = allowControl,
                            onCheckedChange = { allowControl = it },
                        )
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = "投屏时仅电脑播放音频（静音手机）",
                                style = MaterialTheme.typography.bodyMedium,
                                fontWeight = FontWeight.Medium,
                            )
                            Text(
                                text = "默认开启：授权音频捕获后，投屏期间自动静音手机扬声器，停止后恢复原音量",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        Spacer(Modifier.width(8.dp))
                        Switch(
                            checked = mutePhoneOnMirror,
                            onCheckedChange = {
                                mutePhoneOnMirror = it
                                prefs.mutePhoneOnMirror = it
                            },
                        )
                    }

                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(
                            text = "投屏清晰度",
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            MirrorResolution.entries.forEach { res ->
                                FilterChip(
                                    selected = selectedResolution == res,
                                    onClick = { selectedResolution = res },
                                    label = { Text(res.label) },
                                    modifier = Modifier.weight(1f),
                                )
                            }
                        }
                    }

                    if (projectionRunning || projectionStatus.isNotBlank()) {
                        Surface(
                            shape = RoundedCornerShape(10.dp),
                            color = MaterialTheme.colorScheme.secondaryContainer,
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Row(
                                modifier = Modifier.padding(12.dp),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text(
                                    text = projectionStatus.ifBlank { "投屏运行中" },
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSecondaryContainer,
                                    modifier = Modifier.weight(1f),
                                )
                                if (projectionRunning) {
                                    Spacer(Modifier.width(8.dp))
                                    Button(
                                        onClick = { ProjectionService.stop(context) },
                                        colors = ButtonDefaults.buttonColors(
                                            containerColor = MaterialTheme.colorScheme.error,
                                        ),
                                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                                    ) {
                                        Text("停止投屏", fontSize = 12.sp)
                                    }
                                }
                            }
                        }
                    }

                    HorizontalDivider()

                    Text(
                        text = "系统权限快捷入口",
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )

                    FlowRow(
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        OutlinedButton(onClick = {
                            context.startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
                        }) {
                            Text("通知使用权")
                        }
                        OutlinedButton(onClick = {
                            context.startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
                        }) {
                            Text("无障碍服务")
                        }
                        OutlinedButton(onClick = {
                            openBatteryOptimizationSettings(context)
                        }) {
                            Text("电池优化设置")
                        }
                        if (Build.VERSION.SDK_INT >= 29) {
                            OutlinedButton(onClick = {
                                recordAudioLauncher.launch(Manifest.permission.RECORD_AUDIO)
                            }) {
                                Text(if (recordAudioGranted) "音频权限已开启" else "授权音频捕获")
                            }
                        }
                    }

                    Text(
                        text = "提示：Android 13+ 若无法开启无障碍服务，请先进入「系统设置 → 应用 → Tetherly → 右上角 ⋮ → 允许受限设置」。各 ROM 请按需开启自启动，不要使用黑保活。",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }

            // 4. Android Pro Mode Card (PROJECT_MEDIA / Shizuku / ADB)
            ProModeCard(
                status = proStatus,
                onRefresh = { proStatus = AndroidProHelper.inspect(context) },
                onCopyAdb = {
                    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                    cm.setPrimaryClip(ClipData.newPlainText("Tetherly ADB", proStatus.adbCommand))
                    scope.launch { snackbarHostState.showSnackbar("已复制 ADB 命令") }
                },
                onOpenShizuku = {
                    if (!AndroidProHelper.openShizukuApp(context)) {
                        scope.launch { snackbarHostState.showSnackbar("未找到 Shizuku 应用") }
                    }
                },
            )

            Spacer(Modifier.height(16.dp))
        }
    }

    // Add / Pair Host Dialog
    if (showAddHostDialog) {
        AddPairHostDialog(
            prefs = prefs,
            session = session,
            initialPairUri = prefillPairUri,
            onDismiss = {
                showAddHostDialog = false
                prefillPairUri = ""
            },
            onSaved = { msg ->
                refreshHosts()
                showAddHostDialog = false
                prefillPairUri = ""
                scope.launch { snackbarHostState.showSnackbar(msg) }
            },
        )
    }

    // Received APK Install Prompt
    pendingApkFile?.let { apk ->
        AlertDialog(
            onDismissRequest = { pendingApkFile = null },
            title = { Text("收到 Android 安装包") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("文件名: ${apk.name}")
                    Text(
                        text = "大小: ${apk.size} 字节。是否调用系统安装器安装此 APK？",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            },
            confirmButton = {
                Button(onClick = {
                    pendingApkFile = null
                    val err = triggerApkInstall(context, apk)
                    if (err != null) {
                        scope.launch { snackbarHostState.showSnackbar(err) }
                    }
                }) {
                    Text("安装 APK")
                }
            },
            dismissButton = {
                TextButton(onClick = { pendingApkFile = null }) {
                    Text("稍后")
                }
            },
        )
    }

    // Accessibility Required Guide Dialog before starting controllable mirror
    if (showAccessibilityGuideDialog) {
        AlertDialog(
            onDismissRequest = { showAccessibilityGuideDialog = false },
            title = { Text("需要开启无障碍服务") },
            text = {
                Text(
                    "开启「Tetherly」无障碍服务后，电脑才能点击、滑动并使用返回/主页等底部按键。",
                    style = MaterialTheme.typography.bodySmall,
                )
            },
            confirmButton = {
                Button(onClick = {
                    showAccessibilityGuideDialog = false
                    context.startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
                }) {
                    Text("前往开启无障碍")
                }
            },
            dismissButton = {
                TextButton(onClick = {
                    showAccessibilityGuideDialog = false
                    requestMediaProjection(
                        pullSessionId = "",
                        allowCtrl = allowControl,
                    )
                }) {
                    Text("先投屏（稍后开启）")
                }
            },
        )
    }

    // Desktop-initiated PullMirror Accept Dialog
    pendingPullRequest?.let { req ->
        AlertDialog(
            onDismissRequest = {
                session.rejectPullMirror(req.sessionId, "rejected")
                pendingPullRequest = null
            },
            title = { Text("电脑请求查看手机屏幕") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("请求设备: ${req.clientDeviceId.ifBlank { "已配对桌面端" }}")
                    Text(
                        text = if (req.allowControl) {
                            "对方同时请求远程触控反控权限（将结合本机「允许电脑反控手机」开关生效）。"
                        } else {
                            "仅查看屏幕画面，不包含远程控制。"
                        },
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            },
            confirmButton = {
                Button(onClick = {
                    val accepted = req
                    pendingPullRequest = null
                    requestMediaProjection(
                        pullSessionId = accepted.sessionId,
                        allowCtrl = accepted.allowControl && allowControl,
                    )
                }) {
                    Text("同意投屏")
                }
            },
            dismissButton = {
                TextButton(onClick = {
                    session.rejectPullMirror(req.sessionId, "rejected")
                    pendingPullRequest = null
                }) {
                    Text("拒绝")
                }
            },
        )
    }
}

@Composable
private fun PermissionPill(label: String, granted: Boolean) {
    val bg = if (granted) Color(0xFF2E7D32).copy(alpha = 0.14f) else MaterialTheme.colorScheme.surfaceVariant
    val fg = if (granted) Color(0xFF2E7D32) else MaterialTheme.colorScheme.onSurfaceVariant
    Surface(
        shape = RoundedCornerShape(999.dp),
        color = bg,
        border = BorderStroke(1.dp, fg.copy(alpha = 0.35f)),
    ) {
        Text(
            text = if (granted) "$label · 已就绪" else "$label · 未开启",
            color = fg,
            style = MaterialTheme.typography.labelSmall,
            fontWeight = FontWeight.Medium,
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
        )
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SavedHostCard(
    host: SavedHost,
    isCurrentActive: Boolean,
    isConnected: Boolean,
    projectionRunning: Boolean,
    onConnect: () -> Unit,
    onRemoteControl: () -> Unit,
    onStartProjection: () -> Unit,
    onSyncClipboard: () -> Unit,
    onRemove: () -> Unit,
) {
    Card(
        modifier = Modifier.fillMaxWidth(),
        border = if (isCurrentActive && isConnected) {
            BorderStroke(1.5.dp, MaterialTheme.colorScheme.primary)
        } else {
            null
        },
    ) {
        Column(
            modifier = Modifier.padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = host.name.ifBlank {
                                host.addrs.firstOrNull() ?: host.relayServer ?: "未命名主机"
                            },
                            style = MaterialTheme.typography.titleMedium,
                            fontWeight = FontWeight.SemiBold,
                        )
                        if (!host.relayServer.isNullOrBlank()) {
                            Surface(
                                shape = RoundedCornerShape(6.dp),
                                color = Color(0xFFEF6C00).copy(alpha = 0.14f),
                            ) {
                                Text(
                                    text = "Relay",
                                    color = Color(0xFFEF6C00),
                                    style = MaterialTheme.typography.labelSmall,
                                    fontWeight = FontWeight.SemiBold,
                                    modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                                )
                            }
                        }
                    }
                    if (host.addrs.isNotEmpty()) {
                        Text(
                            text = host.addrs.joinToString(", ") + ":${host.port}",
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = FontFamily.Monospace,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    val relay = host.relayServer
                    if (!relay.isNullOrBlank()) {
                        Text(
                            text = "中继 Relay: $relay",
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = FontFamily.Monospace,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    val dev = host.deviceId
                    if (!dev.isNullOrBlank()) {
                        Text(
                            text = "ID: $dev",
                            style = MaterialTheme.typography.labelSmall,
                            fontFamily = FontFamily.Monospace,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    FilledTonalButton(
                        onClick = onConnect,
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                    ) {
                        Text(
                            if (isCurrentActive && isConnected) "重连" else "连接",
                            fontSize = 12.sp,
                        )
                    }
                    TextButton(
                        onClick = onRemove,
                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 6.dp),
                    ) {
                        Text("移除", color = MaterialTheme.colorScheme.error, fontSize = 12.sp)
                    }
                }
            }

            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Button(onClick = onRemoteControl) {
                    Text("控制电脑")
                }
                FilledTonalButton(onClick = onStartProjection) {
                    Text(if (projectionRunning) "投屏中" else "投屏到此电脑")
                }
                OutlinedButton(onClick = onSyncClipboard) {
                    Text("同步剪贴板")
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun AddPairHostDialog(
    prefs: Prefs,
    session: NodeSession,
    initialPairUri: String = "",
    onDismiss: () -> Unit,
    onSaved: (String) -> Unit,
) {
    val context = LocalContext.current
    val lanDiscovery = remember { LanDiscovery(context) }
    val discoveredPeers by lanDiscovery.peers.collectAsState()

    DisposableEffect(Unit) {
        lanDiscovery.start()
        onDispose { lanDiscovery.stop() }
    }

    val initialHost = remember {
        NativeBridge.splitAddr(prefs.desktopAddr)?.first ?: ""
    }
    val initialPort = remember {
        NativeBridge.splitAddr(prefs.desktopAddr)?.second?.toString() ?: "45717"
    }

    var name by remember { mutableStateOf("") }
    var addrsText by remember { mutableStateOf(initialHost) }
    var portText by remember { mutableStateOf(initialPort) }
    var pin by remember { mutableStateOf("") }
    var relayServer by remember { mutableStateOf("") }
    var relayToken by remember { mutableStateOf("") }
    var deviceId by remember { mutableStateOf("") }
    var dialogError by remember { mutableStateOf<String?>(null) }

    LaunchedEffect(initialPairUri) {
        if (initialPairUri.isNotBlank()) {
            val parsed = session.parsePairUri(initialPairUri)
            if (parsed.ok) {
                if (parsed.name.isNotBlank()) name = parsed.name
                addrsText = parsed.addrs.joinToString(", ")
                if (parsed.port in 1..65535) portText = parsed.port.toString()
                if (parsed.pin.isNotBlank()) pin = parsed.pin
                if (!parsed.relayServer.isNullOrBlank()) relayServer = parsed.relayServer
                if (!parsed.relayToken.isNullOrBlank()) relayToken = parsed.relayToken
                if (!parsed.deviceId.isNullOrBlank()) deviceId = parsed.deviceId
                dialogError = null
            } else {
                dialogError = parsed.error.ifBlank { "无法解析配对 URI" }
            }
        }
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("添加 / 配对电脑") },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                // Quick paste tetherly://pair?... URI
                OutlinedButton(
                    onClick = {
                        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                        val clip = cm.primaryClip
                            ?.takeIf { it.itemCount > 0 }
                            ?.getItemAt(0)
                            ?.coerceToText(context)
                            ?.toString()
                            ?.trim()
                            .orEmpty()
                        if (clip.isEmpty()) {
                            dialogError = "剪贴板为空，请先在电脑端复制配对链接"
                        } else {
                            val parsed = session.parsePairUri(clip)
                            if (parsed.ok) {
                                if (parsed.name.isNotBlank()) name = parsed.name
                                addrsText = parsed.addrs.joinToString(", ")
                                if (parsed.port in 1..65535) portText = parsed.port.toString()
                                if (parsed.pin.isNotBlank()) pin = parsed.pin
                                if (!parsed.relayServer.isNullOrBlank()) relayServer = parsed.relayServer
                                if (!parsed.relayToken.isNullOrBlank()) relayToken = parsed.relayToken
                                if (!parsed.deviceId.isNullOrBlank()) deviceId = parsed.deviceId
                                dialogError = null
                            } else {
                                dialogError = parsed.error.ifBlank { "无法解析配对 URI" }
                            }
                        }
                    },
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text("从剪贴板解析 tetherly://pair 链接")
                }

                // Live LAN discovery peers
                if (discoveredPeers.isNotEmpty()) {
                    Text(
                        text = "局域网发现的电脑（点击填入）",
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    FlowRow(
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        for (peer in discoveredPeers) {
                            AssistChip(
                                onClick = {
                                    if (name.isBlank()) name = peer.name
                                    val existing = addrsText.split(',', ' ', ';')
                                        .map { it.trim() }
                                        .filter { it.isNotEmpty() }
                                    val merged = (listOf(peer.host) + existing).distinct()
                                    addrsText = merged.joinToString(", ")
                                    portText = peer.port.toString()
                                    dialogError = null
                                },
                                label = { Text("${peer.name} (${peer.host}:${peer.port})") },
                            )
                        }
                    }
                } else {
                    Text(
                        text = "正在扫描局域网中的 Tetherly 桌面端…",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }

                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("备注名称（可选）") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )

                OutlinedTextField(
                    value = addrsText,
                    onValueChange = { addrsText = it },
                    label = { Text("LAN / EasyTier IP（逗号分隔）") },
                    placeholder = { Text("192.168.1.10, 10.126.126.1") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    OutlinedTextField(
                        value = portText,
                        onValueChange = { portText = it.filter { ch -> ch.isDigit() } },
                        label = { Text("端口") },
                        singleLine = true,
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                        modifier = Modifier.weight(1f),
                    )
                    OutlinedTextField(
                        value = pin,
                        onValueChange = { pin = it.trim() },
                        label = { Text("首次 PIN", maxLines = 1) },
                        singleLine = true,
                        modifier = Modifier.weight(1.4f),
                    )
                }

                HorizontalDivider()

                Text(
                    text = "公网中继 Relay（可选，直连不可达时自动切换）",
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )

                OutlinedTextField(
                    value = relayServer,
                    onValueChange = { relayServer = it.trim() },
                    label = { Text("Relay 服务器地址") },
                    placeholder = { Text("relay.example.com:45721") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )

                OutlinedTextField(
                    value = relayToken,
                    onValueChange = { relayToken = it.trim() },
                    label = { Text("Relay Token（可选）") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )

                OutlinedTextField(
                    value = deviceId,
                    onValueChange = { deviceId = it.trim() },
                    label = { Text("电脑设备 ID（中继必填）", maxLines = 1) },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )

                if (dialogError != null) {
                    Text(
                        text = dialogError!!,
                        color = MaterialTheme.colorScheme.error,
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
            }
        },
        confirmButton = {
            Button(onClick = {
                val addrs = addrsText.split(',', ' ', ';', '\n')
                    .map { it.trim() }
                    .filter { it.isNotEmpty() }
                    .distinct()
                val cleanRelay = relayServer.trim()
                val cleanToken = relayToken.trim()
                val cleanDeviceId = deviceId.trim()
                val port = portText.toIntOrNull()
                if (addrs.isEmpty() && cleanRelay.isEmpty()) {
                    dialogError = "请输入至少一个直连 IP 或 Relay 服务器地址"
                    return@Button
                }
                if (cleanRelay.isNotEmpty() && addrs.isEmpty() && cleanDeviceId.isEmpty()) {
                    dialogError = "仅使用 Relay 连接时必须填写电脑设备 ID（可通过粘贴配对链接自动填入）"
                    return@Button
                }
                if (port == null || port !in 1..65535) {
                    dialogError = "端口必须在 1 到 65535 之间"
                    return@Button
                }
                val hostName = name.trim().ifEmpty { addrs.firstOrNull() ?: cleanRelay }
                val host = SavedHost(
                    id = UUID.randomUUID().toString(),
                    name = hostName,
                    addrs = addrs,
                    port = port,
                    deviceId = cleanDeviceId.ifEmpty { null },
                    autoConnect = true,
                    relayServer = cleanRelay.ifEmpty { null },
                    relayToken = cleanToken.ifEmpty { null },
                )
                val saveErr = session.saveHost(host)
                if (saveErr.isNotEmpty()) {
                    dialogError = saveErr
                    return@Button
                }
                if (addrs.isNotEmpty()) {
                    prefs.desktopAddr = "${addrs.first()}:$port"
                }
                if (pin.isNotEmpty()) {
                    prefs.pin = pin
                }
                val connErr = session.attachHost(host, pin)
                if (connErr.isNotEmpty()) {
                    dialogError = connErr
                    return@Button
                }
                onSaved("已保存并连接 $hostName")
            }) {
                Text("保存并连接")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("取消")
            }
        },
    )
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ProModeCard(
    status: AndroidProHelper.ProStatus,
    onRefresh: () -> Unit,
    onCopyAdb: () -> Unit,
    onOpenShizuku: () -> Unit,
) {
    Card(
        modifier = Modifier.fillMaxWidth(),
        colors = CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.surfaceContainerLow,
        ),
    ) {
        Column(
            modifier = Modifier.padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                text = "Android PRO 模式（免每次投屏弹窗）",
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold,
            )
            Text(
                text = "通过 Shizuku 或一次性 ADB 命令授予 PROJECT_MEDIA 后，可直接授权系统录屏，减少每次弹出确认框。",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                PermissionPill("PROJECT_MEDIA", status.projectMediaAllowed)
                PermissionPill(
                    label = if (status.shizukuRunning) "Shizuku 运行中" else "Shizuku",
                    granted = status.shizukuInstalled,
                )
            }
            Surface(
                shape = RoundedCornerShape(8.dp),
                color = MaterialTheme.colorScheme.surfaceContainerHighest,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text(
                    text = status.adbCommand,
                    style = MaterialTheme.typography.bodySmall,
                    fontFamily = FontFamily.Monospace,
                    modifier = Modifier.padding(10.dp),
                )
            }
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                FilledTonalButton(onClick = onCopyAdb) {
                    Text("复制 ADB 命令")
                }
                OutlinedButton(onClick = onRefresh) {
                    Text("刷新检测")
                }
                if (status.shizukuInstalled) {
                    OutlinedButton(onClick = onOpenShizuku) {
                        Text("打开 Shizuku")
                    }
                }
            }
        }
    }
}

private fun triggerApkInstall(ctx: Context, file: ReceivedFile): String? {
    val apkFile = File(file.path)
    if (!apkFile.exists()) return "安装包不存在: ${file.name}"
    if (Build.VERSION.SDK_INT >= 26 && !ctx.packageManager.canRequestPackageInstalls()) {
        return try {
            val settingsIntent = Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES).apply {
                data = Uri.fromParts("package", ctx.packageName, null)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            ctx.startActivity(settingsIntent)
            "请先开启「允许安装未知应用」权限后重试"
        } catch (_: Throwable) {
            "缺少安装未知应用权限"
        }
    }
    return try {
        val uri = FileProvider.getUriForFile(ctx, "${ctx.packageName}.fileprovider", apkFile)
        val installIntent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, "application/vnd.android.package-archive")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        ctx.startActivity(installIntent)
        null
    } catch (t: Throwable) {
        "打开安装器失败: ${t.message ?: "unknown"}"
    }
}

private fun openBatteryOptimizationSettings(ctx: Context) {
    val primary = Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
    try {
        ctx.startActivity(primary)
    } catch (_: Throwable) {
        val fallback = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
            data = Uri.fromParts("package", ctx.packageName, null)
        }
        ctx.startActivity(fallback)
    }
}
