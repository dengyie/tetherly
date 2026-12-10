package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Test

class LiveDragLeavePlanTest {
    @Test
    fun leaveClosesAnIdleLiveStrokeImmediately() {
        assertEquals(
            LiveDragLeavePlan.CLOSE_NOW,
            planLiveDragLeave(hasLiveStroke = true, gestureInFlight = false),
        )
    }

    @Test
    fun leaveDefersClosingUntilAnInFlightContinuedStrokeCompletes() {
        assertEquals(
            LiveDragLeavePlan.CLOSE_AFTER_CURRENT_GESTURE,
            planLiveDragLeave(hasLiveStroke = true, gestureInFlight = true),
        )
    }

    @Test
    fun leaveDoesNotCreateAReleaseStrokeWithoutAnActiveLiveStroke() {
        assertEquals(
            LiveDragLeavePlan.NONE,
            planLiveDragLeave(hasLiveStroke = false, gestureInFlight = true),
        )
    }
}
