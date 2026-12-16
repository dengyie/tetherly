package app.tetherly

import java.io.File
import java.util.Locale

data class InboxFileEntry(
    val file: File,
    val name: String,
    val sizeBytes: Long,
    val lastModifiedMs: Long,
    val isApk: Boolean,
    val mimeType: String,
)

/**
 * Pure-Kotlin received-files inbox policy (JVM unit-testable).
 * Lists completed files in `filesDir/tetherly/inbox/`, excludes hidden/in-flight `.part`
 * files, detects MIME types for `FileProvider` `ACTION_VIEW` / `ACTION_SEND`, and generates
 * collision-free filenames when exporting to `Downloads`.
 */
object InboxFilePolicy {
    private val MIME_BY_EXT = mapOf(
        "apk" to "application/vnd.android.package-archive",
        "pdf" to "application/pdf",
        "txt" to "text/plain",
        "log" to "text/plain",
        "md" to "text/markdown",
        "csv" to "text/csv",
        "json" to "application/json",
        "xml" to "application/xml",
        "html" to "text/html",
        "htm" to "text/html",
        "jpg" to "image/jpeg",
        "jpeg" to "image/jpeg",
        "png" to "image/png",
        "gif" to "image/gif",
        "webp" to "image/webp",
        "bmp" to "image/bmp",
        "svg" to "image/svg+xml",
        "mp4" to "video/mp4",
        "m4v" to "video/mp4",
        "mkv" to "video/x-matroska",
        "webm" to "video/webm",
        "mov" to "video/quicktime",
        "mp3" to "audio/mpeg",
        "m4a" to "audio/mp4",
        "aac" to "audio/aac",
        "wav" to "audio/wav",
        "ogg" to "audio/ogg",
        "flac" to "audio/flac",
        "zip" to "application/zip",
        "7z" to "application/x-7z-compressed",
        "rar" to "application/vnd.rar",
        "tar" to "application/x-tar",
        "gz" to "application/gzip",
        "doc" to "application/msword",
        "docx" to "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" to "application/vnd.ms-excel",
        "xlsx" to "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" to "application/vnd.ms-powerpoint",
        "pptx" to "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    )

    fun inboxDir(filesDir: File): File = File(filesDir, "tetherly/inbox")

    fun listInboxFiles(inboxDir: File): List<InboxFileEntry> {
        if (!inboxDir.exists() || !inboxDir.isDirectory) return emptyList()
        val files = inboxDir.listFiles() ?: return emptyList()
        return files.asSequence()
            .filter { isCompletedInboxFile(it) }
            .map { file ->
                val name = file.name
                InboxFileEntry(
                    file = file,
                    name = name,
                    sizeBytes = file.length().coerceAtLeast(0L),
                    lastModifiedMs = file.lastModified(),
                    isApk = name.endsWith(".apk", ignoreCase = true),
                    mimeType = detectMimeType(name),
                )
            }
            .sortedWith(
                compareByDescending<InboxFileEntry> { it.lastModifiedMs }
                    .thenBy { it.name.lowercase(Locale.ROOT) },
            )
            .toList()
    }

    fun isCompletedInboxFile(file: File): Boolean {
        if (!file.isFile) return false
        val name = file.name
        if (name.isBlank() || name.startsWith(".")) return false
        if (name.endsWith(".part", ignoreCase = true)) return false
        return true
    }

    fun detectMimeType(
        fileName: String,
        platformLookup: (String) -> String? = { null },
    ): String {
        val clean = fileName.trim()
        val dotIdx = clean.lastIndexOf('.')
        if (dotIdx <= 0 || dotIdx >= clean.length - 1) {
            return "application/octet-stream"
        }
        val ext = clean.substring(dotIdx + 1).lowercase(Locale.ROOT)
        MIME_BY_EXT[ext]?.let { return it }
        val resolved = platformLookup(ext)?.trim()?.takeIf { it.isNotEmpty() }
        return resolved ?: "application/octet-stream"
    }

    fun formatFileSize(bytes: Long): String {
        val safe = bytes.coerceAtLeast(0L)
        return when {
            safe < 1024L -> "$safe B"
            safe < 1024L * 1024L -> String.format(Locale.US, "%.1f KB", safe / 1024.0)
            safe < 1024L * 1024L * 1024L -> String.format(Locale.US, "%.1f MB", safe / (1024.0 * 1024.0))
            else -> String.format(Locale.US, "%.2f GB", safe / (1024.0 * 1024.0 * 1024.0))
        }
    }

    fun resolveUniqueDownloadName(existingNames: Set<String>, desiredName: String): String {
        val clean = desiredName.trim().ifEmpty { "tetherly_file.bin" }
        val lowerExisting = existingNames.map { it.lowercase(Locale.ROOT) }.toSet()
        if (clean.lowercase(Locale.ROOT) !in lowerExisting) return clean
        val dotIdx = clean.lastIndexOf('.')
        val (stem, ext) = if (dotIdx > 0 && dotIdx < clean.length - 1) {
            clean.substring(0, dotIdx) to clean.substring(dotIdx)
        } else {
            clean to ""
        }
        for (i in 1..9_999) {
            val candidate = "$stem ($i)$ext"
            if (candidate.lowercase(Locale.ROOT) !in lowerExisting) return candidate
        }
        return "${stem}_${System.currentTimeMillis()}$ext"
    }
}
