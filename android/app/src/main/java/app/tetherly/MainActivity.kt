package app.tetherly

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.provider.Settings
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import app.tetherly.pro.ProEngineManager
import app.tetherly.pro.ProEngineState
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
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
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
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
import androidx.compose.material3.LinearProgressIndicator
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
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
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

internal data class IncomingSharePayload(
    val seq: Long,
    val streamUris: List<Uri>,
    val sharedText: String?,
    val sharedSubject: String?,
    val rejectedUriCount: Int = 0,
)

/**
 * Main control hub for Tetherly Android:
 * - Shows local device identity, active peer connection & LAN/EasyTier badge, and permission pills.
 * - Manages saved desktop hosts (connect, remote desktop control, screen projection, clipboard sync).
 * - Provides Add/Pair Host dialog with live LAN mDNS/UDP peer chips and `tetherly://pair?...` URI parsing.
 * - Handles Share Sheet (`ACTION_SEND`/`ACTION_SEND_MULTIPLE`) URL handoff & outbound file staging.
 * - Handles foreground PullMirror prompts and bidirectional clipboard sync.
 */
class MainActivity : ComponentActivity() {
    private lateinit var prefs: Prefs
    private var incomingPairUriState by mutableStateOf<String?>(null)
    private var nextShareSeq = 1L
    private var incomingShareState by mutableStateOf<IncomingSharePayload?>(null)

    private val notifPermission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) {}

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        prefs = Prefs(this)
        if (savedInstanceState == null) {
            handleIncomingIntent(intent)
        }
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
                    incomingShare = incomingShareState,
                    onConsumeIncomingShare = { incomingShareState = null },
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
        if (intent == null) return
        val data = intent.data
        if (data != null && data.scheme.equals("tetherly", ignoreCase = true)) {
            incomingPairUriState = data.toString()
            return
        }
        when (intent.action) {
            Intent.ACTION_SEND -> {
                val rawUris = LinkedHashSet<Uri>()
                extractSingleStreamUri(intent)?.let { rawUris.add(it) }
                enqueueIncomingShare(intent, rawUris)
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                val rawUris = LinkedHashSet<Uri>()
                extractMultipleStreamUris(intent).forEach { rawUris.add(it) }
                enqueueIncomingShare(intent, rawUris)
            }
        }
    }

    private fun enqueueIncomingShare(intent: Intent, rawUris: LinkedHashSet<Uri>) {
        extractClipDataUris(intent.clipData, rawUris)
        val acceptedUris = ArrayList<Uri>(rawUris.size)
        var rejected = 0
        for (uri in rawUris) {
            if (ShareIntentPolicy.isSupportedShareStreamScheme(uri.scheme)) {
                acceptedUris.add(uri)
            } else {
                rejected += 1
            }
        }
        val sharedText = if (ShareIntentPolicy.shouldExtractFallbackSharedText(acceptedUris.size)) {
            extractSharedText(intent)
        } else {
            null
        }
        val subject = intent.getStringExtra(Intent.EXTRA_SUBJECT)
            ?: intent.getStringExtra(Intent.EXTRA_TITLE)
        if (acceptedUris.isNotEmpty() || !sharedText.isNullOrBlank() || rejected > 0) {
            incomingShareState = IncomingSharePayload(
                seq = nextShareSeq++,
                streamUris = acceptedUris,
                sharedText = sharedText,
                sharedSubject = subject,
                rejectedUriCount = rejected,
            )
        }
    }

    @Suppress("DEPRECATION")
    private fun extractSingleStreamUri(intent: Intent): Uri? =
        if (Build.VERSION.SDK_INT >= 33) {
            intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
        } else {
            intent.getParcelableExtra(Intent.EXTRA_STREAM)
        }

    @Suppress("DEPRECATION")
    private fun extractMultipleStreamUris(intent: Intent): List<Uri> =
        if (Build.VERSION.SDK_INT >= 33) {
            intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java) ?: emptyList()
        } else {
            intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM) ?: emptyList()
        }

    private fun extractClipDataUris(clipData: ClipData?, out: MutableSet<Uri>) {
        if (clipData == null) return
        for (i in 0 until clipData.itemCount) {
            clipData.getItemAt(i)?.uri?.let { out.add(it) }
        }
    }

    private fun extractSharedText(intent: Intent): String? {
        val extra = intent.getStringExtra(Intent.EXTRA_TEXT)
        if (!extra.isNullOrBlank()) return extra
        val clip = intent.clipData ?: return null
        for (i in 0 until clip.itemCount) {
            val txt = clip.getItemAt(i)?.coerceToText(this)?.toString()
            if (!txt.isNullOrBlank()) return txt
        }
        return null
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
    incomingShare: IncomingSharePayload?,
    onConsumeIncomingShare: () -> Unit,
) {
    val context = LocalContext.current
    val session = TetherlyApp.instance.session
    val snackbarHostState = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()

    var isForeground by remember {
        mutableStateOf(appLifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED))
    }
    DisposableEffect(appLifecycle) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_RESUME -> isForeground = true
                Lifecycle.Event.ON_PAUSE, Lifecycle.Event.ON_STOP -> isForeground = false
                else -> Unit
            }
        }
        isForeground = appLifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)
        appLifecycle.addObserver(observer)
        onDispose {
            appLifecycle.removeObserver(observer)
        }
    }

    val projectionRunning by ProjectionService.isRunning.collectAsState()
    val projectionStatus by ProjectionService.statusText.collectAsState()
    val accessibilityRunning by TetherlyInputService.isRunning.collectAsState()
    val proEngineState by ProEngineManager.state.collectAsState()
    val updateUiState by AndroidUpdater.state.collectAsState()
    val receivedHandoffs by session.receivedHandoffs.collectAsState()
    val remoteMediaState by session.mediaState.collectAsState()
    val activeLocateAlert by session.activeLocateAlert.collectAsState()

    var connState by remember { mutableIntStateOf(session.state()) }
    var activeAddr by remember { mutableStateOf(session.activeAddr()) }
    var routeKind by remember { mutableStateOf(session.routeKind()) }
    var deviceId by remember { mutableStateOf(session.identity) }
    var notifEnabled by remember {
        mutableStateOf(isNotificationListenerEnabled(context) && hasPostNotificationsPermission(context))
    }
    var recordAudioGranted by remember { mutableStateOf(hasRecordAudioPermission(context)) }
    var proStatus by remember {
        mutableStateOf(
            AndroidProHelper.ProStatus(
                projectMediaAllowed = false,
                shizukuInstalled = false,
                shizukuRunning = false,
                adbCommand = AndroidProHelper.adbProjectMediaCommand(context),
            ),
        )
    }
    var savedHosts by remember { mutableStateOf(emptyList<SavedHost>()) }
    var inboxFiles by remember { mutableStateOf(emptyList<InboxFileEntry>()) }
    var fileTransfers by remember { mutableStateOf(emptyList<FileTransferStatus>()) }
    var dismissedTransferKeys by rememberSaveable(stateSaver = StringSetSaver) {
        mutableStateOf(emptySet())
    }
    var activeAttachedHostId by rememberSaveable { mutableStateOf<String?>(null) }
    var hostActionBusy by remember { mutableStateOf(false) }
    val disconnectEpoch = remember { java.util.concurrent.atomic.AtomicLong(0L) }
    var hostBeingEdited by remember { mutableStateOf<SavedHost?>(null) }
    var hostPendingRemove by remember { mutableStateOf<SavedHost?>(null) }
    var showAppPickerDialog by rememberSaveable { mutableStateOf(false) }

    var allowControl by rememberSaveable { mutableStateOf(true) }
    var mutePhoneOnMirror by remember { mutableStateOf(prefs.mutePhoneOnMirror) }
    var proScreenOffOnMirror by remember { mutableStateOf(prefs.proScreenOffOnMirror) }
    var proVirtualDisplayMode by remember { mutableStateOf(prefs.proVirtualDisplayMode) }
    var proVirtualDisplayPackage by remember { mutableStateOf(prefs.proVirtualDisplayPackage) }
    var proVirtualDisplayOrientation by remember { mutableStateOf(prefs.proVirtualDisplayOrientation) }
    var autoCheckUpdates by remember { mutableStateOf(prefs.autoCheckUpdates) }
    var dismissedUpdateTag by rememberSaveable { mutableStateOf("") }
    var selectedResolution by rememberSaveable { mutableStateOf(MirrorResolution.P1080) }
    var selectedMirrorFps by rememberSaveable { mutableIntStateOf(30) }
    var remoteDesktopPreset by remember { mutableStateOf(prefs.remoteDesktopPreset) }
    var recordAudioPromptedThisSession by rememberSaveable { mutableStateOf(false) }
    var pendingProjectionConsent by rememberSaveable(stateSaver = PendingProjectionConsentSaver) {
        mutableStateOf(PendingProjectionConsent())
    }

    var showAddHostDialog by rememberSaveable { mutableStateOf(false) }
    var showQrScanner by rememberSaveable { mutableStateOf(false) }
    var prefillPairUri by rememberSaveable { mutableStateOf("") }
    var pendingShareSerialized by rememberSaveable(stateSaver = StringListSaver) {
        mutableStateOf(emptyList())
    }
    val pendingShareItems = remember(pendingShareSerialized) {
        ShareIntentPolicy.deserializePendingItems(pendingShareSerialized)
    }
    fun updatePendingShareItems(next: List<ShareIntentPolicy.PendingShareItem>) {
        pendingShareSerialized = ShareIntentPolicy.serializePendingItems(next)
    }

    LaunchedEffect(Unit) {
        val pendingProtected = ShareIntentPolicy.protectedCachePaths(pendingShareItems)
        withContext(Dispatchers.IO) {
            ShareIntentPolicy.pruneStaleCacheFiles(
                cacheDir = context.cacheDir,
                protectedPaths = pendingProtected + session.activeOutboundStagedPaths(),
            )
        }
    }
    var pendingShareBusy by remember { mutableStateOf(false) }
    var showUrlHandoffDialog by rememberSaveable { mutableStateOf(false) }
    var prefillHandoffUrl by rememberSaveable { mutableStateOf("") }
    var prefillHandoffTitle by rememberSaveable { mutableStateOf("") }
    var pickerTargetHostId by rememberSaveable { mutableStateOf<String?>(null) }
    var lastMediaFeedback by remember { mutableStateOf<String?>(null) }
    var pendingPullReqId by rememberSaveable { mutableStateOf("") }
    var pendingPullReqClientId by rememberSaveable { mutableStateOf("") }
    var pendingPullReqAllowCtrl by rememberSaveable { mutableStateOf(true) }
    var pendingPullReqTimestampMs by rememberSaveable { mutableLongStateOf(0L) }
    var pendingPullReqOriginAddr by rememberSaveable { mutableStateOf("") }
    var pendingPullReqOriginHostId by rememberSaveable { mutableStateOf("") }
    val pendingPullRequest = remember(
        pendingPullReqId,
        pendingPullReqClientId,
        pendingPullReqAllowCtrl,
        pendingPullReqTimestampMs,
    ) {
        if (pendingPullReqId.isEmpty()) {
            null
        } else {
            PullMirrorRequest(
                sessionId = pendingPullReqId,
                clientDeviceId = pendingPullReqClientId,
                allowControl = pendingPullReqAllowCtrl,
                timestampMs = pendingPullReqTimestampMs,
            )
        }
    }
    fun setPendingPullRequest(
        req: PullMirrorRequest?,
        originAddr: String = "",
        originHostId: String = "",
    ) {
        if (req == null) {
            pendingPullReqId = ""
            pendingPullReqClientId = ""
            pendingPullReqAllowCtrl = true
            pendingPullReqTimestampMs = 0L
            pendingPullReqOriginAddr = ""
            pendingPullReqOriginHostId = ""
        } else {
            pendingPullReqId = req.sessionId
            pendingPullReqClientId = req.clientDeviceId
            pendingPullReqAllowCtrl = req.allowControl
            pendingPullReqTimestampMs = req.timestampMs
            pendingPullReqOriginAddr = originAddr
            pendingPullReqOriginHostId = originHostId
        }
    }

    var pendingApkId by rememberSaveable { mutableStateOf("") }
    var pendingApkName by rememberSaveable { mutableStateOf("") }
    var pendingApkPath by rememberSaveable { mutableStateOf("") }
    var pendingApkSize by rememberSaveable { mutableLongStateOf(0L) }
    val pendingApkFile = remember(pendingApkId, pendingApkName, pendingApkPath, pendingApkSize) {
        if (pendingApkPath.isEmpty()) {
            null
        } else {
            ReceivedFile(
                id = pendingApkId,
                name = pendingApkName,
                path = pendingApkPath,
                size = pendingApkSize,
                isApk = true,
            )
        }
    }
    fun setPendingApkFile(file: ReceivedFile?) {
        if (file == null) {
            pendingApkId = ""
            pendingApkName = ""
            pendingApkPath = ""
            pendingApkSize = 0L
        } else {
            pendingApkId = file.id
            pendingApkName = file.name
            pendingApkPath = file.path
            pendingApkSize = file.size
        }
    }

    var showAccessibilityGuideDialog by rememberSaveable { mutableStateOf(false) }

    fun invalidatePendingPullMirror(reason: String, notifyPeerOnIo: Boolean = true) {
        val openReqId = pendingPullReqId
        if (openReqId.isNotEmpty()) {
            PullMirrorTracker.markRejectedOrSuperseded(openReqId)
            setPendingPullRequest(null)
            if (notifyPeerOnIo) {
                scope.launch(Dispatchers.IO) { session.rejectPullMirror(openReqId, reason) }
            }
        }
        val inflightConsent = pendingProjectionConsent
        if (inflightConsent.mode == PendingProjectionMode.PULL) {
            val inflightSid = inflightConsent.pullSessionId
            pendingProjectionConsent = ProjectionConsentPolicy.invalidatePull(inflightConsent)
            if (inflightSid.isNotEmpty()) {
                PullMirrorTracker.markRejectedOrSuperseded(inflightSid)
                if (notifyPeerOnIo) {
                    scope.launch(Dispatchers.IO) { session.rejectPullMirror(inflightSid, reason) }
                }
            }
        }
    }

    fun refreshHosts() {
        scope.launch {
            savedHosts = withContext(Dispatchers.IO) { session.listHosts() }
        }
    }

    fun refreshInbox() {
        scope.launch {
            inboxFiles = withContext(Dispatchers.IO) {
                InboxFilePolicy.listInboxFiles(InboxFilePolicy.inboxDir(context.filesDir))
            }
        }
    }

    fun disconnectSession() {
        if (hostActionBusy) return
        hostActionBusy = true
        disconnectEpoch.incrementAndGet()
        scope.launch {
            try {
                invalidatePendingPullMirror("disconnected")
                if (ProjectionService.isRunning.value || NativeBridge.mirrorState() != 0) {
                    ProjectionService.stop(context)
                    withContext(Dispatchers.IO) { NativeBridge.mirrorStop() }
                }
                if (NativeBridge.rdState() != 0) {
                    withContext(Dispatchers.IO) { NativeBridge.rdStop() }
                }
                withContext(Dispatchers.IO) { ForegroundKeep.stop(context.applicationContext) }
                activeAttachedHostId = null
                connState = session.state()
                activeAddr = ""
                routeKind = ""
                fileTransfers = emptyList()
                dismissedTransferKeys = emptySet()
                snackbarHostState.showSnackbar("已断开与桌面端的连接")
            } finally {
                hostActionBusy = false
            }
        }
    }

    val cameraPermissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted ->
        if (granted) {
            showQrScanner = true
        } else {
            scope.launch { snackbarHostState.showSnackbar("需要相机权限以扫描电脑端配对二维码") }
            showAddHostDialog = true
        }
    }

    fun openQrScanner() {
        val granted = ContextCompat.checkSelfPermission(
            context,
            Manifest.permission.CAMERA,
        ) == PackageManager.PERMISSION_GRANTED
        if (granted) {
            showQrScanner = true
        } else {
            cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
        }
    }

    fun autoPairFromUri(uri: String) {
        scope.launch {
            val parsed = withContext(Dispatchers.IO) { session.parsePairUri(uri) }
            if (!parsed.ok ||
                parsed.pin.isBlank() ||
                (parsed.addrs.isEmpty() && parsed.relayServer.isNullOrBlank()) ||
                RelaySecurityPolicy.shouldRequirePairConfirmation(parsed)
            ) {
                Log.i(
                    TAG,
                    "autoPairFromUri: routing to confirmation dialog (ok=${parsed.ok}, addrs=${parsed.addrs.size}, hasRelay=${!parsed.relayServer.isNullOrBlank()}, hasToken=${RelaySecurityPolicy.hasRelayToken(parsed.relayToken)}, plaintextRelay=${RelaySecurityPolicy.isPlaintextRelay(parsed.relayServer)}, hasPin=${parsed.pin.isNotBlank()})",
                )
                prefillPairUri = uri
                showAddHostDialog = true
                return@launch
            }
            val cleanRelay = parsed.relayServer?.trim()?.takeIf { it.isNotEmpty() }
            val cleanToken = parsed.relayToken?.trim()?.takeIf { it.isNotEmpty() }
            val cleanDevId = parsed.deviceId?.trim()?.takeIf { it.isNotEmpty() }
            val existingHosts = withContext(Dispatchers.IO) { session.listHosts() }
            val existingId = QrPayloadDecoder.pickExistingHostId(
                existing = existingHosts,
                deviceId = cleanDevId,
                addrs = parsed.addrs,
                port = parsed.port,
            )
            val hostName = parsed.name.trim().ifEmpty {
                parsed.addrs.firstOrNull() ?: cleanRelay ?: "桌面主机"
            }
            Log.i(
                TAG,
                "autoPairFromUri: pairing host='$hostName' deviceId=${cleanDevId ?: "-"} addrs=${parsed.addrs.size} port=${parsed.port} relay=${cleanRelay != null} reuseExisting=${existingId != null}",
            )
            val host = SavedHost(
                id = existingId ?: UUID.randomUUID().toString(),
                name = hostName,
                addrs = parsed.addrs,
                port = parsed.port,
                deviceId = cleanDevId,
                autoConnect = true,
                relayServer = cleanRelay,
                relayToken = cleanToken,
            )
            val saveErr = withContext(Dispatchers.IO) { session.saveHost(host) }
            if (saveErr.isNotEmpty()) {
                Log.w(TAG, "autoPairFromUri: saveHost failed for '$hostName': $saveErr")
                prefillPairUri = uri
                showAddHostDialog = true
                snackbarHostState.showSnackbar("保存主机失败: $saveErr")
                return@launch
            }
            if (parsed.addrs.isNotEmpty()) {
                prefs.desktopAddr = "${parsed.addrs.first()}:${parsed.port}"
            }
            prefs.pin = parsed.pin
            invalidatePendingPullMirror("superseded")
            activeAttachedHostId = host.id
            val (connErr, updatedHosts) = withContext(Dispatchers.IO) {
                val err = session.attachHost(host, parsed.pin)
                val list = session.listHosts()
                err to list
            }
            savedHosts = updatedHosts
            if (connErr.isNotEmpty()) {
                Log.w(TAG, "autoPairFromUri: attachHost failed for '$hostName': $connErr")
                prefillPairUri = uri
                showAddHostDialog = true
                snackbarHostState.showSnackbar("连接失败: $connErr")
                return@launch
            }
            Log.i(TAG, "autoPairFromUri: attachHost initiated for '$hostName' (id=${host.id})")
            snackbarHostState.showSnackbar("已扫码并正在连接 $hostName…")
        }
    }

    LaunchedEffect(incomingPairUri) {
        val uri = incomingPairUri
        if (!uri.isNullOrBlank()) {
            onConsumeIncomingPairUri()
            showQrScanner = false
            prefillPairUri = uri
            showAddHostDialog = true
        }
    }

    val mediaProjectionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val data = result.data
        val resultOk = result.resultCode == Activity.RESULT_OK && data != null
        val consentSnapshot = pendingProjectionConsent
        pendingProjectionConsent = PendingProjectionConsent()

        scope.launch {
            val (curState, curAddr, curHosts) = withContext(Dispatchers.IO) {
                Triple(session.state(), session.activeAddr(), session.listHosts())
            }
            val curHostId = MainScreenHostMatcher.resolveActiveHostId(
                activeAddr = curAddr,
                activeHostId = activeAttachedHostId,
                allHosts = curHosts,
            )
            val isPullSuperseded = consentSnapshot.pullSessionId.isNotEmpty() &&
                PullMirrorTracker.isRejectedOrSuperseded(consentSnapshot.pullSessionId)

            when (
                val decision = ProjectionConsentPolicy.resolveMediaProjectionResult(
                    state = consentSnapshot,
                    resultOk = resultOk,
                    curState = curState,
                    curAddr = curAddr,
                    curHostId = curHostId,
                    isPullSuperseded = isPullSuperseded,
                )
            ) {
                is PendingProjectionDecision.DropInvalidated -> {
                    val sid = decision.rejectPullSid
                    if (!sid.isNullOrEmpty()) {
                        val alreadyRejected = PullMirrorTracker.isRejectedOrSuperseded(sid)
                        PullMirrorTracker.markRejectedOrSuperseded(sid)
                        if (!alreadyRejected && curState == 2) {
                            withContext(Dispatchers.IO) { session.rejectPullMirror(sid, "superseded") }
                        }
                    }
                    if (consentSnapshot.mode != PendingProjectionMode.NONE) {
                        snackbarHostState.showSnackbar("投屏请求已取消或目标电脑已切换")
                    }
                }
                is PendingProjectionDecision.Cancelled -> {
                    val sid = decision.rejectPullSid
                    if (!sid.isNullOrEmpty()) {
                        val alreadyRejected = PullMirrorTracker.isRejectedOrSuperseded(sid)
                        PullMirrorTracker.markRejectedOrSuperseded(sid)
                        if (!alreadyRejected) {
                            withContext(Dispatchers.IO) { session.rejectPullMirror(sid, "cancelled") }
                        }
                    }
                    snackbarHostState.showSnackbar("已取消屏幕投屏授权")
                }
                is PendingProjectionDecision.StartPush -> {
                    if (data != null) {
                        val started = ProjectionService.start(
                            ctx = context,
                            resultCode = result.resultCode,
                            data = data,
                            maxLongSide = selectedResolution.maxLongSide,
                            fps = selectedMirrorFps,
                            bitrateKbps = selectedResolution.bitrateKbps,
                            allowControl = decision.allowControl,
                            pullSessionId = "",
                            mutePhoneSpeaker = mutePhoneOnMirror,
                            screenOffOnMirror = proScreenOffOnMirror && proEngineState.serviceBound,
                        )
                        snackbarHostState.showSnackbar(
                            if (started) "已开始屏幕投屏" else ProjectionService.statusText.value,
                        )
                    }
                }
                is PendingProjectionDecision.StartPull -> {
                    if (data != null) {
                        PullMirrorTracker.markRejectedOrSuperseded(decision.pullSessionId)
                        val started = ProjectionService.start(
                            ctx = context,
                            resultCode = result.resultCode,
                            data = data,
                            maxLongSide = selectedResolution.maxLongSide,
                            fps = selectedMirrorFps,
                            bitrateKbps = selectedResolution.bitrateKbps,
                            allowControl = decision.allowControl,
                            pullSessionId = decision.pullSessionId,
                            mutePhoneSpeaker = mutePhoneOnMirror,
                            screenOffOnMirror = proScreenOffOnMirror && proEngineState.serviceBound,
                        )
                        snackbarHostState.showSnackbar(
                            if (started) "已开始屏幕投屏" else ProjectionService.statusText.value,
                        )
                    }
                }
            }
        }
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
        val (shouldLaunchProjection, nextConsent) =
            ProjectionConsentPolicy.consumeAudioPermReady(pendingProjectionConsent)
        pendingProjectionConsent = nextConsent
        if (shouldLaunchProjection) {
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

    fun requestMediaProjection(
        pullSessionId: String,
        allowCtrl: Boolean,
        originAddr: String = activeAddr,
        originHostId: String = MainScreenHostMatcher.resolveActiveHostId(
            activeAddr = activeAddr,
            activeHostId = activeAttachedHostId,
            allHosts = savedHosts,
        ),
    ) {
        if (pullSessionId.isEmpty()) {
            // User-initiated PushMirror supersedes any stale pending PullMirror request.
            invalidatePendingPullMirror("superseded")
        } else if (PullMirrorTracker.isRejectedOrSuperseded(pullSessionId)) {
            scope.launch { snackbarHostState.showSnackbar("投屏请求已取消或过期") }
            return
        }
        when (
            VirtualDisplayFallbackPolicy.evaluate(
                proVirtualDisplayMode = proVirtualDisplayMode,
                proServiceBound = proEngineState.serviceBound,
            )
        ) {
            VirtualDisplayLaunchMode.VIRTUAL_DISPLAY -> {
                if (pullSessionId.isNotEmpty()) {
                    PullMirrorTracker.markRejectedOrSuperseded(pullSessionId)
                }
                val started = ProjectionService.startVirtualDisplay(
                    ctx = context,
                    maxLongSide = selectedResolution.maxLongSide,
                    fps = selectedMirrorFps,
                    bitrateKbps = selectedResolution.bitrateKbps,
                    allowControl = allowCtrl,
                    pullSessionId = pullSessionId,
                    launchPackage = proVirtualDisplayPackage.trim(),
                    orientation = proVirtualDisplayOrientation,
                )
                scope.launch {
                    snackbarHostState.showSnackbar(
                        if (started) {
                            "已启动 Pro 独立虚拟副屏投屏（无内部音频）"
                        } else {
                            ProjectionService.statusText.value
                        },
                    )
                }
                return
            }
            VirtualDisplayLaunchMode.FALLBACK_STANDARD -> {
                scope.launch {
                    snackbarHostState.showSnackbar("Pro 引擎未连接，独立虚拟副屏已回退为标准投屏（将请求系统录屏授权）")
                }
            }
            VirtualDisplayLaunchMode.STANDARD -> Unit
        }
        val willAskAudioPerm = Build.VERSION.SDK_INT >= 29 &&
            !hasRecordAudioPermission(context) &&
            !recordAudioPromptedThisSession
        pendingProjectionConsent = ProjectionConsentPolicy.startRequest(
            pullSessionId = pullSessionId,
            originAddr = originAddr,
            originHostId = originHostId,
            allowControl = allowCtrl,
            waitingForAudioPerm = willAskAudioPerm,
        )
        if (willAskAudioPerm) {
            recordAudioPromptedThisSession = true
            recordAudioLauncher.launch(Manifest.permission.RECORD_AUDIO)
        } else {
            launchMediaProjectionSystemPrompt()
        }
    }

    suspend fun ensureHostAttachedAndConnected(host: SavedHost): Boolean {
        val currentMatches = connState == 2 &&
            MainScreenHostMatcher.hostMatchesActive(host, activeAddr, activeAttachedHostId, savedHosts)
        if (currentMatches) return true
        if (host.addrs.isEmpty() && host.relayServer.isNullOrBlank()) {
            scope.launch { snackbarHostState.showSnackbar("主机缺少直连地址或 Relay 配置") }
            return false
        }
        invalidatePendingPullMirror("superseded")
        activeAttachedHostId = host.id
        val attachErr = withContext(Dispatchers.IO) {
            session.attachHost(host, "")
        }
        if (attachErr.isNotEmpty()) {
            val refreshed = withContext(Dispatchers.IO) { session.listHosts() }
            savedHosts = refreshed
            scope.launch { snackbarHostState.showSnackbar("连接失败: $attachErr") }
            return false
        }
        repeat(120) {
            val (st, addr, route) = withContext(Dispatchers.IO) {
                Triple(session.state(), session.activeAddr(), session.routeKind())
            }
            connState = st
            activeAddr = addr
            routeKind = route
            if (st == 2) return true
            if (st == 3) {
                val lastErr = withContext(Dispatchers.IO) { session.lastError() }.ifBlank { "连接失败" }
                scope.launch { snackbarHostState.showSnackbar("连接 ${host.name} 失败: $lastErr") }
                return false
            }
            delay(50)
        }
        scope.launch { snackbarHostState.showSnackbar("连接 ${host.name} 超时，请稍后重试") }
        return false
    }

    suspend fun dispatchShareItems(
        items: List<ShareIntentPolicy.PendingShareItem>,
    ): List<ShareIntentPolicy.PendingShareItem> {
        if (items.isEmpty()) return emptyList()
        var urlsSent = 0
        var filesSent = 0
        val failedItems = ArrayList<ShareIntentPolicy.PendingShareItem>()
        var firstError: String? = null
        val pendingProtected = ShareIntentPolicy.protectedCachePaths(pendingShareItems)

        val refreshedTransfers = withContext(Dispatchers.IO) {
            for (item in items) {
                when (item) {
                    is ShareIntentPolicy.PendingShareItem.UrlHandoff -> {
                        val ok = session.sendHandoff(item.url, item.title)
                        if (ok) {
                            urlsSent += 1
                        } else {
                            failedItems.add(item)
                            if (firstError == null) {
                                firstError = "网址发送失败：请确认已连接电脑"
                            }
                        }
                    }
                    is ShareIntentPolicy.PendingShareItem.OutboundFile -> {
                        val staged = File(item.stagedPath)
                        if (!staged.isFile) {
                            if (firstError == null) {
                                firstError = "缓存文件已失效: ${item.displayName}"
                            }
                            continue
                        }
                        val res = session.sendFile(staged.absolutePath, item.displayName)
                        if (res.ok) {
                            filesSent += 1
                        } else {
                            if (ShareIntentPolicy.isRetryableSendFileError(res.error)) {
                                failedItems.add(item)
                            } else {
                                ShareIntentPolicy.deleteOutboundFiles(
                                    context.cacheDir,
                                    listOf(staged.absolutePath),
                                )
                            }
                            if (firstError == null) {
                                firstError = res.error.ifBlank { "发送文件失败: ${item.displayName}" }
                            }
                        }
                    }
                }
            }
            val transfers = NativeBridge.fileTransfers()
            val retryPaths = ShareIntentPolicy.protectedCachePaths(failedItems)
            session.reconcileOutboundStagedTransfers(
                transfers = transfers,
                protectedQueuePaths = pendingProtected + retryPaths,
            )
            transfers
        }
        fileTransfers = refreshedTransfers

        val summary = buildList {
            if (filesSent > 0) add("已开始发送 $filesSent 个文件")
            if (urlsSent > 0) add("已发送 $urlsSent 个网址到电脑")
        }.joinToString("，")

        when {
            summary.isNotEmpty() && failedItems.isEmpty() -> {
                snackbarHostState.showSnackbar(summary)
            }
            summary.isNotEmpty() -> {
                snackbarHostState.showSnackbar("$summary；部分失败: ${firstError ?: "请重试"}")
            }
            firstError != null -> {
                snackbarHostState.showSnackbar(firstError!!)
            }
        }
        return failedItems
    }

    val pickFilesLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris ->
        val targetHostId = pickerTargetHostId
        pickerTargetHostId = null
        if (uris.isEmpty()) return@rememberLauncherForActivityResult
        scope.launch {
            val pendingProtected = ShareIntentPolicy.protectedCachePaths(pendingShareItems)
            val stageResult = withContext(Dispatchers.IO) {
                stageContentUrisOnIo(
                    ctx = context,
                    uris = uris,
                    protectedPaths = pendingProtected + session.activeOutboundStagedPaths(),
                )
            }
            if (stageResult.items.isEmpty()) {
                val msg = stageResult.errors.firstOrNull() ?: "未能读取所选文件"
                snackbarHostState.showSnackbar(msg)
                return@launch
            }
            if (stageResult.errors.isNotEmpty()) {
                snackbarHostState.showSnackbar("部分文件跳过: ${stageResult.errors.first()}")
            }
            val targetHost = targetHostId?.let { id -> savedHosts.firstOrNull { it.id == id } }
            if (targetHost != null && !ensureHostAttachedAndConnected(targetHost)) {
                updatePendingShareItems(
                    ShareIntentPolicy.appendPendingItems(pendingShareItems, stageResult.items),
                )
                snackbarHostState.showSnackbar("未连接 ${targetHost.name}，已暂存所选文件")
                return@launch
            }
            val curState = withContext(Dispatchers.IO) { session.state() }
            when (ShareIntentPolicy.decideShareDispatch(curState)) {
                ShareIntentPolicy.ShareConnectionAction.DISPATCH_NOW -> {
                    val remaining = dispatchShareItems(stageResult.items)
                    if (remaining.isNotEmpty()) {
                        updatePendingShareItems(
                            ShareIntentPolicy.appendPendingItems(pendingShareItems, remaining),
                        )
                    }
                }
                ShareIntentPolicy.ShareConnectionAction.HOLD_PENDING -> {
                    updatePendingShareItems(
                        ShareIntentPolicy.appendPendingItems(pendingShareItems, stageResult.items),
                    )
                    snackbarHostState.showSnackbar("当前未连接电脑，已暂存 ${stageResult.items.size} 个待发送文件")
                }
            }
        }
    }

    fun launchFilePicker(targetHostId: String? = null) {
        pickerTargetHostId = targetHostId
        pickFilesLauncher.launch(arrayOf("*/*"))
    }

    fun triggerClipboardUrlHandoff() {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        val clipText = cm.primaryClip
            ?.takeIf { it.itemCount > 0 }
            ?.getItemAt(0)
            ?.coerceToText(context)
            ?.toString()
            .orEmpty()
        val parsed = ShareIntentPolicy.extractSharedHandoff(clipText)
        if (parsed.isSuccess) {
            val cand = parsed.getOrThrow()
            scope.launch {
                val ok = withContext(Dispatchers.IO) {
                    session.sendHandoff(cand.url, cand.title)
                }
                if (ok) {
                    snackbarHostState.showSnackbar("已发送网址到电脑: ${cand.url}")
                } else {
                    prefillHandoffUrl = cand.url
                    prefillHandoffTitle = cand.title
                    showUrlHandoffDialog = true
                    snackbarHostState.showSnackbar("发送失败：请先连接电脑")
                }
            }
        } else {
            prefillHandoffUrl = ""
            prefillHandoffTitle = ""
            showUrlHandoffDialog = true
            scope.launch {
                val reason = parsed.exceptionOrNull()?.message ?: "剪贴板中未检测到有效 http/https 网址"
                snackbarHostState.showSnackbar(reason)
            }
        }
    }

    fun triggerMediaCommand(command: String, label: String) {
        scope.launch {
            val ok = withContext(Dispatchers.IO) { session.sendMediaCommand(command) }
            if (ok) {
                lastMediaFeedback = "已发送: $label"
            } else {
                lastMediaFeedback = "发送失败: $label"
                snackbarHostState.showSnackbar("媒体指令「$label」发送失败：请确认已连接电脑")
            }
        }
    }

    LaunchedEffect(incomingShare?.seq) {
        val payload = incomingShare ?: return@LaunchedEffect
        onConsumeIncomingShare()

        val extractedItems = ArrayList<ShareIntentPolicy.PendingShareItem>()
        val errors = ArrayList<String>()

        if (payload.rejectedUriCount > 0) {
            errors.add("已忽略 ${payload.rejectedUriCount} 个不支持的文件来源（仅支持 content://）")
        }

        if (payload.streamUris.isNotEmpty()) {
            val pendingProtected = ShareIntentPolicy.protectedCachePaths(pendingShareItems)
            val staged = withContext(Dispatchers.IO) {
                stageContentUrisOnIo(
                    ctx = context,
                    uris = payload.streamUris,
                    protectedPaths = pendingProtected + session.activeOutboundStagedPaths(),
                )
            }
            extractedItems.addAll(staged.items)
            errors.addAll(staged.errors)
        } else if (!payload.sharedText.isNullOrBlank()) {
            val parsed = ShareIntentPolicy.extractSharedHandoff(
                sharedText = payload.sharedText,
                sharedSubject = payload.sharedSubject,
            )
            parsed.onSuccess { cand ->
                extractedItems.add(
                    ShareIntentPolicy.PendingShareItem.UrlHandoff(
                        url = cand.url,
                        title = cand.title,
                    ),
                )
            }.onFailure { err ->
                errors.add(err.message ?: "无法识别分享链接（仅支持 http:// 或 https://）")
            }
        }

        if (extractedItems.isEmpty()) {
            val errMsg = errors.firstOrNull() ?: "分享内容为空或格式不支持"
            snackbarHostState.showSnackbar(errMsg)
            return@LaunchedEffect
        }

        if (errors.isNotEmpty()) {
            snackbarHostState.showSnackbar(errors.first())
        }

        val curState = withContext(Dispatchers.IO) { session.state() }
        when (ShareIntentPolicy.decideShareDispatch(curState)) {
            ShareIntentPolicy.ShareConnectionAction.DISPATCH_NOW -> {
                val remaining = dispatchShareItems(extractedItems)
                if (remaining.isNotEmpty()) {
                    updatePendingShareItems(
                        ShareIntentPolicy.appendPendingItems(pendingShareItems, remaining),
                    )
                }
            }
            ShareIntentPolicy.ShareConnectionAction.HOLD_PENDING -> {
                updatePendingShareItems(
                    ShareIntentPolicy.appendPendingItems(pendingShareItems, extractedItems),
                )
                snackbarHostState.showSnackbar("当前未连接电脑，已暂存分享内容，连接后可一键发送")
            }
        }
    }

    // Foreground-gated 1s status, host list, PullMirror, and received-file poll off Dispatchers.Main.
    LaunchedEffect(isForeground) {
        if (!isForeground) return@LaunchedEffect
        refreshInbox()
        var prevActiveTargetAddr = activeAddr
        var prevActiveTargetHostId = MainScreenHostMatcher.resolveActiveHostId(
            activeAddr = activeAddr,
            activeHostId = activeAttachedHostId,
            allHosts = savedHosts,
        )
        var autoStartAttemptedThisConnect = false
        while (isActive) {
            val epochBeforePoll = disconnectEpoch.get()
            val pendingProtectedSnapshot = ShareIntentPolicy.protectedCachePaths(pendingShareItems)
            val poll = withContext(Dispatchers.IO) {
                val st = session.state()
                val addr = session.activeAddr()
                val route = session.routeKind()
                val err = if (st == 3) session.lastError() else ""
                val id = session.identity
                val hosts = session.listHosts()
                val pullReqs = session.takePullMirrorRequests()
                val rxFiles = session.takeReceivedFiles()
                val transfers = NativeBridge.fileTransfers()
                val parity = session.pollInboundDesktopParity(inForeground = true)
                session.reconcileOutboundStagedTransfers(
                    transfers = transfers,
                    protectedQueuePaths = pendingProtectedSnapshot,
                )
                MainPollSnapshot(
                    state = st,
                    addr = addr,
                    route = route,
                    lastError = err,
                    deviceId = id,
                    hosts = hosts,
                    pullRequests = pullReqs,
                    receivedFiles = rxFiles,
                    fileTransfers = transfers,
                    parity = parity,
                )
            }
            if (disconnectEpoch.get() != epochBeforePoll) {
                autoStartAttemptedThisConnect = false
                delay(1_000L)
                continue
            }
            if (poll.state != connState) {
                if (poll.state == 3) {
                    val err = poll.lastError.ifBlank { "unknown" }
                    Log.w(TAG, "session state: $connState -> ${poll.state} addr=${poll.addr.ifBlank { "-" }} route=${poll.route.ifBlank { "-" }} err=$err")
                } else {
                    Log.i(TAG, "session state: $connState -> ${poll.state} addr=${poll.addr.ifBlank { "-" }} route=${poll.route.ifBlank { "-" }}")
                }
            }
            val currentMatchedHostId = MainScreenHostMatcher.resolveActiveHostId(
                activeAddr = poll.addr,
                activeHostId = activeAttachedHostId,
                allHosts = poll.hosts,
            )
            val consentSnap = pendingProjectionConsent
            val targetChanged = poll.state != 2 ||
                (prevActiveTargetAddr.isNotEmpty() && poll.addr != prevActiveTargetAddr) ||
                (prevActiveTargetHostId.isNotEmpty() && currentMatchedHostId.isNotEmpty() && currentMatchedHostId != prevActiveTargetHostId) ||
                (pendingPullReqId.isNotEmpty() && pendingPullReqOriginAddr.isNotEmpty() && poll.addr != pendingPullReqOriginAddr) ||
                (pendingPullReqId.isNotEmpty() && pendingPullReqOriginHostId.isNotEmpty() && currentMatchedHostId != pendingPullReqOriginHostId) ||
                (consentSnap.mode == PendingProjectionMode.PULL && consentSnap.originAddr.isNotEmpty() && poll.addr != consentSnap.originAddr) ||
                (consentSnap.mode == PendingProjectionMode.PULL && consentSnap.originHostId.isNotEmpty() && currentMatchedHostId != consentSnap.originHostId)
            if (targetChanged) {
                invalidatePendingPullMirror("superseded", notifyPeerOnIo = poll.state == 2)
            }
            if (poll.state == 2 && poll.addr.isNotEmpty()) {
                prevActiveTargetAddr = poll.addr
                prevActiveTargetHostId = currentMatchedHostId
            } else if (poll.state != 2) {
                prevActiveTargetAddr = ""
                prevActiveTargetHostId = ""
            }

            connState = poll.state
            activeAddr = poll.addr
            routeKind = poll.route
            deviceId = poll.deviceId
            if (poll.state != 2) {
                autoStartAttemptedThisConnect = false
            } else if (ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                    isUiForeground = isForeground,
                    connState = poll.state,
                    serviceState = ForegroundKeep.state,
                    hostActionBusy = hostActionBusy,
                    retryFailedAllowed = !autoStartAttemptedThisConnect,
                )
            ) {
                autoStartAttemptedThisConnect = true
                withContext(Dispatchers.IO) {
                    if (disconnectEpoch.get() == epochBeforePoll && !hostActionBusy) {
                        ForegroundKeep.startIfSessionConnected(context.applicationContext)
                    }
                }
            }
            if (poll.state == 2 && prefs.pin.isNotEmpty()) {
                prefs.pin = ""
            }
            notifEnabled = isNotificationListenerEnabled(context) && hasPostNotificationsPermission(context)
            recordAudioGranted = hasRecordAudioPermission(context)
            savedHosts = poll.hosts

            val consentInFlight = pendingProjectionConsent.mode == PendingProjectionMode.PULL ||
                pendingProjectionConsent.mode == PendingProjectionMode.PUSH
            if (poll.pullRequests.isNotEmpty()) {
                if (poll.state != 2) {
                    for (stale in poll.pullRequests) {
                        PullMirrorTracker.markRejectedOrSuperseded(stale.sessionId)
                    }
                } else if (projectionRunning || consentInFlight) {
                    val busyIds = poll.pullRequests.map { it.sessionId }.filter { it.isNotBlank() }
                    for (sid in busyIds) {
                        PullMirrorTracker.markRejectedOrSuperseded(sid)
                    }
                    if (busyIds.isNotEmpty()) {
                        scope.launch(Dispatchers.IO) {
                            for (sid in busyIds) {
                                session.rejectPullMirror(sid, "busy")
                            }
                        }
                    }
                } else {
                    val (latest, superseded) = PullMirrorTracker.filterIncomingBatch(poll.pullRequests)
                    if (superseded.isNotEmpty()) {
                        val supersededIds = superseded.map { it.sessionId }
                        for (sid in supersededIds) {
                            PullMirrorTracker.markRejectedOrSuperseded(sid)
                        }
                        scope.launch(Dispatchers.IO) {
                            for (sid in supersededIds) {
                                session.rejectPullMirror(sid, "superseded")
                            }
                        }
                    }
                    if (latest != null) {
                        val prevOpen = pendingPullRequest
                        if (prevOpen != null && prevOpen.sessionId != latest.sessionId) {
                            PullMirrorTracker.markRejectedOrSuperseded(prevOpen.sessionId)
                            scope.launch(Dispatchers.IO) {
                                session.rejectPullMirror(prevOpen.sessionId, "superseded")
                            }
                        }
                        PullMirrorTracker.markSeen(latest.sessionId)
                        setPendingPullRequest(latest, poll.addr, currentMatchedHostId)
                    }
                }
            }

            val prevReceivingIds = fileTransfers.asSequence()
                .filter { it.state == "receiving" }
                .map { it.transferId }
                .toSet()
            val prevSendingIds = fileTransfers.asSequence()
                .filter { it.state == "sending" }
                .map { it.transferId }
                .toSet()
            val transferFinished = prevReceivingIds.any { prevId ->
                val cur = poll.fileTransfers.firstOrNull { it.transferId == prevId }
                cur == null || cur.state == "completed"
            }
            for (prevId in prevSendingIds) {
                val cur = poll.fileTransfers.firstOrNull { it.transferId == prevId }
                if (cur != null && cur.state == "completed") {
                    val label = cur.fileName.ifBlank { cur.transferId }
                    scope.launch { snackbarHostState.showSnackbar("已发送文件: $label") }
                }
            }
            fileTransfers = poll.fileTransfers
            if (poll.fileTransfers.isEmpty()) {
                dismissedTransferKeys = emptySet()
            } else if (dismissedTransferKeys.isNotEmpty()) {
                val liveKeys = poll.fileTransfers.mapTo(HashSet()) { InboxFilePolicy.transferDismissKey(it) }
                dismissedTransferKeys = dismissedTransferKeys.intersect(liveKeys)
            }
            if (poll.receivedFiles.isNotEmpty() || transferFinished) {
                refreshInbox()
            }
            for (file in poll.receivedFiles) {
                if (file.isApk) {
                    setPendingApkFile(file)
                } else {
                    scope.launch {
                        snackbarHostState.showSnackbar("已接收文件: ${file.name}")
                    }
                }
            }
            for (handoff in poll.parity.autoOpenHandoffs) {
                val err = openValidatedBrowserUrl(context, handoff.url)
                if (err != null) {
                    scope.launch { snackbarHostState.showSnackbar(err) }
                }
            }
            if (poll.parity.locateStarted != null) {
                ForegroundKeep.startLocateAlarm(
                    ctx = context,
                    alert = poll.parity.locateStarted,
                    postNotification = false,
                )
            } else if (poll.parity.locateStopped) {
                ForegroundKeep.stopLocate(context, null)
            }
            delay(
                if (poll.fileTransfers.any { it.state == "receiving" || it.state == "sending" }) {
                    500L
                } else {
                    1_000L
                },
            )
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
            if (session.shouldSendLocalClip(text) &&
                !ProEngineManager.shouldSuppressClipboardEcho(text)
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
        ProEngineManager.refreshStatus()
        proStatus = withContext(Dispatchers.IO) { AndroidProHelper.inspect(context) }
        AndroidUpdater.maybeAutoCheck(context)
        while (isActive) {
            val clips = withContext(Dispatchers.IO) { session.takeClips() }
            val latest = clips.lastOrNull { it.isNotEmpty() }
            if (latest != null && session.tryMarkRemoteClipApplied(latest)) {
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
                .padding(innerPadding),
        ) {
            activeLocateAlert?.let { alert ->
                LocateAlertBanner(
                    alert = alert,
                    onStopRing = { ForegroundKeep.stopLocate(context, alert.requestId) },
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp, vertical = 8.dp),
                )
            }
            Column(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth()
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
                Column(modifier = Modifier.weight(1f)) {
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
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        onClick = { openQrScanner() },
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    ) {
                        Text("扫码配对", fontSize = 13.sp)
                    }
                    FilledTonalButton(
                        onClick = {
                            prefillPairUri = ""
                            showAddHostDialog = true
                        },
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    ) {
                        Text("手动添加", fontSize = 13.sp)
                    }
                }
            }

            // Optional In-App GitHub Release Update Banner
            when (val upPhase = updateUiState.phase) {
                is AndroidUpdatePhase.Available -> {
                    if (upPhase.release.tag != dismissedUpdateTag) {
                        Surface(
                            shape = RoundedCornerShape(12.dp),
                            color = MaterialTheme.colorScheme.primaryContainer,
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Row(
                                modifier = Modifier.padding(12.dp),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        text = "发现新版本 ${upPhase.release.tag}",
                                        style = MaterialTheme.typography.titleSmall,
                                        fontWeight = FontWeight.SemiBold,
                                        color = MaterialTheme.colorScheme.onPrimaryContainer,
                                    )
                                    Text(
                                        text = "来自 GitHub Releases（SHA-256 校验）",
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onPrimaryContainer,
                                    )
                                }
                                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                                    Button(
                                        onClick = { AndroidUpdater.downloadAndInstall(context, upPhase.release) },
                                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                                    ) {
                                        Text("更新", fontSize = 12.sp)
                                    }
                                    TextButton(onClick = { dismissedUpdateTag = upPhase.release.tag }) {
                                        Text("忽略", fontSize = 12.sp)
                                    }
                                }
                            }
                        }
                    }
                }
                is AndroidUpdatePhase.ReadyToInstall -> {
                    Surface(
                        shape = RoundedCornerShape(12.dp),
                        color = MaterialTheme.colorScheme.tertiaryContainer,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Row(
                            modifier = Modifier.padding(12.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = "${upPhase.release.tag} 安装包已就绪",
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.SemiBold,
                                color = MaterialTheme.colorScheme.onTertiaryContainer,
                                modifier = Modifier.weight(1f),
                            )
                            Button(
                                onClick = {
                                    val err = AndroidUpdater.triggerInstall(context, upPhase.apkFile)
                                    if (err != null) {
                                        scope.launch { snackbarHostState.showSnackbar(err) }
                                    }
                                },
                                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                            ) {
                                Text("立即安装", fontSize = 12.sp)
                            }
                        }
                    }
                }
                else -> Unit
            }

            if (pendingShareItems.isNotEmpty()) {
                val quickTargetHost = savedHosts.firstOrNull { it.autoConnect } ?: savedHosts.firstOrNull()
                PendingShareBannerCard(
                    items = pendingShareItems,
                    isConnected = connState == 2,
                    busy = pendingShareBusy || hostActionBusy,
                    quickTargetHostName = quickTargetHost?.name,
                    onSendNow = {
                        if (pendingShareBusy) return@PendingShareBannerCard
                        pendingShareBusy = true
                        scope.launch {
                            try {
                                val remaining = dispatchShareItems(pendingShareItems)
                                updatePendingShareItems(remaining)
                            } finally {
                                pendingShareBusy = false
                            }
                        }
                    },
                    onConnectAndSend = {
                        val target = quickTargetHost ?: return@PendingShareBannerCard
                        if (pendingShareBusy || hostActionBusy) return@PendingShareBannerCard
                        pendingShareBusy = true
                        scope.launch {
                            try {
                                if (ensureHostAttachedAndConnected(target)) {
                                    val remaining = dispatchShareItems(pendingShareItems)
                                    updatePendingShareItems(remaining)
                                }
                            } finally {
                                pendingShareBusy = false
                            }
                        }
                    },
                    onDiscard = {
                        val discardedPaths = ShareIntentPolicy.protectedCachePaths(pendingShareItems) -
                            session.activeOutboundStagedPaths()
                        updatePendingShareItems(emptyList())
                        if (discardedPaths.isNotEmpty()) {
                            scope.launch(Dispatchers.IO) {
                                ShareIntentPolicy.deleteOutboundFiles(context.cacheDir, discardedPaths)
                            }
                        }
                    },
                )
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
                        PermissionPill("PRO 引擎", proEngineState.serviceBound)
                        PermissionPill("PRO 免弹窗", proStatus.projectMediaAllowed)
                    }

                    if (connState == 1 || connState == 2) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.End,
                        ) {
                            OutlinedButton(
                                onClick = { disconnectSession() },
                                enabled = !hostActionBusy,
                                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                            ) {
                                Text("断开连接", fontSize = 12.sp)
                            }
                        }
                    }
                }
            }

            if (receivedHandoffs.isNotEmpty()) {
                InboundHandoffsCard(
                    handoffs = receivedHandoffs,
                    onOpen = { handoff ->
                        val err = openValidatedBrowserUrl(context, handoff.url)
                        if (err != null) {
                            scope.launch { snackbarHostState.showSnackbar(err) }
                        } else {
                            session.dismissHandoff(handoff.id)
                        }
                    },
                    onDismiss = { handoff -> session.dismissHandoff(handoff.id) },
                    onDismissAll = { session.clearAllHandoffs() },
                )
            }

            if (connState == 2) {
                remoteMediaState?.let { media ->
                    NowPlayingCard(
                        media = media,
                        lastFeedback = lastMediaFeedback,
                        onSendCommand = { cmd, label -> triggerMediaCommand(cmd, label) },
                    )
                }
            }

            // 2. Saved Hosts List
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(
                    text = "已保存的电脑 (${savedHosts.size})",
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                )
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    listOf(
                        "ultra_smooth" to "超流畅",
                        "smooth" to "流畅",
                        "balanced" to "均衡",
                        "sharp" to "高清",
                    ).forEach { (key, label) ->
                        FilterChip(
                            selected = remoteDesktopPreset == key,
                            onClick = {
                                remoteDesktopPreset = key
                                prefs.remoteDesktopPreset = key
                            },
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
                            text = "在电脑端打开 Tetherly 客户端点击「配对设备」，用手机直接扫码即可完成配对。",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                            Button(onClick = { openQrScanner() }) {
                                Text("扫码配对")
                            }
                            OutlinedButton(onClick = {
                                prefillPairUri = ""
                                showAddHostDialog = true
                            }) {
                                Text("局域网 / 手动配对")
                            }
                        }
                    }
                }
            } else {
                savedHosts.forEach { host ->
                    val hostMatchesActive = MainScreenHostMatcher.hostMatchesActive(
                        host = host,
                        activeAddr = activeAddr,
                        activeHostId = activeAttachedHostId,
                        allHosts = savedHosts,
                    )
                    SavedHostCard(
                        host = host,
                        isCurrentActive = hostMatchesActive,
                        isConnected = connState == 2,
                        isConnecting = connState == 1,
                        projectionRunning = projectionRunning,
                        onConnect = {
                            if (hostActionBusy) return@SavedHostCard
                            hostActionBusy = true
                            scope.launch {
                                try {
                                    invalidatePendingPullMirror("superseded")
                                    activeAttachedHostId = host.id
                                    val (err, hosts) = withContext(Dispatchers.IO) {
                                        val res = session.attachHost(host, "")
                                        res to session.listHosts()
                                    }
                                    savedHosts = hosts
                                    snackbarHostState.showSnackbar(
                                        if (err.isEmpty()) "正在连接 ${host.name}" else "连接失败: $err",
                                    )
                                } finally {
                                    hostActionBusy = false
                                }
                            }
                        },
                        onDisconnect = { disconnectSession() },
                        onEdit = { hostBeingEdited = host },
                        onRemoteControl = {
                            if (hostActionBusy) return@SavedHostCard
                            hostActionBusy = true
                            scope.launch {
                                try {
                                    if (ProjectionService.isRunning.value || NativeBridge.mirrorState() != 0) {
                                        ProjectionService.stop(context)
                                        withContext(Dispatchers.IO) { NativeBridge.mirrorStop() }
                                    }
                                    if (!ensureHostAttachedAndConnected(host)) {
                                        return@launch
                                    }
                                    context.startActivity(
                                        Intent(context, RemoteDesktopActivity::class.java).apply {
                                            putExtra(RemoteDesktopActivity.EXTRA_HOST_NAME, host.name)
                                            putExtra(RemoteDesktopActivity.EXTRA_PRESET, remoteDesktopPreset)
                                        },
                                    )
                                } finally {
                                    hostActionBusy = false
                                }
                            }
                        },
                        onStartProjection = {
                            if (hostActionBusy) return@SavedHostCard
                            if (projectionRunning) {
                                scope.launch {
                                    snackbarHostState.showSnackbar("投屏已在运行中")
                                }
                            } else {
                                hostActionBusy = true
                                scope.launch {
                                    try {
                                        if (NativeBridge.rdState() in 1..3) {
                                            withContext(Dispatchers.IO) { NativeBridge.rdStop() }
                                        }
                                        if (!ensureHostAttachedAndConnected(host)) {
                                            return@launch
                                        }
                                        if (allowControl && !accessibilityRunning && !proEngineState.serviceBound) {
                                            showAccessibilityGuideDialog = true
                                        } else {
                                            requestMediaProjection(
                                                pullSessionId = "",
                                                allowCtrl = allowControl,
                                            )
                                        }
                                    } finally {
                                        hostActionBusy = false
                                    }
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
                                scope.launch {
                                    val ok = withContext(Dispatchers.IO) { session.sendClip(text) }
                                    snackbarHostState.showSnackbar(
                                        if (ok) "已发送手机剪贴板到电脑" else "发送失败：请先连接电脑",
                                    )
                                }
                            }
                        },
                        onSendFiles = { launchFilePicker(host.id) },
                        onOpenUrlHandoff = {
                            prefillHandoffUrl = ""
                            prefillHandoffTitle = ""
                            showUrlHandoffDialog = true
                        },
                        onPasteAndSendUrl = { triggerClipboardUrlHandoff() },
                        onSendMediaCommand = { cmd, label -> triggerMediaCommand(cmd, label) },
                        lastMediaFeedback = lastMediaFeedback,
                        onRemove = { hostPendingRemove = host },
                    )
                }
                if (connState == 2 && savedHosts.none {
                        MainScreenHostMatcher.hostMatchesActive(
                            host = it,
                            activeAddr = activeAddr,
                            activeHostId = activeAttachedHostId,
                            allHosts = savedHosts,
                        )
                    }
                ) {
                    Card(
                        modifier = Modifier.fillMaxWidth(),
                        border = BorderStroke(1.5.dp, MaterialTheme.colorScheme.primary),
                    ) {
                        Column(
                            modifier = Modifier.padding(14.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Text(
                                text = "已连接电脑快捷控制",
                                style = MaterialTheme.typography.titleMedium,
                                fontWeight = FontWeight.SemiBold,
                            )
                            ConnectedQuickControlPanel(
                                onSendFiles = { launchFilePicker(null) },
                                onOpenUrlHandoff = {
                                    prefillHandoffUrl = ""
                                    prefillHandoffTitle = ""
                                    showUrlHandoffDialog = true
                                },
                                onPasteAndSendUrl = { triggerClipboardUrlHandoff() },
                                onSendMediaCommand = { cmd, label -> triggerMediaCommand(cmd, label) },
                                lastMediaFeedback = lastMediaFeedback,
                                showSendFileButton = true,
                            )
                        }
                    }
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
                                    onClick = {
                                        selectedResolution = res
                                        if (projectionRunning) {
                                            ProjectionService.updateEncoder(
                                                ctx = context,
                                                bitrateKbps = res.bitrateKbps,
                                                fps = selectedMirrorFps,
                                                maxLongSide = res.maxLongSide,
                                            )
                                        }
                                    },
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
                                    if (proEngineState.serviceBound && proEngineState.virtualDisplayId <= 0) {
                                        OutlinedButton(
                                            onClick = { ProjectionService.toggleScreenOff(context) },
                                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                                        ) {
                                            Text(
                                                if (proEngineState.screenPowerOff) "点亮屏幕" else "熄屏挂机",
                                                fontSize = 12.sp,
                                            )
                                        }
                                        Spacer(Modifier.width(6.dp))
                                    }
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

                    if (projectionRunning) {
                        LiveMirrorEncoderCard(
                            selectedResolution = selectedResolution,
                            selectedFps = selectedMirrorFps,
                            onSelectResolution = { res ->
                                selectedResolution = res
                                ProjectionService.updateEncoder(
                                    ctx = context,
                                    bitrateKbps = res.bitrateKbps,
                                    fps = selectedMirrorFps,
                                    maxLongSide = res.maxLongSide,
                                )
                            },
                            onSelectFps = { fps ->
                                val clampedFps = MirrorEncoderPolicy.clampFps(fps)
                                selectedMirrorFps = clampedFps
                                ProjectionService.updateEncoder(
                                    ctx = context,
                                    bitrateKbps = selectedResolution.bitrateKbps,
                                    fps = clampedFps,
                                    maxLongSide = selectedResolution.maxLongSide,
                                )
                            },
                        )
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

            // 4. Android Pro Mode Card (Shizuku Engine: Screen-off / Virtual Display / InputManager / PROJECT_MEDIA)
            ProModeCard(
                status = proStatus,
                engineState = proEngineState,
                projectionRunning = projectionRunning,
                screenOffOnMirror = proScreenOffOnMirror,
                onToggleScreenOff = {
                    proScreenOffOnMirror = it
                    prefs.proScreenOffOnMirror = it
                },
                virtualDisplayMode = proVirtualDisplayMode,
                onToggleVirtualDisplay = {
                    proVirtualDisplayMode = it
                    prefs.proVirtualDisplayMode = it
                },
                virtualDisplayPackage = proVirtualDisplayPackage,
                onChangeVirtualDisplayPackage = {
                    proVirtualDisplayPackage = it
                    prefs.proVirtualDisplayPackage = it
                },
                virtualDisplayOrientation = proVirtualDisplayOrientation,
                onChangeVirtualDisplayOrientation = { orient ->
                    val norm = Prefs.normalizeVirtualOrientation(orient)
                    proVirtualDisplayOrientation = norm
                    prefs.proVirtualDisplayOrientation = norm
                    if (projectionRunning && proEngineState.virtualDisplayId > 0) {
                        ProjectionService.setVirtualDisplayOrientation(norm)
                    }
                },
                onOpenAppPicker = { showAppPickerDialog = true },
                onLaunchAppNow = {
                    val pkg = proVirtualDisplayPackage.trim()
                    scope.launch {
                        val ok = withContext(Dispatchers.IO) {
                            ProEngineManager.launchAppOnVirtualDisplay(pkg)
                        }
                        snackbarHostState.showSnackbar(
                            if (ok) "已在虚拟副屏启动应用" else "虚拟副屏启动应用失败",
                        )
                    }
                },
                onRequestAndBindShizuku = {
                    ProEngineManager.requestPermissionAndBind()
                    scope.launch {
                        proStatus = withContext(Dispatchers.IO) { AndroidProHelper.inspect(context) }
                    }
                },
                onRestartPro = {
                    if (projectionRunning && proEngineState.virtualDisplayId > 0) {
                        ProjectionService.stop(context)
                    }
                    ProEngineManager.restartService()
                    scope.launch {
                        proStatus = withContext(Dispatchers.IO) { AndroidProHelper.inspect(context) }
                    }
                },
                onDisconnectPro = {
                    if (projectionRunning && proEngineState.virtualDisplayId > 0) {
                        ProjectionService.stop(context)
                    }
                    ProEngineManager.unbindService()
                    scope.launch {
                        proStatus = withContext(Dispatchers.IO) { AndroidProHelper.inspect(context) }
                        snackbarHostState.showSnackbar("已断开 Pro 引擎")
                    }
                },
                onGrantProjectMedia = {
                    scope.launch {
                        val (ok, inspected) = withContext(Dispatchers.IO) {
                            val granted = ProEngineManager.grantProjectMedia()
                            val status = AndroidProHelper.inspect(context)
                            granted to status
                        }
                        proStatus = inspected
                        snackbarHostState.showSnackbar(
                            if (ok) "已通过 Shizuku 授予 PROJECT_MEDIA" else "授予失败：请先绑定 Pro 引擎",
                        )
                    }
                },
                onRefresh = {
                    ProEngineManager.refreshStatus()
                    scope.launch {
                        proStatus = withContext(Dispatchers.IO) { AndroidProHelper.inspect(context) }
                    }
                },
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

            // 5. Received Files Inbox Card
            val visibleTransfers = remember(fileTransfers, dismissedTransferKeys) {
                InboxFilePolicy.filterVisibleTransfers(fileTransfers, dismissedTransferKeys)
            }
            ReceivedFilesInboxCard(
                entries = inboxFiles,
                transfers = visibleTransfers,
                onSendFiles = { launchFilePicker(null) },
                onRefresh = {
                    refreshInbox()
                    val pendingProtected = ShareIntentPolicy.protectedCachePaths(pendingShareItems)
                    scope.launch {
                        fileTransfers = withContext(Dispatchers.IO) {
                            val transfers = NativeBridge.fileTransfers()
                            session.reconcileOutboundStagedTransfers(transfers, pendingProtected)
                            transfers
                        }
                    }
                },
                onCancelTransfer = { transfer ->
                    val pendingProtected = ShareIntentPolicy.protectedCachePaths(pendingShareItems)
                    scope.launch {
                        val ok = withContext(Dispatchers.IO) {
                            NativeBridge.cancelFileTransfer(transfer.transferId)
                        }
                        fileTransfers = withContext(Dispatchers.IO) {
                            val transfers = NativeBridge.fileTransfers()
                            session.reconcileOutboundStagedTransfers(transfers, pendingProtected)
                            transfers
                        }
                        val label = transfer.fileName.ifBlank { transfer.transferId }
                        val dirAction = if (transfer.isOutbound) "发送" else "接收"
                        snackbarHostState.showSnackbar(
                            if (ok) "已取消$dirAction $label" else "无法取消 $label",
                        )
                    }
                },
                onDismissTransfer = { transfer ->
                    dismissedTransferKeys =
                        dismissedTransferKeys + InboxFilePolicy.transferDismissKey(transfer)
                },
                onOpen = { entry ->
                    if (entry.isApk) {
                        val err = AndroidUpdater.triggerInstall(context, entry.file)
                        if (err != null) {
                            scope.launch { snackbarHostState.showSnackbar(err) }
                        }
                    } else {
                        val err = openInboxFile(context, entry)
                        if (err != null) {
                            scope.launch { snackbarHostState.showSnackbar(err) }
                        }
                    }
                },
                onShare = { entry ->
                    val err = shareInboxFile(context, entry)
                    if (err != null) {
                        scope.launch { snackbarHostState.showSnackbar(err) }
                    }
                },
                onSaveToDownloads = { entry ->
                    scope.launch {
                        val res = withContext(Dispatchers.IO) {
                            saveInboxFileToDownloads(context, entry)
                        }
                        snackbarHostState.showSnackbar(res)
                    }
                },
                onDelete = { entry ->
                    scope.launch {
                        val deleted = withContext(Dispatchers.IO) { entry.file.delete() }
                        refreshInbox()
                        snackbarHostState.showSnackbar(
                            if (deleted) "已删除 ${entry.name}" else "删除失败: ${entry.name}",
                        )
                    }
                },
            )

            // 6. GitHub Releases App Update Card
            AndroidUpdateCard(
                state = updateUiState,
                autoCheck = autoCheckUpdates,
                onToggleAutoCheck = {
                    autoCheckUpdates = it
                    prefs.autoCheckUpdates = it
                },
                onCheckNow = { AndroidUpdater.checkForUpdate(context, force = true) },
                onDownload = { meta -> AndroidUpdater.downloadAndInstall(context, meta) },
                onCancel = { AndroidUpdater.cancel() },
                onInstall = { file ->
                    val err = AndroidUpdater.triggerInstall(context, file)
                    if (err != null) {
                        scope.launch { snackbarHostState.showSnackbar(err) }
                    }
                },
            )

            Spacer(Modifier.height(16.dp))
        }
        }
    }

    // In-app CameraX + ZXing QR Scanner
    if (showQrScanner) {
        QrScannerOverlay(
            onScannedPairUri = { scannedUri ->
                showQrScanner = false
                autoPairFromUri(scannedUri)
            },
            onFallbackManual = {
                showQrScanner = false
                showAddHostDialog = true
            },
            onDismiss = {
                showQrScanner = false
            },
        )
    }

    // Add / Pair Host Dialog
    if (showAddHostDialog) {
        AddPairHostDialog(
            prefs = prefs,
            session = session,
            initialPairUri = prefillPairUri,
            onOpenScanner = {
                showAddHostDialog = false
                prefillPairUri = ""
                openQrScanner()
            },
            onDismiss = {
                showAddHostDialog = false
                prefillPairUri = ""
            },
            onSaved = { msg, savedHostId ->
                invalidatePendingPullMirror("superseded")
                activeAttachedHostId = savedHostId
                refreshHosts()
                showAddHostDialog = false
                prefillPairUri = ""
                scope.launch { snackbarHostState.showSnackbar(msg) }
            },
        )
    }

    // Edit Host Dialog
    hostBeingEdited?.let { editing ->
        EditHostDialog(
            host = editing,
            session = session,
            onDismiss = { hostBeingEdited = null },
            onSaved = { updated ->
                hostBeingEdited = null
                refreshHosts()
                scope.launch { snackbarHostState.showSnackbar("已保存 ${updated.name}") }
            },
        )
    }

    // Remove Host Confirm Dialog
    hostPendingRemove?.let { target ->
        AlertDialog(
            onDismissRequest = { hostPendingRemove = null },
            title = { Text("移除已配对电脑") },
            text = {
                Text(
                    "确定要移除「${target.name.ifBlank { target.addrs.firstOrNull() ?: target.id }}」吗？移除后如需连接需重新扫码或 PIN 配对。",
                    style = MaterialTheme.typography.bodySmall,
                )
            },
            confirmButton = {
                Button(
                    colors = ButtonDefaults.buttonColors(
                        containerColor = MaterialTheme.colorScheme.error,
                    ),
                    onClick = {
                        val toRemove = target
                        hostPendingRemove = null
                        scope.launch {
                            val (err, hosts) = withContext(Dispatchers.IO) {
                                val res = session.deleteHost(toRemove.id)
                                res to session.listHosts()
                            }
                            if (err.isEmpty() && activeAttachedHostId == toRemove.id) {
                                activeAttachedHostId = null
                            }
                            savedHosts = hosts
                            snackbarHostState.showSnackbar(
                                if (err.isEmpty()) "已移除 ${toRemove.name}" else "移除失败: $err",
                            )
                        }
                    },
                ) {
                    Text("确认移除")
                }
            },
            dismissButton = {
                TextButton(onClick = { hostPendingRemove = null }) {
                    Text("取消")
                }
            },
        )
    }

    // Searchable App Picker Dialog for Virtual Display
    if (showAppPickerDialog) {
        VirtualDisplayAppPickerDialog(
            currentPackage = proVirtualDisplayPackage,
            onSelect = { pkg, label ->
                showAppPickerDialog = false
                proVirtualDisplayPackage = pkg
                prefs.proVirtualDisplayPackage = pkg
                if (projectionRunning && proEngineState.virtualDisplayId > 0) {
                    scope.launch {
                        val ok = withContext(Dispatchers.IO) {
                            ProEngineManager.launchAppOnVirtualDisplay(pkg)
                        }
                        snackbarHostState.showSnackbar(
                            if (ok) "已在虚拟副屏启动 $label" else "虚拟副屏启动 $label 失败",
                        )
                    }
                } else {
                    scope.launch { snackbarHostState.showSnackbar("已选择默认应用: $label") }
                }
            },
            onDismiss = { showAppPickerDialog = false },
        )
    }

    // Received APK Install Prompt
    pendingApkFile?.let { apk ->
        AlertDialog(
            onDismissRequest = { setPendingApkFile(null) },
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
                    setPendingApkFile(null)
                    val err = AndroidUpdater.triggerInstall(context, File(apk.path))
                    if (err != null) {
                        scope.launch { snackbarHostState.showSnackbar(err) }
                    }
                }) {
                    Text("安装 APK")
                }
            },
            dismissButton = {
                TextButton(onClick = { setPendingApkFile(null) }) {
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
                PullMirrorTracker.markRejectedOrSuperseded(req.sessionId)
                setPendingPullRequest(null)
                scope.launch(Dispatchers.IO) {
                    session.rejectPullMirror(req.sessionId, "rejected")
                }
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
                    val acceptedOriginAddr = pendingPullReqOriginAddr
                    val acceptedOriginHostId = pendingPullReqOriginHostId
                    setPendingPullRequest(null)
                    if (PullMirrorTracker.isRejectedOrSuperseded(accepted.sessionId)) {
                        scope.launch { snackbarHostState.showSnackbar("投屏请求已失效") }
                        return@Button
                    }
                    requestMediaProjection(
                        pullSessionId = accepted.sessionId,
                        allowCtrl = accepted.allowControl && allowControl,
                        originAddr = acceptedOriginAddr.ifEmpty { activeAddr },
                        originHostId = acceptedOriginHostId.ifEmpty {
                            MainScreenHostMatcher.resolveActiveHostId(
                                activeAddr = activeAddr,
                                activeHostId = activeAttachedHostId,
                                allHosts = savedHosts,
                            )
                        },
                    )
                }) {
                    Text("同意投屏")
                }
            },
            dismissButton = {
                TextButton(onClick = {
                    PullMirrorTracker.markRejectedOrSuperseded(req.sessionId)
                    setPendingPullRequest(null)
                    scope.launch(Dispatchers.IO) {
                        session.rejectPullMirror(req.sessionId, "rejected")
                    }
                }) {
                    Text("拒绝")
                }
            },
        )
    }

    if (showUrlHandoffDialog) {
        UrlHandoffDialog(
            initialUrl = prefillHandoffUrl,
            initialTitle = prefillHandoffTitle,
            onDismiss = { showUrlHandoffDialog = false },
            onSend = { url, title ->
                val ok = withContext(Dispatchers.IO) {
                    session.sendHandoff(url, title)
                }
                if (ok) {
                    showUrlHandoffDialog = false
                    snackbarHostState.showSnackbar("已发送网址到电脑")
                    null
                } else {
                    "发送失败：请先连接电脑或检查网址格式"
                }
            },
        )
    }
}

@Composable
private fun LiveMirrorEncoderCard(
    selectedResolution: MirrorResolution,
    selectedFps: Int,
    onSelectResolution: (MirrorResolution) -> Unit,
    onSelectFps: (Int) -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(10.dp),
        color = MaterialTheme.colorScheme.surfaceContainer,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "实时画质与帧率",
                    style = MaterialTheme.typography.labelLarge,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    text = "${selectedResolution.label} · ${selectedFps} FPS · ${selectedResolution.bitrateKbps} kbps",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                MirrorResolution.entries.forEach { res ->
                    FilterChip(
                        selected = selectedResolution == res,
                        onClick = { onSelectResolution(res) },
                        label = { Text(res.label, fontSize = 11.sp) },
                        modifier = Modifier.weight(1f),
                    )
                }
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                listOf(15, 30, 60).forEach { fps ->
                    FilterChip(
                        selected = selectedFps == fps,
                        onClick = { onSelectFps(fps) },
                        label = { Text("${fps} FPS", fontSize = 11.sp) },
                        modifier = Modifier.weight(1f),
                    )
                }
            }
        }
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
    isConnecting: Boolean,
    projectionRunning: Boolean,
    onConnect: () -> Unit,
    onDisconnect: () -> Unit,
    onEdit: () -> Unit,
    onRemoteControl: () -> Unit,
    onStartProjection: () -> Unit,
    onSyncClipboard: () -> Unit,
    onSendFiles: () -> Unit,
    onOpenUrlHandoff: () -> Unit,
    onPasteAndSendUrl: () -> Unit,
    onSendMediaCommand: (command: String, label: String) -> Unit,
    lastMediaFeedback: String?,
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
                            val isTls = RelaySecurityPolicy.isTlsRelay(host.relayServer)
                            val badgeColor = if (isTls) Color(0xFF2E7D32) else Color(0xFFEF6C00)
                            Surface(
                                shape = RoundedCornerShape(6.dp),
                                color = badgeColor.copy(alpha = 0.14f),
                            ) {
                                Text(
                                    text = if (isTls) "Relay TLS" else "Relay (明文)",
                                    color = badgeColor,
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
                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    FilledTonalButton(
                        onClick = onConnect,
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                    ) {
                        Text(
                            if (isCurrentActive && isConnected) "重连" else "连接",
                            fontSize = 12.sp,
                        )
                    }
                    if (isCurrentActive && (isConnected || isConnecting)) {
                        OutlinedButton(
                            onClick = onDisconnect,
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                        ) {
                            Text("断开", fontSize = 12.sp)
                        }
                    }
                    TextButton(
                        onClick = onEdit,
                        contentPadding = PaddingValues(horizontal = 6.dp, vertical = 6.dp),
                    ) {
                        Text("编辑", fontSize = 12.sp)
                    }
                    TextButton(
                        onClick = onRemove,
                        contentPadding = PaddingValues(horizontal = 6.dp, vertical = 6.dp),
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
                FilledTonalButton(onClick = onSendFiles) {
                    Text(stringResource(R.string.send_file_button))
                }
                OutlinedButton(onClick = onSyncClipboard) {
                    Text("同步剪贴板")
                }
            }

            if (isCurrentActive && isConnected) {
                HorizontalDivider()
                ConnectedQuickControlPanel(
                    onSendFiles = onSendFiles,
                    onOpenUrlHandoff = onOpenUrlHandoff,
                    onPasteAndSendUrl = onPasteAndSendUrl,
                    onSendMediaCommand = onSendMediaCommand,
                    lastMediaFeedback = lastMediaFeedback,
                    showSendFileButton = false,
                )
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
    onOpenScanner: () -> Unit,
    onDismiss: () -> Unit,
    onSaved: (String, String) -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val lanDiscovery = remember { LanDiscovery(context) }
    val discoveredPeers by lanDiscovery.peers.collectAsState()

    DisposableEffect(Unit) {
        lanDiscovery.start()
        onDispose { lanDiscovery.stop() }
    }

    val hasPrefillPairUri = initialPairUri.isNotBlank()
    val initialHost = remember(initialPairUri) {
        if (hasPrefillPairUri) "" else NativeBridge.splitAddr(prefs.desktopAddr)?.first ?: ""
    }
    val initialPort = remember(initialPairUri) {
        if (hasPrefillPairUri) "45717" else NativeBridge.splitAddr(prefs.desktopAddr)?.second?.toString() ?: "45717"
    }

    var name by rememberSaveable(initialPairUri) { mutableStateOf("") }
    var addrsText by rememberSaveable(initialPairUri) { mutableStateOf(initialHost) }
    var portText by rememberSaveable(initialPairUri) { mutableStateOf(initialPort) }
    var pin by rememberSaveable(initialPairUri) { mutableStateOf("") }
    var relayServer by rememberSaveable(initialPairUri) { mutableStateOf("") }
    var relayToken by rememberSaveable(initialPairUri) { mutableStateOf("") }
    var showRelayToken by rememberSaveable(initialPairUri) { mutableStateOf(false) }
    var deviceId by rememberSaveable(initialPairUri) { mutableStateOf("") }
    var dialogError by rememberSaveable(initialPairUri) { mutableStateOf<String?>(null) }
    var prefilledUriApplied by rememberSaveable(initialPairUri) { mutableStateOf("") }
    var parsingClipboard by remember { mutableStateOf(false) }
    var saving by remember { mutableStateOf(false) }

    LaunchedEffect(initialPairUri) {
        if (initialPairUri.isNotBlank() && prefilledUriApplied != initialPairUri) {
            prefilledUriApplied = initialPairUri
            val parsed = withContext(Dispatchers.IO) { session.parsePairUri(initialPairUri) }
            if (parsed.ok) {
                name = parsed.name
                addrsText = parsed.addrs.joinToString(", ")
                portText = if (parsed.port in 1..65535) parsed.port.toString() else "45717"
                pin = parsed.pin
                relayServer = parsed.relayServer.orEmpty()
                relayToken = parsed.relayToken.orEmpty()
                deviceId = parsed.deviceId.orEmpty()
                dialogError = null
            } else {
                name = ""
                addrsText = ""
                portText = "45717"
                pin = ""
                relayServer = ""
                relayToken = ""
                deviceId = ""
                dialogError = parsed.error.ifBlank { "无法解析配对 URI" }
            }
        }
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(if (hasPrefillPairUri) "确认配对电脑" else "添加 / 配对电脑") },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (hasPrefillPairUri) {
                    Surface(
                        shape = RoundedCornerShape(10.dp),
                        color = MaterialTheme.colorScheme.secondaryContainer,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Column(
                            modifier = Modifier.padding(12.dp),
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Text(
                                text = "来自外部配对链接，请核对目标主机后确认连接",
                                style = MaterialTheme.typography.labelLarge,
                                fontWeight = FontWeight.SemiBold,
                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                            )
                            Text(
                                text = "主机名称: ${name.ifBlank { "未指定" }}",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                            )
                            Text(
                                text = "直连地址: ${if (addrsText.isNotBlank()) "$addrsText : $portText" else "无"}",
                                style = MaterialTheme.typography.bodySmall,
                                fontFamily = FontFamily.Monospace,
                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                            )
                            val relayDisplay = when {
                                relayServer.isBlank() -> "无"
                                RelaySecurityPolicy.isTlsRelay(relayServer) -> "$relayServer (TLS)"
                                else -> "$relayServer (明文)"
                            }
                            Text(
                                text = "中继 Relay: $relayDisplay",
                                style = MaterialTheme.typography.bodySmall,
                                fontFamily = FontFamily.Monospace,
                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                            )
                            if (RelaySecurityPolicy.hasRelayToken(relayToken)) {
                                Text(
                                    text = "中继凭据: 包含 relay_token (已隐藏)",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSecondaryContainer,
                                )
                            }
                            if (deviceId.isNotBlank()) {
                                Text(
                                    text = "设备 ID: $deviceId",
                                    style = MaterialTheme.typography.bodySmall,
                                    fontFamily = FontFamily.Monospace,
                                    color = MaterialTheme.colorScheme.onSecondaryContainer,
                                )
                            }
                        }
                    }
                }

                if (RelaySecurityPolicy.hasRelayToken(relayToken)) {
                    RelaySecurityWarningCard(
                        title = "⚠️ 链接包含中继凭据 (relay_token)",
                        body = "relay_token 为服务端共享凭据，请仅在来源可信且通过加密渠道获得该配对信息时保存，切勿泄露或转发给他人。",
                    )
                }

                if (RelaySecurityPolicy.isPlaintextRelay(relayServer)) {
                    RelaySecurityWarningCard(
                        title = "⚠️ 明文中继传输 (未使用 relay+tls://)",
                        body = "当前 Relay 地址未启用 relay+tls://，中继控制指令与 relay_token 将以明文 TCP 发送；公网请改用 relay+tls://host:45722 或仅在受信任隧道中使用。",
                    )
                }

                Button(
                    onClick = onOpenScanner,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text("打开相机扫码配对")
                }

                // Quick paste tetherly://pair?... URI
                OutlinedButton(
                    enabled = !parsingClipboard && !saving,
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
                            parsingClipboard = true
                            scope.launch {
                                try {
                                    val parsed = withContext(Dispatchers.IO) { session.parsePairUri(clip) }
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
                                } finally {
                                    parsingClipboard = false
                                }
                            }
                        }
                    },
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text(if (parsingClipboard) "正在解析剪贴板链接..." else "从剪贴板解析 tetherly://pair 链接")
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
                    placeholder = { Text("relay+tls://relay.example.com:45722") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )

                OutlinedTextField(
                    value = relayToken,
                    onValueChange = { relayToken = it.trim() },
                    label = { Text("Relay Token（可选）") },
                    singleLine = true,
                    visualTransformation = if (showRelayToken) {
                        VisualTransformation.None
                    } else {
                        PasswordVisualTransformation()
                    },
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                    trailingIcon = {
                        TextButton(onClick = { showRelayToken = !showRelayToken }) {
                            Text(if (showRelayToken) "隐藏" else "显示", fontSize = 12.sp)
                        }
                    },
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
            Button(
                enabled = !saving,
                onClick = {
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
                    saving = true
                    scope.launch {
                        try {
                            val existingHosts = withContext(Dispatchers.IO) { session.listHosts() }
                            val existingId = QrPayloadDecoder.pickExistingHostId(
                                existing = existingHosts,
                                deviceId = cleanDeviceId.ifEmpty { null },
                                addrs = addrs,
                                port = port,
                            )
                            val host = SavedHost(
                                id = existingId ?: UUID.randomUUID().toString(),
                                name = hostName,
                                addrs = addrs,
                                port = port,
                                deviceId = cleanDeviceId.ifEmpty { null },
                                autoConnect = true,
                                relayServer = cleanRelay.ifEmpty { null },
                                relayToken = cleanToken.ifEmpty { null },
                            )
                            val saveErr = withContext(Dispatchers.IO) { session.saveHost(host) }
                            if (saveErr.isNotEmpty()) {
                                dialogError = saveErr
                                return@launch
                            }
                            if (addrs.isNotEmpty()) {
                                prefs.desktopAddr = "${addrs.first()}:$port"
                            }
                            if (pin.isNotEmpty()) {
                                prefs.pin = pin
                            }
                            val connErr = withContext(Dispatchers.IO) { session.attachHost(host, pin) }
                            if (connErr.isNotEmpty()) {
                                dialogError = connErr
                                return@launch
                            }
                            onSaved("已保存并连接 $hostName", host.id)
                        } finally {
                            saving = false
                        }
                    }
                },
            ) {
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
    engineState: ProEngineState,
    projectionRunning: Boolean,
    screenOffOnMirror: Boolean,
    onToggleScreenOff: (Boolean) -> Unit,
    virtualDisplayMode: Boolean,
    onToggleVirtualDisplay: (Boolean) -> Unit,
    virtualDisplayPackage: String,
    onChangeVirtualDisplayPackage: (String) -> Unit,
    virtualDisplayOrientation: String,
    onChangeVirtualDisplayOrientation: (String) -> Unit,
    onOpenAppPicker: () -> Unit,
    onLaunchAppNow: () -> Unit,
    onRequestAndBindShizuku: () -> Unit,
    onRestartPro: () -> Unit,
    onDisconnectPro: () -> Unit,
    onGrantProjectMedia: () -> Unit,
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
                text = "Android PRO 模式（Shizuku 系统级增强）",
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold,
            )
            Text(
                text = "接入 Shizuku 后解锁：系统 InputManager 密码框穿透输入、投屏时物理屏熄屏挂机、独立虚拟副屏（不占手机主屏）及免系统录屏弹窗（PROJECT_MEDIA）。",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            val shizukuRunAlive = status.shizukuRunning || engineState.shizukuRunning
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                PermissionPill("Shizuku 安装", status.shizukuInstalled)
                PermissionPill("Shizuku 运行", shizukuRunAlive)
                PermissionPill("Shizuku 授权", engineState.shizukuGranted)
                PermissionPill("PRO 引擎在线", engineState.serviceBound)
                PermissionPill("PROJECT_MEDIA", status.projectMediaAllowed)
            }
            if (!status.shizukuInstalled) {
                Text(
                    text = "未安装 Shizuku：请先安装 Shizuku 应用后再启用 Pro 模式。",
                    style = MaterialTheme.typography.bodySmall,
                    color = Color(0xFFEF6C00),
                )
            } else if (!shizukuRunAlive) {
                Text(
                    text = "Shizuku 已安装但未启动：请先打开 Shizuku 并激活服务。",
                    style = MaterialTheme.typography.bodySmall,
                    color = Color(0xFFEF6C00),
                )
            }
            if (engineState.lastMessage.isNotBlank()) {
                Text(
                    text = engineState.lastMessage,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.primary,
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "投屏时自动熄屏挂机（Pro）",
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Medium,
                    )
                    Text(
                        text = "关闭手机物理显示屏但保持电脑端画面与触控正常（停止投屏自动亮屏）",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Spacer(Modifier.width(8.dp))
                Switch(
                    checked = screenOffOnMirror,
                    enabled = engineState.serviceBound && !virtualDisplayMode,
                    onCheckedChange = onToggleScreenOff,
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "独立虚拟副屏模式（Pro，免弹窗）",
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Medium,
                    )
                    Text(
                        text = "在后台新建虚拟副屏并只投影给电脑，手机前台可正常做其他事（不支持捕获内部音频）",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Spacer(Modifier.width(8.dp))
                Switch(
                    checked = virtualDisplayMode,
                    enabled = engineState.serviceBound,
                    onCheckedChange = onToggleVirtualDisplay,
                )
            }

            if (virtualDisplayMode) {
                Surface(
                    shape = RoundedCornerShape(8.dp),
                    color = MaterialTheme.colorScheme.secondaryContainer,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text(
                        text = "音频说明：独立虚拟副屏不经过系统 MediaProjection，投屏期间不会转发手机内部音频，声音仍保留在手机扬声器。",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSecondaryContainer,
                        modifier = Modifier.padding(10.dp),
                    )
                }
                OutlinedTextField(
                    value = virtualDisplayPackage,
                    onValueChange = onChangeVirtualDisplayPackage,
                    label = { Text("虚拟副屏初始启动应用包名（留空默认打开设置）") },
                    placeholder = { Text("例如 com.android.chrome") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    FilledTonalButton(onClick = onOpenAppPicker) {
                        Text("选择应用", fontSize = 12.sp)
                    }
                    if (projectionRunning && engineState.virtualDisplayId > 0) {
                        Button(onClick = onLaunchAppNow) {
                            Text("在当前副屏启动", fontSize = 12.sp)
                        }
                    }
                }
                Text(
                    text = "虚拟副屏方向",
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    listOf(
                        "auto" to "跟随手机",
                        "portrait" to "竖屏",
                        "landscape" to "横屏",
                    ).forEach { (key, label) ->
                        FilterChip(
                            selected = virtualDisplayOrientation == key,
                            onClick = { onChangeVirtualDisplayOrientation(key) },
                            label = { Text(label, fontSize = 12.sp) },
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }

            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (engineState.serviceBound) {
                    FilledTonalButton(onClick = onRestartPro) {
                        Text("重启 Pro 引擎")
                    }
                    OutlinedButton(onClick = onDisconnectPro) {
                        Text("断开 Pro 引擎")
                    }
                } else {
                    Button(onClick = onRequestAndBindShizuku) {
                        Text("授权并启动 Pro 引擎")
                    }
                }
                if (engineState.serviceBound && !status.projectMediaAllowed) {
                    FilledTonalButton(onClick = onGrantProjectMedia) {
                        Text("一键授 PROJECT_MEDIA")
                    }
                }
                OutlinedButton(onClick = onRefresh) {
                    Text("刷新检测")
                }
                if (status.shizukuInstalled) {
                    OutlinedButton(onClick = onOpenShizuku) {
                        Text("打开 Shizuku")
                    }
                }
                OutlinedButton(onClick = onCopyAdb) {
                    Text("复制 ADB 命令")
                }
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
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun AndroidUpdateCard(
    state: AndroidUpdateUiState,
    autoCheck: Boolean,
    onToggleAutoCheck: (Boolean) -> Unit,
    onCheckNow: () -> Unit,
    onDownload: (AndroidReleaseMeta) -> Unit,
    onCancel: () -> Unit,
    onInstall: (File) -> Unit,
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
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "应用更新（GitHub Releases）",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = "当前版本: v${state.currentVersion} · 自动校验 SHA256SUMS",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Switch(
                    checked = autoCheck,
                    onCheckedChange = onToggleAutoCheck,
                )
            }

            when (val p = state.phase) {
                is AndroidUpdatePhase.Idle -> Text(
                    text = "点击「检查更新」获取最新 APK 版本。",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                is AndroidUpdatePhase.Checking -> Text(
                    text = "正在连接 GitHub Releases 检查最新版本...",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.primary,
                )
                is AndroidUpdatePhase.UpToDate -> Text(
                    text = "已是最新版本 (${p.latestTag})",
                    style = MaterialTheme.typography.bodySmall,
                    color = Color(0xFF2E7D32),
                )
                is AndroidUpdatePhase.Available -> Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(
                        text = "发现新版本: ${p.release.tag}",
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Medium,
                        color = MaterialTheme.colorScheme.primary,
                    )
                    if (p.release.releaseNotes.isNotBlank()) {
                        Text(
                            text = p.release.releaseNotes.take(240),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                is AndroidUpdatePhase.Downloading -> Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    val pct = if (p.bytesTotal > 0) {
                        (p.bytesDownloaded.toFloat() / p.bytesTotal.toFloat()).coerceIn(0f, 1f)
                    } else {
                        0f
                    }
                    val progressText = if (p.bytesTotal > 0L) {
                        "正在下载 ${p.release.tag} (${p.bytesDownloaded / 1024} / ${p.bytesTotal / 1024} KB)..."
                    } else {
                        "正在下载 ${p.release.tag} (${p.bytesDownloaded / 1024} KB)..."
                    }
                    Text(
                        text = progressText,
                        style = MaterialTheme.typography.bodySmall,
                    )
                    if (p.bytesTotal > 0) {
                        LinearProgressIndicator(progress = { pct }, modifier = Modifier.fillMaxWidth())
                    } else {
                        LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
                    }
                }
                is AndroidUpdatePhase.Verifying -> Text(
                    text = "正在校验 ${p.release.tag} APK SHA-256 签名指纹...",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.primary,
                )
                is AndroidUpdatePhase.ReadyToInstall -> Text(
                    text = "已校验通过，可立即安装 ${p.release.tag} (${p.apkFile.name})",
                    style = MaterialTheme.typography.bodySmall,
                    color = Color(0xFF2E7D32),
                )
                is AndroidUpdatePhase.Error -> Text(
                    text = p.message,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }

            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                val busy = state.phase is AndroidUpdatePhase.Checking ||
                    state.phase is AndroidUpdatePhase.Downloading ||
                    state.phase is AndroidUpdatePhase.Verifying
                OutlinedButton(onClick = onCheckNow, enabled = !busy) {
                    Text("检查更新")
                }
                when (val p = state.phase) {
                    is AndroidUpdatePhase.Available -> Button(onClick = { onDownload(p.release) }) {
                        Text("下载并安装 ${p.release.tag}")
                    }
                    is AndroidUpdatePhase.Downloading -> OutlinedButton(onClick = onCancel) {
                        Text("取消下载")
                    }
                    is AndroidUpdatePhase.ReadyToInstall -> Button(onClick = { onInstall(p.apkFile) }) {
                        Text("立即安装 ${p.release.tag}")
                    }
                    is AndroidUpdatePhase.Error -> {
                        p.release?.let { rel ->
                            Button(onClick = { onDownload(rel) }) {
                                Text("重试下载 ${rel.tag}")
                            }
                        }
                    }
                    else -> Unit
                }
            }
        }
    }
}

private data class MainPollSnapshot(
    val state: Int,
    val addr: String,
    val route: String,
    val lastError: String,
    val deviceId: String,
    val hosts: List<SavedHost>,
    val pullRequests: List<PullMirrorRequest>,
    val receivedFiles: List<ReceivedFile>,
    val fileTransfers: List<FileTransferStatus>,
    val parity: DesktopInboundCoordinator.InboundPollResult,
)

internal object RelaySecurityPolicy {
    fun hasRelayToken(relayToken: String?): Boolean =
        !relayToken.isNullOrBlank()

    fun isTlsRelay(relayServer: String?): Boolean {
        val clean = relayServer?.trim().orEmpty()
        return clean.startsWith("relay+tls://", ignoreCase = true)
    }

    fun isPlaintextRelay(relayServer: String?): Boolean {
        val clean = relayServer?.trim().orEmpty()
        return clean.isNotEmpty() && !isTlsRelay(clean)
    }

    fun shouldRequirePairConfirmation(parsed: PairUriResult): Boolean =
        hasRelayToken(parsed.relayToken) || isPlaintextRelay(parsed.relayServer)
}

internal enum class VirtualDisplayLaunchMode {
    VIRTUAL_DISPLAY,
    FALLBACK_STANDARD,
    STANDARD,
}

internal object VirtualDisplayFallbackPolicy {
    fun evaluate(
        proVirtualDisplayMode: Boolean,
        proServiceBound: Boolean,
    ): VirtualDisplayLaunchMode = when {
        proVirtualDisplayMode && proServiceBound -> VirtualDisplayLaunchMode.VIRTUAL_DISPLAY
        proVirtualDisplayMode -> VirtualDisplayLaunchMode.FALLBACK_STANDARD
        else -> VirtualDisplayLaunchMode.STANDARD
    }
}

@Composable
private fun RelaySecurityWarningCard(
    title: String,
    body: String,
) {
    Surface(
        shape = RoundedCornerShape(10.dp),
        color = MaterialTheme.colorScheme.errorContainer,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.error.copy(alpha = 0.55f)),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Text(
                text = title,
                style = MaterialTheme.typography.labelLarge,
                fontWeight = FontWeight.SemiBold,
                color = MaterialTheme.colorScheme.onErrorContainer,
            )
            Text(
                text = body,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onErrorContainer,
            )
        }
    }
}

internal object MainScreenHostMatcher {
    fun parseEndpoint(raw: String): Pair<String, Int?>? {
        val trimmed = raw.trim()
        if (trimmed.isEmpty() || trimmed.contains("://")) return null
        if (trimmed.startsWith('[')) {
            val closeIdx = trimmed.indexOf(']')
            if (closeIdx <= 1) return null
            val host = trimmed.substring(1, closeIdx).trim().lowercase()
            if (host.isEmpty()) return null
            val rest = trimmed.substring(closeIdx + 1).trim()
            if (rest.isEmpty()) return host to null
            if (!rest.startsWith(':')) return null
            val port = rest.substring(1).toIntOrNull()?.takeIf { it in 1..65535 } ?: return null
            return host to port
        }
        val firstColon = trimmed.indexOf(':')
        val lastColon = trimmed.lastIndexOf(':')
        if (firstColon < 0) {
            return trimmed.lowercase() to null
        }
        if (firstColon != lastColon) {
            return trimmed.lowercase() to null
        }
        val host = trimmed.substring(0, lastColon).trim().lowercase()
        if (host.isEmpty()) return null
        val port = trimmed.substring(lastColon + 1).toIntOrNull()?.takeIf { it in 1..65535 } ?: return null
        return host to port
    }

    fun matchesEndpoint(host: SavedHost, activeAddr: String): Boolean {
        val cleanActive = activeAddr.trim()
        if (cleanActive.isEmpty()) return false

        val cleanRelay = host.relayServer?.trim()?.takeIf { it.isNotEmpty() }
        if (cleanRelay != null && cleanRelay.equals(cleanActive, ignoreCase = true)) {
            return true
        }

        val (activeHost, activePort) = parseEndpoint(cleanActive) ?: return false
        val candidates = buildList {
            addAll(host.addrs)
            host.lastAddr?.let { add(it) }
        }
        for (rawCandidate in candidates) {
            val (candHost, candPort) = parseEndpoint(rawCandidate) ?: continue
            if (candHost != activeHost) continue
            val effectivePort = candPort ?: host.port
            if (activePort == null || effectivePort == activePort) {
                return true
            }
        }
        return false
    }

    fun hostMatchesActive(
        host: SavedHost,
        activeAddr: String,
        activeHostId: String?,
        allHosts: List<SavedHost>,
    ): Boolean {
        if (activeAddr.isBlank()) return false
        if (!matchesEndpoint(host, activeAddr)) return false
        if (!activeHostId.isNullOrBlank()) {
            val explicitTarget = allHosts.firstOrNull { it.id == activeHostId }
            if (explicitTarget != null && matchesEndpoint(explicitTarget, activeAddr)) {
                return host.id == activeHostId
            }
        }
        val matching = allHosts.filter { matchesEndpoint(it, activeAddr) }
        if (matching.size > 1) {
            val owner = matching.firstOrNull { it.autoConnect } ?: matching.first()
            return host.id == owner.id
        }
        return true
    }

    fun resolveActiveHostId(
        activeAddr: String,
        activeHostId: String?,
        allHosts: List<SavedHost>,
    ): String {
        if (activeAddr.isBlank()) return activeHostId?.trim().orEmpty()
        val matched = allHosts.firstOrNull {
            hostMatchesActive(it, activeAddr, activeHostId, allHosts)
        }
        return matched?.id ?: activeHostId?.trim().orEmpty()
    }
}

internal enum class PendingProjectionMode {
    NONE,
    PUSH,
    PULL,
    INVALIDATED,
}

internal data class PendingProjectionConsent(
    val mode: PendingProjectionMode = PendingProjectionMode.NONE,
    val pullSessionId: String = "",
    val originAddr: String = "",
    val originHostId: String = "",
    val allowControl: Boolean = false,
    val waitingForAudioPerm: Boolean = false,
)

internal sealed class PendingProjectionDecision {
    data class DropInvalidated(val rejectPullSid: String? = null) : PendingProjectionDecision()
    data class Cancelled(val rejectPullSid: String?) : PendingProjectionDecision()
    data class StartPush(val allowControl: Boolean) : PendingProjectionDecision()
    data class StartPull(val pullSessionId: String, val allowControl: Boolean) : PendingProjectionDecision()
}

private val StringSetSaver = listSaver<Set<String>, String>(
    save = { it.toList() },
    restore = { it.toSet() },
)

private val StringListSaver = listSaver<List<String>, String>(
    save = { it },
    restore = { it.toList() },
)

private val PendingProjectionConsentSaver = listSaver<PendingProjectionConsent, Any>(
    save = {
        listOf(
            it.mode.name,
            it.pullSessionId,
            it.originAddr,
            it.originHostId,
            it.allowControl,
            it.waitingForAudioPerm,
        )
    },
    restore = { raw ->
        PendingProjectionConsent(
            mode = runCatching { PendingProjectionMode.valueOf(raw[0] as String) }
                .getOrDefault(PendingProjectionMode.NONE),
            pullSessionId = raw[1] as String,
            originAddr = raw[2] as String,
            originHostId = raw[3] as String,
            allowControl = raw[4] as Boolean,
            waitingForAudioPerm = raw[5] as Boolean,
        )
    },
)

internal object ProjectionConsentPolicy {
    fun startRequest(
        pullSessionId: String,
        originAddr: String,
        originHostId: String,
        allowControl: Boolean,
        waitingForAudioPerm: Boolean,
    ): PendingProjectionConsent {
        val cleanPullSid = pullSessionId.trim()
        val cleanAddr = originAddr.trim()
        val cleanHostId = originHostId.trim()
        return if (cleanPullSid.isNotEmpty()) {
            PendingProjectionConsent(
                mode = PendingProjectionMode.PULL,
                pullSessionId = cleanPullSid,
                originAddr = cleanAddr,
                originHostId = cleanHostId,
                allowControl = allowControl,
                waitingForAudioPerm = waitingForAudioPerm,
            )
        } else {
            PendingProjectionConsent(
                mode = PendingProjectionMode.PUSH,
                pullSessionId = "",
                originAddr = cleanAddr,
                originHostId = cleanHostId,
                allowControl = allowControl,
                waitingForAudioPerm = waitingForAudioPerm,
            )
        }
    }

    fun invalidatePull(state: PendingProjectionConsent): PendingProjectionConsent =
        when (state.mode) {
            PendingProjectionMode.PULL -> state.copy(
                mode = PendingProjectionMode.INVALIDATED,
                waitingForAudioPerm = false,
            )
            PendingProjectionMode.INVALIDATED -> state.copy(waitingForAudioPerm = false)
            PendingProjectionMode.NONE, PendingProjectionMode.PUSH -> state
        }

    fun consumeAudioPermReady(
        state: PendingProjectionConsent,
    ): Pair<Boolean, PendingProjectionConsent> {
        val shouldLaunch =
            (state.mode == PendingProjectionMode.PUSH || state.mode == PendingProjectionMode.PULL) &&
                state.waitingForAudioPerm
        val next = if (state.waitingForAudioPerm) {
            state.copy(waitingForAudioPerm = false)
        } else {
            state
        }
        return shouldLaunch to next
    }

    fun resolveMediaProjectionResult(
        state: PendingProjectionConsent,
        resultOk: Boolean,
        curState: Int,
        curAddr: String,
        curHostId: String,
        isPullSuperseded: Boolean,
    ): PendingProjectionDecision {
        if (state.mode == PendingProjectionMode.NONE) {
            return PendingProjectionDecision.DropInvalidated(null)
        }
        if (state.mode == PendingProjectionMode.INVALIDATED) {
            val unrejectedSid = state.pullSessionId.takeIf { it.isNotEmpty() && !isPullSuperseded }
            return PendingProjectionDecision.DropInvalidated(unrejectedSid)
        }
        if (!resultOk) {
            val rejectSid = if (state.mode == PendingProjectionMode.PULL) {
                state.pullSessionId.takeIf { it.isNotEmpty() }
            } else {
                null
            }
            return PendingProjectionDecision.Cancelled(rejectSid)
        }
        val cleanCurAddr = curAddr.trim()
        val cleanCurHostId = curHostId.trim()
        return when (state.mode) {
            PendingProjectionMode.PULL -> {
                val valid = curState == 2 &&
                    !isPullSuperseded &&
                    (state.originAddr.isEmpty() || cleanCurAddr == state.originAddr) &&
                    (state.originHostId.isEmpty() || cleanCurHostId == state.originHostId)
                if (valid) {
                    PendingProjectionDecision.StartPull(
                        pullSessionId = state.pullSessionId,
                        allowControl = state.allowControl,
                    )
                } else {
                    PendingProjectionDecision.DropInvalidated(state.pullSessionId.takeIf { it.isNotEmpty() })
                }
            }
            PendingProjectionMode.PUSH -> {
                val valid = curState == 2 &&
                    (state.originHostId.isEmpty() || cleanCurHostId == state.originHostId)
                if (valid) {
                    PendingProjectionDecision.StartPush(allowControl = state.allowControl)
                } else {
                    PendingProjectionDecision.DropInvalidated(null)
                }
            }
            PendingProjectionMode.NONE, PendingProjectionMode.INVALIDATED ->
                PendingProjectionDecision.DropInvalidated(null)
        }
    }
}

internal object PullMirrorTracker {
    private const val MAX_TRACKED_IDS = 256
    private val lock = Any()
    private val seenOrHandledIds = LinkedHashSet<String>()
    private val rejectedOrSupersededIds = LinkedHashSet<String>()

    fun isRejectedOrSuperseded(sessionId: String): Boolean {
        val clean = sessionId.trim()
        if (clean.isEmpty()) return true
        synchronized(lock) {
            return clean in rejectedOrSupersededIds
        }
    }

    fun markSeen(sessionId: String) {
        val clean = sessionId.trim()
        if (clean.isEmpty()) return
        synchronized(lock) {
            rememberBounded(seenOrHandledIds, clean)
        }
    }

    fun markRejectedOrSuperseded(sessionId: String) {
        val clean = sessionId.trim()
        if (clean.isEmpty()) return
        synchronized(lock) {
            rememberBounded(seenOrHandledIds, clean)
            rememberBounded(rejectedOrSupersededIds, clean)
        }
    }

    fun filterIncomingBatch(
        requests: List<PullMirrorRequest>,
    ): Pair<PullMirrorRequest?, List<PullMirrorRequest>> {
        val valid = ArrayList<PullMirrorRequest>()
        synchronized(lock) {
            for (req in requests) {
                val sid = req.sessionId.trim()
                if (sid.isEmpty() || sid in seenOrHandledIds || sid in rejectedOrSupersededIds) {
                    continue
                }
                if (valid.none { it.sessionId.trim() == sid }) {
                    valid.add(req)
                }
            }
        }
        if (valid.isEmpty()) return null to emptyList()
        val latest = valid.last()
        val superseded = if (valid.size > 1) valid.dropLast(1) else emptyList()
        return latest to superseded
    }

    fun resetForTests() {
        synchronized(lock) {
            seenOrHandledIds.clear()
            rejectedOrSupersededIds.clear()
        }
    }

    private fun rememberBounded(set: LinkedHashSet<String>, id: String) {
        if (set.contains(id)) return
        if (set.size >= MAX_TRACKED_IDS) {
            val it = set.iterator()
            if (it.hasNext()) {
                it.next()
                it.remove()
            }
        }
        set.add(id)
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

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun PendingShareBannerCard(
    items: List<ShareIntentPolicy.PendingShareItem>,
    isConnected: Boolean,
    busy: Boolean,
    quickTargetHostName: String?,
    onSendNow: () -> Unit,
    onConnectAndSend: () -> Unit,
    onDiscard: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(12.dp),
        color = if (isConnected) {
            MaterialTheme.colorScheme.primaryContainer
        } else {
            MaterialTheme.colorScheme.secondaryContainer
        },
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "${stringResource(R.string.pending_share_banner_title)} (${items.size})",
                    style = MaterialTheme.typography.titleSmall,
                    fontWeight = FontWeight.SemiBold,
                    color = if (isConnected) {
                        MaterialTheme.colorScheme.onPrimaryContainer
                    } else {
                        MaterialTheme.colorScheme.onSecondaryContainer
                    },
                )
                TextButton(
                    onClick = onDiscard,
                    enabled = !busy,
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                ) {
                    Text(stringResource(R.string.pending_share_discard), fontSize = 12.sp)
                }
            }
            Text(
                text = ShareIntentPolicy.summarizePendingShare(items),
                style = MaterialTheme.typography.bodySmall,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                color = if (isConnected) {
                    MaterialTheme.colorScheme.onPrimaryContainer
                } else {
                    MaterialTheme.colorScheme.onSecondaryContainer
                },
            )
            Text(
                text = if (isConnected) {
                    "电脑已连接，点击下方按钮立即发送。"
                } else {
                    "当前未连接电脑。分享内容已暂存，连接后可一键发送。"
                },
                style = MaterialTheme.typography.labelSmall,
                color = if (isConnected) {
                    MaterialTheme.colorScheme.onPrimaryContainer
                } else {
                    MaterialTheme.colorScheme.onSecondaryContainer
                },
            )
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (isConnected) {
                    Button(
                        onClick = onSendNow,
                        enabled = !busy,
                        contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp),
                    ) {
                        Text(
                            if (busy) "发送中..." else stringResource(R.string.pending_share_send_now),
                            fontSize = 12.sp,
                        )
                    }
                } else if (!quickTargetHostName.isNullOrBlank()) {
                    Button(
                        onClick = onConnectAndSend,
                        enabled = !busy,
                        contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp),
                    ) {
                        Text(
                            if (busy) "连接中..." else "连接 $quickTargetHostName 并发送",
                            fontSize = 12.sp,
                        )
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ConnectedQuickControlPanel(
    onSendFiles: () -> Unit,
    onOpenUrlHandoff: () -> Unit,
    onPasteAndSendUrl: () -> Unit,
    onSendMediaCommand: (command: String, label: String) -> Unit,
    lastMediaFeedback: String?,
    showSendFileButton: Boolean,
) {
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (showSendFileButton) {
                FilledTonalButton(
                    onClick = onSendFiles,
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 5.dp),
                ) {
                    Text(stringResource(R.string.send_file_button), fontSize = 12.sp)
                }
            }
            FilledTonalButton(
                onClick = onOpenUrlHandoff,
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 5.dp),
            ) {
                Text(stringResource(R.string.url_handoff_button), fontSize = 12.sp)
            }
            OutlinedButton(
                onClick = onPasteAndSendUrl,
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 5.dp),
            ) {
                Text("粘贴链接直发", fontSize = 12.sp)
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = stringResource(R.string.media_controls_label),
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            if (!lastMediaFeedback.isNullOrBlank()) {
                Text(
                    text = lastMediaFeedback,
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.primary,
                )
            }
        }

        val mediaButtons = listOf(
            Triple("previous", "⏮", "上一曲"),
            Triple("play_pause", "⏯", "播放/暂停"),
            Triple("next", "⏭", "下一曲"),
            Triple("volume_down", "🔉-", "音量-"),
            Triple("volume_up", "🔊+", "音量+"),
            Triple("mute", "🔇", "静音"),
        )
        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            mediaButtons.forEach { (cmd, iconLabel, spokenLabel) ->
                FilledTonalButton(
                    onClick = { onSendMediaCommand(cmd, spokenLabel) },
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                ) {
                    Text("$iconLabel $spokenLabel", fontSize = 11.sp)
                }
            }
        }
    }
}

@Composable
private fun UrlHandoffDialog(
    initialUrl: String,
    initialTitle: String,
    onDismiss: () -> Unit,
    onSend: suspend (url: String, title: String) -> String?,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var urlText by rememberSaveable(initialUrl) { mutableStateOf(initialUrl) }
    var titleText by rememberSaveable(initialTitle) { mutableStateOf(initialTitle) }
    var errorText by remember { mutableStateOf<String?>(null) }
    var sending by remember { mutableStateOf(false) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.url_handoff_dialog_title)) },
        text = {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedButton(
                    onClick = {
                        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                        val clip = cm.primaryClip
                            ?.takeIf { it.itemCount > 0 }
                            ?.getItemAt(0)
                            ?.coerceToText(context)
                            ?.toString()
                            .orEmpty()
                        val parsed = ShareIntentPolicy.extractSharedHandoff(clip)
                        parsed.onSuccess { cand ->
                            urlText = cand.url
                            if (titleText.isBlank() && cand.title.isNotBlank()) {
                                titleText = cand.title
                            }
                            errorText = null
                        }.onFailure { err ->
                            errorText = err.message ?: "剪贴板中未找到有效网址"
                        }
                    },
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text("从剪贴板填入网址")
                }
                OutlinedTextField(
                    value = urlText,
                    onValueChange = {
                        urlText = it
                        errorText = null
                    },
                    label = { Text("网址（仅支持 http:// 或 https://）") },
                    placeholder = { Text("https://example.com") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = titleText,
                    onValueChange = { titleText = it },
                    label = { Text("页面标题（可选）") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                if (!errorText.isNullOrBlank()) {
                    Text(
                        text = errorText!!,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error,
                    )
                }
            }
        },
        confirmButton = {
            Button(
                enabled = !sending,
                onClick = {
                    when (val check = ShareIntentPolicy.validateHandoffUrl(urlText)) {
                        is ShareIntentPolicy.UrlValidationResult.Invalid -> {
                            errorText = check.reason
                        }
                        is ShareIntentPolicy.UrlValidationResult.Valid -> {
                            sending = true
                            scope.launch {
                                try {
                                    val err = onSend(
                                        check.url,
                                        ShareIntentPolicy.sanitizeHandoffTitle(titleText),
                                    )
                                    if (!err.isNullOrBlank()) {
                                        errorText = err
                                    }
                                } finally {
                                    sending = false
                                }
                            }
                        }
                    }
                },
            ) {
                Text(if (sending) "发送中..." else "发送")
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
private fun ReceivedFilesInboxCard(
    entries: List<InboxFileEntry>,
    transfers: List<FileTransferStatus>,
    onSendFiles: () -> Unit,
    onRefresh: () -> Unit,
    onCancelTransfer: (FileTransferStatus) -> Unit,
    onDismissTransfer: (FileTransferStatus) -> Unit,
    onOpen: (InboxFileEntry) -> Unit,
    onShare: (InboxFileEntry) -> Unit,
    onSaveToDownloads: (InboxFileEntry) -> Unit,
    onDelete: (InboxFileEntry) -> Unit,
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
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "文件传输与收件箱 · ${entries.size}",
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.weight(1f),
                )
                Row(
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    FilledTonalButton(
                        onClick = onSendFiles,
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                    ) {
                        Text(stringResource(R.string.send_file_button), fontSize = 12.sp)
                    }
                    TextButton(onClick = onRefresh) {
                        Text("刷新", fontSize = 12.sp)
                    }
                }
            }
            if (transfers.isNotEmpty()) {
                transfers.forEach { transfer ->
                    TransferStatusRow(
                        transfer = transfer,
                        onCancel = { onCancelTransfer(transfer) },
                        onDismiss = { onDismissTransfer(transfer) },
                    )
                }
            }
            if (entries.isEmpty() && transfers.isEmpty()) {
                Text(
                    text = "暂无传输记录或已接收文件。点击「发送文件」向电脑传文件，或从电脑端发送文件至此。",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            } else {
                entries.forEach { entry ->
                    Surface(
                        shape = RoundedCornerShape(10.dp),
                        color = MaterialTheme.colorScheme.surfaceContainer,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Column(
                            modifier = Modifier.padding(10.dp),
                            verticalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text(
                                    text = entry.name,
                                    style = MaterialTheme.typography.bodyMedium,
                                    fontWeight = FontWeight.Medium,
                                    modifier = Modifier.weight(1f),
                                )
                                Text(
                                    text = InboxFilePolicy.formatFileSize(entry.sizeBytes),
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                            FlowRow(
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                FilledTonalButton(
                                    onClick = { onOpen(entry) },
                                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                                ) {
                                    Text(if (entry.isApk) "安装" else "打开", fontSize = 12.sp)
                                }
                                OutlinedButton(
                                    onClick = { onShare(entry) },
                                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                                ) {
                                    Text("分享", fontSize = 12.sp)
                                }
                                OutlinedButton(
                                    onClick = { onSaveToDownloads(entry) },
                                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                                ) {
                                    Text("存到下载", fontSize = 12.sp)
                                }
                                TextButton(
                                    onClick = { onDelete(entry) },
                                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 4.dp),
                                ) {
                                    Text("删除", color = MaterialTheme.colorScheme.error, fontSize = 12.sp)
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun TransferStatusRow(
    transfer: FileTransferStatus,
    onCancel: () -> Unit,
    onDismiss: () -> Unit,
) {
    val displayName = transfer.fileName.ifBlank { transfer.transferId }
    val normalizedState = transfer.state.lowercase()
    val isActive = normalizedState == "receiving" || normalizedState == "sending"
    val isFailed = normalizedState == "failed"
    val isCompleted = normalizedState == "completed"
    val dirLabel = if (transfer.isOutbound) {
        stringResource(R.string.transfer_direction_outbound)
    } else {
        stringResource(R.string.transfer_direction_inbound)
    }
    val badgeBg = if (transfer.isOutbound) {
        Color(0xFF1565C0).copy(alpha = 0.16f)
    } else {
        Color(0xFF00695C).copy(alpha = 0.16f)
    }
    val badgeFg = if (transfer.isOutbound) {
        Color(0xFF1565C0)
    } else {
        Color(0xFF00695C)
    }
    val containerColor = when {
        isFailed -> MaterialTheme.colorScheme.errorContainer
        isActive -> MaterialTheme.colorScheme.secondaryContainer
        isCompleted -> MaterialTheme.colorScheme.primaryContainer
        else -> MaterialTheme.colorScheme.surfaceContainerHigh
    }
    val contentColor = when {
        isFailed -> MaterialTheme.colorScheme.onErrorContainer
        isActive -> MaterialTheme.colorScheme.onSecondaryContainer
        isCompleted -> MaterialTheme.colorScheme.onPrimaryContainer
        else -> MaterialTheme.colorScheme.onSurface
    }
    val stateLabel = when (normalizedState) {
        "sending" -> "发送中"
        "receiving" -> "接收中"
        "completed" -> "已完成"
        "failed" -> if (transfer.isOutbound) "发送失败" else "接收失败"
        "cancelled" -> "已取消"
        else -> normalizedState
    }
    val progressLabel = InboxFilePolicy.formatTransferProgress(transfer)
    val errDetail = transfer.error?.takeIf { it.isNotBlank() }

    Surface(
        shape = RoundedCornerShape(10.dp),
        color = containerColor,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(3.dp),
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Surface(
                            shape = RoundedCornerShape(6.dp),
                            color = badgeBg,
                        ) {
                            Text(
                                text = dirLabel,
                                color = badgeFg,
                                style = MaterialTheme.typography.labelSmall,
                                fontWeight = FontWeight.SemiBold,
                                modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                            )
                        }
                        Text(
                            text = displayName,
                            style = MaterialTheme.typography.bodyMedium,
                            fontWeight = FontWeight.Medium,
                            color = contentColor,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                    }
                    val detailLine = buildString {
                        append(stateLabel)
                        if (transfer.totalBytes > 0L || transfer.effectiveTransferredBytes > 0L) {
                            append(" · ")
                            append(progressLabel)
                        }
                        if (!errDetail.isNullOrBlank()) {
                            append(" · ")
                            append(errDetail)
                        } else if (isFailed) {
                            append(" · 传输中断")
                        }
                    }
                    Text(
                        text = detailLine,
                        style = MaterialTheme.typography.labelSmall,
                        color = contentColor,
                    )
                }
                if (isActive) {
                    TextButton(
                        onClick = onCancel,
                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 4.dp),
                    ) {
                        Text(
                            text = "取消",
                            color = MaterialTheme.colorScheme.error,
                            fontSize = 12.sp,
                        )
                    }
                } else {
                    TextButton(
                        onClick = onDismiss,
                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 4.dp),
                    ) {
                        Text(
                            text = "关闭",
                            color = contentColor,
                            fontSize = 12.sp,
                        )
                    }
                }
            }
            if (isActive) {
                val fraction = InboxFilePolicy.transferProgressFraction(transfer)
                if (fraction != null) {
                    LinearProgressIndicator(
                        progress = { fraction },
                        modifier = Modifier.fillMaxWidth(),
                    )
                } else {
                    LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
                }
            }
        }
    }
}

@Composable
private fun EditHostDialog(
    host: SavedHost,
    session: NodeSession,
    onDismiss: () -> Unit,
    onSaved: (SavedHost) -> Unit,
) {
    val scope = rememberCoroutineScope()
    var name by rememberSaveable(host.id) { mutableStateOf(host.name) }
    var addrsText by rememberSaveable(host.id) { mutableStateOf(host.addrs.joinToString(", ")) }
    var portText by rememberSaveable(host.id) { mutableStateOf(host.port.toString()) }
    var autoConnect by rememberSaveable(host.id) { mutableStateOf(host.autoConnect) }
    var relayServer by rememberSaveable(host.id) { mutableStateOf(host.relayServer.orEmpty()) }
    var relayToken by rememberSaveable(host.id) { mutableStateOf(host.relayToken.orEmpty()) }
    var showRelayToken by rememberSaveable(host.id) { mutableStateOf(false) }
    var deviceId by rememberSaveable(host.id) { mutableStateOf(host.deviceId.orEmpty()) }
    var dialogError by rememberSaveable(host.id) { mutableStateOf<String?>(null) }
    var saving by remember { mutableStateOf(false) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("编辑电脑配置") },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("备注名称") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = addrsText,
                    onValueChange = { addrsText = it },
                    label = { Text("LAN / EasyTier IP（逗号分隔）") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = portText,
                    onValueChange = { portText = it.filter { ch -> ch.isDigit() } },
                    label = { Text("端口") },
                    singleLine = true,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    modifier = Modifier.fillMaxWidth(),
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("启动时自动连接", style = MaterialTheme.typography.bodyMedium)
                    Switch(
                        checked = autoConnect,
                        onCheckedChange = { autoConnect = it },
                    )
                }
                OutlinedTextField(
                    value = relayServer,
                    onValueChange = { relayServer = it.trim() },
                    label = { Text("Relay 服务器地址（可选）") },
                    placeholder = { Text("relay+tls://relay.example.com:45722") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = relayToken,
                    onValueChange = { relayToken = it.trim() },
                    label = { Text("Relay Token（可选）") },
                    singleLine = true,
                    visualTransformation = if (showRelayToken) {
                        VisualTransformation.None
                    } else {
                        PasswordVisualTransformation()
                    },
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                    trailingIcon = {
                        TextButton(onClick = { showRelayToken = !showRelayToken }) {
                            Text(if (showRelayToken) "隐藏" else "显示", fontSize = 12.sp)
                        }
                    },
                    modifier = Modifier.fillMaxWidth(),
                )
                if (RelaySecurityPolicy.hasRelayToken(relayToken)) {
                    RelaySecurityWarningCard(
                        title = "⚠️ 已配置 relay_token 共享凭据",
                        body = "该凭据用于访问中继服务器，请妥善保管并勿泄露给不可信方。",
                    )
                }
                if (RelaySecurityPolicy.isPlaintextRelay(relayServer)) {
                    RelaySecurityWarningCard(
                        title = "⚠️ 明文中继传输 (未使用 relay+tls://)",
                        body = "公网建议改用 relay+tls://host:45722；明文地址仅限受信任加密隧道内使用。",
                    )
                }
                OutlinedTextField(
                    value = deviceId,
                    onValueChange = { deviceId = it.trim() },
                    label = { Text("电脑设备 ID（中继必填）") },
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
            Button(
                enabled = !saving,
                onClick = {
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
                        dialogError = "仅使用 Relay 连接时必须填写电脑设备 ID"
                        return@Button
                    }
                    if (port == null || port !in 1..65535) {
                        dialogError = "端口必须在 1 到 65535 之间"
                        return@Button
                    }
                    val updated = host.copy(
                        name = name.trim().ifEmpty { addrs.firstOrNull() ?: cleanRelay },
                        addrs = addrs,
                        port = port,
                        deviceId = cleanDeviceId.ifEmpty { null },
                        autoConnect = autoConnect,
                        relayServer = cleanRelay.ifEmpty { null },
                        relayToken = cleanToken.ifEmpty { null },
                    )
                    saving = true
                    scope.launch {
                        try {
                            val saveErr = withContext(Dispatchers.IO) { session.saveHost(updated) }
                            if (saveErr.isNotEmpty()) {
                                dialogError = saveErr
                            } else {
                                onSaved(updated)
                            }
                        } finally {
                            saving = false
                        }
                    }
                },
            ) {
                Text("保存")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("取消")
            }
        },
    )
}

private data class LaunchableAppEntry(
    val label: String,
    val packageName: String,
)

@Composable
private fun VirtualDisplayAppPickerDialog(
    currentPackage: String,
    onSelect: (pkg: String, label: String) -> Unit,
    onDismiss: () -> Unit,
) {
    val context = LocalContext.current
    var query by remember { mutableStateOf("") }
    var apps by remember { mutableStateOf<List<LaunchableAppEntry>?>(null) }

    LaunchedEffect(Unit) {
        apps = withContext(Dispatchers.IO) {
            val pm = context.packageManager
            val intent = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
            val resolved = if (Build.VERSION.SDK_INT >= 33) {
                pm.queryIntentActivities(intent, PackageManager.ResolveInfoFlags.of(0))
            } else {
                @Suppress("DEPRECATION")
                pm.queryIntentActivities(intent, 0)
            }
            resolved.asSequence()
                .mapNotNull { ri ->
                    val pkg = ri.activityInfo?.packageName?.trim().orEmpty()
                    if (pkg.isEmpty() || pkg == context.packageName) return@mapNotNull null
                    val label = ri.loadLabel(pm)?.toString()?.trim()?.ifEmpty { pkg } ?: pkg
                    LaunchableAppEntry(label = label, packageName = pkg)
                }
                .distinctBy { it.packageName }
                .sortedBy { it.label.lowercase() }
                .toList()
        }
    }

    val filtered = remember(apps, query) {
        val list = apps ?: emptyList()
        val q = query.trim()
        if (q.isEmpty()) {
            list
        } else {
            list.filter {
                it.label.contains(q, ignoreCase = true) ||
                    it.packageName.contains(q, ignoreCase = true)
            }
        }
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("选择虚拟副屏应用") },
        text = {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedTextField(
                    value = query,
                    onValueChange = { query = it },
                    label = { Text("搜索应用名称或包名") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                Surface(
                    shape = RoundedCornerShape(8.dp),
                    color = if (currentPackage.isBlank()) {
                        MaterialTheme.colorScheme.primaryContainer
                    } else {
                        MaterialTheme.colorScheme.surfaceContainer
                    },
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable { onSelect("", "系统设置") },
                ) {
                    Text(
                        text = "系统设置（默认）",
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Medium,
                    )
                }
                if (apps == null) {
                    Text(
                        text = "正在加载已安装应用...",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                } else {
                    LazyColumn(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(max = 280.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        items(filtered, key = { it.packageName }) { app ->
                            val selected = app.packageName == currentPackage.trim()
                            Surface(
                                shape = RoundedCornerShape(8.dp),
                                color = if (selected) {
                                    MaterialTheme.colorScheme.primaryContainer
                                } else {
                                    MaterialTheme.colorScheme.surfaceContainerLow
                                },
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable { onSelect(app.packageName, app.label) },
                            ) {
                                Column(modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp)) {
                                    Text(
                                        text = app.label,
                                        style = MaterialTheme.typography.bodyMedium,
                                        fontWeight = FontWeight.Medium,
                                    )
                                    Text(
                                        text = app.packageName,
                                        style = MaterialTheme.typography.labelSmall,
                                        fontFamily = FontFamily.Monospace,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        },
        confirmButton = {},
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("关闭")
            }
        },
    )
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun LocateAlertBanner(
    alert: LocateAlertState,
    onStopRing: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        shape = RoundedCornerShape(14.dp),
        color = MaterialTheme.colorScheme.errorContainer,
        border = BorderStroke(1.5.dp, MaterialTheme.colorScheme.error),
        shadowElevation = 6.dp,
        modifier = modifier,
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Text(
                    text = "🔔 正在响铃查找手机（最长 ${alert.durationSecs} 秒）",
                    style = MaterialTheme.typography.titleSmall,
                    fontWeight = FontWeight.Bold,
                    color = MaterialTheme.colorScheme.onErrorContainer,
                )
                Text(
                    text = alert.message.ifBlank { "电脑端正在请求响铃定位此设备" },
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onErrorContainer,
                )
            }
            Spacer(Modifier.width(10.dp))
            Button(
                onClick = onStopRing,
                colors = ButtonDefaults.buttonColors(
                    containerColor = MaterialTheme.colorScheme.error,
                    contentColor = MaterialTheme.colorScheme.onError,
                ),
                contentPadding = PaddingValues(horizontal = 14.dp, vertical = 8.dp),
            ) {
                Text("停止响铃", fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
            }
        }
    }
}

@Composable
private fun InboundHandoffsCard(
    handoffs: List<ReceivedHandoff>,
    onOpen: (ReceivedHandoff) -> Unit,
    onDismiss: (ReceivedHandoff) -> Unit,
    onDismissAll: () -> Unit,
) {
    Card(
        modifier = Modifier.fillMaxWidth(),
        colors = CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.55f),
        ),
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.primary.copy(alpha = 0.45f)),
    ) {
        Column(
            modifier = Modifier.padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "收到来自电脑的网页链接 (${handoffs.size})",
                    style = MaterialTheme.typography.titleSmall,
                    fontWeight = FontWeight.SemiBold,
                    color = MaterialTheme.colorScheme.onSurface,
                )
                if (handoffs.size > 1) {
                    TextButton(
                        onClick = onDismissAll,
                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                    ) {
                        Text("全部忽略", fontSize = 12.sp)
                    }
                }
            }
            handoffs.forEach { handoff ->
                Surface(
                    shape = RoundedCornerShape(10.dp),
                    color = MaterialTheme.colorScheme.surface,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(
                        modifier = Modifier.padding(10.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        if (handoff.title.isNotBlank()) {
                            Text(
                                text = handoff.title,
                                style = MaterialTheme.typography.bodyMedium,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        Text(
                            text = handoff.url,
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = FontFamily.Monospace,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.End,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            TextButton(
                                onClick = { onDismiss(handoff) },
                                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                            ) {
                                Text("忽略", fontSize = 12.sp)
                            }
                            Spacer(Modifier.width(6.dp))
                            Button(
                                onClick = { onOpen(handoff) },
                                contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp),
                            ) {
                                Text("打开", fontSize = 12.sp)
                            }
                        }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun NowPlayingCard(
    media: RemoteMediaState,
    lastFeedback: String?,
    onSendCommand: (command: String, label: String) -> Unit,
) {
    val stateLabel = when (media.state) {
        MediaPlaybackState.PLAYING -> "播放中"
        MediaPlaybackState.PAUSED -> "已暂停"
        MediaPlaybackState.STOPPED -> "已停止"
    }
    val stateColor = when (media.state) {
        MediaPlaybackState.PLAYING -> Color(0xFF2E7D32)
        MediaPlaybackState.PAUSED -> Color(0xFFEF6C00)
        MediaPlaybackState.STOPPED -> Color(0xFF78909C)
    }
    val subtitle = DesktopParityPolicy.formatMediaSubtitle(media)

    Card(
        modifier = Modifier.fillMaxWidth(),
        colors = CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.surfaceContainerLow,
        ),
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
    ) {
        Column(
            modifier = Modifier.padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Text(
                        text = "桌面正在播放",
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.SemiBold,
                    )
                    if (media.playerId.isNotBlank()) {
                        Surface(
                            shape = RoundedCornerShape(6.dp),
                            color = MaterialTheme.colorScheme.secondaryContainer,
                        ) {
                            Text(
                                text = media.playerId,
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                                modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                            )
                        }
                    }
                }
                Surface(
                    shape = RoundedCornerShape(999.dp),
                    color = stateColor.copy(alpha = 0.14f),
                ) {
                    Text(
                        text = stateLabel,
                        color = stateColor,
                        style = MaterialTheme.typography.labelSmall,
                        fontWeight = FontWeight.SemiBold,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp),
                    )
                }
            }

            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = media.title.ifBlank { "未在播放" },
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (subtitle.isNotEmpty()) {
                    Text(
                        text = subtitle,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            if (media.durationMs > 0L) {
                val fraction = (media.positionMs.toFloat() / media.durationMs.toFloat()).coerceIn(0f, 1f)
                Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                    LinearProgressIndicator(
                        progress = { fraction },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            text = DesktopParityPolicy.formatMediaDurationMs(media.positionMs),
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Text(
                            text = DesktopParityPolicy.formatMediaDurationMs(media.durationMs),
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                val volumeText = if (media.muted) {
                    "音量 ${media.volumePercent}% · 已静音"
                } else {
                    "音量 ${media.volumePercent}%"
                }
                Text(
                    text = volumeText,
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                if (!lastFeedback.isNullOrBlank()) {
                    Text(
                        text = lastFeedback,
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.primary,
                    )
                }
            }

            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                FilledTonalButton(
                    enabled = media.canPrevious,
                    onClick = { onSendCommand("previous", "上一曲") },
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                ) {
                    Text("⏮ 上一曲", fontSize = 11.sp)
                }
                Button(
                    enabled = media.canPlayPause,
                    onClick = {
                        val label = if (media.state == MediaPlaybackState.PLAYING) "暂停" else "播放"
                        onSendCommand("play_pause", label)
                    },
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                ) {
                    Text(
                        if (media.state == MediaPlaybackState.PLAYING) "⏸ 暂停" else "▶ 播放",
                        fontSize = 11.sp,
                    )
                }
                FilledTonalButton(
                    enabled = media.canNext,
                    onClick = { onSendCommand("next", "下一曲") },
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                ) {
                    Text("⏭ 下一曲", fontSize = 11.sp)
                }
                OutlinedButton(
                    onClick = { onSendCommand("volume_down", "音量-") },
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                ) {
                    Text("🔉 -", fontSize = 11.sp)
                }
                OutlinedButton(
                    onClick = { onSendCommand("volume_up", "音量+") },
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                ) {
                    Text("🔊 +", fontSize = 11.sp)
                }
                OutlinedButton(
                    onClick = {
                        val label = if (media.muted) "取消静音" else "静音"
                        onSendCommand("mute", label)
                    },
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                ) {
                    Text(if (media.muted) "🔊 取消静音" else "🔇 静音", fontSize = 11.sp)
                }
            }
        }
    }
}

private fun openInboxFile(ctx: Context, entry: InboxFileEntry): String? {
    if (!entry.file.exists()) return "文件不存在: ${entry.name}"
    val mime = InboxFilePolicy.detectMimeType(entry.name) { ext ->
        MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
    }
    return try {
        val uri = FileProvider.getUriForFile(ctx, "${ctx.packageName}.fileprovider", entry.file)
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, mime)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        ctx.startActivity(intent)
        null
    } catch (_: ActivityNotFoundException) {
        "未找到可打开 ${entry.name} 的应用"
    } catch (t: Throwable) {
        "打开失败: ${t.message ?: "unknown"}"
    }
}

private fun openValidatedBrowserUrl(ctx: Context, rawUrl: String): String? {
    val validUrl = DesktopParityPolicy.validateInboundHttpUrl(rawUrl)
        ?: return "链接地址无效或不受支持（仅支持 http/https）"
    return try {
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(validUrl)).apply {
            addCategory(Intent.CATEGORY_BROWSABLE)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        ctx.startActivity(intent)
        null
    } catch (_: ActivityNotFoundException) {
        "未找到可打开网页的浏览器应用"
    } catch (t: Throwable) {
        "打开网页失败: ${t.message ?: "unknown"}"
    }
}

private fun shareInboxFile(ctx: Context, entry: InboxFileEntry): String? {
    if (!entry.file.exists()) return "文件不存在: ${entry.name}"
    val mime = InboxFilePolicy.detectMimeType(entry.name) { ext ->
        MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
    }
    return try {
        val uri = FileProvider.getUriForFile(ctx, "${ctx.packageName}.fileprovider", entry.file)
        val sendIntent = Intent(Intent.ACTION_SEND).apply {
            type = mime
            putExtra(Intent.EXTRA_STREAM, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        ctx.startActivity(Intent.createChooser(sendIntent, "分享 ${entry.name}"))
        null
    } catch (t: Throwable) {
        "分享失败: ${t.message ?: "unknown"}"
    }
}

private fun saveInboxFileToDownloads(ctx: Context, entry: InboxFileEntry): String {
    if (!entry.file.exists()) return "文件不存在: ${entry.name}"
    val mime = InboxFilePolicy.detectMimeType(entry.name) { ext ->
        MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
    }
    return try {
        if (Build.VERSION.SDK_INT >= 29) {
            val resolver = ctx.contentResolver
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, entry.name)
                put(MediaStore.Downloads.MIME_TYPE, mime)
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                ?: return "保存到下载目录失败"
            try {
                resolver.openOutputStream(uri)?.use { out ->
                    FileInputStream(entry.file).use { input ->
                        input.copyTo(out)
                    }
                } ?: return "写入下载目录失败"
                val done = ContentValues().apply {
                    put(MediaStore.Downloads.IS_PENDING, 0)
                }
                resolver.update(uri, done, null, null)
                "已保存至下载目录: ${entry.name}"
            } catch (t: Throwable) {
                try {
                    resolver.delete(uri, null, null)
                } catch (_: Throwable) {
                }
                "保存失败: ${t.message ?: "unknown"}"
            }
        } else {
            @Suppress("DEPRECATION")
            val downloadsDir = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
            downloadsDir.mkdirs()
            val existing = downloadsDir.list()?.toSet().orEmpty()
            val outName = InboxFilePolicy.resolveUniqueDownloadName(existing, entry.name)
            val dst = File(downloadsDir, outName)
            FileInputStream(entry.file).use { input ->
                FileOutputStream(dst).use { out ->
                    input.copyTo(out)
                }
            }
            "已保存至下载目录: $outName"
        }
    } catch (t: Throwable) {
        "保存到下载目录失败: ${t.message ?: "权限或存储不可用"}"
    }
}

private data class StageBatchResult(
    val items: List<ShareIntentPolicy.PendingShareItem.OutboundFile>,
    val errors: List<String>,
)

private fun stageContentUrisOnIo(
    ctx: Context,
    uris: List<Uri>,
    protectedPaths: Set<String>,
): StageBatchResult {
    ShareIntentPolicy.pruneStaleCacheFiles(
        cacheDir = ctx.cacheDir,
        protectedPaths = protectedPaths,
    )
    val staged = ArrayList<ShareIntentPolicy.PendingShareItem.OutboundFile>(uris.size)
    val errors = ArrayList<String>()
    val resolver = ctx.contentResolver

    for (uri in uris) {
        if (!ShareIntentPolicy.isSupportedShareStreamScheme(uri.scheme)) {
            errors.add("不支持的文件来源: ${uri.scheme ?: "unknown"}")
            continue
        }
        var queriedName: String? = null
        var queriedSize: Long? = null
        try {
            resolver.query(
                uri,
                arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE),
                null,
                null,
                null,
            )?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val nameIdx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (nameIdx >= 0 && !cursor.isNull(nameIdx)) {
                        queriedName = cursor.getString(nameIdx)
                    }
                    val sizeIdx = cursor.getColumnIndex(OpenableColumns.SIZE)
                    if (sizeIdx >= 0 && !cursor.isNull(sizeIdx)) {
                        val rawSize = cursor.getLong(sizeIdx)
                        if (rawSize >= 0L) {
                            queriedSize = rawSize
                        }
                    }
                }
            }
        } catch (_: Throwable) {
        }

        val mimeType = runCatching { resolver.getType(uri) }.getOrNull()
        val extFromMime = mimeType
            ?.let { MimeTypeMap.getSingleton().getExtensionFromMimeType(it) }
            ?.takeIf { it.isNotBlank() }
        val fallbackBase = uri.lastPathSegment?.takeIf { it.isNotBlank() } ?: "shared_file"
        val fallbackName = if (extFromMime != null && !fallbackBase.contains('.')) {
            "$fallbackBase.$extFromMime"
        } else {
            fallbackBase
        }
        val effectiveRawName = queriedName?.takeIf { it.isNotBlank() } ?: fallbackName

        val res = ShareIntentPolicy.stageStreamToCache(
            cacheDir = ctx.cacheDir,
            rawDisplayName = effectiveRawName,
            reportedSizeBytes = queriedSize,
            inputProvider = { resolver.openInputStream(uri) },
        )
        res.onSuccess { out ->
            staged.add(
                ShareIntentPolicy.PendingShareItem.OutboundFile(
                    stagedPath = out.file.absolutePath,
                    displayName = out.displayName,
                    sizeBytes = out.sizeBytes,
                ),
            )
        }.onFailure { err ->
            errors.add("${ShareIntentPolicy.sanitizeFileName(effectiveRawName)}: ${err.message ?: "读取失败"}")
        }
    }
    return StageBatchResult(items = staged, errors = errors)
}

private const val TAG = "TetherlyMain"
