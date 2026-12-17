package app.tetherly

import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.nio.charset.StandardCharsets
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong

/**
 * Pure-Kotlin, JVM unit-testable policy for Android Share Sheet extraction,
 * URL Handoff validation, outbound file staging & stale cache cleanup, and
 * disconnected pending-share queueing.
 */
object ShareIntentPolicy {
    const val MAX_HANDOFF_URL_BYTES: Int = 4096
    const val MAX_HANDOFF_TITLE_BYTES: Int = 256
    const val MAX_OUTBOUND_FILE_BYTES: Long = 2L * 1024L * 1024L * 1024L // 2 GiB
    const val STALE_CACHE_MAX_AGE_MS: Long = 24L * 60L * 60L * 1000L // 24 hours
    const val OUTBOUND_CACHE_SUBDIR: String = "outbound_share"
    const val DEFAULT_SHARE_FILENAME: String = "shared_file.bin"
    private const val MAX_DISK_FILENAME_CHARS: Int = 180
    private const val COPY_BUFFER_BYTES: Int = 64 * 1024

    val VALID_MEDIA_COMMANDS: Set<String> = setOf(
        "play",
        "pause",
        "play_pause",
        "stop",
        "next",
        "previous",
        "mute",
        "volume_up",
        "volume_down",
    )

    private val BANNED_URL_SCHEMES: Set<String> = setOf(
        "javascript",
        "vbscript",
        "data",
        "blob",
        "file",
        "content",
        "intent",
        "about",
        "ftp",
        "tftp",
        "cmd",
        "powershell",
        "ssh",
        "telnet",
        "ms-msdt",
        "ws",
        "wss",
    )

    private val CANDIDATE_PREFIX_CHARS: Set<Char> = setOf(
        ' ', '\t', '\r', '\n',
        '(', '[', '<', '"', '\'',
        '「', '【', '」', '】', '：', '-', '—',
    )

    private val TRAILING_CJK_DELIMITERS: Set<Char> = setOf(
        '」', '】', '，', '。', '、', '；', '！', '？',
    )

    private val ILLEGAL_FILENAME_CHARS: Set<Char> = setOf(
        '<', '>', ':', '"', '/', '\\', '|', '?', '*',
    )

    private val stageSequence = AtomicLong(1L)

    data class SharedHandoffCandidate(
        val url: String,
        val title: String,
    )

    sealed class UrlValidationResult {
        data class Valid(val url: String) : UrlValidationResult()
        data class Invalid(val reason: String) : UrlValidationResult()
    }

    data class StagedOutboundFile(
        val file: File,
        val displayName: String,
        val sizeBytes: Long,
    )

    sealed class PendingShareItem {
        data class UrlHandoff(
            val url: String,
            val title: String,
        ) : PendingShareItem()

        data class OutboundFile(
            val stagedPath: String,
            val displayName: String,
            val sizeBytes: Long,
        ) : PendingShareItem()
    }

    enum class ShareConnectionAction {
        DISPATCH_NOW,
        HOLD_PENDING,
    }

    fun decideShareDispatch(connectionState: Int): ShareConnectionAction =
        if (connectionState == 2) ShareConnectionAction.DISPATCH_NOW else ShareConnectionAction.HOLD_PENDING

    fun isSupportedShareStreamScheme(scheme: String?): Boolean =
        scheme?.trim()?.equals("content", ignoreCase = true) == true

    fun normalizeMediaCommand(command: String?): String? {
        val clean = command?.trim()?.lowercase(Locale.ROOT).orEmpty()
        return clean.takeIf { it in VALID_MEDIA_COMMANDS }
    }

    fun isValidMediaCommand(command: String?): Boolean = normalizeMediaCommand(command) != null

    fun sanitizeHandoffTitle(rawTitle: String?): String {
        if (rawTitle.isNullOrBlank()) return ""
        val sb = StringBuilder(rawTitle.length)
        for (ch in rawTitle.trim()) {
            if (ch.code >= 0x20 && ch.code != 0x7F) {
                sb.append(ch)
            }
        }
        val cleaned = sb.toString().trim()
        if (cleaned.isEmpty()) return ""
        return truncateUtf8(cleaned, MAX_HANDOFF_TITLE_BYTES)
    }

    fun validateHandoffUrl(rawUrl: String?): UrlValidationResult {
        val trimmed = rawUrl?.trim().orEmpty()
        if (trimmed.isEmpty()) {
            return UrlValidationResult.Invalid("网址不能为空")
        }
        if (trimmed.toByteArray(StandardCharsets.UTF_8).size > MAX_HANDOFF_URL_BYTES) {
            return UrlValidationResult.Invalid("网址长度超过 $MAX_HANDOFF_URL_BYTES 字节上限")
        }
        for (ch in trimmed) {
            if (ch.code <= 0x1F || ch.code == 0x7F || ch.isWhitespace() || ch == '\\' || Character.isISOControl(ch)) {
                return UrlValidationResult.Invalid("网址包含非法空白或控制字符")
            }
        }
        if (trimmed.contains("..")) {
            return UrlValidationResult.Invalid("网址包含不允许的路径片段")
        }

        val colonIdx = trimmed.indexOf(':')
        if (colonIdx <= 0) {
            return UrlValidationResult.Invalid("网址缺少 http:// 或 https:// 协议头")
        }
        val scheme = trimmed.substring(0, colonIdx).lowercase(Locale.ROOT)
        if (scheme in BANNED_URL_SCHEMES) {
            return UrlValidationResult.Invalid("不支持的危险链接协议: $scheme")
        }
        if (scheme != "http" && scheme != "https") {
            return UrlValidationResult.Invalid("仅支持 http:// 或 https:// 网址")
        }

        val lower = trimmed.lowercase(Locale.ROOT)
        val expectedPrefix = "$scheme://"
        if (!lower.startsWith(expectedPrefix)) {
            return UrlValidationResult.Invalid("无效的 http/https 网址格式")
        }

        val rest = trimmed.substring(expectedPrefix.length)
        if (rest.isEmpty()) {
            return UrlValidationResult.Invalid("网址缺少主机名")
        }
        val authEnd = rest.indexOfAny(charArrayOf('/', '?', '#')).let { idx ->
            if (idx < 0) rest.length else idx
        }
        val authority = rest.substring(0, authEnd)
        if (authority.isEmpty()) {
            return UrlValidationResult.Invalid("网址缺少主机名")
        }
        if (authority.contains('@')) {
            return UrlValidationResult.Invalid("网址不允许包含用户信息凭据")
        }

        val hostClean: String
        if (authority.startsWith('[')) {
            val closeBracket = authority.indexOf(']')
            if (closeBracket <= 1) {
                return UrlValidationResult.Invalid("网址中的 IPv6 主机格式无效")
            }
            hostClean = authority.substring(1, closeBracket).trim().lowercase(Locale.ROOT)
            val afterBracket = authority.substring(closeBracket + 1)
            if (afterBracket.isNotEmpty()) {
                if (!afterBracket.startsWith(':') || !isValidPort(afterBracket.substring(1))) {
                    return UrlValidationResult.Invalid("网址端口无效")
                }
            }
        } else {
            val colonInAuth = authority.indexOf(':')
            if (colonInAuth >= 0) {
                hostClean = authority.substring(0, colonInAuth).trim().lowercase(Locale.ROOT)
                val portStr = authority.substring(colonInAuth + 1)
                if (!isValidPort(portStr)) {
                    return UrlValidationResult.Invalid("网址端口无效")
                }
            } else {
                hostClean = authority.trim().lowercase(Locale.ROOT)
            }
        }

        if (hostClean.isEmpty()) {
            return UrlValidationResult.Invalid("网址主机名不能为空")
        }
        if (hostClean == "169.254.169.254") {
            return UrlValidationResult.Invalid("禁止访问受限元数据地址")
        }

        // Normalize scheme to lowercase while preserving host, path, query, and fragment verbatim.
        val normalized = expectedPrefix + rest
        return UrlValidationResult.Valid(normalized)
    }

    fun extractSharedHandoff(
        sharedText: String?,
        sharedSubject: String? = null,
    ): Result<SharedHandoffCandidate> {
        val raw = sharedText?.trim().orEmpty()
        if (raw.isEmpty()) {
            return Result.failure(IllegalArgumentException("分享内容为空，未找到有效网址"))
        }

        val leadingScheme = extractLeadingScheme(raw)
        if (leadingScheme != null && leadingScheme in BANNED_URL_SCHEMES) {
            return Result.failure(IllegalArgumentException("不支持的危险链接协议: $leadingScheme"))
        }

        val match = findFirstHttpUrlSpan(raw)
        if (match == null) {
            val err = when (val v = validateHandoffUrl(raw)) {
                is UrlValidationResult.Invalid -> v.reason
                is UrlValidationResult.Valid -> "未找到有效的 http/https 网址"
            }
            return Result.failure(IllegalArgumentException(err))
        }

        val (startIdx, endIdx, candidate) = match
        val validUrl = when (val v = validateHandoffUrl(candidate)) {
            is UrlValidationResult.Valid -> v.url
            is UrlValidationResult.Invalid -> return Result.failure(IllegalArgumentException(v.reason))
        }

        val subjectTitle = sanitizeHandoffTitle(sharedSubject)
        val title = if (subjectTitle.isNotEmpty()) {
            subjectTitle
        } else {
            val remainder = (raw.substring(0, startIdx) + " " + raw.substring(endIdx))
                .trim()
                .trim('-', '|', ':', '：', '·', '—', ' ')
            sanitizeHandoffTitle(remainder)
        }
        return Result.success(SharedHandoffCandidate(url = validUrl, title = title))
    }

    fun sanitizeFileName(
        rawName: String?,
        fallbackName: String = DEFAULT_SHARE_FILENAME,
    ): String {
        val safeFallback = cleanFilenameSegment(fallbackName).ifEmpty { DEFAULT_SHARE_FILENAME }
        if (rawName.isNullOrBlank()) return safeFallback
        val base = rawName.substringAfterLast('/').substringAfterLast('\\').trim()
        val cleaned = cleanFilenameSegment(base)
        if (cleaned.isEmpty() || cleaned == "." || cleaned == "..") {
            return safeFallback
        }
        return boundFilenameLength(cleaned, MAX_DISK_FILENAME_CHARS)
    }

    fun outboundCacheDir(cacheDir: File): File = File(cacheDir, OUTBOUND_CACHE_SUBDIR)

    fun stageStreamToCache(
        cacheDir: File,
        rawDisplayName: String?,
        reportedSizeBytes: Long?,
        inputProvider: () -> InputStream?,
        nowMs: Long = System.currentTimeMillis(),
        maxBytes: Long = MAX_OUTBOUND_FILE_BYTES,
    ): Result<StagedOutboundFile> {
        if (reportedSizeBytes != null && reportedSizeBytes > maxBytes) {
            return Result.failure(
                IllegalArgumentException("文件超过 ${InboxFilePolicy.formatFileSize(maxBytes)} 大小限制"),
            )
        }
        val outDir = outboundCacheDir(cacheDir)
        if (!outDir.exists() && !outDir.mkdirs()) {
            return Result.failure(IllegalStateException("无法创建缓存目录"))
        }

        val displayName = sanitizeFileName(rawDisplayName)
        val seq = stageSequence.getAndIncrement()
        val diskSuffix = boundFilenameLength(displayName, 120)
        val partFile = File(outDir, ".tmp_${nowMs}_${seq}_${diskSuffix}.part")
        val finalFile = File(outDir, "${nowMs}_${seq}_${diskSuffix}")

        var totalBytes = 0L
        try {
            val stream = inputProvider()
                ?: return Result.failure(IllegalStateException("无法读取所选文件"))
            stream.use { input ->
                FileOutputStream(partFile).use { out ->
                    val buf = ByteArray(COPY_BUFFER_BYTES)
                    while (true) {
                        val read = input.read(buf)
                        if (read <= 0) break
                        totalBytes += read.toLong()
                        if (totalBytes > maxBytes) {
                            throw IllegalArgumentException(
                                "文件超过 ${InboxFilePolicy.formatFileSize(maxBytes)} 大小限制",
                            )
                        }
                        out.write(buf, 0, read)
                    }
                    out.flush()
                }
            }
            if (totalBytes <= 0L) {
                partFile.delete()
                return Result.failure(IllegalArgumentException("不能发送空文件"))
            }
            if (!partFile.renameTo(finalFile)) {
                partFile.inputStream().use { src ->
                    FileOutputStream(finalFile).use { dst ->
                        src.copyTo(dst)
                    }
                }
                partFile.delete()
            }
            finalFile.setLastModified(nowMs)
            return Result.success(
                StagedOutboundFile(
                    file = finalFile,
                    displayName = displayName,
                    sizeBytes = totalBytes,
                ),
            )
        } catch (t: Throwable) {
            partFile.delete()
            finalFile.delete()
            return Result.failure(t)
        }
    }

    fun pruneStaleCacheFiles(
        cacheDir: File,
        nowMs: Long = System.currentTimeMillis(),
        maxAgeMs: Long = STALE_CACHE_MAX_AGE_MS,
        protectedPaths: Set<String> = emptySet(),
    ): Int {
        val outDir = outboundCacheDir(cacheDir)
        if (!outDir.exists() || !outDir.isDirectory) return 0
        val children = outDir.listFiles() ?: return 0

        val protectedCanonical = HashSet<String>(protectedPaths.size * 2)
        for (p in protectedPaths) {
            val trimmed = p.trim()
            if (trimmed.isEmpty()) continue
            val f = File(trimmed)
            protectedCanonical.add(f.absolutePath)
            runCatching { f.canonicalPath }.getOrNull()?.let { protectedCanonical.add(it) }
        }

        var deleted = 0
        for (file in children) {
            if (!file.isFile) continue
            val abs = file.absolutePath
            val canon = runCatching { file.canonicalPath }.getOrNull()
            if (abs in protectedCanonical || (canon != null && canon in protectedCanonical)) {
                continue
            }
            val modified = file.lastModified()
            if (modified <= 0L) continue
            val age = nowMs - modified
            if (age > maxAgeMs && file.delete()) {
                deleted += 1
            }
        }
        return deleted
    }

    fun appendPendingItems(
        existing: List<PendingShareItem>,
        incoming: List<PendingShareItem>,
    ): List<PendingShareItem> {
        if (incoming.isEmpty()) return existing
        val out = existing.toMutableList()
        for (item in incoming) {
            val duplicate = when (item) {
                is PendingShareItem.UrlHandoff -> out.any {
                    it is PendingShareItem.UrlHandoff && it.url == item.url
                }
                is PendingShareItem.OutboundFile -> out.any {
                    it is PendingShareItem.OutboundFile && it.stagedPath == item.stagedPath
                }
            }
            if (!duplicate) {
                out.add(item)
            }
        }
        return out
    }

    fun protectedCachePaths(items: List<PendingShareItem>): Set<String> {
        if (items.isEmpty()) return emptySet()
        val paths = LinkedHashSet<String>()
        for (item in items) {
            if (item is PendingShareItem.OutboundFile && item.stagedPath.isNotBlank()) {
                paths.add(item.stagedPath)
            }
        }
        return paths
    }

    fun shouldExtractFallbackSharedText(acceptedUriCount: Int): Boolean =
        acceptedUriCount <= 0

    fun isInsideOutboundCache(cacheDir: File, path: String?): Boolean {
        val clean = path?.trim().orEmpty()
        if (clean.isEmpty()) return false
        val outDir = outboundCacheDir(cacheDir)
        val outCanon = runCatching { outDir.canonicalFile }.getOrNull() ?: outDir.absoluteFile
        val target = File(clean)
        val targetCanon = runCatching { target.canonicalFile }.getOrNull() ?: target.absoluteFile
        return targetCanon.parentFile == outCanon
    }

    fun deleteOutboundFiles(cacheDir: File, paths: Iterable<String>): Int {
        var deleted = 0
        for (raw in paths) {
            val clean = raw.trim()
            if (clean.isEmpty()) continue
            if (!isInsideOutboundCache(cacheDir, clean)) continue
            val file = File(clean)
            if (file.isFile && runCatching { file.delete() }.getOrDefault(false)) {
                deleted += 1
            }
        }
        return deleted
    }

    fun isRetryableSendFileError(error: String?): Boolean {
        val msg = error?.trim().orEmpty()
        if (msg.isEmpty()) return false
        return msg.contains("no active control session", ignoreCase = true) ||
            msg.contains("session disconnected", ignoreCase = true)
    }

    fun summarizePendingShare(items: List<PendingShareItem>): String {
        if (items.isEmpty()) return ""
        if (items.size == 1) {
            return when (val single = items.first()) {
                is PendingShareItem.UrlHandoff -> {
                    val label = if (single.title.isNotBlank()) "${single.title} (${single.url})" else single.url
                    "网址: $label"
                }
                is PendingShareItem.OutboundFile ->
                    "文件: ${single.displayName} (${InboxFilePolicy.formatFileSize(single.sizeBytes)})"
            }
        }
        val fileCount = items.count { it is PendingShareItem.OutboundFile }
        val urlCount = items.count { it is PendingShareItem.UrlHandoff }
        val totalBytes = items.sumOf {
            (it as? PendingShareItem.OutboundFile)?.sizeBytes ?: 0L
        }
        return buildString {
            append("共 ${items.size} 项")
            if (fileCount > 0) {
                val firstName = items.filterIsInstance<PendingShareItem.OutboundFile>().first().displayName
                append(" · $fileCount 个文件 ($firstName 等, ${InboxFilePolicy.formatFileSize(totalBytes)})")
            }
            if (urlCount > 0) {
                append(" · $urlCount 个网址")
            }
        }
    }

    fun serializePendingItems(items: List<PendingShareItem>): List<String> =
        items.map { item ->
            when (item) {
                is PendingShareItem.UrlHandoff ->
                    "U\t${item.url.replace("\t", " ")}\t${item.title.replace("\t", " ")}"
                is PendingShareItem.OutboundFile ->
                    "F\t${item.stagedPath.replace("\t", " ")}\t${item.displayName.replace("\t", " ")}\t${item.sizeBytes}"
            }
        }

    fun deserializePendingItems(
        raw: List<String>,
        fileExists: (String) -> Boolean = { File(it).isFile },
    ): List<PendingShareItem> {
        val out = ArrayList<PendingShareItem>(raw.size)
        for (line in raw) {
            val parts = line.split('\t')
            when (parts.firstOrNull()) {
                "U" -> if (parts.size >= 2) {
                    val url = parts[1].trim()
                    val title = parts.getOrNull(2)?.trim().orEmpty()
                    if (validateHandoffUrl(url) is UrlValidationResult.Valid) {
                        out.add(PendingShareItem.UrlHandoff(url = url, title = title))
                    }
                }
                "F" -> if (parts.size >= 4) {
                    val path = parts[1].trim()
                    val name = sanitizeFileName(parts[2])
                    val size = parts[3].toLongOrNull() ?: 0L
                    if (path.isNotEmpty() && size > 0L && fileExists(path)) {
                        out.add(
                            PendingShareItem.OutboundFile(
                                stagedPath = path,
                                displayName = name,
                                sizeBytes = size,
                            ),
                        )
                    }
                }
            }
        }
        return out
    }

    private fun extractLeadingScheme(raw: String): String? {
        val colon = raw.indexOf(':')
        if (colon <= 0) return null
        val candidate = raw.substring(0, colon)
        if (!candidate.all { it.isLetterOrDigit() || it == '+' || it == '-' || it == '.' }) {
            return null
        }
        return candidate.lowercase(Locale.ROOT)
    }

    private data class UrlSpan(
        val start: Int,
        val end: Int,
        val url: String,
    )

    private fun findFirstHttpUrlSpan(raw: String): UrlSpan? {
        val lower = raw.lowercase(Locale.ROOT)
        var searchFrom = 0
        while (searchFrom < lower.length) {
            val httpIdx = lower.indexOf("http://", searchFrom)
            val httpsIdx = lower.indexOf("https://", searchFrom)
            val idx = when {
                httpIdx < 0 -> httpsIdx
                httpsIdx < 0 -> httpIdx
                else -> minOf(httpIdx, httpsIdx)
            }
            if (idx < 0) return null

            val boundaryOk = idx == 0 || raw[idx - 1] in CANDIDATE_PREFIX_CHARS
            if (!boundaryOk) {
                searchFrom = idx + 1
                continue
            }

            var end = idx
            while (end < raw.length) {
                val ch = raw[end]
                if (ch.isWhitespace() || ch.code <= 0x1F || ch.code == 0x7F ||
                    ch == '<' || ch == '>' || ch == '"' || ch == '\'' || ch == '`'
                ) {
                    break
                }
                end++
            }
            var candidate = raw.substring(idx, end)
            while (candidate.isNotEmpty() && candidate.last() in TRAILING_CJK_DELIMITERS) {
                candidate = candidate.dropLast(1)
                end--
            }
            while (candidate.endsWith(')') &&
                candidate.count { it == ')' } > candidate.count { it == '(' }
            ) {
                candidate = candidate.dropLast(1)
                end--
            }
            while (candidate.endsWith(']') &&
                candidate.count { it == ']' } > candidate.count { it == '[' }
            ) {
                candidate = candidate.dropLast(1)
                end--
            }
            if (candidate.isNotEmpty()) {
                return UrlSpan(idx, end, candidate)
            }
            searchFrom = idx + 1
        }
        return null
    }

    private fun isValidPort(portStr: String): Boolean {
        if (portStr.isEmpty() || !portStr.all { it.isDigit() }) return false
        val port = portStr.toIntOrNull() ?: return false
        return port in 1..65535
    }

    private fun cleanFilenameSegment(raw: String): String {
        val sb = StringBuilder(raw.length)
        for (ch in raw.trim()) {
            if (ch == '\u0000' || ch.code < 0x20 || ch.code == 0x7F) continue
            sb.append(if (ch in ILLEGAL_FILENAME_CHARS) '_' else ch)
        }
        val cleaned = sb.toString().trim()
        if (cleaned.trim('.').trim().isEmpty()) return ""
        return cleaned
    }

    private fun boundFilenameLength(name: String, maxChars: Int): String {
        if (name.length <= maxChars) return name
        val dot = name.lastIndexOf('.')
        if (dot in 1 until name.length - 1) {
            val ext = name.substring(dot)
            if (ext.length < maxChars - 8) {
                val stemMax = maxChars - ext.length
                return name.substring(0, stemMax) + ext
            }
        }
        return name.substring(0, maxChars)
    }

    private fun truncateUtf8(text: String, maxBytes: Int): String {
        val bytes = text.toByteArray(StandardCharsets.UTF_8)
        if (bytes.size <= maxBytes) return text
        var charEnd = text.length
        while (charEnd > 0) {
            val candidate = text.substring(0, charEnd)
            if (candidate.toByteArray(StandardCharsets.UTF_8).size <= maxBytes) {
                return candidate
            }
            charEnd--
        }
        return ""
    }
}

/**
 * Thread-safe tracker mapping active outbound `transferId -> stagedPath` so
 * in-flight uploads are protected from stale-cache pruning and deleted on
 * completion, failure, cancellation, eviction, or session stop.
 */
class OutboundStagedCacheTracker(
    private val missingTransferGraceMs: Long = DEFAULT_MISSING_TRANSFER_GRACE_MS,
) {
    private data class TrackedEntry(
        val stagedPath: String,
        val trackedAtMs: Long,
        @Volatile var seenInSnapshot: Boolean = false,
    )

    private val entries = ConcurrentHashMap<String, TrackedEntry>()

    fun track(
        transferId: String,
        stagedPath: String,
        nowMs: Long = System.currentTimeMillis(),
    ) {
        val cleanId = transferId.trim()
        val cleanPath = stagedPath.trim()
        if (cleanId.isNotEmpty() && cleanPath.isNotEmpty()) {
            entries[cleanId] = TrackedEntry(
                stagedPath = cleanPath,
                trackedAtMs = nowMs,
            )
        }
    }

    fun activePathsSnapshot(): Set<String> {
        if (entries.isEmpty()) return emptySet()
        val out = LinkedHashSet<String>()
        for (entry in entries.values) {
            out.add(entry.stagedPath)
        }
        return out
    }

    fun activeMappingSnapshot(): Map<String, String> {
        if (entries.isEmpty()) return emptyMap()
        val out = LinkedHashMap<String, String>(entries.size)
        for ((tid, entry) in entries) {
            out[tid] = entry.stagedPath
        }
        return out
    }

    fun releaseTransfer(transferId: String): String? {
        val cleanId = transferId.trim()
        if (cleanId.isEmpty()) return null
        val removed = entries.remove(cleanId) ?: return null
        val path = removed.stagedPath
        val stillActive = entries.values.any { it.stagedPath == path }
        return if (stillActive) null else path
    }

    fun reconcileTransfers(
        transfers: List<FileTransferStatus>,
        sessionActive: Boolean = true,
        nowMs: Long = System.currentTimeMillis(),
    ): List<String> {
        if (entries.isEmpty()) return emptyList()
        val byId = HashMap<String, FileTransferStatus>(transfers.size)
        for (t in transfers) {
            if (t.transferId.isNotBlank()) {
                byId[t.transferId] = t
            }
        }
        val toRemove = ArrayList<String>()
        for ((tid, entry) in entries) {
            val status = byId[tid]
            val shouldRemove = when {
                !sessionActive -> true
                status != null -> {
                    if (isTerminalTransferState(status.state)) {
                        true
                    } else {
                        entry.seenInSnapshot = true
                        false
                    }
                }
                else -> entry.seenInSnapshot || (nowMs - entry.trackedAtMs) >= missingTransferGraceMs
            }
            if (shouldRemove) {
                toRemove.add(tid)
            }
        }
        if (toRemove.isEmpty()) return emptyList()
        val candidatePaths = LinkedHashSet<String>()
        for (tid in toRemove) {
            entries.remove(tid)?.let { candidatePaths.add(it.stagedPath) }
        }
        if (candidatePaths.isEmpty()) return emptyList()
        val stillActive = activePathsSnapshot()
        return candidatePaths.filter { it !in stillActive }
    }

    fun clearAll(): List<String> {
        if (entries.isEmpty()) return emptyList()
        val paths = activePathsSnapshot().toList()
        entries.clear()
        return paths
    }

    companion object {
        const val DEFAULT_MISSING_TRANSFER_GRACE_MS = 10_000L
        private val TERMINAL_STATES = setOf("completed", "failed", "cancelled")

        fun isTerminalTransferState(state: String?): Boolean =
            state?.trim()?.lowercase(Locale.ROOT) in TERMINAL_STATES
    }
}
