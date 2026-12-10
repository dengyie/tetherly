package app.tetherly.pro

import android.view.KeyEvent
import android.view.MotionEvent
import android.view.InputDevice
import app.tetherly.RemoteInputCmd
import java.lang.reflect.InvocationHandler
import java.lang.reflect.Proxy
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ProInputDispatcherTest {
    private data class InjectedKey(val action: Int, val keyCode: Int)
    private data class InjectedMotion(val action: Int, val source: Int)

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
                InjectedMotion(MotionEvent.ACTION_DOWN, InputDevice.SOURCE_MOUSE),
                InjectedMotion(MotionEvent.ACTION_DOWN, InputDevice.SOURCE_TOUCHSCREEN),
                InjectedMotion(MotionEvent.ACTION_CANCEL, InputDevice.SOURCE_MOUSE),
                InjectedMotion(MotionEvent.ACTION_CANCEL, InputDevice.SOURCE_TOUCHSCREEN),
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

    private fun createService(
        motions: MutableList<InjectedMotion>,
        keys: MutableList<InjectedKey>,
        acceptInjections: Boolean = true,
        onMotion: (Int) -> Unit = {},
    ): ITetherlyProService {
        val handler = InvocationHandler { _, method, args ->
            when (method.name) {
                "injectKey" -> {
                    keys += InjectedKey(args!![1] as Int, args[2] as Int)
                    acceptInjections
                }
                "injectMotion" -> {
                    val action = args!![1] as Int
                    motions += InjectedMotion(action, args[6] as Int)
                    onMotion(action)
                    acceptInjections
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
