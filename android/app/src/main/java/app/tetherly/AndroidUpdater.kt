package app.tetherly

import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest

data class ReleaseAssetInfo(
    val name: String,
    val downloadUrl: String,
    val size: Long,
)

data class AndroidReleaseMeta(
    val tag: String,
    val version: String,
    val htmlUrl: String,
    val publishedAt: String,
    val releaseNotes: String,
    val apkAsset: ReleaseAssetInfo?,
    val sha256Asset: ReleaseAssetInfo?,
)

sealed interface AndroidUpdatePhase {
    data object Idle : AndroidUpdatePhase
    data object Checking : AndroidUpdatePhase
    data class UpToDate(val latestTag: String) : AndroidUpdatePhase
    data class Available(val release: AndroidReleaseMeta) : AndroidUpdatePhase
    data class Downloading(
        val release: AndroidReleaseMeta,
        val bytesDownloaded: Long,
        val bytesTotal: Long,
    ) : AndroidUpdatePhase
    data class Verifying(val release: AndroidReleaseMeta) : AndroidUpdatePhase
    data class ReadyToInstall(val release: AndroidReleaseMeta, val apkFile: File) : AndroidUpdatePhase
    data class Error(val message: String, val release: AndroidReleaseMeta? = null) : AndroidUpdatePhase
}

data class AndroidUpdateUiState(
    val currentVersion: String = "",
    val phase: AndroidUpdatePhase = AndroidUpdatePhase.Idle,
    val lastCheckedMs: Long = 0L,
)

/**
 * Pure unit-testable parsing, semver comparison, SHA-256 manifest verification,
 * and URL allowlist guards for GitHub Releases APK self-updates.
 */
object AndroidUpdateLogic {
    const val REPO = "dengyie/tetherly"
    const val APK_ASSET_NAME = "tetherly-android-arm64-v8a.apk"
    const val SHA256SUMS_NAME = "SHA256SUMS"
    const val CHECK_INTERVAL_MS = 6L * 60L * 60L * 1000L
    const val MAX_TEXT_RESPONSE_BYTES = 1 * 1024 * 1024 // 1 MiB
    const val MAX_APK_DOWNLOAD_BYTES = 256L * 1024L * 1024L // 256 MiB

    private val ALLOWED_HOSTS = setOf(
        "api.github.com",
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
        "github-releases.githubusercontent.com",
        "codeload.github.com",
    )

    fun parseSemver(raw: String): Triple<Int, Int, Int>? {
        val cleaned = raw.trim().removePrefix("v").removePrefix("V")
        val core = cleaned.substringBefore('-').substringBefore('+')
        val parts = core.split('.')
        if (parts.size != 3) return null
        val major = parts[0].toIntOrNull() ?: return null
        val minor = parts[1].toIntOrNull() ?: return null
        val patch = parts[2].toIntOrNull() ?: return null
        if (major < 0 || minor < 0 || patch < 0) return null
        return Triple(major, minor, patch)
    }

    fun isNewerVersion(current: String, candidate: String): Boolean {
        val cur = parseSemver(current) ?: return false
        val next = parseSemver(candidate) ?: return false
        if (next.first != cur.first) return next.first > cur.first
        if (next.second != cur.second) return next.second > cur.second
        return next.third > cur.third
    }

    fun isTrustedGitHubUrl(rawUrl: String): Boolean {
        return try {
            val u = URL(rawUrl.trim())
            if (!u.protocol.equals("https", ignoreCase = true)) return false
            if (!u.userInfo.isNullOrEmpty()) return false
            val host = u.host?.lowercase() ?: return false
            host in ALLOWED_HOSTS
        } catch (_: Throwable) {
            false
        }
    }

    fun parseSha256Sums(manifest: String): Map<String, String> {
        val map = LinkedHashMap<String, String>()
        for (rawLine in manifest.lineSequence()) {
            val line = rawLine.trim()
            if (line.isEmpty() || line.startsWith('#')) continue
            val wsIdx = line.indexOfFirst { it == ' ' || it == '\t' }
            if (wsIdx <= 0) continue
            val digest = line.substring(0, wsIdx).trim().lowercase()
            if (digest.length != 64 || !digest.all { it in '0'..'9' || it in 'a'..'f' }) continue
            val filePart = line.substring(wsIdx)
                .trim()
                .removePrefix("*")
                .removePrefix("./")
            if (filePart.isNotEmpty()) {
                map[filePart] = digest
            }
        }
        return map
    }

    fun parseReleaseJson(json: String): AndroidReleaseMeta? {
        return try {
            val o = JSONObject(json)
            val tag = o.optString("tag_name", "").trim()
            if (tag.isEmpty()) return null
            val sem = parseSemver(tag) ?: return null
            val ver = "${sem.first}.${sem.second}.${sem.third}"
            val htmlUrl = o.optString("html_url", "")
            val publishedAt = o.optString("published_at", "")
            val body = o.optString("body", "")
            val assetsArr = o.optJSONArray("assets")
            var apk: ReleaseAssetInfo? = null
            var sums: ReleaseAssetInfo? = null
            if (assetsArr != null) {
                for (i in 0 until assetsArr.length()) {
                    val a = assetsArr.optJSONObject(i) ?: continue
                    val name = a.optString("name", "").trim()
                    val url = a.optString("browser_download_url", "").trim()
                    val size = a.optLong("size", 0L)
                    if (!isTrustedGitHubUrl(url)) continue
                    when (name) {
                        APK_ASSET_NAME -> apk = ReleaseAssetInfo(name, url, size)
                        SHA256SUMS_NAME -> sums = ReleaseAssetInfo(name, url, size)
                    }
                }
            }
            AndroidReleaseMeta(
                tag = tag,
                version = ver,
                htmlUrl = htmlUrl,
                publishedAt = publishedAt,
                releaseNotes = body,
                apkAsset = apk,
                sha256Asset = sums,
            )
        } catch (_: Throwable) {
            null
        }
    }

    fun validateInstallableApkFile(file: File): String? {
        if (!file.exists() || !file.isFile) {
            return "更新包不存在: ${file.name}"
        }
        if (file.name.endsWith(".part", ignoreCase = true)) {
            return "临时下载文件不可安装: ${file.name}"
        }
        if (!file.name.endsWith(".apk", ignoreCase = true)) {
            return "非 APK 安装包: ${file.name}"
        }
        if (file.length() <= 0L) {
            return "更新包为空: ${file.name}"
        }
        return null
    }
}

internal data class UpdateHttpResponse(
    val code: Int,
    val contentLength: Long,
    val headers: Map<String, String>,
    val bodyStream: () -> InputStream,
    val close: () -> Unit,
) {
    fun header(name: String): String? = headers[name.lowercase()]
}

internal interface UpdateHttpTransport {
    fun open(
        url: String,
        headers: Map<String, String>,
        connectTimeoutMs: Int,
        readTimeoutMs: Int,
    ): UpdateHttpResponse
}

internal object HttpUrlConnectionUpdateTransport : UpdateHttpTransport {
    override fun open(
        url: String,
        headers: Map<String, String>,
        connectTimeoutMs: Int,
        readTimeoutMs: Int,
    ): UpdateHttpResponse {
        val conn = (URL(url).openConnection() as HttpURLConnection).apply {
            instanceFollowRedirects = false
            connectTimeout = connectTimeoutMs
            readTimeout = readTimeoutMs
            for ((k, v) in headers) {
                setRequestProperty(k, v)
            }
        }
        val code = try {
            conn.responseCode
        } catch (t: Throwable) {
            try {
                conn.disconnect()
            } catch (_: Throwable) {
            }
            throw t
        }
        val normalizedHeaders = LinkedHashMap<String, String>()
        for ((k, values) in conn.headerFields) {
            val key = k?.lowercase() ?: continue
            val value = values?.lastOrNull() ?: continue
            normalizedHeaders[key] = value
        }
        return UpdateHttpResponse(
            code = code,
            contentLength = conn.contentLengthLong,
            headers = normalizedHeaders,
            bodyStream = { conn.inputStream },
            close = { conn.disconnect() },
        )
    }
}

internal class AndroidUpdateEngine(
    private val updatesDirProvider: () -> File,
    private val currentVersionProvider: () -> String,
    private val readEtag: () -> String,
    private val writeEtag: (String) -> Unit,
    private val readLastCheckedMs: () -> Long,
    private val writeLastCheckedMs: (Long) -> Unit,
    private val transport: UpdateHttpTransport = HttpUrlConnectionUpdateTransport,
    private val clockMs: () -> Long = { System.currentTimeMillis() },
    private val scope: CoroutineScope = CoroutineScope(SupervisorJob() + Dispatchers.IO),
    private val checkIntervalMs: Long = AndroidUpdateLogic.CHECK_INTERVAL_MS,
    private val checkUrl: String = "https://api.github.com/repos/${AndroidUpdateLogic.REPO}/releases/latest",
    private val maxTextResponseBytes: Int = AndroidUpdateLogic.MAX_TEXT_RESPONSE_BYTES,
    private val maxApkDownloadBytes: Long = AndroidUpdateLogic.MAX_APK_DOWNLOAD_BYTES,
) {
    private val _state = MutableStateFlow(AndroidUpdateUiState())
    val state: StateFlow<AndroidUpdateUiState> = _state.asStateFlow()

    private val opLock = Any()
    private var activeGen: Long = 0L
    private var activeJob: Job? = null
    private var activeCloseHook: (() -> Unit)? = null
    private var lastKnownMeta: AndroidReleaseMeta? = null
    private var lastAutoCheckAtMs: Long? = null

    fun init() {
        synchronized(opLock) {
            if (_state.value.currentVersion.isEmpty()) {
                _state.value = _state.value.copy(
                    currentVersion = currentVersionProvider(),
                    lastCheckedMs = readLastCheckedMs(),
                )
            }
        }
    }

    fun maybeAutoCheck(autoCheckEnabled: Boolean): Job? {
        init()
        if (!autoCheckEnabled) return null
        return startCheck(force = false, respectAutoInterval = true)
    }

    fun cancel() {
        val hookToClose: (() -> Unit)?
        val jobToCancel: Job?
        synchronized(opLock) {
            activeGen++
            hookToClose = activeCloseHook
            activeCloseHook = null
            jobToCancel = activeJob
            activeJob = null
            val cur = _state.value.phase
            val nextPhase = when (cur) {
                is AndroidUpdatePhase.Downloading -> AndroidUpdatePhase.Available(cur.release)
                is AndroidUpdatePhase.Verifying -> AndroidUpdatePhase.Available(cur.release)
                is AndroidUpdatePhase.Checking -> AndroidUpdatePhase.Idle
                else -> cur
            }
            _state.value = _state.value.copy(phase = nextPhase)
        }
        try {
            hookToClose?.invoke()
        } catch (_: Throwable) {
        }
        jobToCancel?.cancel()
    }

    fun checkForUpdate(force: Boolean = true): Job? {
        init()
        return startCheck(force = force, respectAutoInterval = false)
    }

    private fun startCheck(force: Boolean, respectAutoInterval: Boolean): Job? {
        val gen: Long
        val currentVer: String
        val cachedEtag: String
        val cachedMeta: AndroidReleaseMeta?
        synchronized(opLock) {
            if (isBusyPhase(_state.value.phase)) {
                return null
            }
            if (respectAutoInterval) {
                val now = clockMs()
                val persisted = readLastCheckedMs().takeIf { it > 0L }
                val lastAuto = lastAutoCheckAtMs
                val lastAt = when {
                    lastAuto != null && persisted != null -> maxOf(lastAuto, persisted)
                    lastAuto != null -> lastAuto
                    else -> persisted
                }
                if (lastAt != null && (now - lastAt) < checkIntervalMs) {
                    return null
                }
                lastAutoCheckAtMs = now
            }
            gen = ++activeGen
            currentVer = _state.value.currentVersion
            cachedEtag = if (!force) readEtag() else ""
            cachedMeta = lastKnownMeta
            _state.value = _state.value.copy(phase = AndroidUpdatePhase.Checking)
        }
        val job = scope.launch {
            var resp: UpdateHttpResponse? = null
            try {
                ensureCurrent(gen)
                val updatesDir = updatesDirProvider().apply { mkdirs() }
                synchronized(opLock) {
                    if (activeGen != gen) {
                        throw CancellationException("update operation cancelled or superseded")
                    }
                    cleanupPartFilesLocked(updatesDir, activeGen)
                }
                val headers = LinkedHashMap<String, String>().apply {
                    put("Accept", "application/vnd.github+json")
                    put("User-Agent", "Tetherly-Android/$currentVer")
                    if (cachedEtag.isNotBlank() && cachedMeta != null) {
                        put("If-None-Match", cachedEtag)
                    }
                }
                val opened = transport.open(
                    url = checkUrl,
                    headers = headers,
                    connectTimeoutMs = 15_000,
                    readTimeoutMs = 20_000,
                )
                resp = opened
                setCloseHook(gen) { opened.close() }
                ensureCurrent(gen)

                val now = clockMs()
                if (opened.code == 304 && cachedMeta != null) {
                    val nextPhase = evaluateMetaPhase(updatesDir, currentVer, cachedMeta, gen)
                    updateStateIfCurrent(gen) { state ->
                        writeLastCheckedMs(now)
                        state.copy(phase = nextPhase, lastCheckedMs = now)
                    }
                    return@launch
                }
                if (opened.code !in 200..299) {
                    val msg = "GitHub 检查失败 (HTTP ${opened.code})"
                    updateStateIfCurrent(gen) { state ->
                        writeLastCheckedMs(now)
                        state.copy(
                            phase = AndroidUpdatePhase.Error(msg),
                            lastCheckedMs = now,
                        )
                    }
                    return@launch
                }
                val etag = opened.header("ETag")
                val body = readBoundedText(opened, gen)
                ensureCurrent(gen)

                val meta = AndroidUpdateLogic.parseReleaseJson(body)
                if (meta == null) {
                    updateStateIfCurrent(gen) { state ->
                        writeLastCheckedMs(now)
                        state.copy(
                            phase = AndroidUpdatePhase.Error("无法解析 GitHub Release 数据"),
                            lastCheckedMs = now,
                        )
                    }
                    return@launch
                }
                val nextPhase = evaluateMetaPhase(updatesDir, currentVer, meta, gen)
                updateStateIfCurrent(gen) { state ->
                    if (!etag.isNullOrBlank()) {
                        writeEtag(etag)
                    }
                    lastKnownMeta = meta
                    writeLastCheckedMs(now)
                    state.copy(phase = nextPhase, lastCheckedMs = now)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (t: Throwable) {
                ensureCurrent(gen)
                updateStateIfCurrent(gen) { state ->
                    state.copy(
                        phase = AndroidUpdatePhase.Error("检查更新失败: ${t.message ?: "网络异常"}"),
                    )
                }
            } finally {
                try {
                    resp?.close()
                } catch (_: Throwable) {
                }
                clearActiveOnFinish(gen)
            }
        }
        synchronized(opLock) {
            if (activeGen == gen) {
                activeJob = job
            } else {
                job.cancel()
            }
        }
        return job
    }

    fun downloadAndInstall(release: AndroidReleaseMeta): Job? {
        init()
        val apkAsset = release.apkAsset
        val shaAsset = release.sha256Asset
        if (apkAsset == null || shaAsset == null) {
            synchronized(opLock) {
                val phaseNow = _state.value.phase
                if (phaseNow !is AndroidUpdatePhase.Downloading && phaseNow !is AndroidUpdatePhase.Verifying) {
                    _state.value = _state.value.copy(
                        phase = AndroidUpdatePhase.Error(
                            "Release ${release.tag} 缺少 APK 或 SHA256SUMS 资产",
                            release,
                        ),
                    )
                }
            }
            return null
        }
        val gen: Long
        val currentVer: String
        synchronized(opLock) {
            val phaseNow = _state.value.phase
            if (phaseNow is AndroidUpdatePhase.Downloading || phaseNow is AndroidUpdatePhase.Verifying) {
                return null
            }
            gen = ++activeGen
            currentVer = _state.value.currentVersion
            _state.value = _state.value.copy(
                phase = AndroidUpdatePhase.Downloading(release, 0L, apkAsset.size),
            )
        }
        val job = scope.launch {
            val updatesDir = updatesDirProvider().apply { mkdirs() }
            val finalApk = cachedApkFile(updatesDir, release.tag)
            val partFile = File(updatesDir, "${finalApk.name}.$gen.part")
            val sidecarFile = digestSidecarFile(finalApk)
            val sidecarPart = File(updatesDir, "${finalApk.name}.sha256.$gen.part")
            try {
                // Checkpoint 1: prune stale .part files under opLock after verifying generation, then fetch SHA256SUMS.
                synchronized(opLock) {
                    if (activeGen != gen) {
                        throw CancellationException("update operation cancelled or superseded")
                    }
                    cleanupPartFilesLocked(updatesDir, activeGen)
                }
                val sumsText = downloadSmallText(shaAsset.downloadUrl, currentVer, gen)
                val expectedDigest = AndroidUpdateLogic.parseSha256Sums(sumsText)[apkAsset.name]
                    ?: throw IllegalStateException("SHA256SUMS 中缺少 ${apkAsset.name}")

                // Checkpoint 2: redirect hops & chunked APK read loop.
                ensureCurrent(gen)
                val digest = MessageDigest.getInstance("SHA-256")
                val conn = openRedirectSafeConnection(apkAsset.downloadUrl, currentVer, gen)
                try {
                    setCloseHook(gen) { conn.close() }
                    val expectedContentLength = conn.contentLength.takeIf { it > 0 } ?: apkAsset.size
                    if (expectedContentLength > maxApkDownloadBytes) {
                        throw IOException("安装包大小超过 ${maxApkDownloadBytes / (1024L * 1024L)} MB 上限")
                    }
                    val total = expectedContentLength
                    var downloaded = 0L
                    var lastEmitAt = 0L
                    conn.bodyStream().use { input ->
                        FileOutputStream(partFile).use { output ->
                            val buf = ByteArray(32 * 1024)
                            while (true) {
                                ensureCurrent(gen)
                                val read = input.read(buf)
                                ensureCurrent(gen)
                                if (read < 0) break
                                if (read == 0) continue
                                if (downloaded + read > maxApkDownloadBytes) {
                                    throw IOException("安装包下载超过 ${maxApkDownloadBytes / (1024L * 1024L)} MB 上限")
                                }
                                digest.update(buf, 0, read)
                                output.write(buf, 0, read)
                                downloaded += read
                                val now = clockMs()
                                if (now - lastEmitAt >= 150L) {
                                    lastEmitAt = now
                                    updateStateIfCurrent(gen) { state ->
                                        state.copy(
                                            phase = AndroidUpdatePhase.Downloading(release, downloaded, total),
                                        )
                                    }
                                }
                            }
                            output.fd.sync()
                        }
                    }
                    if (expectedContentLength > 0 && downloaded != expectedContentLength) {
                        throw IOException("下载响应被截断 ($downloaded / $expectedContentLength bytes)")
                    }
                } finally {
                    setCloseHook(gen, null)
                    try {
                        conn.close()
                    } catch (_: Throwable) {
                    }
                }

                // Checkpoint 3: before SHA-256 verification.
                ensureCurrent(gen)
                updateStateIfCurrent(gen) { state ->
                    state.copy(phase = AndroidUpdatePhase.Verifying(release))
                }
                val actualDigest = digest.digest().joinToString("") { "%02x".format(it) }
                if (!actualDigest.equals(expectedDigest, ignoreCase = true)) {
                    partFile.delete()
                    throw IllegalStateException("APK SHA-256 校验失败，已中止安装")
                }

                // Checkpoint 4: write digest sidecar temp, atomic promote check & rename inside opLock.
                FileOutputStream(sidecarPart).use { out ->
                    out.write((actualDigest.lowercase() + "\n").toByteArray(Charsets.UTF_8))
                    out.fd.sync()
                }
                val promoted = synchronized(opLock) {
                    if (activeGen != gen) {
                        false
                    } else {
                        if (finalApk.exists()) finalApk.delete()
                        if (sidecarFile.exists()) sidecarFile.delete()
                        if (!partFile.renameTo(finalApk)) {
                            throw IllegalStateException("保存更新 APK 失败")
                        }
                        if (!sidecarPart.renameTo(sidecarFile)) {
                            finalApk.delete()
                            throw IllegalStateException("保存更新校验摘要失败")
                        }
                        updatesDir.listFiles()?.forEach { f ->
                            val isApkOrSidecar = f.name.endsWith(".apk") || f.name.endsWith(".apk.sha256")
                            if (isApkOrSidecar && f.name != finalApk.name && f.name != sidecarFile.name) {
                                f.delete()
                            }
                        }
                        _state.value = _state.value.copy(
                            phase = AndroidUpdatePhase.ReadyToInstall(release, finalApk),
                        )
                        true
                    }
                }
                if (!promoted) {
                    throw CancellationException("update cancelled before install promote")
                }
            } catch (e: CancellationException) {
                partFile.delete()
                sidecarPart.delete()
                throw e
            } catch (t: Throwable) {
                partFile.delete()
                sidecarPart.delete()
                ensureCurrent(gen)
                updateStateIfCurrent(gen) { state ->
                    state.copy(
                        phase = AndroidUpdatePhase.Error("下载更新失败: ${t.message ?: "unknown"}", release),
                    )
                }
            } finally {
                partFile.delete()
                sidecarPart.delete()
                clearActiveOnFinish(gen)
            }
        }
        synchronized(opLock) {
            if (activeGen == gen) {
                activeJob = job
            } else {
                job.cancel()
            }
        }
        return job
    }

    private fun ensureCurrent(gen: Long) {
        synchronized(opLock) {
            if (activeGen != gen) {
                throw CancellationException("update operation cancelled or superseded")
            }
        }
    }

    private fun updateStateIfCurrent(
        gen: Long,
        transform: (AndroidUpdateUiState) -> AndroidUpdateUiState,
    ): Boolean {
        synchronized(opLock) {
            if (activeGen != gen) return false
            _state.value = transform(_state.value)
            return true
        }
    }

    private fun setCloseHook(gen: Long, hook: (() -> Unit)?) {
        synchronized(opLock) {
            if (activeGen == gen) {
                activeCloseHook = hook
            }
        }
    }

    private fun clearActiveOnFinish(gen: Long) {
        synchronized(opLock) {
            if (activeGen == gen) {
                activeCloseHook = null
                activeJob = null
            }
        }
    }

    private fun isBusyPhase(phase: AndroidUpdatePhase): Boolean =
        phase is AndroidUpdatePhase.Checking ||
            phase is AndroidUpdatePhase.Downloading ||
            phase is AndroidUpdatePhase.Verifying

    private fun evaluateMetaPhase(
        updatesDir: File,
        currentVer: String,
        meta: AndroidReleaseMeta,
        gen: Long,
    ): AndroidUpdatePhase {
        ensureCurrent(gen)
        if (!AndroidUpdateLogic.isNewerVersion(currentVer, meta.version)) {
            return AndroidUpdatePhase.UpToDate(meta.tag)
        }
        val cached = cachedApkFile(updatesDir, meta.tag)
        val sidecar = digestSidecarFile(cached)
        if (AndroidUpdateLogic.validateInstallableApkFile(cached) == null &&
            meta.apkAsset != null &&
            cached.length() == meta.apkAsset.size &&
            verifyCachedApkWithSidecar(cached, sidecar, gen)
        ) {
            return AndroidUpdatePhase.ReadyToInstall(meta, cached)
        }
        if (cached.exists()) cached.delete()
        if (sidecar.exists()) sidecar.delete()
        return AndroidUpdatePhase.Available(meta)
    }

    private fun cachedApkFile(updatesDir: File, tag: String): File {
        val safeTag = tag.replace(Regex("[^A-Za-z0-9._-]"), "_")
        return File(updatesDir, "tetherly-$safeTag.apk")
    }

    private fun digestSidecarFile(apkFile: File): File =
        File(apkFile.parentFile, "${apkFile.name}.sha256")

    private fun verifyCachedApkWithSidecar(apkFile: File, sidecarFile: File, gen: Long): Boolean {
        ensureCurrent(gen)
        if (!sidecarFile.exists() || !sidecarFile.isFile) return false
        val expected = try {
            sidecarFile.readText(Charsets.UTF_8).trim().lowercase()
        } catch (_: Throwable) {
            return false
        }
        if (expected.length != 64 || !expected.all { it in '0'..'9' || it in 'a'..'f' }) {
            return false
        }
        val actual = try {
            computeFileSha256Hex(apkFile, gen)
        } catch (e: CancellationException) {
            throw e
        } catch (_: Throwable) {
            return false
        }
        return actual.equals(expected, ignoreCase = true)
    }

    internal fun computeFileSha256Hex(
        file: File,
        gen: Long,
        onChunk: () -> Unit = { ensureCurrent(gen) },
    ): String {
        val digest = MessageDigest.getInstance("SHA-256")
        val buf = ByteArray(32 * 1024)
        FileInputStream(file).use { input ->
            while (true) {
                onChunk()
                val read = input.read(buf)
                onChunk()
                if (read < 0) break
                if (read > 0) digest.update(buf, 0, read)
            }
        }
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    private fun cleanupPartFilesLocked(updatesDir: File, currentActiveGen: Long) {
        val activeSuffix = ".$currentActiveGen.part"
        updatesDir.listFiles()?.forEach { f ->
            if (f.isFile &&
                f.name.endsWith(".part", ignoreCase = true) &&
                !f.name.endsWith(activeSuffix, ignoreCase = true)
            ) {
                f.delete()
            }
        }
    }

    private fun readBoundedText(resp: UpdateHttpResponse, gen: Long): String {
        ensureCurrent(gen)
        if (resp.contentLength > maxTextResponseBytes) {
            throw IOException("文本响应超过 ${maxTextResponseBytes / 1024} KB 上限")
        }
        val out = ByteArrayOutputStream()
        val buf = ByteArray(8 * 1024)
        var total = 0
        resp.bodyStream().use { input ->
            while (true) {
                ensureCurrent(gen)
                val read = input.read(buf)
                ensureCurrent(gen)
                if (read < 0) break
                if (read == 0) continue
                total += read
                if (total > maxTextResponseBytes) {
                    throw IOException("文本响应超过 ${maxTextResponseBytes / 1024} KB 上限")
                }
                out.write(buf, 0, read)
            }
        }
        return out.toString(Charsets.UTF_8.name())
    }

    private fun downloadSmallText(urlStr: String, ver: String, gen: Long): String {
        val conn = openRedirectSafeConnection(urlStr, ver, gen)
        setCloseHook(gen) { conn.close() }
        return try {
            readBoundedText(conn, gen)
        } finally {
            setCloseHook(gen, null)
            try {
                conn.close()
            } catch (_: Throwable) {
            }
        }
    }

    private fun openRedirectSafeConnection(
        initialUrl: String,
        ver: String,
        gen: Long,
    ): UpdateHttpResponse {
        var currentUrl = initialUrl
        for (hop in 0..5) {
            ensureCurrent(gen)
            require(AndroidUpdateLogic.isTrustedGitHubUrl(currentUrl)) {
                "不受信任的下载地址: $currentUrl"
            }
            val resp = transport.open(
                url = currentUrl,
                headers = mapOf("User-Agent" to "Tetherly-Android/$ver"),
                connectTimeoutMs = 15_000,
                readTimeoutMs = 30_000,
            )
            if (resp.code in 300..399) {
                val loc = resp.header("Location")?.trim().orEmpty()
                try {
                    resp.close()
                } catch (_: Throwable) {
                }
                require(loc.isNotEmpty()) { "重定向缺少 Location 头" }
                currentUrl = URL(URL(currentUrl), loc).toString()
                continue
            }
            if (resp.code !in 200..299) {
                try {
                    resp.close()
                } catch (_: Throwable) {
                }
                throw IllegalStateException("HTTP ${resp.code}")
            }
            return resp
        }
        throw IllegalStateException("下载重定向次数过多")
    }
}

object AndroidUpdater {
    @Volatile
    private var appCtx: Context? = null

    private val engine by lazy {
        AndroidUpdateEngine(
            updatesDirProvider = { File(requireAppCtx().filesDir, "tetherly/updates") },
            currentVersionProvider = { resolveCurrentVersion(requireAppCtx()) },
            readEtag = { Prefs(requireAppCtx()).releaseEtag },
            writeEtag = { etag -> Prefs(requireAppCtx()).releaseEtag = etag },
            readLastCheckedMs = { Prefs(requireAppCtx()).lastUpdateCheckMs },
            writeLastCheckedMs = { ts -> Prefs(requireAppCtx()).lastUpdateCheckMs = ts },
        )
    }

    val state: StateFlow<AndroidUpdateUiState>
        get() = engine.state

    private fun requireAppCtx(): Context =
        checkNotNull(appCtx) { "AndroidUpdater.init(ctx) must be called first" }

    fun init(ctx: Context) {
        appCtx = ctx.applicationContext
        engine.init()
    }

    fun maybeAutoCheck(ctx: Context) {
        init(ctx)
        engine.maybeAutoCheck(Prefs(requireAppCtx()).autoCheckUpdates)
    }

    fun checkForUpdate(ctx: Context, force: Boolean = true) {
        init(ctx)
        engine.checkForUpdate(force = force)
    }

    fun downloadAndInstall(ctx: Context, release: AndroidReleaseMeta) {
        init(ctx)
        engine.downloadAndInstall(release)
    }

    fun cancel() {
        engine.cancel()
    }

    fun triggerInstall(ctx: Context, apkFile: File): String? {
        AndroidUpdateLogic.validateInstallableApkFile(apkFile)?.let { return it }
        if (Build.VERSION.SDK_INT >= 26 && !ctx.packageManager.canRequestPackageInstalls()) {
            return try {
                val settingsIntent = Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES).apply {
                    data = Uri.fromParts("package", ctx.packageName, null)
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                ctx.startActivity(settingsIntent)
                "请先授予「允许安装未知应用」权限后再次点击安装"
            } catch (_: Throwable) {
                "缺少安装未知应用权限"
            }
        }
        return try {
            val uri = FileProvider.getUriForFile(ctx, "${ctx.packageName}.fileprovider", apkFile)
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            ctx.startActivity(intent)
            null
        } catch (t: Throwable) {
            "拉起系统安装器失败: ${t.message ?: "unknown"}"
        }
    }

    @Suppress("DEPRECATION")
    private fun resolveCurrentVersion(ctx: Context): String {
        return try {
            val info: PackageInfo = ctx.packageManager.getPackageInfo(ctx.packageName, 0)
            info.versionName ?: "0.0.0"
        } catch (_: Throwable) {
            "0.0.0"
        }
    }
}
