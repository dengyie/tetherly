package app.tetherly

import java.io.File
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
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

    @Test
    fun parseFileTransfersJsonHandlesAllStatesErrorsAndMalformedPayloads() {
        val payload = """
            [
              {
                "transfer_id": "tr-1",
                "file_name": "video.mp4",
                "bytes_received": 512,
                "total_bytes": 1024,
                "state": "receiving",
                "error": null
              },
              {
                "transfer_id": "tr-2",
                "file_name": "app.apk",
                "bytes_received": 2048,
                "total_bytes": 2048,
                "state": "completed"
              },
              {
                "transfer_id": "tr-3",
                "file_name": "archive.zip",
                "bytes_received": 256,
                "total_bytes": 4096,
                "state": "cancelled",
                "error": ""
              },
              {
                "transfer_id": "tr-4",
                "file_name": "broken.bin",
                "bytes_received": -10,
                "total_bytes": 1000,
                "state": "failed",
                "error": "sha256 mismatch"
              },
              {
                "transfer_id": "",
                "file_name": "ignored.txt",
                "state": "receiving"
              },
              "not-an-object"
            ]
        """.trimIndent()

        val parsed = InboxFilePolicy.parseFileTransfersJson(payload)
        assertEquals(4, parsed.size)

        assertEquals(
            FileTransferStatus("tr-1", "video.mp4", 512L, 1024L, "receiving", null),
            parsed[0],
        )
        assertEquals(
            FileTransferStatus("tr-2", "app.apk", 2048L, 2048L, "completed", null),
            parsed[1],
        )
        assertEquals(
            FileTransferStatus("tr-3", "archive.zip", 256L, 4096L, "cancelled", null),
            parsed[2],
        )
        assertEquals(
            FileTransferStatus("tr-4", "broken.bin", 0L, 1000L, "failed", "sha256 mismatch"),
            parsed[3],
        )

        assertTrue(InboxFilePolicy.parseFileTransfersJson("[]").isEmpty())
        assertTrue(InboxFilePolicy.parseFileTransfersJson("").isEmpty())
        assertTrue(InboxFilePolicy.parseFileTransfersJson("   ").isEmpty())
        assertTrue(InboxFilePolicy.parseFileTransfersJson("{not-valid-json").isEmpty())
        assertTrue(InboxFilePolicy.parseFileTransfersJson("{\"transfer_id\":\"tr-1\"}").isEmpty())
    }

    @Test
    fun transferProgressAndVisibilityFilterBehaveCleanly() {
        val receiving = FileTransferStatus("tr-rx", "movie.mkv", 512L, 1024L, "receiving", null)
        val completed = FileTransferStatus("tr-done", "done.txt", 100L, 100L, "completed", null)
        val failed = FileTransferStatus("tr-err", "fail.zip", 2048L, 4096L, "failed", "timeout")
        val cancelled = FileTransferStatus("tr-can", "stop.iso", 0L, 0L, "cancelled", null)
        val overflowed = FileTransferStatus("tr-over", "big.bin", 2000L, 1000L, "receiving", null)

        assertEquals(0.5f, InboxFilePolicy.transferProgressFraction(receiving)!!, 0.001f)
        assertEquals(50, InboxFilePolicy.transferProgressPercent(receiving))
        assertEquals("512 B / 1.0 KB (50%)", InboxFilePolicy.formatTransferProgress(receiving))

        assertNull(InboxFilePolicy.transferProgressFraction(cancelled))
        assertNull(InboxFilePolicy.transferProgressPercent(cancelled))
        assertEquals("0 B", InboxFilePolicy.formatTransferProgress(cancelled))

        assertEquals(1.0f, InboxFilePolicy.transferProgressFraction(overflowed)!!, 0.001f)
        assertEquals(100, InboxFilePolicy.transferProgressPercent(overflowed))
        assertEquals("1000 B / 1000 B (100%)", InboxFilePolicy.formatTransferProgress(overflowed))

        // Completed items are excluded; receiving items are ordered first.
        val visible = InboxFilePolicy.filterVisibleTransfers(
            listOf(completed, failed, cancelled, receiving),
        )
        assertEquals(listOf(receiving, failed, cancelled), visible)

        // Dismissing failed hides it, while dismissing a receiving ID never hides active receiving.
        val dismissed = setOf(
            InboxFilePolicy.transferDismissKey(failed),
            InboxFilePolicy.transferDismissKey(receiving),
        )
        val afterDismiss = InboxFilePolicy.filterVisibleTransfers(
            listOf(completed, failed, cancelled, receiving),
            dismissedKeys = dismissed,
        )
        assertEquals(listOf(receiving, cancelled), afterDismiss)
    }

    @Test
    fun nativeBridgeWave2MethodsAreSafeWhenLibraryNotLoaded() {
        assertFalse(NativeBridge.isLoaded)
        assertEquals(-1, NativeBridge.rttMs())
        assertTrue(NativeBridge.fileTransfers().isEmpty())
        assertFalse(NativeBridge.cancelFileTransfer("tr-1"))
        assertFalse(NativeBridge.cancelFileTransfer("   "))
        NativeBridge.onNetworkChanged()
    }
}
