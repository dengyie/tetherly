package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class CodecPoliciesTest {
    @Test
    fun encoderRecoveryEscalatesBoundedlyThroughReconfigureStripKeysSoftwareAndGiveUp() {
        val policy = EncoderRecoveryPolicy(maxRecoveryAttempts = 3)
        assertEquals(
            listOf(
                EncoderConfigTier.HARDWARE_FULL,
                EncoderConfigTier.HARDWARE_STRIPPED,
                EncoderConfigTier.SOFTWARE_FALLBACK,
            ),
            policy.remainingTiersFromCurrent(),
        )

        assertEquals(EncoderRecoveryAction.RECONFIGURE_CURRENT, policy.onCodecError())
        assertFalse(policy.stripOptionalKeys)
        assertFalse(policy.preferSoftwareEncoder)

        assertEquals(EncoderRecoveryAction.STRIP_OPTIONAL_KEYS, policy.onCodecError())
        assertTrue(policy.stripOptionalKeys)
        assertFalse(policy.preferSoftwareEncoder)

        assertEquals(EncoderRecoveryAction.SOFTWARE_FALLBACK, policy.onCodecError())
        assertTrue(policy.stripOptionalKeys)
        assertTrue(policy.preferSoftwareEncoder)

        assertEquals(EncoderRecoveryAction.GIVE_UP, policy.onCodecError())
        assertEquals(EncoderRecoveryAction.GIVE_UP, policy.onCodecError())

        policy.reset()
        assertEquals(EncoderConfigTier.HARDWARE_FULL, policy.currentTier())
        assertEquals(0, policy.recoveryAttempts)
    }

    @Test
    fun decoderKeyframePolicyRearmsWaitingAndRequestsKeyframeOnQueueFailure() {
        // Non-IDR during waitingForKeyframe -> skip silently.
        val waitPlan = DecoderKeyframePolicy.planIncomingPacket(
            waitingForKeyframe = true,
            isIdr = false,
            discontinuity = false,
        )
        assertFalse(waitPlan.shouldDecode)
        assertTrue(waitPlan.nextWaitingForKeyframe)
        assertFalse(waitPlan.shouldRequestKeyframe)

        // Discontinuity on P-frame -> reset and request keyframe.
        val discPlan = DecoderKeyframePolicy.planIncomingPacket(
            waitingForKeyframe = false,
            isIdr = false,
            discontinuity = true,
        )
        assertTrue(discPlan.shouldResetBeforeDecode)
        assertFalse(discPlan.shouldDecode)
        assertTrue(discPlan.nextWaitingForKeyframe)
        assertTrue(discPlan.shouldRequestKeyframe)

        // IDR clears waitingForKeyframe.
        val idrPlan = DecoderKeyframePolicy.planIncomingPacket(
            waitingForKeyframe = true,
            isIdr = true,
            discontinuity = true,
        )
        assertTrue(idrPlan.shouldDecode)
        assertFalse(idrPlan.nextWaitingForKeyframe)

        // dequeueInputBuffer < 0 -> re-arm waitingForKeyframe and request keyframe.
        val noInputFail = DecoderKeyframePolicy.planQueueFailure(
            dequeuedInputIndex = -1,
            inputBufferNull = true,
            payloadBytes = 1024,
            bufferRemainingBytes = 0,
        )
        assertNotNull(noInputFail)
        assertTrue(noInputFail!!.nextWaitingForKeyframe)
        assertTrue(noInputFail.shouldRequestKeyframe)

        // Buffer too small -> re-arm waitingForKeyframe and request keyframe.
        val tooSmallFail = DecoderKeyframePolicy.planQueueFailure(
            dequeuedInputIndex = 2,
            inputBufferNull = false,
            payloadBytes = 4096,
            bufferRemainingBytes = 2048,
        )
        assertNotNull(tooSmallFail)
        assertTrue(tooSmallFail!!.nextWaitingForKeyframe)
        assertTrue(tooSmallFail.shouldRequestKeyframe)

        // Valid buffer -> null failure plan.
        assertNull(
            DecoderKeyframePolicy.planQueueFailure(
                dequeuedInputIndex = 0,
                inputBufferNull = false,
                payloadBytes = 1024,
                bufferRemainingBytes = 4096,
            ),
        )
    }

    @Test
    fun decoderRecoveryBackoffBoundsRetriesAndResetsOnSuccess() {
        val backoff = DecoderRecoveryBackoff(baseBackoffMs = 250L, maxBackoffMs = 4_000L)
        assertTrue(backoff.canAttemptConfigure(1_000L))

        val f1 = backoff.onFailure(1_000L)
        assertTrue(f1.shouldRequestKeyframe)
        assertEquals(1_250L, f1.nextAttemptAllowedAtMs)
        assertFalse(backoff.canAttemptConfigure(1_249L))
        assertTrue(backoff.canAttemptConfigure(1_250L))

        // Failure inside cooldown suppresses duplicate keyframe spam and doubles delay.
        val f2 = backoff.onFailure(1_100L)
        assertFalse(f2.shouldRequestKeyframe)
        assertEquals(1_600L, f2.nextAttemptAllowedAtMs)

        // Subsequent failures cap at maxBackoffMs (4000ms).
        backoff.onFailure(2_000L) // +1000
        backoff.onFailure(3_000L) // +2000
        val f5 = backoff.onFailure(5_000L) // +4000
        assertEquals(9_000L, f5.nextAttemptAllowedAtMs)
        val f6 = backoff.onFailure(9_000L) // still capped at +4000
        assertEquals(13_000L, f6.nextAttemptAllowedAtMs)

        backoff.reset()
        assertEquals(0, backoff.consecutiveFailures)
        assertTrue(backoff.canAttemptConfigure(9_001L))
    }

    @Test
    fun decoderInputBufferPolicyGrowsBoundedlyForOversizedIdrsAndResetsBeforeFallbackConfigure() {
        assertEquals(
            DecoderInputBufferPolicy.DEFAULT_MIN_MAX_INPUT_BYTES,
            DecoderInputBufferPolicy.effectiveMaxInputSize(0),
        )
        assertEquals(
            DecoderInputBufferPolicy.MAX_INPUT_BYTES_CEILING,
            DecoderInputBufferPolicy.effectiveMaxInputSize(64 * 1024 * 1024),
        )

        // Packet that fits needs no reconfigure.
        val fits = DecoderInputBufferPolicy.planOversizedPacket(
            payloadBytes = 512 * 1024,
            bufferRemainingBytes = 2 * 1024 * 1024,
            currentRequiredMaxInputBytes = DecoderInputBufferPolicy.DEFAULT_MIN_MAX_INPUT_BYTES,
        )
        assertFalse(fits.needsReconfigure)
        assertEquals(DecoderInputBufferPolicy.DEFAULT_MIN_MAX_INPUT_BYTES, fits.nextRequiredMaxInputBytes)

        // Large 4K/lossless 3 MiB IDR exceeding 2 MiB buffer triggers reconfigure with headroom.
        val oversized = DecoderInputBufferPolicy.planOversizedPacket(
            payloadBytes = 3 * 1024 * 1024,
            bufferRemainingBytes = 2 * 1024 * 1024,
            currentRequiredMaxInputBytes = DecoderInputBufferPolicy.DEFAULT_MIN_MAX_INPUT_BYTES,
        )
        assertTrue(oversized.needsReconfigure)
        assertTrue(oversized.nextRequiredMaxInputBytes >= 3 * 1024 * 1024 + 256 * 1024)

        // Once already at ceiling, stops triggering infinite reconfigure loops.
        val atCeiling = DecoderInputBufferPolicy.planOversizedPacket(
            payloadBytes = 20 * 1024 * 1024,
            bufferRemainingBytes = 4 * 1024 * 1024,
            currentRequiredMaxInputBytes = DecoderInputBufferPolicy.MAX_INPUT_BYTES_CEILING,
        )
        assertFalse(atCeiling.needsReconfigure)
        assertEquals(DecoderInputBufferPolicy.MAX_INPUT_BYTES_CEILING, atCeiling.nextRequiredMaxInputBytes)

        // Primary configure failure MUST call resetCodec() before configureFallback().
        val steps = mutableListOf<String>()
        val usedFallback = DecoderInputBufferPolicy.configureWithResetFallback(
            configurePrimary = {
                steps += "primary"
                throw IllegalArgumentException("unsupported low-latency key")
            },
            resetCodec = { steps += "reset" },
            configureFallback = { steps += "fallback" },
        )
        assertTrue(usedFallback)
        assertEquals(listOf("primary", "reset", "fallback"), steps)

        // Primary configure success skips reset and fallback.
        val okSteps = mutableListOf<String>()
        val okFallback = DecoderInputBufferPolicy.configureWithResetFallback(
            configurePrimary = { okSteps += "primary" },
            resetCodec = { okSteps += "reset" },
            configureFallback = { okSteps += "fallback" },
        )
        assertFalse(okFallback)
        assertEquals(listOf("primary"), okSteps)
    }
}
