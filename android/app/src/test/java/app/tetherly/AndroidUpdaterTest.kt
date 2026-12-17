package app.tetherly

import java.io.ByteArrayInputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.net.SocketTimeoutException
import java.nio.file.Files
import java.security.MessageDigest
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AndroidUpdaterTest {
    @Test
    fun semverParsingAndNoDowngradeComparison() {
        assertEquals(Triple(0, 6, 7), AndroidUpdateLogic.parseSemver("v0.6.7"))
        assertEquals(Triple(1, 2, 3), AndroidUpdateLogic.parseSemver("1.2.3-rc.1"))
        assertNull(AndroidUpdateLogic.parseSemver("invalid"))

        assertTrue(AndroidUpdateLogic.isNewerVersion("0.6.7", "0.6.8"))
        assertTrue(AndroidUpdateLogic.isNewerVersion("0.6.7", "v0.7.0"))
        assertFalse(AndroidUpdateLogic.isNewerVersion("0.6.7", "v0.6.7"))
        assertFalse(AndroidUpdateLogic.isNewerVersion("0.6.8", "v0.6.7"))
    }

    @Test
    fun sha256ManifestParsingHandlesStandardAndBinaryPrefix() {
        val h1 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        val h2 = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"
        val manifest = """
            # comment
            $h1  ./tetherly-android-arm64-v8a.apk
            $h2 *tetherly-windows-x86_64.exe
            not-a-hash  broken.txt
        """.trimIndent()
        val parsed = AndroidUpdateLogic.parseSha256Sums(manifest)
        assertEquals(2, parsed.size)
        assertEquals(h1, parsed["tetherly-android-arm64-v8a.apk"])
        assertEquals(h2, parsed["tetherly-windows-x86_64.exe"])
    }

    @Test
    fun releaseJsonAndTrustedUrlValidation() {
        assertTrue(AndroidUpdateLogic.isTrustedGitHubUrl("https://github.com/dengyie/tetherly/releases/download/v0.6.8/tetherly-android-arm64-v8a.apk"))
        assertTrue(AndroidUpdateLogic.isTrustedGitHubUrl("https://objects.githubusercontent.com/github-production-release-asset-123/file.apk"))
        assertFalse(AndroidUpdateLogic.isTrustedGitHubUrl("http://github.com/dengyie/tetherly"))
        assertFalse(AndroidUpdateLogic.isTrustedGitHubUrl("https://evil.example.com/tetherly-android-arm64-v8a.apk"))
        assertFalse(AndroidUpdateLogic.isTrustedGitHubUrl("https://user:pass@github.com/dengyie/tetherly"))

        val json = """
            {
              "tag_name": "v0.6.8",
              "html_url": "https://github.com/dengyie/tetherly/releases/tag/v0.6.8",
              "published_at": "2026-12-10T12:00:00Z",
              "body": "Android Pro Shizuku + In-App Updater",
              "assets": [
                {
                  "name": "tetherly-android-arm64-v8a.apk",
                  "size": 12345678,
                  "browser_download_url": "https://github.com/dengyie/tetherly/releases/download/v0.6.8/tetherly-android-arm64-v8a.apk"
                },
                {
                  "name": "SHA256SUMS",
                  "size": 512,
                  "browser_download_url": "https://github.com/dengyie/tetherly/releases/download/v0.6.8/SHA256SUMS"
                },
                {
                  "name": "untrusted-asset",
                  "size": 100,
                  "browser_download_url": "https://evil.com/x.apk"
                }
              ]
            }
        """.trimIndent()
        val meta = AndroidUpdateLogic.parseReleaseJson(json)
        assertNotNull(meta)
        assertEquals("v0.6.8", meta?.tag)
        assertEquals("0.6.8", meta?.version)
        assertNotNull(meta?.apkAsset)
        assertNotNull(meta?.sha256Asset)
        assertEquals(12345678L, meta?.apkAsset?.size)
    }

    @Test
    fun cancelAtAllFourCheckpointsCleansPartAndAllowsRetry() = runBlocking {
        val updatesDir = Files.createTempDirectory("tetherly-upd-cancel").toFile()
        try {
            val payload = ByteArray(16_384) { (it % 251).toByte() }
            val digest = sha256Hex(payload)
            val meta = sampleRelease("v0.6.14", payload.size.toLong())
            val sumsUrl = meta.sha256Asset!!.downloadUrl
            val apkUrl = meta.apkAsset!!.downloadUrl
            val latestUrl = "https://api.github.com/repos/dengyie/tetherly/releases/latest"

            // (a) Cancel right before/during SHA256SUMS fetch.
            val sumsStarted = CountDownLatch(1)
            val sumsClosed = CountDownLatch(1)
            lateinit var engine: AndroidUpdateEngine
            val transport = FakeTransport { url, _ ->
                when (url) {
                    sumsUrl -> {
                        sumsStarted.countDown()
                        UpdateHttpResponse(
                            code = 200,
                            contentLength = -1,
                            headers = emptyMap(),
                            bodyStream = {
                                object : InputStream() {
                                    override fun read(): Int {
                                        sumsClosed.await(2, TimeUnit.SECONDS)
                                        throw IOException("aborted")
                                    }
                                }
                            },
                            close = { sumsClosed.countDown() },
                        )
                    }
                    else -> error("unexpected url $url")
                }
            }
            engine = newEngine(updatesDir, transport, currentVersion = "0.6.13")
            val j1 = engine.downloadAndInstall(meta)!!
            assertTrue(sumsStarted.await(2, TimeUnit.SECONDS))
            engine.cancel()
            j1.join()
            assertEquals(AndroidUpdatePhase.Available(meta), engine.state.value.phase)
            assertNoTempOrApkFiles(updatesDir)

            // (b) Cancel mid-APK download while stream is blocked on second chunk.
            val midReadReached = CountDownLatch(1)
            val midStreamClosed = CountDownLatch(1)
            val sumsText = "$digest  ${AndroidUpdateLogic.APK_ASSET_NAME}\n"
            val midTransport = FakeTransport { url, _ ->
                when (url) {
                    sumsUrl -> textResponse(200, sumsText)
                    apkUrl -> UpdateHttpResponse(
                        code = 200,
                        contentLength = payload.size.toLong(),
                        headers = emptyMap(),
                        bodyStream = {
                            object : InputStream() {
                                private var sentFirst = false
                                override fun read(): Int = throw UnsupportedOperationException()
                                override fun read(b: ByteArray, off: Int, len: Int): Int {
                                    if (!sentFirst) {
                                        sentFirst = true
                                        val firstLen = minOf(len, 1024)
                                        System.arraycopy(payload, 0, b, off, firstLen)
                                        return firstLen
                                    }
                                    midReadReached.countDown()
                                    midStreamClosed.await(2, TimeUnit.SECONDS)
                                    throw IOException("closed")
                                }
                            }
                        },
                        close = { midStreamClosed.countDown() },
                    )
                    else -> error("unexpected url $url")
                }
            }
            val midEngine = newEngine(updatesDir, midTransport, currentVersion = "0.6.13")
            val j2 = midEngine.downloadAndInstall(meta)!!
            assertTrue(midReadReached.await(2, TimeUnit.SECONDS))
            midEngine.cancel()
            j2.join()
            assertEquals(AndroidUpdatePhase.Available(meta), midEngine.state.value.phase)
            assertNoTempOrApkFiles(updatesDir)

            // (c) Cancel right before SHA-256 verification (during close of APK stream at EOF).
            lateinit var cEngine: AndroidUpdateEngine
            val cTransport = FakeTransport { url, _ ->
                when (url) {
                    sumsUrl -> textResponse(200, sumsText)
                    apkUrl -> UpdateHttpResponse(
                        code = 200,
                        contentLength = payload.size.toLong(),
                        headers = emptyMap(),
                        bodyStream = { ByteArrayInputStream(payload) },
                        close = { cEngine.cancel() },
                    )
                    else -> error("unexpected url $url")
                }
            }
            cEngine = newEngine(updatesDir, cTransport, currentVersion = "0.6.13")
            val j3 = cEngine.downloadAndInstall(meta)!!
            j3.join()
            assertEquals(AndroidUpdatePhase.Available(meta), cEngine.state.value.phase)
            assertNoTempOrApkFiles(updatesDir)

            // (d) Cancel right before final promote check; use empty close-hook after checkForUpdate + retry succeed.
            lateinit var dEngine: AndroidUpdateEngine
            val dTransport = FakeTransport { url, _ ->
                when (url) {
                    latestUrl -> textResponse(200, sampleReleaseJson("v0.6.14", payload.size.toLong()))
                    sumsUrl -> {
                        // Cancel when SHA256SUMS finishes reading, just before Verifying / promote if already read APK.
                        textResponse(200, sumsText)
                    }
                    apkUrl -> UpdateHttpResponse(
                        code = 200,
                        contentLength = payload.size.toLong(),
                        headers = emptyMap(),
                        bodyStream = { ByteArrayInputStream(payload) },
                        close = { },
                    )
                    else -> error("unexpected url $url")
                }
            }
            // Intercept clockMs during final progress emit to cancel before Verifying/promote, then retry cleanly.
            val cancelOnDownloadEmit = AtomicInteger(1)
            lateinit var dClockEngine: AndroidUpdateEngine
            val nowVal = AtomicLong(1_000L)
            dClockEngine = newEngine(
                updatesDir = updatesDir,
                transport = dTransport,
                currentVersion = "0.6.13",
                clockMs = {
                    val v = nowVal.addAndGet(500L)
                    if (cancelOnDownloadEmit.compareAndSet(1, 0)) {
                        dClockEngine.cancel()
                    }
                    v
                },
            )
            val j4 = dClockEngine.downloadAndInstall(meta)!!
            j4.join()
            assertEquals(AndroidUpdatePhase.Available(meta), dClockEngine.state.value.phase)
            assertNoTempOrApkFiles(updatesDir)

            // Retry after cancellation succeeds cleanly to ReadyToInstall.
            val jRetry = dClockEngine.downloadAndInstall(meta)!!
            jRetry.join()
            val phase = dClockEngine.state.value.phase
            assertTrue("expected ReadyToInstall on retry, got $phase", phase is AndroidUpdatePhase.ReadyToInstall)
            val ready = phase as AndroidUpdatePhase.ReadyToInstall
            assertNull(AndroidUpdateLogic.validateInstallableApkFile(ready.apkFile))
            assertTrue(ready.apkFile.exists())
            assertEquals(0, updatesDir.listFiles { f -> f.name.endsWith(".part") }?.size ?: 0)
        } finally {
            updatesDir.deleteRecursively()
        }
    }

    @Test
    fun truncatedStreamTimeoutAndNetworkDisconnectCleanPartAndNeverMarkReady() = runBlocking {
        val updatesDir = Files.createTempDirectory("tetherly-upd-err").toFile()
        try {
            val payload = ByteArray(8192) { (it * 3 % 251).toByte() }
            val meta = sampleRelease("v0.6.14", payload.size.toLong())
            val sumsText = "${sha256Hex(payload)}  ${AndroidUpdateLogic.APK_ASSET_NAME}\n"

            val modes = listOf("truncated", "timeout", "reset")
            for (mode in modes) {
                val transport = FakeTransport { url, _ ->
                    when (url) {
                        meta.sha256Asset!!.downloadUrl -> textResponse(200, sumsText)
                        meta.apkAsset!!.downloadUrl -> UpdateHttpResponse(
                            code = 200,
                            contentLength = payload.size.toLong(),
                            headers = emptyMap(),
                            bodyStream = {
                                when (mode) {
                                    "truncated" -> ByteArrayInputStream(payload.copyOf(1024))
                                    "timeout" -> failingAfterFirstChunkStream(payload, SocketTimeoutException("read timed out"))
                                    else -> failingAfterFirstChunkStream(payload, IOException("connection reset"))
                                }
                            },
                            close = {},
                        )
                        else -> error("unexpected url $url")
                    }
                }
                val engine = newEngine(updatesDir, transport, currentVersion = "0.6.13")
                val job = engine.downloadAndInstall(meta)!!
                job.join()
                val phase = engine.state.value.phase
                assertTrue("mode=$mode must end in Error, got $phase", phase is AndroidUpdatePhase.Error)
                assertEquals(meta, (phase as AndroidUpdatePhase.Error).release)
                assertNoTempOrApkFiles(updatesDir)
            }
        } finally {
            updatesDir.deleteRecursively()
        }
    }

    @Test
    fun doubleClickDownloadIgnoresDuplicateAndPreservesInFlightDownload() = runBlocking {
        val updatesDir = Files.createTempDirectory("tetherly-upd-dup").toFile()
        try {
            val payload = ByteArray(4096) { (it % 199).toByte() }
            val meta = sampleRelease("v0.6.14", payload.size.toLong())
            val sumsText = "${sha256Hex(payload)}  ${AndroidUpdateLogic.APK_ASSET_NAME}\n"
            val apkRequests = AtomicInteger(0)
            val downloadStarted = CountDownLatch(1)
            val allowFinish = CountDownLatch(1)

            val transport = FakeTransport { url, _ ->
                when (url) {
                    meta.sha256Asset!!.downloadUrl -> textResponse(200, sumsText)
                    meta.apkAsset!!.downloadUrl -> {
                        apkRequests.incrementAndGet()
                        UpdateHttpResponse(
                            code = 200,
                            contentLength = payload.size.toLong(),
                            headers = emptyMap(),
                            bodyStream = {
                                object : InputStream() {
                                    private var pos = 0
                                    override fun read(): Int = throw UnsupportedOperationException()
                                    override fun read(b: ByteArray, off: Int, len: Int): Int {
                                        if (pos == 0) {
                                            downloadStarted.countDown()
                                            allowFinish.await(3, TimeUnit.SECONDS)
                                        }
                                        if (pos >= payload.size) return -1
                                        val n = minOf(len, payload.size - pos)
                                        System.arraycopy(payload, pos, b, off, n)
                                        pos += n
                                        return n
                                    }
                                }
                            },
                            close = { allowFinish.countDown() },
                        )
                    }
                    else -> error("unexpected url $url")
                }
            }
            val engine = newEngine(updatesDir, transport, currentVersion = "0.6.13")
            val first = engine.downloadAndInstall(meta)
            assertNotNull(first)
            assertTrue(downloadStarted.await(2, TimeUnit.SECONDS))

            // Second tap while downloading must be a no-op and return null.
            val second = engine.downloadAndInstall(meta)
            assertNull("duplicate download click must be ignored while in flight", second)
            allowFinish.countDown()
            first!!.join()

            assertEquals(1, apkRequests.get())
            assertTrue(engine.state.value.phase is AndroidUpdatePhase.ReadyToInstall)
        } finally {
            updatesDir.deleteRecursively()
        }
    }

    @Test
    fun partFileNeverRecognizedAsCachedApkAndRejectedByInstallValidator() = runBlocking {
        val updatesDir = Files.createTempDirectory("tetherly-upd-part").toFile()
        try {
            val fakeSize = 4096L
            val stalePart = File(updatesDir, "tetherly-v0.6.14.apk.part").apply {
                writeBytes(ByteArray(fakeSize.toInt()) { 7 })
            }
            val genPart = File(updatesDir, "tetherly-v0.6.14.apk.99.part").apply {
                writeBytes(ByteArray(fakeSize.toInt()) { 9 })
            }
            assertNotNull(AndroidUpdateLogic.validateInstallableApkFile(stalePart))
            assertNotNull(AndroidUpdateLogic.validateInstallableApkFile(genPart))

            val emptyApk = File(updatesDir, "empty.apk").apply { writeBytes(ByteArray(0)) }
            assertNotNull(AndroidUpdateLogic.validateInstallableApkFile(emptyApk))

            val validApk = File(updatesDir, "valid.apk").apply { writeBytes(byteArrayOf(1, 2, 3)) }
            assertNull(AndroidUpdateLogic.validateInstallableApkFile(validApk))

            val json = sampleReleaseJson("v0.6.14", fakeSize)
            val transport = FakeTransport { _, _ -> textResponse(200, json) }
            val engine = newEngine(updatesDir, transport, currentVersion = "0.6.13")
            engine.checkForUpdate(force = true)!!.join()

            assertTrue(
                "checkForUpdate must report Available, never ReadyToInstall, for .part files",
                engine.state.value.phase is AndroidUpdatePhase.Available,
            )
            assertFalse("stale .part should be deleted", stalePart.exists())
            assertFalse("stale gen .part should be deleted", genPart.exists())
        } finally {
            updatesDir.deleteRecursively()
        }
    }

    @Test
    fun untrustedRedirectExcessiveRedirectsAndSha256MismatchDeletePart() = runBlocking {
        val updatesDir = Files.createTempDirectory("tetherly-upd-sec").toFile()
        try {
            val payload = ByteArray(2048) { 11 }
            val meta = sampleRelease("v0.6.14", payload.size.toLong())
            val sumsText = "${"0".repeat(64)}  ${AndroidUpdateLogic.APK_ASSET_NAME}\n"

            // 1. Untrusted redirect target rejected.
            val badRedirectTransport = FakeTransport { url, _ ->
                if (url == meta.sha256Asset!!.downloadUrl) {
                    UpdateHttpResponse(
                        code = 302,
                        contentLength = 0,
                        headers = mapOf("location" to "https://evil.example.com/SHA256SUMS"),
                        bodyStream = { ByteArrayInputStream(ByteArray(0)) },
                        close = {},
                    )
                } else error("unexpected $url")
            }
            val e1 = newEngine(updatesDir, badRedirectTransport, currentVersion = "0.6.13")
            e1.downloadAndInstall(meta)!!.join()
            assertTrue(e1.state.value.phase is AndroidUpdatePhase.Error)
            assertNoTempOrApkFiles(updatesDir)

            // 2. >5 redirects rejected.
            val hopCount = AtomicInteger(0)
            val loopTransport = FakeTransport { _, _ ->
                val n = hopCount.incrementAndGet()
                UpdateHttpResponse(
                    code = 302,
                    contentLength = 0,
                    headers = mapOf("location" to "https://objects.githubusercontent.com/hop/$n"),
                    bodyStream = { ByteArrayInputStream(ByteArray(0)) },
                    close = {},
                )
            }
            val e2 = newEngine(updatesDir, loopTransport, currentVersion = "0.6.13")
            e2.downloadAndInstall(meta)!!.join()
            assertTrue(e2.state.value.phase is AndroidUpdatePhase.Error)
            assertEquals(6, hopCount.get())
            assertNoTempOrApkFiles(updatesDir)

            // 3. SHA-256 mismatch deletes .part and emits Error without promoting .apk.
            val mismatchTransport = FakeTransport { url, _ ->
                when (url) {
                    meta.sha256Asset!!.downloadUrl -> textResponse(200, sumsText)
                    meta.apkAsset!!.downloadUrl -> UpdateHttpResponse(
                        code = 200,
                        contentLength = payload.size.toLong(),
                        headers = emptyMap(),
                        bodyStream = { ByteArrayInputStream(payload) },
                        close = {},
                    )
                    else -> error("unexpected $url")
                }
            }
            val e3 = newEngine(updatesDir, mismatchTransport, currentVersion = "0.6.13")
            e3.downloadAndInstall(meta)!!.join()
            assertTrue(e3.state.value.phase is AndroidUpdatePhase.Error)
            assertNoTempOrApkFiles(updatesDir)
        } finally {
            updatesDir.deleteRecursively()
        }
    }

    @Test
    fun returningToIdleDoesNotBypassSixHourAutoCheckThrottle() = runBlocking {
        val updatesDir = Files.createTempDirectory("tetherly-upd-throttle").toFile()
        try {
            val nowMs = AtomicLong(1_000_000L)
            val requestCount = AtomicInteger(0)
            val checkStarted = CountDownLatch(1)
            val releaseFirst = CountDownLatch(1)
            var etag = ""
            var lastChecked = 0L

            val transport = FakeTransport { _, _ ->
                val n = requestCount.incrementAndGet()
                if (n == 1) {
                    checkStarted.countDown()
                    UpdateHttpResponse(
                        code = 200,
                        contentLength = -1,
                        headers = emptyMap(),
                        bodyStream = {
                            object : InputStream() {
                                override fun read(): Int {
                                    releaseFirst.await(2, TimeUnit.SECONDS)
                                    throw IOException("cancelled")
                                }
                            }
                        },
                        close = { releaseFirst.countDown() },
                    )
                } else {
                    textResponse(200, sampleReleaseJson("v0.6.13", 1024L))
                }
            }

            val engine = AndroidUpdateEngine(
                updatesDirProvider = { updatesDir },
                currentVersionProvider = { "0.6.13" },
                readEtag = { etag },
                writeEtag = { etag = it },
                readLastCheckedMs = { lastChecked },
                writeLastCheckedMs = { lastChecked = it },
                transport = transport,
                clockMs = { nowMs.get() },
                scope = CoroutineScope(SupervisorJob() + Dispatchers.IO),
            )

            // 1. First auto-check runs and gets cancelled mid-flight, returning state to Idle.
            val firstJob = engine.maybeAutoCheck(autoCheckEnabled = true)
            assertNotNull(firstJob)
            assertTrue(checkStarted.await(2, TimeUnit.SECONDS))
            engine.cancel()
            firstJob!!.join()
            assertEquals(AndroidUpdatePhase.Idle, engine.state.value.phase)
            assertEquals(1, requestCount.get())

            // 2. Subsequent auto-check within 6h while Idle MUST be throttled.
            nowMs.addAndGet(30L * 60L * 1000L)
            assertNull(
                "returning to Idle must not bypass 6h auto-check throttle",
                engine.maybeAutoCheck(autoCheckEnabled = true),
            )
            assertEquals(1, requestCount.get())

            // 3. Manual check still works immediately inside the 6h auto-check cooldown.
            val manualJob = engine.checkForUpdate(force = true)
            assertNotNull(manualJob)
            manualJob!!.join()
            assertEquals(2, requestCount.get())
            assertTrue(engine.state.value.phase is AndroidUpdatePhase.UpToDate)

            // 4. A fresh engine instance starting in Idle also respects persisted lastCheckedMs.
            val restartedEngine = AndroidUpdateEngine(
                updatesDirProvider = { updatesDir },
                currentVersionProvider = { "0.6.13" },
                readEtag = { etag },
                writeEtag = { etag = it },
                readLastCheckedMs = { lastChecked },
                writeLastCheckedMs = { lastChecked = it },
                transport = transport,
                clockMs = { nowMs.get() },
                scope = CoroutineScope(SupervisorJob() + Dispatchers.IO),
            )
            assertEquals(AndroidUpdatePhase.Idle, restartedEngine.state.value.phase)
            nowMs.addAndGet(60L * 60L * 1000L)
            assertNull(
                "fresh Idle engine within 6h of persisted check must stay throttled",
                restartedEngine.maybeAutoCheck(autoCheckEnabled = true),
            )
            assertEquals(2, requestCount.get())

            // 5. After full 6h elapsed, auto-check runs again.
            nowMs.set(lastChecked + AndroidUpdateLogic.CHECK_INTERVAL_MS)
            val afterCooldown = restartedEngine.maybeAutoCheck(autoCheckEnabled = true)
            assertNotNull(afterCooldown)
            afterCooldown!!.join()
            assertEquals(3, requestCount.get())
        } finally {
            updatesDir.deleteRecursively()
        }
    }

    @Test
    fun overlappedCancelAndRetryPreservesActiveRetryPartFile() = runBlocking {
        val updatesDir = Files.createTempDirectory("tetherly-upd-overlap").toFile()
        try {
            val payload = ByteArray(8192) { (it % 241).toByte() }
            val digest = sha256Hex(payload)
            val meta = sampleRelease("v0.6.14", payload.size.toLong())
            val sumsText = "$digest  ${AndroidUpdateLogic.APK_ASSET_NAME}\n"

            val dirCallCount = AtomicInteger(0)
            val job1EnteredDir = CountDownLatch(1)
            val releaseJob1 = CountDownLatch(1)
            val retryPartWritten = CountDownLatch(1)
            val allowRetryFinish = CountDownLatch(1)
            var etag = ""
            var lastChecked = 0L

            val transport = FakeTransport { url, _ ->
                when (url) {
                    meta.sha256Asset!!.downloadUrl -> textResponse(200, sumsText)
                    meta.apkAsset!!.downloadUrl -> UpdateHttpResponse(
                        code = 200,
                        contentLength = payload.size.toLong(),
                        headers = emptyMap(),
                        bodyStream = {
                            object : InputStream() {
                                private var pos = 0
                                override fun read(): Int = throw UnsupportedOperationException()
                                override fun read(b: ByteArray, off: Int, len: Int): Int {
                                    if (pos >= payload.size) return -1
                                    if (pos > 0) {
                                        retryPartWritten.countDown()
                                        allowRetryFinish.await(3, TimeUnit.SECONDS)
                                    }
                                    val chunk = if (pos == 0) minOf(len, 1024) else minOf(len, payload.size - pos)
                                    System.arraycopy(payload, pos, b, off, chunk)
                                    pos += chunk
                                    return chunk
                                }
                            }
                        },
                        close = { allowRetryFinish.countDown() },
                    )
                    else -> error("unexpected url $url")
                }
            }

            val engine = AndroidUpdateEngine(
                updatesDirProvider = {
                    if (dirCallCount.incrementAndGet() == 1) {
                        job1EnteredDir.countDown()
                        releaseJob1.await(3, TimeUnit.SECONDS)
                    }
                    updatesDir
                },
                currentVersionProvider = { "0.6.13" },
                readEtag = { etag },
                writeEtag = { etag = it },
                readLastCheckedMs = { lastChecked },
                writeLastCheckedMs = { lastChecked = it },
                transport = transport,
                scope = CoroutineScope(SupervisorJob() + Dispatchers.IO),
            )

            val job1 = engine.downloadAndInstall(meta)!!
            assertTrue(job1EnteredDir.await(2, TimeUnit.SECONDS))

            engine.cancel()
            val retryJob = engine.downloadAndInstall(meta)!!
            assertTrue(retryPartWritten.await(2, TimeUnit.SECONDS))

            val activeRetryPart = File(updatesDir, "tetherly-v0.6.14.apk.3.part")
            assertTrue("retry .part file should exist before stale job wakes up", activeRetryPart.exists())

            releaseJob1.countDown()
            job1.join()
            assertTrue(
                "stale cancelled job must not delete active retry .part file",
                activeRetryPart.exists(),
            )

            allowRetryFinish.countDown()
            retryJob.join()
            val phase = engine.state.value.phase
            assertTrue("expected ReadyToInstall after retry, got $phase", phase is AndroidUpdatePhase.ReadyToInstall)
            val ready = phase as AndroidUpdatePhase.ReadyToInstall
            assertTrue(ready.apkFile.exists())
            assertTrue(File(updatesDir, "${ready.apkFile.name}.sha256").exists())
            assertFalse(activeRetryPart.exists())
        } finally {
            updatesDir.deleteRecursively()
        }
    }

    @Test
    fun corruptedOrUnsidecaredCachedApkDoesNotBecomeReadyToInstall() = runBlocking {
        val updatesDir = Files.createTempDirectory("tetherly-upd-corrupt").toFile()
        try {
            val payload = ByteArray(4096) { (it * 7 % 251).toByte() }
            val digest = sha256Hex(payload)
            val meta = sampleRelease("v0.6.14", payload.size.toLong())
            val sumsText = "$digest  ${AndroidUpdateLogic.APK_ASSET_NAME}\n"
            val latestUrl = "https://api.github.com/repos/dengyie/tetherly/releases/latest"

            val transport = FakeTransport { url, _ ->
                when (url) {
                    latestUrl -> textResponse(200, sampleReleaseJson("v0.6.14", payload.size.toLong()))
                    meta.sha256Asset!!.downloadUrl -> textResponse(200, sumsText)
                    meta.apkAsset!!.downloadUrl -> UpdateHttpResponse(
                        code = 200,
                        contentLength = payload.size.toLong(),
                        headers = emptyMap(),
                        bodyStream = { ByteArrayInputStream(payload) },
                        close = {},
                    )
                    else -> error("unexpected url $url")
                }
            }

            val e1 = newEngine(updatesDir, transport, currentVersion = "0.6.13")
            e1.downloadAndInstall(meta)!!.join()
            val ready = e1.state.value.phase as AndroidUpdatePhase.ReadyToInstall
            val cachedApk = ready.apkFile
            val sidecar = File(updatesDir, "${cachedApk.name}.sha256")
            assertTrue(cachedApk.exists())
            assertTrue(sidecar.exists())

            // Valid cached APK + sidecar is recognized as ReadyToInstall on fresh check.
            val eValid = newEngine(updatesDir, transport, currentVersion = "0.6.13")
            eValid.checkForUpdate(force = true)!!.join()
            assertTrue(eValid.state.value.phase is AndroidUpdatePhase.ReadyToInstall)

            // Same-length corrupted cached APK must NOT become ReadyToInstall.
            val corrupted = cachedApk.readBytes()
            corrupted[0] = (corrupted[0].toInt() xor 0xFF).toByte()
            cachedApk.writeBytes(corrupted)
            assertEquals(payload.size.toLong(), cachedApk.length())

            val eCorrupt = newEngine(updatesDir, transport, currentVersion = "0.6.13")
            eCorrupt.checkForUpdate(force = true)!!.join()
            assertEquals(AndroidUpdatePhase.Available(meta), eCorrupt.state.value.phase)
            assertFalse("corrupted cached APK must be deleted", cachedApk.exists())
            assertFalse("sidecar for corrupted APK must be deleted", sidecar.exists())

            // Cached APK without verified .sha256 sidecar must also NOT become ReadyToInstall.
            cachedApk.writeBytes(payload)
            assertFalse(sidecar.exists())
            val eNoSidecar = newEngine(updatesDir, transport, currentVersion = "0.6.13")
            eNoSidecar.checkForUpdate(force = true)!!.join()
            assertEquals(AndroidUpdatePhase.Available(meta), eNoSidecar.state.value.phase)
            assertFalse("unverified cached APK without sidecar must be deleted", cachedApk.exists())
        } finally {
            updatesDir.deleteRecursively()
        }
    }

    private fun newEngine(
        updatesDir: File,
        transport: UpdateHttpTransport,
        currentVersion: String,
        clockMs: () -> Long = { System.currentTimeMillis() },
        maxTextResponseBytes: Int = AndroidUpdateLogic.MAX_TEXT_RESPONSE_BYTES,
        maxApkDownloadBytes: Long = AndroidUpdateLogic.MAX_APK_DOWNLOAD_BYTES,
    ): AndroidUpdateEngine {
        var etag = ""
        var lastChecked = 0L
        return AndroidUpdateEngine(
            updatesDirProvider = { updatesDir },
            currentVersionProvider = { currentVersion },
            readEtag = { etag },
            writeEtag = { etag = it },
            readLastCheckedMs = { lastChecked },
            writeLastCheckedMs = { lastChecked = it },
            transport = transport,
            clockMs = clockMs,
            scope = CoroutineScope(SupervisorJob() + Dispatchers.IO),
            maxTextResponseBytes = maxTextResponseBytes,
            maxApkDownloadBytes = maxApkDownloadBytes,
        )
    }

    private class FakeTransport(
        private val handler: (String, Map<String, String>) -> UpdateHttpResponse,
    ) : UpdateHttpTransport {
        override fun open(
            url: String,
            headers: Map<String, String>,
            connectTimeoutMs: Int,
            readTimeoutMs: Int,
        ): UpdateHttpResponse = handler(url, headers)
    }

    private fun textResponse(code: Int, text: String): UpdateHttpResponse {
        val bytes = text.toByteArray(Charsets.UTF_8)
        return UpdateHttpResponse(
            code = code,
            contentLength = bytes.size.toLong(),
            headers = emptyMap(),
            bodyStream = { ByteArrayInputStream(bytes) },
            close = {},
        )
    }

    private fun failingAfterFirstChunkStream(payload: ByteArray, ex: IOException): InputStream =
        object : InputStream() {
            private var sent = false
            override fun read(): Int = throw UnsupportedOperationException()
            override fun read(b: ByteArray, off: Int, len: Int): Int {
                if (!sent) {
                    sent = true
                    val n = minOf(len, 512)
                    System.arraycopy(payload, 0, b, off, n)
                    return n
                }
                throw ex
            }
        }

    private fun sampleReleaseJson(tag: String, apkSize: Long): String = """
        {
          "tag_name": "$tag",
          "html_url": "https://github.com/dengyie/tetherly/releases/tag/$tag",
          "published_at": "2026-12-12T00:00:00Z",
          "body": "Test release",
          "assets": [
            {
              "name": "${AndroidUpdateLogic.APK_ASSET_NAME}",
              "size": $apkSize,
              "browser_download_url": "https://github.com/dengyie/tetherly/releases/download/$tag/${AndroidUpdateLogic.APK_ASSET_NAME}"
            },
            {
              "name": "${AndroidUpdateLogic.SHA256SUMS_NAME}",
              "size": 256,
              "browser_download_url": "https://github.com/dengyie/tetherly/releases/download/$tag/${AndroidUpdateLogic.SHA256SUMS_NAME}"
            }
          ]
        }
    """.trimIndent()

    private fun sampleRelease(tag: String, apkSize: Long): AndroidReleaseMeta =
        AndroidUpdateLogic.parseReleaseJson(sampleReleaseJson(tag, apkSize))!!

    private fun sha256Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

    private fun assertNoTempOrApkFiles(dir: File) {
        val left = dir.listFiles()?.filter {
            it.name.endsWith(".part") || it.name.endsWith(".apk") || it.name.endsWith(".sha256")
        }.orEmpty()
        assertTrue("expected no .part/.apk/.sha256 files left in $dir, found: $left", left.isEmpty())
    }

    @Test
    fun enforcesBoundedTextReadsBoundedApkDownloadsAndCancelDuringCachedSha256() = runBlocking {
        assertEquals(1 * 1024 * 1024, AndroidUpdateLogic.MAX_TEXT_RESPONSE_BYTES)
        assertEquals(256L * 1024L * 1024L, AndroidUpdateLogic.MAX_APK_DOWNLOAD_BYTES)

        val updatesDir = Files.createTempDirectory("tetherly-upd-bounds").toFile()
        try {
            // 1. Oversized release JSON rejected without OOM.
            val hugeJson = "{ \"padding\": \"" + "x".repeat(4096) + "\" }"
            val jsonCapEngine = newEngine(
                updatesDir = updatesDir,
                transport = FakeTransport { _, _ -> textResponse(200, hugeJson) },
                currentVersion = "0.6.13",
                maxTextResponseBytes = 512,
            )
            jsonCapEngine.checkForUpdate(force = true)!!.join()
            assertTrue(jsonCapEngine.state.value.phase is AndroidUpdatePhase.Error)

            // 2. Oversized SHA256SUMS rejected cleanly.
            val meta = sampleRelease("v0.6.14", 1024L)
            val hugeSums = "# " + "a".repeat(2048)
            val sumsCapEngine = newEngine(
                updatesDir = updatesDir,
                transport = FakeTransport { url, _ ->
                    if (url == meta.sha256Asset!!.downloadUrl) {
                        textResponse(200, hugeSums)
                    } else {
                        error("unexpected $url")
                    }
                },
                currentVersion = "0.6.13",
                maxTextResponseBytes = 512,
            )
            sumsCapEngine.downloadAndInstall(meta)!!.join()
            assertTrue(sumsCapEngine.state.value.phase is AndroidUpdatePhase.Error)
            assertNoTempOrApkFiles(updatesDir)

            // 3. Unknown-length chunked APK stream exceeding cap aborts and cleans .part.
            val unknownLenMeta = sampleRelease("v0.6.14", 0L)
            val payload = ByteArray(4096) { 0x5A }
            val sumsText = "${sha256Hex(payload)}  ${AndroidUpdateLogic.APK_ASSET_NAME}\n"
            val apkCapEngine = newEngine(
                updatesDir = updatesDir,
                transport = FakeTransport { url, _ ->
                    when (url) {
                        unknownLenMeta.sha256Asset!!.downloadUrl -> textResponse(200, sumsText)
                        unknownLenMeta.apkAsset!!.downloadUrl -> UpdateHttpResponse(
                            code = 200,
                            contentLength = -1L,
                            headers = emptyMap(),
                            bodyStream = { ByteArrayInputStream(payload) },
                            close = {},
                        )
                        else -> error("unexpected $url")
                    }
                },
                currentVersion = "0.6.13",
                maxApkDownloadBytes = 2048L,
            )
            apkCapEngine.downloadAndInstall(unknownLenMeta)!!.join()
            assertTrue(apkCapEngine.state.value.phase is AndroidUpdatePhase.Error)
            assertNoTempOrApkFiles(updatesDir)

            // 4. Cancellation during cached APK SHA-256 verification (computeFileSha256Hex) aborts via ensureCurrent(gen).
            val cachedSize = 96 * 1024
            val cachedApk = File(updatesDir, "tetherly-v0.6.14.apk").apply {
                writeBytes(ByteArray(cachedSize) { 1 })
            }
            File(updatesDir, "${cachedApk.name}.sha256").writeText(sha256Hex(cachedApk.readBytes()) + "\n")
            val releaseMetaJson = sampleReleaseJson("v0.6.14", cachedSize.toLong())
            val cancelCheckEngine = AndroidUpdateEngine(
                updatesDirProvider = { updatesDir },
                currentVersionProvider = { "0.6.13" },
                readEtag = { "" },
                writeEtag = {},
                readLastCheckedMs = { 0L },
                writeLastCheckedMs = {},
                transport = FakeTransport { _, _ -> textResponse(200, releaseMetaJson) },
                scope = CoroutineScope(SupervisorJob() + Dispatchers.IO),
            )
            var chunkCount = 0
            var cancelledDuringHash = false
            try {
                cancelCheckEngine.computeFileSha256Hex(cachedApk, gen = 0L) {
                    chunkCount++
                    if (chunkCount >= 2) {
                        throw kotlinx.coroutines.CancellationException("cancelled mid-hash")
                    }
                }
            } catch (_: kotlinx.coroutines.CancellationException) {
                cancelledDuringHash = true
            }
            assertTrue("computeFileSha256Hex must check cancellation on each chunk", cancelledDuringHash)
            assertEquals(2, chunkCount)

            val checkJob = cancelCheckEngine.checkForUpdate(force = true)!!
            cancelCheckEngine.cancel()
            checkJob.join()
            assertEquals(AndroidUpdatePhase.Idle, cancelCheckEngine.state.value.phase)
        } finally {
            updatesDir.deleteRecursively()
        }
    }
}
