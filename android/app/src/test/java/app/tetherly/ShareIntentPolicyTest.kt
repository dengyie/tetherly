package app.tetherly

import java.io.ByteArrayInputStream
import java.io.File
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ShareIntentPolicyTest {
    @Test
    fun extractSharedHandoffValidatesHttpAndHttpsUrlsWithOptionalTitles() {
        val direct = ShareIntentPolicy.extractSharedHandoff("https://example.com/path?a=1#frag")
            .getOrThrow()
        assertEquals("https://example.com/path?a=1#frag", direct.url)
        assertEquals("", direct.title)

        val upperScheme = ShareIntentPolicy.extractSharedHandoff("HTTPS://Example.COM:8443/Demo")
            .getOrThrow()
        assertEquals("https://Example.COM:8443/Demo", upperScheme.url)

        val ipv6 = ShareIntentPolicy.extractSharedHandoff("http://[::1]:8080/status")
            .getOrThrow()
        assertEquals("http://[::1]:8080/status", ipv6.url)

        val titled = ShareIntentPolicy.extractSharedHandoff(
            sharedText = "「Tetherly 发布说明」\nhttps://github.com/dengyie/tetherly/releases?tag=v0.6.16",
            sharedSubject = null,
        ).getOrThrow()
        assertEquals("https://github.com/dengyie/tetherly/releases?tag=v0.6.16", titled.url)
        assertEquals("「Tetherly 发布说明」", titled.title)

        val withSubject = ShareIntentPolicy.extractSharedHandoff(
            sharedText = "Read more - https://en.wikipedia.org/wiki/Kotlin_(programming_language)",
            sharedSubject = "Kotlin Wiki\u0007",
        ).getOrThrow()
        assertEquals("https://en.wikipedia.org/wiki/Kotlin_(programming_language)", withSubject.url)
        assertEquals("Kotlin Wiki", withSubject.title)

        val wrapped = ShareIntentPolicy.extractSharedHandoff("(https://example.com/docs)")
            .getOrThrow()
        assertEquals("https://example.com/docs", wrapped.url)
    }

    @Test
    fun extractAndValidateRejectDangerousBlankAndOversizedUrls() {
        val dangerous = listOf(
            "",
            "   ",
            "just some plain notes without links",
            "javascript:alert(1)",
            "javascript:https://evil.com",
            "file:///etc/passwd",
            "file:///data/data/app.tetherly/files/tetherly/identity.bin",
            "content://media/external/images/42",
            "data:text/html,<script>alert(1)</script>",
            "data:text/plain,https://evil.com",
            "vbscript:msgbox(1)",
            "ftp://example.com/archive.zip",
            "https:///missing-host",
            "https://user:secret@example.com/admin",
            "http://169.254.169.254/latest/meta-data",
            "https://example.com/../../etc/passwd",
            "https://example.com/bad\\path",
            "https://example.com:99999/badport",
            "https://example.com/" + "a".repeat(ShareIntentPolicy.MAX_HANDOFF_URL_BYTES + 10),
        )
        for (raw in dangerous) {
            val res = ShareIntentPolicy.extractSharedHandoff(raw)
            assertTrue("expected rejection for '$raw'", res.isFailure)
            assertTrue(
                "validateHandoffUrl should also reject '$raw'",
                ShareIntentPolicy.validateHandoffUrl(raw) is ShareIntentPolicy.UrlValidationResult.Invalid,
            )
        }
    }

    @Test
    fun sanitizeFileNameStripsTraversalAndIllegalChars() {
        assertEquals("passwd", ShareIntentPolicy.sanitizeFileName("../../etc/passwd"))
        assertEquals("report.pdf", ShareIntentPolicy.sanitizeFileName("C:\\Users\\demo\\report.pdf"))
        assertEquals("photo.png", ShareIntentPolicy.sanitizeFileName("/storage/emulated/0/DCIM/photo.png"))
        assertEquals("a_b_c_d_e_f_g.txt", ShareIntentPolicy.sanitizeFileName("a<b>c:d\"e|f?g.txt"))
        assertEquals("clean.bin", ShareIntentPolicy.sanitizeFileName("clean\u0000\u0007.bin"))

        assertEquals(ShareIntentPolicy.DEFAULT_SHARE_FILENAME, ShareIntentPolicy.sanitizeFileName(null))
        assertEquals(ShareIntentPolicy.DEFAULT_SHARE_FILENAME, ShareIntentPolicy.sanitizeFileName("   "))
        assertEquals(ShareIntentPolicy.DEFAULT_SHARE_FILENAME, ShareIntentPolicy.sanitizeFileName("."))
        assertEquals(ShareIntentPolicy.DEFAULT_SHARE_FILENAME, ShareIntentPolicy.sanitizeFileName(".."))
        assertEquals(ShareIntentPolicy.DEFAULT_SHARE_FILENAME, ShareIntentPolicy.sanitizeFileName("..."))
        assertEquals(ShareIntentPolicy.DEFAULT_SHARE_FILENAME, ShareIntentPolicy.sanitizeFileName("subdir/.."))

        val veryLong = "x".repeat(250) + ".tar.gz"
        val bounded = ShareIntentPolicy.sanitizeFileName(veryLong)
        assertTrue(bounded.length <= 180)
        assertTrue(bounded.endsWith(".gz"))
    }

    @Test
    fun streamSchemeAndStagingEnforceSizeLimitsAndCleanFailures() {
        assertTrue(ShareIntentPolicy.isSupportedShareStreamScheme("content"))
        assertTrue(ShareIntentPolicy.isSupportedShareStreamScheme("CONTENT"))
        assertFalse(ShareIntentPolicy.isSupportedShareStreamScheme("file"))
        assertFalse(ShareIntentPolicy.isSupportedShareStreamScheme("http"))
        assertFalse(ShareIntentPolicy.isSupportedShareStreamScheme(null))
        assertEquals(2L * 1024L * 1024L * 1024L, ShareIntentPolicy.MAX_OUTBOUND_FILE_BYTES)

        val cacheDir = Files.createTempDirectory("tetherly-share-stage-test").toFile()
        try {
            val payload = "hello-tetherly-outbound".toByteArray()
            val ok = ShareIntentPolicy.stageStreamToCache(
                cacheDir = cacheDir,
                rawDisplayName = "../../docs/demo:file?.txt",
                reportedSizeBytes = payload.size.toLong(),
                inputProvider = { ByteArrayInputStream(payload) },
                nowMs = 1_000_000L,
            ).getOrThrow()

            assertTrue(ok.file.isFile)
            assertEquals("demo_file_.txt", ok.displayName)
            assertEquals(payload.size.toLong(), ok.sizeBytes)
            assertEquals(payload.toList(), ok.file.readBytes().toList())

            // Empty file rejected and leaves no stray files.
            val emptyRes = ShareIntentPolicy.stageStreamToCache(
                cacheDir = cacheDir,
                rawDisplayName = "empty.txt",
                reportedSizeBytes = 0L,
                inputProvider = { ByteArrayInputStream(ByteArray(0)) },
                nowMs = 1_000_100L,
            )
            assertTrue(emptyRes.isFailure)

            // Pre-reported size over limit fails without reading stream.
            var streamOpened = false
            val preOversized = ShareIntentPolicy.stageStreamToCache(
                cacheDir = cacheDir,
                rawDisplayName = "huge.iso",
                reportedSizeBytes = ShareIntentPolicy.MAX_OUTBOUND_FILE_BYTES + 1L,
                inputProvider = {
                    streamOpened = true
                    ByteArrayInputStream(byteArrayOf(1, 2, 3))
                },
                nowMs = 1_000_200L,
            )
            assertTrue(preOversized.isFailure)
            assertFalse(streamOpened)

            // Unknown reported size exceeding runtime cap aborts and cleans up temp file.
            val streamOversized = ShareIntentPolicy.stageStreamToCache(
                cacheDir = cacheDir,
                rawDisplayName = "unknown_huge.bin",
                reportedSizeBytes = null,
                inputProvider = { ByteArrayInputStream(ByteArray(2048)) },
                nowMs = 1_000_300L,
                maxBytes = 1024L,
            )
            assertTrue(streamOversized.isFailure)

            // Only the one valid staged file should exist in cacheDir/outbound_share.
            val remaining = ShareIntentPolicy.outboundCacheDir(cacheDir).listFiles()?.toList().orEmpty()
            assertEquals(listOf(ok.file), remaining)
        } finally {
            cacheDir.deleteRecursively()
        }
    }

    @Test
    fun pruneStaleCacheFilesDeletesOnlyUnprotectedFilesOlderThan24Hours() {
        val cacheDir = Files.createTempDirectory("tetherly-share-prune-test").toFile()
        try {
            val outDir = ShareIntentPolicy.outboundCacheDir(cacheDir).apply { mkdirs() }
            val nowMs = 10_000_000_000L
            val staleUnprotected = File(outDir, "stale_unprotected.bin").apply {
                writeBytes(byteArrayOf(1))
                setLastModified(nowMs - ShareIntentPolicy.STALE_CACHE_MAX_AGE_MS - 1_000L)
            }
            val staleProtected = File(outDir, "stale_protected.bin").apply {
                writeBytes(byteArrayOf(2))
                setLastModified(nowMs - ShareIntentPolicy.STALE_CACHE_MAX_AGE_MS - 60_000L)
            }
            val boundaryFile = File(outDir, "exact_24h.bin").apply {
                writeBytes(byteArrayOf(3))
                setLastModified(nowMs - ShareIntentPolicy.STALE_CACHE_MAX_AGE_MS)
            }
            val freshFile = File(outDir, "fresh.bin").apply {
                writeBytes(byteArrayOf(4))
                setLastModified(nowMs - 5_000L)
            }

            val deletedCount = ShareIntentPolicy.pruneStaleCacheFiles(
                cacheDir = cacheDir,
                nowMs = nowMs,
                protectedPaths = setOf(staleProtected.absolutePath),
            )
            assertEquals(1, deletedCount)
            assertFalse(staleUnprotected.exists())
            assertTrue(staleProtected.exists())
            assertTrue(boundaryFile.exists())
            assertTrue(freshFile.exists())
        } finally {
            cacheDir.deleteRecursively()
        }
    }

    @Test
    fun disconnectedStateHoldsPendingSharesSafelyAndRoundTrips() {
        assertEquals(ShareIntentPolicy.ShareConnectionAction.HOLD_PENDING, ShareIntentPolicy.decideShareDispatch(-1))
        assertEquals(ShareIntentPolicy.ShareConnectionAction.HOLD_PENDING, ShareIntentPolicy.decideShareDispatch(0))
        assertEquals(ShareIntentPolicy.ShareConnectionAction.HOLD_PENDING, ShareIntentPolicy.decideShareDispatch(1))
        assertEquals(ShareIntentPolicy.ShareConnectionAction.HOLD_PENDING, ShareIntentPolicy.decideShareDispatch(3))
        assertEquals(ShareIntentPolicy.ShareConnectionAction.DISPATCH_NOW, ShareIntentPolicy.decideShareDispatch(2))

        val cacheDir = Files.createTempDirectory("tetherly-pending-share-test").toFile()
        try {
            val staged = File(cacheDir, "photo.jpg").apply { writeBytes(ByteArray(128)) }
            val urlItem = ShareIntentPolicy.PendingShareItem.UrlHandoff(
                url = "https://example.com/news",
                title = "News",
            )
            val fileItem = ShareIntentPolicy.PendingShareItem.OutboundFile(
                stagedPath = staged.absolutePath,
                displayName = "photo.jpg",
                sizeBytes = 128L,
            )

            val held = ShareIntentPolicy.appendPendingItems(
                emptyList(),
                listOf(urlItem, fileItem, urlItem),
            )
            assertEquals(2, held.size)
            assertEquals(setOf(staged.absolutePath), ShareIntentPolicy.protectedCachePaths(held))
            assertTrue(ShareIntentPolicy.summarizePendingShare(held).contains("photo.jpg"))

            val serialized = ShareIntentPolicy.serializePendingItems(held)
            val restored = ShareIntentPolicy.deserializePendingItems(serialized)
            assertEquals(held, restored)

            // If a staged file disappears before restore, only valid items remain.
            assertTrue(staged.delete())
            val afterMissing = ShareIntentPolicy.deserializePendingItems(serialized)
            assertEquals(listOf(urlItem), afterMissing)
        } finally {
            cacheDir.deleteRecursively()
        }
    }

    @Test
    fun mediaCommandAllowlistAcceptsCanonicalCommandsAndRejectsUnknown() {
        val expected = listOf(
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
        for (cmd in expected) {
            assertTrue(ShareIntentPolicy.isValidMediaCommand(cmd))
            assertEquals(cmd, ShareIntentPolicy.normalizeMediaCommand("  ${cmd.uppercase()} "))
        }
        assertFalse(ShareIntentPolicy.isValidMediaCommand(""))
        assertFalse(ShareIntentPolicy.isValidMediaCommand("rewind"))
        assertNull(ShareIntentPolicy.normalizeMediaCommand("rm -rf"))
    }

    @Test
    fun outboundStagedCacheTrackerProtectsActiveUploadsAndCleansTerminalTransfers() {
        val cacheDir = Files.createTempDirectory("tetherly-outbound-tracker").toFile()
        try {
            val outDir = ShareIntentPolicy.outboundCacheDir(cacheDir).apply { mkdirs() }
            val nowMs = 10_000_000_000L
            val activeFile = File(outDir, "active_old.bin").apply {
                writeBytes(byteArrayOf(1, 2, 3))
                setLastModified(nowMs - ShareIntentPolicy.STALE_CACHE_MAX_AGE_MS - 120_000L)
            }
            val doneFile = File(outDir, "done.bin").apply { writeBytes(byteArrayOf(4)) }
            val failedFile = File(outDir, "failed.bin").apply { writeBytes(byteArrayOf(5)) }
            val cancelledFile = File(outDir, "cancelled.bin").apply { writeBytes(byteArrayOf(6)) }
            val outsideFile = File(cacheDir, "outside.bin").apply { writeBytes(byteArrayOf(7)) }

            val tracker = OutboundStagedCacheTracker(missingTransferGraceMs = 10_000L)
            tracker.track("tr-active", activeFile.absolutePath, nowMs = 1_000L)
            tracker.track("tr-done", doneFile.absolutePath, nowMs = 1_000L)
            tracker.track("tr-failed", failedFile.absolutePath, nowMs = 1_000L)
            tracker.track("tr-cancel", cancelledFile.absolutePath, nowMs = 1_000L)

            // Active >24h staged file MUST survive pruneStaleCacheFiles when protected.
            val pruned = ShareIntentPolicy.pruneStaleCacheFiles(
                cacheDir = cacheDir,
                nowMs = nowMs,
                protectedPaths = tracker.activePathsSnapshot(),
            )
            assertEquals(0, pruned)
            assertTrue(activeFile.exists())

            // Reconcile terminal states and keep active upload untouched.
            val toDelete = tracker.reconcileTransfers(
                transfers = listOf(
                    FileTransferStatus("tr-active", "active_old.bin", 0L, 3L, "sending", direction = "outbound"),
                    FileTransferStatus("tr-done", "done.bin", 0L, 1L, "completed", direction = "outbound"),
                    FileTransferStatus("tr-failed", "failed.bin", 0L, 1L, "failed", "rejected", direction = "outbound"),
                    FileTransferStatus("tr-cancel", "cancelled.bin", 0L, 1L, "cancelled", direction = "outbound"),
                ),
                sessionActive = true,
                nowMs = 2_000L,
            )
            assertEquals(
                setOf(doneFile.absolutePath, failedFile.absolutePath, cancelledFile.absolutePath),
                toDelete.toSet(),
            )
            assertEquals(setOf(activeFile.absolutePath), tracker.activePathsSnapshot())

            // Guardrail: deleteOutboundFiles deletes only files inside cacheDir/outbound_share.
            val deleted = ShareIntentPolicy.deleteOutboundFiles(
                cacheDir,
                toDelete + outsideFile.absolutePath,
            )
            assertEquals(3, deleted)
            assertFalse(doneFile.exists())
            assertFalse(failedFile.exists())
            assertFalse(cancelledFile.exists())
            assertTrue("files outside outbound_share must never be deleted", outsideFile.exists())

            // Poll-vs-sendFile race: newly tracked transfer missing within grace window is kept.
            val raceFile = File(outDir, "race.bin").apply { writeBytes(byteArrayOf(9)) }
            tracker.track("tr-race", raceFile.absolutePath, nowMs = 5_000L)
            assertTrue(
                tracker.reconcileTransfers(
                    transfers = listOf(
                        FileTransferStatus("tr-active", "active_old.bin", 0L, 3L, "sending", direction = "outbound"),
                    ),
                    sessionActive = true,
                    nowMs = 5_500L,
                ).isEmpty(),
            )
            assertTrue("tr-active missing after previously seen IS cleaned up", tracker.reconcileTransfers(emptyList(), sessionActive = true, nowMs = 6_000L).contains(activeFile.absolutePath))

            // After grace expires, un-seen missing entry cleans up too.
            val afterGrace = tracker.reconcileTransfers(emptyList(), sessionActive = true, nowMs = 16_000L)
            assertEquals(listOf(raceFile.absolutePath), afterGrace)
        } finally {
            cacheDir.deleteRecursively()
        }
    }

    @Test
    fun retryableSendFileErrorAndFallbackSharedTextCheckWorkCleanly() {
        assertTrue(ShareIntentPolicy.isRetryableSendFileError("no active control session"))
        assertTrue(ShareIntentPolicy.isRetryableSendFileError("session disconnected"))
        assertFalse(ShareIntentPolicy.isRetryableSendFileError("path is not a regular file"))
        assertFalse(ShareIntentPolicy.isRetryableSendFileError(null))

        assertTrue(ShareIntentPolicy.shouldExtractFallbackSharedText(acceptedUriCount = 0))
        assertFalse(ShareIntentPolicy.shouldExtractFallbackSharedText(acceptedUriCount = 1))
    }
}
