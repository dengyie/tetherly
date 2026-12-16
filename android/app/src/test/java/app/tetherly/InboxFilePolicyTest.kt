package app.tetherly

import java.io.File
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class InboxFilePolicyTest {
    @Test
    fun listInboxFilesExcludesTempAndHiddenFilesAndSortsNewestFirst() {
        val dir = Files.createTempDirectory("tetherly-inbox-test").toFile()
        try {
            File(dir, ".in-flight.part").writeBytes(byteArrayOf(1, 2))
            File(dir, "download.bin.part").writeBytes(byteArrayOf(3, 4))
            File(dir, ".hidden").writeBytes(byteArrayOf(5))
            File(dir, "subdir").mkdirs()

            val older = File(dir, "notes.txt").apply {
                writeText("hello")
                setLastModified(1_000_000L)
            }
            val newer = File(dir, "app-release.apk").apply {
                writeBytes(ByteArray(2048))
                setLastModified(2_000_000L)
            }

            val entries = InboxFilePolicy.listInboxFiles(dir)
            assertEquals(listOf(newer.name, older.name), entries.map { it.name })
            assertTrue(entries[0].isApk)
            assertEquals("application/vnd.android.package-archive", entries[0].mimeType)
            assertFalse(entries[1].isApk)
            assertEquals("text/plain", entries[1].mimeType)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun detectMimeFormatSizeAndUniqueDownloadNames() {
        assertEquals("application/pdf", InboxFilePolicy.detectMimeType("report.PDF"))
        assertEquals("image/png", InboxFilePolicy.detectMimeType("screenshot.png"))
        assertEquals("video/mp4", InboxFilePolicy.detectMimeType("clip.mp4"))
        assertEquals(
            "application/x-custom",
            InboxFilePolicy.detectMimeType("data.xyz") { ext -> if (ext == "xyz") "application/x-custom" else null },
        )
        assertEquals("application/octet-stream", InboxFilePolicy.detectMimeType("noext"))

        assertEquals("512 B", InboxFilePolicy.formatFileSize(512))
        assertEquals("2.0 KB", InboxFilePolicy.formatFileSize(2048))
        assertEquals("1.5 MB", InboxFilePolicy.formatFileSize(1_572_864))

        assertEquals(
            "photo (2).jpg",
            InboxFilePolicy.resolveUniqueDownloadName(
                setOf("photo.jpg", "PHOTO (1).JPG"),
                "photo.jpg",
            ),
        )
    }
}
