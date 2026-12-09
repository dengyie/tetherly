package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ReverseGesturePlannerTest {
    @Test
    fun clickWithTrailingIdenticalMovePlansAtomicTap() {
        val plan = ReverseGesturePlanner.planLeftMouseRelease(
            downX = 500f,
            downY = 900f,
            endX = 502f,
            endY = 901f,
            rawPoints = listOf(PointPx(500f, 900f), PointPx(502f, 901f)),
            elapsedMs = 45L,
            liveDragActive = false,
        )
        assertTrue(plan is PlannedMouseRelease.Tap)
        val tap = plan as PlannedMouseRelease.Tap
        assertEquals(501f, tap.x, 0.1f)
        assertEquals(900.5f, tap.y, 0.1f)
        assertEquals(ReverseGesturePlanner.TAP_DURATION_MS, tap.durationMs)
    }

    @Test
    fun quickSwipePlansAtomicMultiPointSwipeWithFlingDuration() {
        val raw = listOf(
            PointPx(540f, 1800f),
            PointPx(540f, 1500f),
            PointPx(540f, 1100f),
            PointPx(540f, 700f),
        )
        val plan = ReverseGesturePlanner.planLeftMouseRelease(
            downX = 540f,
            downY = 1800f,
            endX = 540f,
            endY = 700f,
            rawPoints = raw,
            elapsedMs = 150L,
            liveDragActive = false,
        )
        assertTrue(plan is PlannedMouseRelease.Swipe)
        val swipe = plan as PlannedMouseRelease.Swipe
        assertEquals(4, swipe.points.size)
        assertEquals(150L, swipe.durationMs)
    }

    @Test
    fun liveDragAlwaysPlansCloseLiveDrag() {
        val plan = ReverseGesturePlanner.planLeftMouseRelease(
            downX = 100f,
            downY = 100f,
            endX = 500f,
            endY = 600f,
            rawPoints = emptyList(),
            elapsedMs = 800L,
            liveDragActive = true,
        )
        assertEquals(PlannedMouseRelease.CloseLiveDrag, plan)
    }

    @Test
    fun wheelSwipeScalesToScreenHeight() {
        val single = ReverseGesturePlanner.computeWheelSwipe(
            cursorX = 540f,
            cursorY = 1200f,
            dx = 0,
            dy = -1,
            screenW = 1080,
            screenH = 2400,
        )
        assertNotNull(single)
        val s1 = single!!
        val dist1 = s1.startY - s1.endY
        assertTrue("Expected gentle single-detent scroll (~108px), got $dist1", dist1 in 90f..140f)
        assertTrue(
            "Expected gentle wheel duration",
            s1.durationMs in ReverseGesturePlanner.WHEEL_DURATION_MS..ReverseGesturePlanner.WHEEL_MAX_DURATION_MS,
        )

        val doubleStep = ReverseGesturePlanner.computeWheelSwipe(
            cursorX = 540f,
            cursorY = 1200f,
            dx = 0,
            dy = -2,
            screenW = 1080,
            screenH = 2400,
        )
        assertNotNull(doubleStep)
        val s2 = doubleStep!!
        val dist2 = s2.startY - s2.endY
        assertTrue("Expected 2-detent scroll (~216px), got $dist2", dist2 in 180f..260f)
        assertTrue(
            "Expected scaled wheel duration",
            s2.durationMs in ReverseGesturePlanner.WHEEL_DURATION_MS..ReverseGesturePlanner.WHEEL_MAX_DURATION_MS,
        )
        assertNull(ReverseGesturePlanner.computeWheelSwipe(540f, 1200f, 0, 0, 1080, 2400))
    }

    @Test
    fun fastFlickClampsToMinimumSwipeDurationAndSmallJitterStaysTap() {
        val fastPlan = ReverseGesturePlanner.planLeftMouseRelease(
            downX = 540f,
            downY = 1600f,
            endX = 540f,
            endY = 1000f,
            rawPoints = listOf(PointPx(540f, 1600f), PointPx(540f, 1300f), PointPx(540f, 1000f)),
            elapsedMs = 50L,
            liveDragActive = false,
        )
        assertTrue(fastPlan is PlannedMouseRelease.Swipe)
        assertEquals(ReverseGesturePlanner.SWIPE_MIN_MS, (fastPlan as PlannedMouseRelease.Swipe).durationMs)

        val jitterPlan = ReverseGesturePlanner.planLeftMouseRelease(
            downX = 540f,
            downY = 1200f,
            endX = 540f,
            endY = 1214f,
            rawPoints = listOf(PointPx(540f, 1200f), PointPx(540f, 1214f)),
            elapsedMs = 60L,
            liveDragActive = false,
        )
        assertTrue(jitterPlan is PlannedMouseRelease.Tap)
    }

    @Test
    fun pinchMultiTouchBatchPreservesBothFingers() {
        val p0 = TouchPointerTrajectory(
            pointerId = 0,
            points = listOf(PointPx(400f, 1000f), PointPx(300f, 900f), PointPx(200f, 800f)),
            durationMs = 180L,
        )
        val p1 = TouchPointerTrajectory(
            pointerId = 1,
            points = listOf(PointPx(680f, 1400f), PointPx(780f, 1500f), PointPx(880f, 1600f)),
            durationMs = 180L,
        )
        val planned = ReverseGesturePlanner.planTouchGestureBatch(listOf(p0, p1))
        assertEquals(2, planned.size)
        assertEquals(0, planned[0].pointerId)
        assertEquals(1, planned[1].pointerId)
        assertEquals(180L, planned[0].durationMs)
        assertEquals(180L, planned[1].durationMs)
    }

    @Test
    fun asciiCharToWinVkMapsLettersDigitsAndShiftedSymbols() {
        assertEquals(0x43 to false, asciiCharToWinVk('c'))
        assertEquals(0x43 to true, asciiCharToWinVk('C'))
        assertEquals(0x31 to false, asciiCharToWinVk('1'))
        assertEquals(0x32 to true, asciiCharToWinVk('@'))
        assertEquals(0x20 to false, asciiCharToWinVk(' '))
        assertEquals(0x0D to false, asciiCharToWinVk('\n'))
        assertNull(asciiCharToWinVk('中'))
    }
}
