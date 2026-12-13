package app.tetherly

import android.util.Log
import android.util.Size
import androidx.camera.core.Camera
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.NotFoundException
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import java.nio.ByteBuffer
import java.util.EnumMap
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

sealed class ScannedQrAction {
    data class PairUri(val uri: String) : ScannedQrAction()
    data class Unsupported(val raw: String) : ScannedQrAction()
}

/**
 * Pure ZXing QR luminance decoder & pairing URI classifier (JVM-testable without CameraX).
 */
object QrPayloadDecoder {
    private val decodeHints: Map<DecodeHintType, Any> = EnumMap<DecodeHintType, Any>(
        DecodeHintType::class.java,
    ).apply {
        put(DecodeHintType.TRY_HARDER, true)
        put(DecodeHintType.CHARACTER_SET, "UTF-8")
    }

    fun decodeLuminance(yBytes: ByteArray, width: Int, height: Int): String? {
        if (width <= 0 || height <= 0 || yBytes.size < width * height) return null
        val source = PlanarYUVLuminanceSource(
            yBytes,
            width,
            height,
            0,
            0,
            width,
            height,
            false,
        )
        val reader = QRCodeReader()
        return tryDecode(reader, source) ?: run {
            reader.reset()
            tryDecode(reader, source.invert())
        }
    }

    private fun tryDecode(reader: QRCodeReader, source: com.google.zxing.LuminanceSource): String? {
        val bitmap = BinaryBitmap(HybridBinarizer(source))
        return try {
            reader.decode(bitmap, decodeHints).text?.trim()?.takeIf { it.isNotEmpty() }
        } catch (_: NotFoundException) {
            null
        } catch (_: Throwable) {
            null
        }
    }

    fun extractTightYPlane(
        planeBuffer: ByteBuffer,
        width: Int,
        height: Int,
        rowStride: Int,
        pixelStride: Int,
    ): ByteArray {
        val buf = planeBuffer.duplicate()
        buf.rewind()
        val out = ByteArray(width * height)
        if (pixelStride == 1 && rowStride == width && buf.remaining() >= out.size) {
            buf.get(out)
            return out
        }
        val rowBytes = ByteArray(rowStride.coerceAtLeast(width * pixelStride))
        for (y in 0 until height) {
            val rowRemaining = buf.remaining()
            if (rowRemaining <= 0) break
            val toRead = minOf(rowStride, rowRemaining)
            buf.get(rowBytes, 0, toRead)
            val dstOffset = y * width
            if (pixelStride == 1) {
                val copyLen = minOf(width, toRead)
                System.arraycopy(rowBytes, 0, out, dstOffset, copyLen)
            } else {
                for (x in 0 until width) {
                    val srcIdx = x * pixelStride
                    if (srcIdx >= toRead) break
                    out[dstOffset + x] = rowBytes[srcIdx]
                }
            }
        }
        return out
    }

    fun classify(raw: String): ScannedQrAction {
        val trimmed = raw.trim()
        return if (trimmed.startsWith("tetherly://pair", ignoreCase = true)) {
            ScannedQrAction.PairUri(trimmed)
        } else {
            ScannedQrAction.Unsupported(trimmed)
        }
    }

    /**
     * Find an existing [SavedHost] matching the scanned desktop (`deviceId` first, then
     * overlapping `addrs` + matching `port`) so re-pairing updates in place without duplicates.
     */
    fun pickExistingHostId(
        existing: List<SavedHost>,
        deviceId: String?,
        addrs: List<String>,
        port: Int,
    ): String? {
        val cleanId = deviceId?.trim()?.takeIf { it.isNotEmpty() }
        if (cleanId != null) {
            existing.firstOrNull { it.deviceId == cleanId }?.let { return it.id }
        }
        if (addrs.isNotEmpty()) {
            val normalized = addrs.map { it.trim() }.filter { it.isNotEmpty() }.toSet()
            existing.firstOrNull { host ->
                host.port == port && host.addrs.any { it.trim() in normalized }
            }?.let { return it.id }
        }
        return null
    }
}

private const val TAG = "TetherlyQr"

@Suppress("DEPRECATION")
@Composable
fun QrScannerOverlay(
    onScannedPairUri: (String) -> Unit,
    onFallbackManual: () -> Unit,
    onDismiss: () -> Unit,
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val latestOnScanned by rememberUpdatedState(onScannedPairUri)

    var cameraError by remember { mutableStateOf<String?>(null) }
    var unsupportedHint by remember { mutableStateOf<String?>(null) }
    var torchEnabled by remember { mutableStateOf(false) }
    var hasFlash by remember { mutableStateOf(false) }
    var boundCamera by remember { mutableStateOf<Camera?>(null) }
    val previewView = remember {
        PreviewView(context).apply {
            implementationMode = PreviewView.ImplementationMode.COMPATIBLE
            scaleType = PreviewView.ScaleType.FILL_CENTER
        }
    }

    DisposableEffect(lifecycleOwner) {
        val mainExecutor = ContextCompat.getMainExecutor(context)
        val analyzerExecutor = Executors.newSingleThreadExecutor()
        val providerFuture = ProcessCameraProvider.getInstance(context)
        val disposed = AtomicBoolean(false)
        val settled = AtomicBoolean(false)
        var provider: ProcessCameraProvider? = null

        providerFuture.addListener(
            {
                if (disposed.get()) return@addListener
                try {
                    val camProvider = providerFuture.get()
                    if (disposed.get()) return@addListener
                    provider = camProvider
                    val preview = Preview.Builder().build().apply {
                        setSurfaceProvider(previewView.surfaceProvider)
                    }
                    val analysis = ImageAnalysis.Builder()
                        .setTargetResolution(Size(1280, 720))
                        .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                        .build()

                    analysis.setAnalyzer(analyzerExecutor) { imageProxy ->
                        try {
                            if (disposed.get() || settled.get()) return@setAnalyzer
                            val yPlane = imageProxy.planes.firstOrNull() ?: return@setAnalyzer
                            val tightY = QrPayloadDecoder.extractTightYPlane(
                                planeBuffer = yPlane.buffer,
                                width = imageProxy.width,
                                height = imageProxy.height,
                                rowStride = yPlane.rowStride,
                                pixelStride = yPlane.pixelStride,
                            )
                            val decoded = QrPayloadDecoder.decodeLuminance(
                                yBytes = tightY,
                                width = imageProxy.width,
                                height = imageProxy.height,
                            ) ?: return@setAnalyzer
                            if (disposed.get() || settled.get()) return@setAnalyzer

                            when (val action = QrPayloadDecoder.classify(decoded)) {
                                is ScannedQrAction.PairUri -> {
                                    if (!disposed.get() && settled.compareAndSet(false, true)) {
                                        Log.i(TAG, "QR scanner decoded tetherly pair URI (len=${action.uri.length})")
                                        mainExecutor.execute {
                                            if (!disposed.get()) {
                                                latestOnScanned(action.uri)
                                            }
                                        }
                                    }
                                }
                                is ScannedQrAction.Unsupported -> {
                                    Log.d(TAG, "QR scanner ignored non-tetherly QR payload (len=${action.raw.length})")
                                    mainExecutor.execute {
                                        if (!disposed.get() && !settled.get()) {
                                            unsupportedHint = "识别到非 Tetherly 二维码，请扫描电脑端「配对设备」中的二维码"
                                        }
                                    }
                                }
                            }
                        } finally {
                            imageProxy.close()
                        }
                    }

                    if (disposed.get()) return@addListener
                    camProvider.unbindAll()
                    val cam = camProvider.bindToLifecycle(
                        lifecycleOwner,
                        CameraSelector.DEFAULT_BACK_CAMERA,
                        preview,
                        analysis,
                    )
                    if (disposed.get()) {
                        try {
                            camProvider.unbindAll()
                        } catch (_: Throwable) {
                        }
                        return@addListener
                    }
                    boundCamera = cam
                    hasFlash = cam.cameraInfo.hasFlashUnit()
                    cameraError = null
                    Log.i(TAG, "QR scanner camera bound (hasFlash=$hasFlash)")
                } catch (t: Throwable) {
                    if (disposed.get()) return@addListener
                    Log.w(TAG, "QR scanner camera bind failed: ${t.message}")
                    cameraError = t.message?.takeIf { it.isNotBlank() } ?: "无法打开设备相机（可能缺少物理摄像头）"
                }
            },
            mainExecutor,
        )

        onDispose {
            disposed.set(true)
            settled.set(true)
            try {
                provider?.unbindAll()
            } catch (_: Throwable) {
            }
            boundCamera = null
            analyzerExecutor.shutdownNow()
        }
    }

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(Color.Black)
                .systemBarsPadding(),
        ) {
            if (cameraError == null) {
                AndroidView(
                    factory = { previewView },
                    modifier = Modifier.fillMaxSize(),
                )
            }

            // Top bar
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .align(Alignment.TopCenter)
                    .padding(horizontal = 16.dp, vertical = 14.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                TextButton(onClick = onDismiss) {
                    Text("关闭", color = Color.White, fontWeight = FontWeight.Medium)
                }
                Text(
                    text = "扫码配对电脑",
                    color = Color.White,
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                )
                if (hasFlash) {
                    FilledTonalButton(
                        onClick = {
                            val next = !torchEnabled
                            torchEnabled = next
                            boundCamera?.cameraControl?.enableTorch(next)
                        },
                    ) {
                        Text(if (torchEnabled) "关灯" else "手电筒")
                    }
                } else {
                    Spacer(Modifier.size(56.dp))
                }
            }

            // Center viewfinder or graceful camera error fallback
            if (cameraError != null) {
                Surface(
                    shape = RoundedCornerShape(16.dp),
                    color = MaterialTheme.colorScheme.surface,
                    modifier = Modifier
                        .align(Alignment.Center)
                        .padding(horizontal = 24.dp),
                ) {
                    Column(
                        modifier = Modifier.padding(20.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        Text(
                            text = "相机暂不可用",
                            style = MaterialTheme.typography.titleMedium,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = cameraError!!,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            textAlign = TextAlign.Center,
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                            OutlinedButton(onClick = onDismiss) {
                                Text("返回")
                            }
                            Button(onClick = onFallbackManual) {
                                Text("改用手动 / PIN 配对")
                            }
                        }
                    }
                }
            } else {
                Box(
                    modifier = Modifier
                        .size(250.dp)
                        .align(Alignment.Center)
                        .border(
                            BorderStroke(2.dp, Color(0xFFF87800)),
                            RoundedCornerShape(18.dp),
                        ),
                )
            }

            // Bottom guidance + fallback
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .align(Alignment.BottomCenter)
                    .background(Color.Black.copy(alpha = 0.65f))
                    .padding(horizontal = 20.dp, vertical = 18.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Text(
                    text = "对准电脑端 Tetherly 客户端的配对二维码",
                    color = Color.White,
                    style = MaterialTheme.typography.bodyMedium,
                    textAlign = TextAlign.Center,
                )
                if (!unsupportedHint.isNullOrBlank()) {
                    Text(
                        text = unsupportedHint!!,
                        color = Color(0xFFFFB74D),
                        style = MaterialTheme.typography.bodySmall,
                        textAlign = TextAlign.Center,
                    )
                }
                Spacer(Modifier.height(2.dp))
                OutlinedButton(onClick = onFallbackManual) {
                    Text("手动输入 IP / 粘贴配对链接", color = Color.White)
                }
            }
        }
    }
}
