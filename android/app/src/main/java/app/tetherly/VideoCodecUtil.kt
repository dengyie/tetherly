package app.tetherly

import kotlin.math.roundToInt

/**
 * Pure-Kotlin H.264 Annex-B, resolution alignment, binary packet header, and
 * viewport coordinate mapping helpers. Has zero `android.*` dependencies so
 * it can be unit-tested directly on the host JVM.
 */
object VideoCodecUtil {
    private const val MIN_DIM = 64
    private const val H264_HEADER_BYTES = 28
    private const val FLAG_IS_IDR = 0x1
    private const val FLAG_IS_H264 = 0x2
    private const val FLAG_DISCONTINUITY = 0x4

    /** Rounds [v] to the nearest multiple of 16 with a minimum of 64. */
    fun align16(v: Int): Int {
        if (v <= MIN_DIM) return MIN_DIM
        val rounded = ((v + 8) / 16) * 16
        return rounded.coerceAtLeast(MIN_DIM)
    }

    /**
     * Scales `[srcW] x [srcH]` so the longer side does not exceed [maxLongSide]
     * while preserving aspect ratio and aligning both dimensions to 16px.
     * If [maxLongSide] <= 0, aligns both dimensions without downscaling.
     */
    fun scaleToMaxSide(srcW: Int, srcH: Int, maxLongSide: Int): Pair<Int, Int> {
        if (srcW <= 0 || srcH <= 0) return MIN_DIM to MIN_DIM
        if (maxLongSide <= 0) return align16(srcW) to align16(srcH)

        val longSide = maxOf(srcW, srcH)
        if (longSide <= maxLongSide) {
            return align16(srcW) to align16(srcH)
        }
        val scale = maxLongSide.toDouble() / longSide.toDouble()
        val w = align16((srcW * scale).roundToInt())
        val h = align16((srcH * scale).roundToInt())
        return w to h
    }

    /**
     * Scans Annex-B 3-byte (`00 00 01`) and 4-byte (`00 00 00 01`) start codes
     * inside `[offset, offset + len)` and returns `true` if an IDR (NAL 5) or
     * SPS (NAL 7) unit is present.
     */
    fun isAnnexBIdr(data: ByteArray, offset: Int = 0, len: Int = data.size - offset): Boolean {
        return hasNalType(data, offset, len, targetA = 5, targetB = 7)
    }

    /**
     * Ensures [frame] carries SPS/PPS ahead of an IDR slice when [isIdr] is
     * true and [frame] does not already include an SPS NAL (type 7).
     */
    fun prependSpsPpsIfNeeded(spsPps: ByteArray?, frame: ByteArray, isIdr: Boolean): ByteArray {
        if (!isIdr || spsPps == null || spsPps.isEmpty()) return frame
        if (hasNalType(frame, 0, frame.size, targetA = 7, targetB = 7)) return frame
        val out = ByteArray(spsPps.size + frame.size)
        System.arraycopy(spsPps, 0, out, 0, spsPps.size)
        System.arraycopy(frame, 0, out, spsPps.size, frame.size)
        return out
    }

    /**
     * Decodes the 28-byte little-endian header returned by `nativeRdPollH264`:
     * `[0..8] gen:u64 | [8..16] seq:u64 | [16..20] w:u32 | [20..24] h:u32 | [24..28] flags:u32`
     * followed by Annex-B payload bytes.
     */
    fun parseH264Packet(raw: ByteArray): H264Packet? {
        if (raw.size < H264_HEADER_BYTES) return null
        val gen = readU64Le(raw, 0)
        val seq = readU64Le(raw, 8)
        val width = readU32Le(raw, 16)
        val height = readU32Le(raw, 20)
        val flags = readU32Le(raw, 24)
        val annexB = raw.copyOfRange(H264_HEADER_BYTES, raw.size)
        return H264Packet(
            gen = gen,
            seq = seq,
            width = width,
            height = height,
            isIdr = (flags and FLAG_IS_IDR) != 0,
            isH264 = (flags and FLAG_IS_H264) != 0,
            discontinuity = (flags and FLAG_DISCONTINUITY) != 0,
            annexB = annexB,
        )
    }

    /**
     * Computes an aspect-fit rectangle `[left, top, right, bottom]` inside a
     * container of size `[containerW] x [containerH]` for `[contentW] x [contentH]`.
     */
    fun computeContainRect(
        containerW: Float,
        containerH: Float,
        contentW: Int,
        contentH: Int,
    ): FloatArray {
        if (containerW <= 0f || containerH <= 0f || contentW <= 0 || contentH <= 0) {
            return floatArrayOf(0f, 0f, containerW.coerceAtLeast(0f), containerH.coerceAtLeast(0f))
        }
        val containerAspect = containerW / containerH
        val contentAspect = contentW.toFloat() / contentH.toFloat()
        val left: Float
        val top: Float
        val drawW: Float
        val drawH: Float
        if (contentAspect > containerAspect) {
            drawW = containerW
            drawH = containerW / contentAspect
            left = 0f
            top = (containerH - drawH) * 0.5f
        } else {
            drawH = containerH
            drawW = containerH * contentAspect
            top = 0f
            left = (containerW - drawW) * 0.5f
        }
        return floatArrayOf(left, top, left + drawW, top + drawH)
    }

    /**
     * Maps view coordinates `(x, y)` inside `rect = [left, top, right, bottom]`
     * to normalized remote coordinates in `0..=10000`, or `null` if outside.
     */
    fun mapPointToRemote(x: Float, y: Float, rect: FloatArray): Pair<Int, Int>? {
        if (rect.size < 4) return null
        val left = rect[0]
        val top = rect[1]
        val right = rect[2]
        val bottom = rect[3]
        val w = right - left
        val h = bottom - top
        if (w <= 0f || h <= 0f) return null
        if (x < left || x > right || y < top || y > bottom) return null
        val nx = (((x - left) / w) * 10_000f).roundToInt().coerceIn(0, 10_000)
        val ny = (((y - top) / h) * 10_000f).roundToInt().coerceIn(0, 10_000)
        return nx to ny
    }

    private fun hasNalType(
        data: ByteArray,
        offset: Int,
        len: Int,
        targetA: Int,
        targetB: Int,
    ): Boolean {
        val start = offset.coerceAtLeast(0)
        val end = (offset + len).coerceAtMost(data.size)
        if (end - start < 4) return false

        var i = start
        while (i <= end - 4) {
            if (i + 4 < end &&
                data[i] == 0.toByte() &&
                data[i + 1] == 0.toByte() &&
                data[i + 2] == 0.toByte() &&
                data[i + 3] == 1.toByte()
            ) {
                val nal = data[i + 4].toInt() and 0x1F
                if (nal == targetA || nal == targetB) return true
                i += 4
                continue
            }
            if (data[i] == 0.toByte() &&
                data[i + 1] == 0.toByte() &&
                data[i + 2] == 1.toByte()
            ) {
                val nal = data[i + 3].toInt() and 0x1F
                if (nal == targetA || nal == targetB) return true
                i += 3
                continue
            }
            i += 1
        }
        return false
    }

    private fun readU32Le(buf: ByteArray, offset: Int): Int {
        return (buf[offset].toInt() and 0xFF) or
            ((buf[offset + 1].toInt() and 0xFF) shl 8) or
            ((buf[offset + 2].toInt() and 0xFF) shl 16) or
            ((buf[offset + 3].toInt() and 0xFF) shl 24)
    }

    private fun readU64Le(buf: ByteArray, offset: Int): Long {
        var value = 0L
        for (i in 0 until 8) {
            value = value or ((buf[offset + i].toLong() and 0xFFL) shl (i * 8))
        }
        return value
    }
}
