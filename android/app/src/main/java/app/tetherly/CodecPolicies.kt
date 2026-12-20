package app.tetherly

enum class EncoderRecoveryAction {
    RECONFIGURE_CURRENT,
    STRIP_OPTIONAL_KEYS,
    SOFTWARE_FALLBACK,
    GIVE_UP,
}

enum class EncoderConfigTier {
    HARDWARE_FULL,
    HARDWARE_STRIPPED,
    SOFTWARE_FALLBACK,
}

/**
 * Bounded recovery policy for `ScreenEncoder` `CodecException`s and configuration failures.
 * Escalates cleanly: retry reconfigure -> strip optional format keys -> software AVC -> give up.
 */
internal class EncoderRecoveryPolicy(
    val maxRecoveryAttempts: Int = 3,
) {
    var recoveryAttempts: Int = 0
        private set
    var stripOptionalKeys: Boolean = false
        private set
    var preferSoftwareEncoder: Boolean = false
        private set

    fun currentTier(): EncoderConfigTier = when {
        preferSoftwareEncoder -> EncoderConfigTier.SOFTWARE_FALLBACK
        stripOptionalKeys -> EncoderConfigTier.HARDWARE_STRIPPED
        else -> EncoderConfigTier.HARDWARE_FULL
    }

    fun remainingTiersFromCurrent(): List<EncoderConfigTier> = when (currentTier()) {
        EncoderConfigTier.HARDWARE_FULL -> listOf(
            EncoderConfigTier.HARDWARE_FULL,
            EncoderConfigTier.HARDWARE_STRIPPED,
            EncoderConfigTier.SOFTWARE_FALLBACK,
        )
        EncoderConfigTier.HARDWARE_STRIPPED -> listOf(
            EncoderConfigTier.HARDWARE_STRIPPED,
            EncoderConfigTier.SOFTWARE_FALLBACK,
        )
        EncoderConfigTier.SOFTWARE_FALLBACK -> listOf(
            EncoderConfigTier.SOFTWARE_FALLBACK,
        )
    }

    fun markTierSucceeded(tier: EncoderConfigTier) {
        when (tier) {
            EncoderConfigTier.HARDWARE_FULL -> Unit
            EncoderConfigTier.HARDWARE_STRIPPED -> stripOptionalKeys = true
            EncoderConfigTier.SOFTWARE_FALLBACK -> {
                stripOptionalKeys = true
                preferSoftwareEncoder = true
            }
        }
    }

    fun onCodecError(): EncoderRecoveryAction {
        if (recoveryAttempts >= maxRecoveryAttempts) {
            return EncoderRecoveryAction.GIVE_UP
        }
        recoveryAttempts += 1
        return when {
            recoveryAttempts == 1 && !stripOptionalKeys && !preferSoftwareEncoder ->
                EncoderRecoveryAction.RECONFIGURE_CURRENT
            !stripOptionalKeys -> {
                stripOptionalKeys = true
                EncoderRecoveryAction.STRIP_OPTIONAL_KEYS
            }
            !preferSoftwareEncoder -> {
                stripOptionalKeys = true
                preferSoftwareEncoder = true
                EncoderRecoveryAction.SOFTWARE_FALLBACK
            }
            else -> EncoderRecoveryAction.GIVE_UP
        }
    }

    fun reset() {
        recoveryAttempts = 0
        stripOptionalKeys = false
        preferSoftwareEncoder = false
    }
}

internal data class DecoderPacketPlan(
    val shouldResetBeforeDecode: Boolean,
    val shouldDecode: Boolean,
    val nextWaitingForKeyframe: Boolean,
    val shouldRequestKeyframe: Boolean,
)

internal data class DecoderQueueFailurePlan(
    val nextWaitingForKeyframe: Boolean,
    val shouldRequestKeyframe: Boolean,
)

/**
 * Pure-Kotlin keyframe gating & recovery state helper for `VideoDecoder`.
 * Re-arms `waitingForKeyframe` and requests an IDR whenever a packet cannot be queued.
 */
internal object DecoderKeyframePolicy {
    fun planIncomingPacket(
        waitingForKeyframe: Boolean,
        isIdr: Boolean,
        discontinuity: Boolean,
    ): DecoderPacketPlan {
        if (discontinuity && !isIdr) {
            return DecoderPacketPlan(
                shouldResetBeforeDecode = true,
                shouldDecode = false,
                nextWaitingForKeyframe = true,
                shouldRequestKeyframe = true,
            )
        }
        if (waitingForKeyframe && !isIdr) {
            return DecoderPacketPlan(
                shouldResetBeforeDecode = false,
                shouldDecode = false,
                nextWaitingForKeyframe = true,
                shouldRequestKeyframe = false,
            )
        }
        return DecoderPacketPlan(
            shouldResetBeforeDecode = false,
            shouldDecode = true,
            nextWaitingForKeyframe = false,
            shouldRequestKeyframe = false,
        )
    }

    fun planQueueFailure(
        dequeuedInputIndex: Int,
        inputBufferNull: Boolean,
        payloadBytes: Int,
        bufferRemainingBytes: Int,
    ): DecoderQueueFailurePlan? {
        val failed = dequeuedInputIndex < 0 ||
            inputBufferNull ||
            payloadBytes > bufferRemainingBytes
        return if (failed) {
            DecoderQueueFailurePlan(
                nextWaitingForKeyframe = true,
                shouldRequestKeyframe = true,
            )
        } else {
            null
        }
    }
}

internal data class DecoderFailurePlan(
    val nextAttemptAllowedAtMs: Long,
    val shouldRequestKeyframe: Boolean,
)

/**
 * Bounded exponential backoff for `VideoDecoder` configure/decode exceptions so
 * transient MediaCodec / Surface failures never crash the polling coroutine or
 * spam keyframe requests at 30-60 Hz.
 */
internal class DecoderRecoveryBackoff(
    private val baseBackoffMs: Long = DEFAULT_BASE_BACKOFF_MS,
    private val maxBackoffMs: Long = DEFAULT_MAX_BACKOFF_MS,
) {
    var consecutiveFailures: Int = 0
        private set

    private var nextConfigureAtMs: Long = 0L
    private var nextKeyframeRequestAtMs: Long = 0L

    fun canAttemptConfigure(nowMs: Long): Boolean = nowMs >= nextConfigureAtMs

    fun onFailure(nowMs: Long): DecoderFailurePlan {
        consecutiveFailures += 1
        val shift = (consecutiveFailures - 1).coerceIn(0, 10)
        val delayMs = (baseBackoffMs shl shift).coerceAtMost(maxBackoffMs)
        val allowKf = nowMs >= nextKeyframeRequestAtMs
        if (allowKf) {
            nextKeyframeRequestAtMs = nowMs + delayMs
        }
        nextConfigureAtMs = nowMs + delayMs
        return DecoderFailurePlan(
            nextAttemptAllowedAtMs = nextConfigureAtMs,
            shouldRequestKeyframe = allowKf,
        )
    }

    fun reset() {
        consecutiveFailures = 0
        nextConfigureAtMs = 0L
        nextKeyframeRequestAtMs = 0L
    }

    companion object {
        const val DEFAULT_BASE_BACKOFF_MS = 250L
        const val DEFAULT_MAX_BACKOFF_MS = 4_000L
    }
}

internal data class DecoderInputSizePlan(
    val needsReconfigure: Boolean,
    val nextRequiredMaxInputBytes: Int,
)

/**
 * Pure-Kotlin input buffer sizing and `MediaCodec.configure` retry helpers for `VideoDecoder`.
 *
 * Ensures:
 * - Decoders request a generous `KEY_MAX_INPUT_SIZE` (at least 2 MiB) so 4K / lossless IDRs fit.
 * - Oversized packets trigger bounded growth and codec reconfiguration instead of dropping IDRs forever.
 * - Retrying `MediaCodec.configure` after rejecting optional latency keys always resets the codec first.
 */
internal object DecoderInputBufferPolicy {
    const val DEFAULT_MIN_MAX_INPUT_BYTES = 2 * 1024 * 1024
    const val MAX_INPUT_BYTES_CEILING = 16 * 1024 * 1024
    private const val MIN_HEADROOM_BYTES = 256 * 1024

    fun effectiveMaxInputSize(requiredMaxInputBytes: Int): Int =
        requiredMaxInputBytes
            .coerceAtLeast(DEFAULT_MIN_MAX_INPUT_BYTES)
            .coerceAtMost(MAX_INPUT_BYTES_CEILING)

    fun planOversizedPacket(
        payloadBytes: Int,
        bufferRemainingBytes: Int,
        currentRequiredMaxInputBytes: Int,
    ): DecoderInputSizePlan {
        val currentEffective = effectiveMaxInputSize(currentRequiredMaxInputBytes)
        if (payloadBytes <= bufferRemainingBytes) {
            return DecoderInputSizePlan(
                needsReconfigure = false,
                nextRequiredMaxInputBytes = currentEffective,
            )
        }
        val headroom = maxOf(payloadBytes / 4, MIN_HEADROOM_BYTES)
        val padded = (payloadBytes.toLong() + headroom.toLong())
            .coerceAtMost(MAX_INPUT_BYTES_CEILING.toLong())
            .toInt()
        val grown = if (padded > currentEffective) {
            padded
        } else {
            (currentEffective.toLong() * 2L)
                .coerceAtMost(MAX_INPUT_BYTES_CEILING.toLong())
                .toInt()
        }
        val nextSize = maxOf(currentEffective, grown).coerceAtMost(MAX_INPUT_BYTES_CEILING)
        return DecoderInputSizePlan(
            needsReconfigure = nextSize > currentEffective,
            nextRequiredMaxInputBytes = nextSize,
        )
    }

    fun configureWithResetFallback(
        configurePrimary: () -> Unit,
        resetCodec: () -> Unit,
        configureFallback: () -> Unit,
    ): Boolean {
        return try {
            configurePrimary()
            false
        } catch (_: Throwable) {
            resetCodec()
            configureFallback()
            true
        }
    }
}
