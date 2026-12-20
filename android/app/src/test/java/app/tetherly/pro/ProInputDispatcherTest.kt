package app.tetherly.pro

import android.os.IBinder
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.InputDevice
import app.tetherly.RemoteInputCmd
import app.tetherly.ReverseGesturePlanner
import app.tetherly.resolveLeaveCloseCoordinates
import java.lang.reflect.InvocationHandler
import java.lang.reflect.Proxy
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ProInputDispatcherTest {
    private data class InjectedKey(val action: Int, val keyCode: Int)
    private data class InjectedMotion(
        val action: Int,
        val source: Int,
        val pointerCount: Int = 1,
        val pointerIds: List<Int> = listOf(0),
        val displayId: Int = 0,
    )

    @Test
    fun leaveReleasesHeldMouseKeysAndTouches() {
        val keys = mutableListOf<InjectedKey>()
        val motions = mutableListOf<InjectedMotion>()
        val service = createService(motions, keys)

        val handled = ProInputDispatcher().dispatch(
            ctx = null,
            svc = service,
            events = listOf(
                RemoteInputCmd.Button(mask = 1, down = true),
                RemoteInputCmd.Key(code = 0x41, down = true, mods = 0),
                RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 5000, y = 5000, pressure = 1000),
                RemoteInputCmd.Leave,
            ),
            displayId = 7,
            screenWidth = 1080,
            screenHeight = 1920,
            onScreenOffChanged = {},
        )

        assertTrue(handled)
        assertEquals(
            listOf(
                InjectedKey(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_A),
                InjectedKey(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_A),
            ),
            keys,
        )
        assertEquals(
            listOf(
                InjectedMotion(MotionEvent.ACTION_DOWN, InputDevice.SOURCE_MOUSE, 1, listOf(0), 7),
                InjectedMotion(MotionEvent.ACTION_DOWN, InputDevice.SOURCE_TOUCHSCREEN, 1, listOf(0), 7),
                InjectedMotion(MotionEvent.ACTION_CANCEL, InputDevice.SOURCE_MOUSE, 1, listOf(0), 7),
                InjectedMotion(MotionEvent.ACTION_CANCEL, InputDevice.SOURCE_TOUCHSCREEN, 1, listOf(0), 7),
            ),
            motions,
        )
    }

    @Test
    fun leaveConsumesBatchWhenReleaseInjectionIsRejected() {
        val motions = mutableListOf<InjectedMotion>()
        val keys = mutableListOf<InjectedKey>()
        val service = createService(motions, keys, acceptInjections = false)

        val handled = ProInputDispatcher().dispatch(
            ctx = null,
            svc = service,
            events = listOf(
                RemoteInputCmd.Button(mask = 1, down = true),
                RemoteInputCmd.Key(code = 0x41, down = true, mods = 0),
                RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 5000, y = 5000, pressure = 1000),
                RemoteInputCmd.Leave,
            ),
            displayId = 7,
            screenWidth = 1080,
            screenHeight = 1920,
            onScreenOffChanged = {},
        )

        assertTrue("Leave must not replay an already partially injected batch via Accessibility", handled)
        assertEquals(MotionEvent.ACTION_CANCEL, motions[motions.lastIndex - 1].action)
        assertEquals(MotionEvent.ACTION_CANCEL, motions.last().action)
        assertEquals(KeyEvent.ACTION_UP, keys.last().action)
    }

    @Test
    fun releaseHeldInputsReportsRejectedTouchCancel() {
        val dispatcher = ProInputDispatcher()
        val service = createService(
            mutableListOf(),
            mutableListOf(),
            acceptInjections = false,
        )

        assertTrue(
            dispatcher.dispatch(
                ctx = null,
                svc = service,
                events = listOf(
                    RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 5000, y = 5000, pressure = 1000),
                ),
                displayId = 7,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            ),
        )

        assertFalse(dispatcher.releaseHeldInputs(service, displayId = 7, now = 10L))
    }

    @Test
    fun releaseWaitsForInFlightInputDispatch() {
        val downStarted = CountDownLatch(1)
        val finishDown = CountDownLatch(1)
        val cancelInjected = CountDownLatch(1)
        val downCompleted = AtomicBoolean(false)
        val cancelSawCompletedDown = AtomicBoolean(false)
        val service = createService(
            mutableListOf(),
            mutableListOf(),
            onMotion = { action ->
                when (action) {
                    MotionEvent.ACTION_DOWN -> {
                        downStarted.countDown()
                        finishDown.await(2, TimeUnit.SECONDS)
                        downCompleted.set(true)
                    }
                    MotionEvent.ACTION_CANCEL -> {
                        cancelSawCompletedDown.set(downCompleted.get())
                        cancelInjected.countDown()
                    }
                }
            },
        )
        val dispatcher = ProInputDispatcher()
        val dispatchThread = Thread {
            dispatcher.dispatch(
                ctx = null,
                svc = service,
                events = listOf(RemoteInputCmd.Button(mask = 1, down = true)),
                displayId = 7,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            )
        }
        dispatchThread.start()
        assertTrue("input dispatch did not reach the injected down event", downStarted.await(1, TimeUnit.SECONDS))

        val releaseStarted = CountDownLatch(1)
        val releaseFinished = CountDownLatch(1)
        val releaseThread = Thread {
            releaseStarted.countDown()
            dispatcher.releaseHeldInputs(service, displayId = 7, now = 10L)
            releaseFinished.countDown()
        }
        releaseThread.start()
        assertTrue(releaseStarted.await(1, TimeUnit.SECONDS))
        val blockDeadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(1)
        while (
            releaseThread.isAlive &&
            releaseThread.state != Thread.State.BLOCKED &&
            cancelInjected.count != 0L &&
            System.nanoTime() < blockDeadline
        ) {
            Thread.yield()
        }
        assertEquals("release must wait for the in-flight input batch", Thread.State.BLOCKED, releaseThread.state)
        assertEquals("ACTION_CANCEL must follow the in-flight ACTION_DOWN", 1L, cancelInjected.count)

        finishDown.countDown()
        dispatchThread.join(1_000)
        assertTrue("dispatch thread did not finish", !dispatchThread.isAlive)
        assertTrue("held input was not released", cancelInjected.await(1, TimeUnit.SECONDS))
        assertTrue("release thread did not finish", releaseFinished.await(1, TimeUnit.SECONDS))
        assertTrue("release raced ahead of the input injection", cancelSawCompletedDown.get())
    }

    @Test
    fun enterSupersedesOrphanedHeldInputs() {
        val motions = mutableListOf<InjectedMotion>()
        val keys = mutableListOf<InjectedKey>()
        val service = createService(motions, keys)
        val dispatcher = ProInputDispatcher()

        assertTrue(
            dispatcher.dispatch(
                ctx = null,
                svc = service,
                events = listOf(
                    RemoteInputCmd.Button(mask = 1, down = true),
                    RemoteInputCmd.Key(code = 0x41, down = true, mods = 0),
                    RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 1000, y = 1000, pressure = 1000),
                    RemoteInputCmd.Touch(pointerId = 1, action = 0, x = 2000, y = 2000, pressure = 1000),
                ),
                displayId = 7,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            ),
        )
        motions.clear()
        keys.clear()

        assertTrue(
            dispatcher.dispatch(
                ctx = null,
                svc = service,
                events = listOf(
                    RemoteInputCmd.Enter,
                    RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 3000, y = 3000, pressure = 1000),
                ),
                displayId = 7,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            ),
        )

        assertEquals(listOf(InjectedKey(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_A)), keys)
        assertEquals(
            listOf(
                InjectedMotion(MotionEvent.ACTION_CANCEL, InputDevice.SOURCE_MOUSE, 1, listOf(0), 7),
                InjectedMotion(MotionEvent.ACTION_CANCEL, InputDevice.SOURCE_TOUCHSCREEN, 2, listOf(0, 1), 7),
                InjectedMotion(MotionEvent.ACTION_DOWN, InputDevice.SOURCE_TOUCHSCREEN, 1, listOf(0), 7),
            ),
            motions,
        )
    }

    @Test
    fun binderDeathMidBatchResetsHeldStateForReconnect() {
        val motions = mutableListOf<InjectedMotion>()
        val keys = mutableListOf<InjectedKey>()
        var calls = 0
        val dyingService = createService(
            motions,
            keys,
            onMotion = {
                calls++
                if (calls == 2) throw RuntimeException("DeadObjectException")
            },
        )
        val dispatcher = ProInputDispatcher()

        val ok = dispatcher.dispatch(
            ctx = null,
            svc = dyingService,
            events = listOf(
                RemoteInputCmd.Button(mask = 1, down = true),
                RemoteInputCmd.Key(code = 0x41, down = true, mods = 0),
                RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 1000, y = 1000, pressure = 1000),
            ),
            displayId = 7,
            screenWidth = 1080,
            screenHeight = 1920,
            onScreenOffChanged = {},
        )
        assertFalse("dead binder exception must return false", ok)

        val freshMotions = mutableListOf<InjectedMotion>()
        val freshKeys = mutableListOf<InjectedKey>()
        val freshService = createService(freshMotions, freshKeys)
        assertTrue(
            dispatcher.dispatch(
                ctx = null,
                svc = freshService,
                events = listOf(
                    RemoteInputCmd.Leave,
                    RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 4000, y = 4000, pressure = 1000),
                ),
                displayId = 7,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            ),
        )
        assertTrue("reconnected service must not inherit orphaned key down", freshKeys.isEmpty())
        assertEquals(
            listOf(InjectedMotion(MotionEvent.ACTION_DOWN, InputDevice.SOURCE_TOUCHSCREEN, 1, listOf(0), 7)),
            freshMotions,
        )
    }

    @Test
    fun touchGuardsIgnoreUnknownUpAndDuplicateDown() {
        val motions = mutableListOf<InjectedMotion>()
        val service = createService(motions, mutableListOf())
        val dispatcher = ProInputDispatcher()

        assertTrue(
            dispatcher.dispatch(
                ctx = null,
                svc = service,
                events = listOf(
                    RemoteInputCmd.Touch(pointerId = 9, action = 2, x = 1000, y = 1000, pressure = 0),
                    RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 1000, y = 1000, pressure = 1000),
                    RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 1500, y = 1500, pressure = 1000),
                ),
                displayId = 0,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            ),
        )

        assertEquals(
            listOf(
                InjectedMotion(MotionEvent.ACTION_DOWN, InputDevice.SOURCE_TOUCHSCREEN, 1, listOf(0), 0),
                InjectedMotion(MotionEvent.ACTION_MOVE, InputDevice.SOURCE_TOUCHSCREEN, 1, listOf(0), 0),
            ),
            motions,
        )
    }

    @Test
    fun coordinatorReleasesVirtualDisplayInputsBeforeDestroyAndResetsOnBinderDeath() {
        val callLog = mutableListOf<String>()
        val motions = mutableListOf<InjectedMotion>()
        val keys = mutableListOf<InjectedKey>()
        val aliveFlag = AtomicBoolean(true)
        val svc1 = createService(
            motions = motions,
            keys = keys,
            binderAlive = aliveFlag,
            callLog = callLog,
            createdDisplayId = 7,
        )
        val coordinator = ProSessionCoordinator()
        coordinator.onConnected(svc1)
        assertEquals(7, coordinator.createVirtualDisplay("vd", 1080, 1920, 320, null, ""))
        assertTrue(
            coordinator.dispatchInputs(
                ctx = null,
                events = listOf(
                    RemoteInputCmd.Button(mask = 1, down = true),
                    RemoteInputCmd.Key(code = 0x41, down = true, mods = 0),
                    RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 1000, y = 1000, pressure = 1000),
                    RemoteInputCmd.Touch(pointerId = 1, action = 0, x = 2000, y = 2000, pressure = 1000),
                ),
                displayId = 7,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            ),
        )
        callLog.clear()
        coordinator.releaseVirtualDisplay(now = 42L)

        val releaseIdx = callLog.indexOf("releaseVirtualDisplay")
        assertTrue("releaseVirtualDisplay must be called", releaseIdx > 0)
        assertTrue(
            "mouse cancel on display 7 must precede releaseVirtualDisplay",
            callLog.subList(0, releaseIdx).contains("motion:7:${MotionEvent.ACTION_CANCEL}"),
        )
        assertTrue(
            "key up on display 7 must precede releaseVirtualDisplay",
            callLog.subList(0, releaseIdx).contains("key:7:${KeyEvent.ACTION_UP}"),
        )

        // Binder death triggers clean reset and reconnect starts with zero inherited held inputs.
        assertEquals(7, coordinator.createVirtualDisplay("vd2", 1080, 1920, 320, null, ""))
        assertTrue(
            coordinator.dispatchInputs(
                ctx = null,
                events = listOf(RemoteInputCmd.Key(code = 0x41, down = true, mods = 0)),
                displayId = 7,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            ),
        )
        aliveFlag.set(false)
        val binderDeadCalled = AtomicBoolean(false)
        assertFalse(
            coordinator.dispatchInputs(
                ctx = null,
                events = listOf(RemoteInputCmd.Key(code = 0x41, down = false, mods = 0)),
                displayId = 7,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
                onBinderDead = { binderDeadCalled.set(true) },
            ),
        )
        assertTrue("onBinderDead callback should fire when binder dies", binderDeadCalled.get())

        val freshMotions = mutableListOf<InjectedMotion>()
        val freshKeys = mutableListOf<InjectedKey>()
        val freshSvc = createService(freshMotions, freshKeys)
        coordinator.onConnected(freshSvc)
        assertTrue(
            coordinator.dispatchInputs(
                ctx = null,
                events = listOf(
                    RemoteInputCmd.Leave,
                    RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 5000, y = 5000, pressure = 1000),
                ),
                displayId = 0,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            ),
        )
        assertTrue("new session must inherit no held keys from dead binder", freshKeys.isEmpty())
        assertEquals(
            listOf(InjectedMotion(MotionEvent.ACTION_DOWN, InputDevice.SOURCE_TOUCHSCREEN, 1, listOf(0), 0)),
            freshMotions,
        )
    }

    @Test
    fun nonBinderDeathErrorDoesNotReplayBatchOrWipeHeldInputs() {
        val motions = mutableListOf<InjectedMotion>()
        val keys = mutableListOf<InjectedKey>()
        val aliveFlag = AtomicBoolean(true)
        var motionCount = 0
        val service = createService(
            motions = motions,
            keys = keys,
            binderAlive = aliveFlag,
            onMotion = {
                motionCount++
                if (motionCount == 1) {
                    throw IllegalStateException("window temporarily rejected injection")
                }
            },
        )
        val coordinator = ProSessionCoordinator()
        coordinator.onConnected(service)
        val binderDeadCalled = AtomicBoolean(false)

        val handled = coordinator.dispatchInputs(
            ctx = null,
            events = listOf(
                RemoteInputCmd.Button(mask = 1, down = true), // throws IllegalStateException
                RemoteInputCmd.Key(code = 0x41, down = true, mods = 0),
                RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 1000, y = 1000, pressure = 1000),
                RemoteInputCmd.Key(code = 0x41, down = false, mods = 0),
                RemoteInputCmd.Touch(pointerId = 0, action = 2, x = 1000, y = 1000, pressure = 0),
            ),
            displayId = 7,
            screenWidth = 1080,
            screenHeight = 1920,
            onScreenOffChanged = {},
            onBinderDead = { binderDeadCalled.set(true) },
        )

        assertTrue("non-binder-death error must NOT replay entire batch via Accessibility", handled)
        assertFalse("onBinderDead must NOT fire when binder is alive", binderDeadCalled.get())
        assertTrue("coordinator must remain connected on non-binder-death error", coordinator.hasService())
        assertEquals(
            listOf(
                InjectedKey(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_A),
                InjectedKey(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_A),
            ),
            keys,
        )
        assertEquals(
            listOf(
                InjectedMotion(MotionEvent.ACTION_DOWN, InputDevice.SOURCE_MOUSE, 1, listOf(0), 7),
                InjectedMotion(MotionEvent.ACTION_DOWN, InputDevice.SOURCE_TOUCHSCREEN, 1, listOf(0), 7),
                InjectedMotion(MotionEvent.ACTION_UP, InputDevice.SOURCE_TOUCHSCREEN, 1, listOf(0), 7),
            ),
            motions,
        )
    }

    @Test
    fun onBinderDeadIsInvokedStrictlyOutsideCoordinatorLock() {
        val aliveFlag = AtomicBoolean(true)
        var calls = 0
        val dyingService = createService(
            motions = mutableListOf(),
            keys = mutableListOf(),
            binderAlive = aliveFlag,
            onMotion = {
                calls++
                if (calls == 2) throw RuntimeException("DeadObjectException")
            },
        )
        val coordinator = ProSessionCoordinator()
        coordinator.onConnected(dyingService)

        val callbackRan = AtomicBoolean(false)
        val holdsCoordinatorLockInCallback = AtomicBoolean(true)
        val crossThreadCheckCompleted = AtomicBoolean(false)

        val ok = coordinator.dispatchInputs(
            ctx = null,
            events = listOf(
                RemoteInputCmd.Button(mask = 1, down = true),
                RemoteInputCmd.Touch(pointerId = 0, action = 0, x = 1000, y = 1000, pressure = 1000),
            ),
            displayId = 0,
            screenWidth = 1080,
            screenHeight = 1920,
            onScreenOffChanged = {},
            onBinderDead = {
                callbackRan.set(true)
                holdsCoordinatorLockInCallback.set(Thread.holdsLock(coordinator))
                val latch = CountDownLatch(1)
                val probe = Thread {
                    assertFalse(coordinator.hasService())
                    crossThreadCheckCompleted.set(true)
                    latch.countDown()
                }
                probe.start()
                assertTrue(
                    "coordinator lock must not be held while invoking onBinderDead",
                    latch.await(2, TimeUnit.SECONDS),
                )
            },
        )

        assertFalse(ok)
        assertTrue(callbackRan.get())
        assertFalse("onBinderDead must run outside ProSessionCoordinator lock", holdsCoordinatorLockInCallback.get())
        assertTrue(crossThreadCheckCompleted.get())
    }

    @Test
    fun unicodePasteSerializationPreservesOrderAndSuppressesClipboardEcho() {
        val trace = mutableListOf<String>()
        val inPaste = AtomicBoolean(false)
        val overlapCount = AtomicInteger(0)
        val service = createService(
            motions = mutableListOf(),
            keys = mutableListOf(),
            onInjectText = { text -> trace += "ascii:$text" },
        )
        val dispatcher = ProInputDispatcher(
            clipboardPasteHandler = { _, _, displayId, text ->
                if (!inPaste.compareAndSet(false, true)) {
                    overlapCount.incrementAndGet()
                }
                try {
                    trace += "paste:$displayId:$text"
                } finally {
                    inPaste.set(false)
                }
            },
        )

        val cmds = buildList {
            add(RemoteInputCmd.Unicode('a'.code))
            "中文".codePoints().forEach { add(RemoteInputCmd.Unicode(it)) }
            add(RemoteInputCmd.Unicode('b'.code))
            "测试".codePoints().forEach { add(RemoteInputCmd.Unicode(it)) }
        }
        assertTrue(
            dispatcher.dispatch(
                ctx = null,
                svc = service,
                events = cmds,
                displayId = 9,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            ),
        )

        assertEquals(0, overlapCount.get())
        assertEquals(
            listOf("ascii:a", "paste:9:中文", "ascii:b", "paste:9:测试"),
            trace,
        )

        ProEngineManager.markInjectedClipboardText("中文", nowMs = 1_000L)
        assertTrue(ProEngineManager.shouldSuppressClipboardEcho("中文", nowMs = 1_500L))
        assertFalse(ProEngineManager.shouldSuppressClipboardEcho("其他", nowMs = 1_500L))
        assertFalse(ProEngineManager.shouldSuppressClipboardEcho("中文", nowMs = 5_000L))
    }

    @Test
    fun deviceActionReleasesHeldMousePressBeforePerformingAction() {
        val motions = mutableListOf<InjectedMotion>()
        val keys = mutableListOf<InjectedKey>()
        val callLog = mutableListOf<String>()
        val service = createService(
            motions = motions,
            keys = keys,
            callLog = callLog,
        )
        val dispatcher = ProInputDispatcher()

        val handled = dispatcher.dispatch(
            ctx = null,
            svc = service,
            events = listOf(
                RemoteInputCmd.Button(mask = 1, down = true),
                RemoteInputCmd.DeviceAction(action = 1),
                RemoteInputCmd.Move(x = 5000, y = 5000),
            ),
            displayId = 7,
            screenWidth = 1080,
            screenHeight = 1920,
            onScreenOffChanged = {},
        )

        assertTrue(handled)
        assertEquals(
            listOf(
                InjectedMotion(MotionEvent.ACTION_DOWN, InputDevice.SOURCE_MOUSE, 1, listOf(0), 7),
                InjectedMotion(MotionEvent.ACTION_CANCEL, InputDevice.SOURCE_MOUSE, 1, listOf(0), 7),
                InjectedMotion(MotionEvent.ACTION_HOVER_MOVE, InputDevice.SOURCE_MOUSE, 1, listOf(0), 7),
            ),
            motions,
        )
        assertEquals(
            listOf(
                "motion:7:${MotionEvent.ACTION_DOWN}",
                "motion:7:${MotionEvent.ACTION_CANCEL}",
                "deviceAction:7:1",
                "motion:7:${MotionEvent.ACTION_HOVER_MOVE}",
            ),
            callLog,
        )
    }

    @Test
    fun deviceActionReleasesHeldKeyBeforePerformingAction() {
        val motions = mutableListOf<InjectedMotion>()
        val keys = mutableListOf<InjectedKey>()
        val callLog = mutableListOf<String>()
        val service = createService(
            motions = motions,
            keys = keys,
            callLog = callLog,
        )
        val dispatcher = ProInputDispatcher()

        val handled = dispatcher.dispatch(
            ctx = null,
            svc = service,
            events = listOf(
                RemoteInputCmd.Key(code = 0x41, down = true, mods = 0),
                RemoteInputCmd.DeviceAction(action = 1),
            ),
            displayId = 7,
            screenWidth = 1080,
            screenHeight = 1920,
            onScreenOffChanged = {},
        )

        assertTrue(handled)
        assertEquals(
            listOf(
                InjectedKey(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_A),
                InjectedKey(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_A),
            ),
            keys,
        )
        assertEquals(
            listOf(
                "key:7:${KeyEvent.ACTION_DOWN}",
                "key:7:${KeyEvent.ACTION_UP}",
                "deviceAction:7:1",
            ),
            callLog,
        )
    }

    @Test
    fun lockScreenDeviceActionClearsScreenPowerOffState() {
        val screenPowerOff = AtomicBoolean(true)
        val service = createService(
            motions = mutableListOf(),
            keys = mutableListOf(),
            screenPowerOffState = screenPowerOff,
        )
        val dispatcher = ProInputDispatcher()
        val offChanges = mutableListOf<Boolean>()

        val handled = dispatcher.dispatch(
            ctx = null,
            svc = service,
            events = listOf(RemoteInputCmd.DeviceAction(action = 10)),
            displayId = 0,
            screenWidth = 1080,
            screenHeight = 1920,
            onScreenOffChanged = { offChanges += it },
        )

        assertTrue(handled)
        assertFalse(screenPowerOff.get())
        assertEquals(listOf(false), offChanges)
    }

    @Test
    fun computeMotionPointerPressureZeroesOnlyLiftingPointerAndHoverOrCancel() {
        val pointer0Up = MotionEvent.ACTION_POINTER_UP or (0 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
        assertEquals(0f, computeMotionPointerPressure(pointer0Up, pointerIndex = 0), 0f)
        assertEquals(1f, computeMotionPointerPressure(pointer0Up, pointerIndex = 1), 0f)

        val pointer1Up = MotionEvent.ACTION_POINTER_UP or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
        assertEquals(1f, computeMotionPointerPressure(pointer1Up, pointerIndex = 0), 0f)
        assertEquals(0f, computeMotionPointerPressure(pointer1Up, pointerIndex = 1), 0f)

        assertEquals(0f, computeMotionPointerPressure(MotionEvent.ACTION_UP, pointerIndex = 0), 0f)
        assertEquals(0f, computeMotionPointerPressure(MotionEvent.ACTION_CANCEL, pointerIndex = 0), 0f)
        assertEquals(0f, computeMotionPointerPressure(MotionEvent.ACTION_HOVER_MOVE, pointerIndex = 0), 0f)
        assertEquals(0f, computeMotionPointerPressure(MotionEvent.ACTION_HOVER_ENTER, pointerIndex = 0), 0f)
        assertEquals(0f, computeMotionPointerPressure(MotionEvent.ACTION_HOVER_EXIT, pointerIndex = 0), 0f)
        assertEquals(1f, computeMotionPointerPressure(MotionEvent.ACTION_DOWN, pointerIndex = 0), 0f)
        assertEquals(1f, computeMotionPointerPressure(MotionEvent.ACTION_MOVE, pointerIndex = 0), 0f)
        assertEquals(
            1f,
            computeMotionPointerPressure(
                MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
                pointerIndex = 1,
            ),
            0f,
        )
    }

    @Test
    fun coordinatorIsReadyDoesNotBlockDuringSlowClipboardPaste() {
        val service = createService(mutableListOf(), mutableListOf())
        val pasteEntered = CountDownLatch(1)
        val allowPasteFinish = CountDownLatch(1)
        val dispatcher = ProInputDispatcher(
            clipboardPasteHandler = { _, _, _, _ ->
                pasteEntered.countDown()
                allowPasteFinish.await(3, TimeUnit.SECONDS)
            },
        )
        val coordinator = ProSessionCoordinator(dispatcher)
        coordinator.onConnected(service)

        val dispatchOk = AtomicBoolean(false)
        val dispatchThread = Thread {
            val ok = coordinator.dispatchInputs(
                ctx = null,
                events = listOf(RemoteInputCmd.Unicode('中'.code)),
                displayId = 7,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            )
            dispatchOk.set(ok)
        }
        dispatchThread.start()
        assertTrue("clipboard paste handler did not start", pasteEntered.await(2, TimeUnit.SECONDS))

        val probeDone = CountDownLatch(1)
        val readyObserved = AtomicBoolean(false)
        val hasServiceObserved = AtomicBoolean(false)
        val sameServiceObserved = AtomicBoolean(false)
        val probeThread = Thread {
            readyObserved.set(coordinator.isReady())
            hasServiceObserved.set(coordinator.hasService())
            sameServiceObserved.set(coordinator.currentService() === service)
            probeDone.countDown()
        }
        probeThread.start()
        assertTrue(
            "isReady()/hasService()/currentService() must not block on coordinator lock during paste",
            probeDone.await(1, TimeUnit.SECONDS),
        )
        assertTrue(readyObserved.get())
        assertTrue(hasServiceObserved.get())
        assertTrue(sameServiceObserved.get())

        allowPasteFinish.countDown()
        dispatchThread.join(2_000)
        assertFalse(dispatchThread.isAlive)
        assertTrue(dispatchOk.get())
    }

    @Test
    fun resolveLeaveCloseCoordinatesUsesDragLastForTouchAndCursorForMouse() {
        assertEquals(
            120f to 340f,
            resolveLeaveCloseCoordinates(
                touchActive = true,
                dragLastX = 120f,
                dragLastY = 340f,
                cursorX = 800f,
                cursorY = 900f,
            ),
        )
        assertEquals(
            800f to 900f,
            resolveLeaveCloseCoordinates(
                touchActive = false,
                dragLastX = 120f,
                dragLastY = 340f,
                cursorX = 800f,
                cursorY = 900f,
            ),
        )
    }

    @Test
    fun failedInjectTextFallsBackToClipboardPasteAndSideButtonsAlign() {
        val callLog = mutableListOf<String>()
        val pasted = mutableListOf<String>()
        val service = createService(
            motions = mutableListOf(),
            keys = mutableListOf(),
            acceptInjections = false,
            callLog = callLog,
        )
        val dispatcher = ProInputDispatcher(
            clipboardPasteHandler = { _, _, displayId, text ->
                pasted += "$displayId:$text"
            },
        )

        val handled = dispatcher.dispatch(
            ctx = null,
            svc = service,
            events = listOf(
                RemoteInputCmd.Unicode('a'.code),
                RemoteInputCmd.Button(mask = 8, down = true),
                RemoteInputCmd.Button(mask = 16, down = true),
            ),
            displayId = 5,
            screenWidth = 1080,
            screenHeight = 1920,
            onScreenOffChanged = {},
        )

        assertTrue(handled)
        assertEquals(listOf("5:a"), pasted)
        assertEquals(
            listOf(
                "deviceAction:5:${ReverseGesturePlanner.DEVICE_ACTION_RECENTS}",
                "deviceAction:5:${ReverseGesturePlanner.DEVICE_ACTION_NOTIFICATIONS}",
            ),
            callLog,
        )
    }

    @Test
    fun launchAppWithRetryRetriesOnceWithBackoffAndStopsWhenDisplayChanges() {
        val attempts = AtomicInteger(0)
        val slept = mutableListOf<Long>()
        val handler = InvocationHandler { _, method, args ->
            when (method.name) {
                "asBinder" -> createService(mutableListOf(), mutableListOf()).asBinder()
                "createVirtualDisplay" -> 9
                "launchAppOnDisplay" -> {
                    if (args?.getOrNull(1) == "com.android.chrome") {
                        attempts.incrementAndGet() >= 2
                    } else {
                        true
                    }
                }
                else -> when (method.returnType) {
                    java.lang.Boolean.TYPE -> true
                    java.lang.Integer.TYPE -> 0
                    else -> null
                }
            }
        }
        val svc = Proxy.newProxyInstance(
            ITetherlyProService::class.java.classLoader,
            arrayOf(ITetherlyProService::class.java),
            handler,
        ) as ITetherlyProService

        val coordinator = ProSessionCoordinator()
        coordinator.onConnected(svc)
        assertEquals(9, coordinator.createVirtualDisplay("vd", 1080, 1920, 320, null, ""))

        assertTrue(
            coordinator.launchAppWithRetry(
                svc = svc,
                displayId = 9,
                launchPackage = "com.android.chrome",
                maxAttempts = 2,
                backoffMs = 200L,
                sleepFn = { ms -> slept += ms },
            ),
        )
        assertEquals(2, attempts.get())
        assertEquals(listOf(200L), slept)

        // Wrong displayId -> returns false immediately without calling launchAppOnDisplay.
        assertFalse(
            coordinator.launchAppWithRetry(
                svc = svc,
                displayId = 999,
                launchPackage = "com.android.chrome",
            ),
        )
    }

    @Test
    fun proEngineStatusPolicyVerifiesPingAndDistinguishesMissingVsStoppedShizuku() {
        assertTrue(ProEngineStatusPolicy.shizukuUnavailableMessage(shizukuInstalled = false).contains("未安装 Shizuku"))
        assertTrue(ProEngineStatusPolicy.shizukuUnavailableMessage(shizukuInstalled = true).contains("未启动"))

        assertFalse(ProEngineStatusPolicy.verifyPing(null).ok)

        val okSvc = createPingService { "ok:api=35" }
        val okRes = ProEngineStatusPolicy.verifyPing(okSvc)
        assertTrue(okRes.ok)
        assertEquals("ok:api=35", okRes.detail)

        val badSvc = createPingService { "err:not ready" }
        assertFalse(ProEngineStatusPolicy.verifyPing(badSvc).ok)

        val blankSvc = createPingService { "   " }
        assertFalse(ProEngineStatusPolicy.verifyPing(blankSvc).ok)

        val throwingSvc = createPingService { throw android.os.RemoteException("binder died") }
        assertFalse(ProEngineStatusPolicy.verifyPing(throwingSvc).ok)
    }

    @Test
    fun coordinatorTeardownDoesNotBlockDuringSlowDeviceActionOrClipboardPaste() {
        val deviceActionEntered = CountDownLatch(1)
        val allowDeviceActionFinish = CountDownLatch(1)
        val callLog = mutableListOf<String>()
        val service = createService(
            motions = mutableListOf(),
            keys = mutableListOf(),
            callLog = callLog,
            createdDisplayId = 11,
            onDeviceAction = {
                deviceActionEntered.countDown()
                allowDeviceActionFinish.await(3, TimeUnit.SECONDS)
            },
        )
        val coordinator = ProSessionCoordinator()
        coordinator.onConnected(service)
        assertEquals(11, coordinator.createVirtualDisplay("vd", 1080, 1920, 320, null, ""))

        val dispatchDone = CountDownLatch(1)
        val dispatchThread = Thread {
            coordinator.dispatchInputs(
                ctx = null,
                events = listOf(RemoteInputCmd.DeviceAction(action = 4)), // slow shell cmd statusbar
                displayId = 11,
                screenWidth = 1080,
                screenHeight = 1920,
                onScreenOffChanged = {},
            )
            dispatchDone.countDown()
        }
        dispatchThread.start()
        assertTrue("slow performDeviceAction did not start", deviceActionEntered.await(2, TimeUnit.SECONDS))

        // Main-thread teardown (releaseVirtualDisplay / releaseHeldInputs) must return immediately without ANR!
        val teardownDone = CountDownLatch(1)
        val teardownThread = Thread {
            coordinator.releaseHeldInputs(displayId = 11, now = 99L)
            coordinator.releaseVirtualDisplay(now = 100L)
            teardownDone.countDown()
        }
        teardownThread.start()
        assertTrue(
            "releaseVirtualDisplay() must not block on slow Binder shell RPC",
            teardownDone.await(1, TimeUnit.SECONDS),
        )
        assertTrue("releaseVirtualDisplay RPC should have completed immediately", callLog.contains("releaseVirtualDisplay"))

        allowDeviceActionFinish.countDown()
        assertTrue(dispatchDone.await(2, TimeUnit.SECONDS))
    }

    @Test
    fun proServiceHeldInputTrackerDrainsHeldMouseTouchesAndKeysForClientDeathCleanup() {
        val tracker = ProServiceHeldInputTracker()
        tracker.recordMotion(
            displayId = 0,
            action = MotionEvent.ACTION_DOWN,
            pointerCount = 1,
            pointerIds = intArrayOf(0),
            xs = floatArrayOf(120f),
            ys = floatArrayOf(240f),
            source = InputDevice.SOURCE_MOUSE,
            downTimeMs = 10L,
        )
        tracker.recordMotion(
            displayId = 7,
            action = MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
            pointerCount = 2,
            pointerIds = intArrayOf(0, 1),
            xs = floatArrayOf(10f, 20f),
            ys = floatArrayOf(30f, 40f),
            source = InputDevice.SOURCE_TOUCHSCREEN,
            downTimeMs = 20L,
        )
        // Lifting pointer 0 leaves pointer 1 still active.
        tracker.recordMotion(
            displayId = 7,
            action = MotionEvent.ACTION_POINTER_UP or (0 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
            pointerCount = 2,
            pointerIds = intArrayOf(0, 1),
            xs = floatArrayOf(10f, 20f),
            ys = floatArrayOf(30f, 40f),
            source = InputDevice.SOURCE_TOUCHSCREEN,
            downTimeMs = 20L,
        )
        tracker.recordKey(displayId = 7, action = KeyEvent.ACTION_DOWN, keyCode = KeyEvent.KEYCODE_A, downTimeMs = 30L)
        tracker.recordKey(displayId = 7, action = KeyEvent.ACTION_DOWN, keyCode = KeyEvent.KEYCODE_B, downTimeMs = 35L)
        tracker.recordKey(displayId = 7, action = KeyEvent.ACTION_UP, keyCode = KeyEvent.KEYCODE_B, downTimeMs = 35L)

        val drained = tracker.drainAll()
        assertEquals(1, drained.mice.size)
        assertEquals(0, drained.mice[0].displayId)
        assertEquals(120f, drained.mice[0].x, 0f)
        assertEquals(240f, drained.mice[0].y, 0f)

        assertEquals(1, drained.touches.size)
        assertEquals(7, drained.touches[0].displayId)
        assertEquals(listOf(1), drained.touches[0].pointerIds.toList())

        assertEquals(1, drained.keys.size)
        assertEquals(KeyEvent.KEYCODE_A, drained.keys[0].keyCode)

        // Second drain must be empty.
        val emptyDrain = tracker.drainAll()
        assertTrue(emptyDrain.mice.isEmpty())
        assertTrue(emptyDrain.touches.isEmpty())
        assertTrue(emptyDrain.keys.isEmpty())
    }

    private fun createPingService(onPing: () -> String): ITetherlyProService {
        return Proxy.newProxyInstance(
            ITetherlyProService::class.java.classLoader,
            arrayOf(ITetherlyProService::class.java),
        ) { _, method, _ ->
            when (method.name) {
                "ping" -> onPing()
                else -> when (method.returnType) {
                    java.lang.Boolean.TYPE -> false
                    java.lang.Integer.TYPE -> 0
                    else -> null
                }
            }
        } as ITetherlyProService
    }

    private fun createService(
        motions: MutableList<InjectedMotion>,
        keys: MutableList<InjectedKey>,
        acceptInjections: Boolean = true,
        onMotion: (Int) -> Unit = {},
        onInjectText: (String) -> Unit = {},
        onDeviceAction: (Int) -> Unit = {},
        binderAlive: AtomicBoolean = AtomicBoolean(true),
        callLog: MutableList<String>? = null,
        createdDisplayId: Int = 0,
        screenPowerOffState: AtomicBoolean = AtomicBoolean(false),
    ): ITetherlyProService {
        val binderProxy = Proxy.newProxyInstance(
            IBinder::class.java.classLoader,
            arrayOf(IBinder::class.java),
        ) { _, method, _ ->
            when (method.name) {
                "isBinderAlive", "pingBinder" -> binderAlive.get()
                else -> when (method.returnType) {
                    java.lang.Boolean.TYPE -> false
                    java.lang.Integer.TYPE -> 0
                    else -> null
                }
            }
        } as IBinder
        val handler = InvocationHandler { _, method, args ->
            when (method.name) {
                "asBinder" -> binderProxy
                "createVirtualDisplay" -> {
                    callLog?.add("createVirtualDisplay")
                    createdDisplayId
                }
                "releaseVirtualDisplay" -> {
                    callLog?.add("releaseVirtualDisplay")
                    Unit
                }
                "injectKey" -> {
                    val did = args!![0] as Int
                    val action = args[1] as Int
                    callLog?.add("key:$did:$action")
                    keys += InjectedKey(action, args[2] as Int)
                    acceptInjections
                }
                "injectMotion" -> {
                    val displayId = args!![0] as Int
                    val action = args[1] as Int
                    val count = args[2] as Int
                    val ids = (args[3] as IntArray).take(count)
                    callLog?.add("motion:$displayId:$action")
                    motions += InjectedMotion(action, args[6] as Int, count, ids, displayId)
                    onMotion(action)
                    acceptInjections
                }
                "injectText" -> {
                    val text = args!![1] as String
                    onInjectText(text)
                    acceptInjections
                }
                "isScreenPowerOff" -> screenPowerOffState.get()
                "performDeviceAction" -> {
                    val did = args!![0] as Int
                    val action = args[1] as Int
                    callLog?.add("deviceAction:$did:$action")
                    onDeviceAction(action)
                    when (action) {
                        6 -> screenPowerOffState.set(!screenPowerOffState.get())
                        10 -> screenPowerOffState.set(false)
                    }
                    true
                }
                else -> when (method.returnType) {
                    java.lang.Boolean.TYPE -> true
                    java.lang.Integer.TYPE -> 0
                    String::class.java -> "ok"
                    else -> null
                }
            }
        }
        return Proxy.newProxyInstance(
            ITetherlyProService::class.java.classLoader,
            arrayOf(ITetherlyProService::class.java),
            handler,
        ) as ITetherlyProService
    }
}
