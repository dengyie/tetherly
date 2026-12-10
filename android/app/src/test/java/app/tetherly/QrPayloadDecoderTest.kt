package app.tetherly

import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeWriter
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer

class QrPayloadDecoderTest {
    private fun encodeQrToYPlane(
        text: String,
        width: Int = 256,
        height: Int = 256,
        inverted: Boolean = false,
    ): ByteArray {
        val matrix = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, width, height)
        val y = ByteArray(width * height)
        for (row in 0 until height) {
            for (col in 0 until width) {
                val isDark = matrix.get(col, row)
                val luma = if (inverted) {
                    if (isDark) 240 else 20
                } else {
                    if (isDark) 20 else 240
                }
                y[row * width + col] = luma.toByte()
            }
        }
        return y
    }

    @Test
    fun decodesStandardAndInvertedQrLuminance() {
        val uri = "tetherly://pair?addrs=192.168.1.50,10.144.144.10&port=45717&pin=84920193&name=Desk"
        val normalY = encodeQrToYPlane(uri, inverted = false)
        assertEquals(uri, QrPayloadDecoder.decodeLuminance(normalY, 256, 256))

        val invertedY = encodeQrToYPlane(uri, inverted = true)
        assertEquals(uri, QrPayloadDecoder.decodeLuminance(invertedY, 256, 256))
    }

    @Test
    fun extractsPaddedRowStrideYPlaneCleanly() {
        val uri = "tetherly://pair?addrs=10.126.126.1&port=45717&pin=12345678&name=Work"
        val width = 240
        val height = 240
        val rowStride = 288
        val tight = encodeQrToYPlane(uri, width = width, height = height)
        val padded = ByteArray(rowStride * height) { 0x7F.toByte() }
        for (r in 0 until height) {
            System.arraycopy(tight, r * width, padded, r * rowStride, width)
        }
        val extracted = QrPayloadDecoder.extractTightYPlane(
            planeBuffer = ByteBuffer.wrap(padded),
            width = width,
            height = height,
            rowStride = rowStride,
            pixelStride = 1,
        )
        assertEquals(uri, QrPayloadDecoder.decodeLuminance(extracted, width, height))
    }

    @Test
    fun classifiesPairVsUnsupportedQrPayloads() {
        val pair = QrPayloadDecoder.classify("tetherly://pair?addrs=192.168.1.10&port=45717&pin=11223344")
        assertTrue(pair is ScannedQrAction.PairUri)
        val upperPair = QrPayloadDecoder.classify("TETHERLY://PAIR?addrs=10.0.0.2&pin=87654321")
        assertTrue(upperPair is ScannedQrAction.PairUri)
        val web = QrPayloadDecoder.classify("https://example.com")
        assertEquals(ScannedQrAction.Unsupported("https://example.com"), web)
    }

    @Test
    fun deduplicatesExistingHostsByDeviceIdOrAddrAndPort() {
        val hosts = listOf(
            SavedHost(
                id = "h1",
                name = "Office",
                addrs = listOf("192.168.1.20", "10.144.144.2"),
                port = 45717,
                deviceId = "tdev_office",
            ),
            SavedHost(
                id = "h2",
                name = "Lab",
                addrs = listOf("10.0.0.8"),
                port = 45718,
                deviceId = null,
            ),
        )
        assertEquals(
            "h1",
            QrPayloadDecoder.pickExistingHostId(
                existing = hosts,
                deviceId = "tdev_office",
                addrs = listOf("172.16.0.5"),
                port = 45717,
            ),
        )
        assertEquals(
            "h2",
            QrPayloadDecoder.pickExistingHostId(
                existing = hosts,
                deviceId = null,
                addrs = listOf("10.0.0.8"),
                port = 45718,
            ),
        )
        assertNull(
            QrPayloadDecoder.pickExistingHostId(
                existing = hosts,
                deviceId = "tdev_new",
                addrs = listOf("10.0.0.99"),
                port = 45717,
            ),
        )
    }
}
