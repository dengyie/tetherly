package app.tetherly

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
}
