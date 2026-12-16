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
}
