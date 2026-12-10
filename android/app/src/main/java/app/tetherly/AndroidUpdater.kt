package app.tetherly

import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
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
}

object AndroidUpdater {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val _state = MutableStateFlow(AndroidUpdateUiState())
    val state: StateFlow<AndroidUpdateUiState> = _state.asStateFlow()

    @Volatile
    private var activeJob: Job? = null

    @Volatile
    private var lastKnownMeta: AndroidReleaseMeta? = null

    fun init(ctx: Context) {
        if (_state.value.currentVersion.isEmpty()) {
            val ver = resolveCurrentVersion(ctx)
            val prefs = Prefs(ctx)
            _state.value = _state.value.copy(
                currentVersion = ver,
                lastCheckedMs = prefs.lastUpdateCheckMs,
            )
        }
    }

    fun maybeAutoCheck(ctx: Context) {
        init(ctx)
        val prefs = Prefs(ctx)
        if (!prefs.autoCheckUpdates) return
        val phase = _state.value.phase
        if (phase is AndroidUpdatePhase.Checking ||
            phase is AndroidUpdatePhase.Downloading ||
            phase is AndroidUpdatePhase.Verifying
        ) {
            return
        }
        val elapsed = System.currentTimeMillis() - prefs.lastUpdateCheckMs
        if (elapsed >= AndroidUpdateLogic.CHECK_INTERVAL_MS || phase is AndroidUpdatePhase.Idle) {
            checkForUpdate(ctx, force = false)
        }
    }

    fun checkForUpdate(ctx: Context, force: Boolean = true) {
        init(ctx)
        val appCtx = ctx.applicationContext
        val currentVer = _state.value.currentVersion
        val phaseNow = _state.value.phase
        if (phaseNow is AndroidUpdatePhase.Downloading || phaseNow is AndroidUpdatePhase.Verifying) {
            return
        }
        activeJob?.cancel()
        _state.value = _state.value.copy(phase = AndroidUpdatePhase.Checking)
        activeJob = scope.launch {
            val prefs = Prefs(appCtx)
            try {
                val url = URL("https://api.github.com/repos/${AndroidUpdateLogic.REPO}/releases/latest")
                val conn = (url.openConnection() as HttpURLConnection).apply {
                    connectTimeout = 15_000
                    readTimeout = 20_000
                    setRequestProperty("Accept", "application/vnd.github+json")
                    setRequestProperty("User-Agent", "Tetherly-Android/$currentVer")
                    val cachedEtag = prefs.releaseEtag
                    if (!force && cachedEtag.isNotBlank() && lastKnownMeta != null) {
                        setRequestProperty("If-None-Match", cachedEtag)
                    }
                }
                val code = try {
                    conn.responseCode
                } finally {
                    // stream read below before disconnect
                }
                val now = System.currentTimeMillis()
                prefs.lastUpdateCheckMs = now
                if (code == 304 && lastKnownMeta != null) {
                    val meta = lastKnownMeta!!
                    val nextPhase = evaluateMetaPhase(appCtx, currentVer, meta)
                    _state.value = _state.value.copy(phase = nextPhase, lastCheckedMs = now)
                    conn.disconnect()
                    return@launch
                }
                if (code !in 200..299) {
                    val msg = "GitHub 检查失败 (HTTP $code)"
                    conn.disconnect()
                    _state.value = _state.value.copy(
                        phase = AndroidUpdatePhase.Error(msg),
                        lastCheckedMs = now,
                    )
                    return@launch
                }
                val etag = conn.getHeaderField("ETag")
                if (!etag.isNullOrBlank()) {
                    prefs.releaseEtag = etag
                }
                val body = conn.inputStream.bufferedReader().use { it.readText() }
                conn.disconnect()

                val meta = AndroidUpdateLogic.parseReleaseJson(body)
                if (meta == null) {
                    _state.value = _state.value.copy(
                        phase = AndroidUpdatePhase.Error("无法解析 GitHub Release 数据"),
                        lastCheckedMs = now,
                    )
                    return@launch
                }
                lastKnownMeta = meta
                val nextPhase = evaluateMetaPhase(appCtx, currentVer, meta)
                _state.value = _state.value.copy(phase = nextPhase, lastCheckedMs = now)
            } catch (t: Throwable) {
                _state.value = _state.value.copy(
                    phase = AndroidUpdatePhase.Error("检查更新失败: ${t.message ?: "网络异常"}"),
                )
            }
        }
    }

    private fun evaluateMetaPhase(
        ctx: Context,
        currentVer: String,
        meta: AndroidReleaseMeta,
    ): AndroidUpdatePhase {
        if (!AndroidUpdateLogic.isNewerVersion(currentVer, meta.version)) {
            return AndroidUpdatePhase.UpToDate(meta.tag)
        }
        val cached = cachedApkFile(ctx, meta.tag)
        if (cached.isFile() && cached.length() > 0 && meta.apkAsset != null && cached.length() == meta.apkAsset.size) {
            return AndroidUpdatePhase.ReadyToInstall(meta, cached)
        }
        return AndroidUpdatePhase.Available(meta)
    }

    fun downloadAndInstall(ctx: Context, release: AndroidReleaseMeta) {
        init(ctx)
        val appCtx = ctx.applicationContext
        val apkAsset = release.apkAsset
        val shaAsset = release.sha256Asset
        if (apkAsset == null || shaAsset == null) {
            _state.value = _state.value.copy(
                phase = AndroidUpdatePhase.Error(
                    "Release ${release.tag} 缺少 APK 或 SHA256SUMS 资产",
                    release,
                ),
            )
            return
        }
        activeJob?.cancel()
        activeJob = scope.launch {
            val updatesDir = File(appCtx.filesDir, "tetherly/updates").apply { mkdirs() }
            val finalApk = cachedApkFile(appCtx, release.tag)
            val partFile = File(updatesDir, "${finalApk.name}.part")
            try {
                _state.value = _state.value.copy(
                    phase = AndroidUpdatePhase.Downloading(release, 0L, apkAsset.size),
                )
                val sumsText = downloadSmallText(shaAsset.downloadUrl, _state.value.currentVersion)
                val expectedDigest = AndroidUpdateLogic.parseSha256Sums(sumsText)[apkAsset.name]
                    ?: throw IllegalStateException("SHA256SUMS 中缺少 ${apkAsset.name}")

                val digest = MessageDigest.getInstance("SHA-256")
                val conn = openRedirectSafeConnection(apkAsset.downloadUrl, _state.value.currentVersion)
                try {
                    val total = conn.contentLengthLong.takeIf { it > 0 } ?: apkAsset.size
                    var downloaded = 0L
                    var lastEmitAt = 0L
                    conn.inputStream.use { input ->
                        FileOutputStream(partFile).use { output ->
                            val buf = ByteArray(32 * 1024)
                            while (true) {
                                val read = input.read(buf)
                                if (read <= 0) break
                                digest.update(buf, 0, read)
                                output.write(buf, 0, read)
                                downloaded += read
                                val now = System.currentTimeMillis()
                                if (now - lastEmitAt >= 150L) {
                                    lastEmitAt = now
                                    _state.value = _state.value.copy(
                                        phase = AndroidUpdatePhase.Downloading(release, downloaded, total),
                                    )
                                }
                            }
                            output.fd.sync()
                        }
                    }
                } finally {
                    conn.disconnect()
                }

                _state.value = _state.value.copy(phase = AndroidUpdatePhase.Verifying(release))
                val actualDigest = digest.digest().joinToString("") { "%02x".format(it) }
                if (!actualDigest.equals(expectedDigest, ignoreCase = true)) {
                    partFile.delete()
                    throw IllegalStateException("APK SHA-256 校验失败，已中止安装")
                }

                if (finalApk.exists()) finalApk.delete()
                if (!partFile.renameTo(finalApk)) {
                    partFile.delete()
                    throw IllegalStateException("保存更新 APK 失败")
                }

                // Clean up older cached APKs
                updatesDir.listFiles()?.forEach { f ->
                    if (f.name.endsWith(".apk") && f.name != finalApk.name) {
                        f.delete()
                    }
                }

                _state.value = _state.value.copy(
                    phase = AndroidUpdatePhase.ReadyToInstall(release, finalApk),
                )
            } catch (t: Throwable) {
                partFile.delete()
                _state.value = _state.value.copy(
                    phase = AndroidUpdatePhase.Error("下载更新失败: ${t.message ?: "unknown"}", release),
                )
            }
        }
    }

    fun triggerInstall(ctx: Context, apkFile: File): String? {
        if (!apkFile.exists()) return "更新包不存在: ${apkFile.name}"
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

    private fun cachedApkFile(ctx: Context, tag: String): File {
        val safeTag = tag.replace(Regex("[^A-Za-z0-9._-]"), "_")
        return File(ctx.filesDir, "tetherly/updates/tetherly-$safeTag.apk")
    }

    private fun downloadSmallText(urlStr: String, ver: String): String {
        val conn = openRedirectSafeConnection(urlStr, ver)
        return try {
            conn.inputStream.bufferedReader().use { it.readText() }
        } finally {
            conn.disconnect()
        }
    }

    private fun openRedirectSafeConnection(initialUrl: String, ver: String): HttpURLConnection {
        var currentUrl = initialUrl
        for (hop in 0..5) {
            require(AndroidUpdateLogic.isTrustedGitHubUrl(currentUrl)) {
                "不受信任的下载地址: $currentUrl"
            }
            val conn = (URL(currentUrl).openConnection() as HttpURLConnection).apply {
                instanceFollowRedirects = false
                connectTimeout = 15_000
                readTimeout = 30_000
                setRequestProperty("User-Agent", "Tetherly-Android/$ver")
            }
            val code = conn.responseCode
            if (code in 300..399) {
                val loc = conn.getHeaderField("Location")?.trim().orEmpty()
                conn.disconnect()
                require(loc.isNotEmpty()) { "重定向缺少 Location 头" }
                currentUrl = URL(URL(currentUrl), loc).toString()
                continue
            }
            if (code !in 200..299) {
                conn.disconnect()
                throw IllegalStateException("HTTP $code")
            }
            return conn
        }
        throw IllegalStateException("下载重定向次数过多")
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
