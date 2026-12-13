package com.oxideplay.client.ui

import android.view.MotionEvent
import com.oxideplay.client.nativecore.HostGestureId
import com.oxideplay.client.nativecore.MouseButtons
import com.oxideplay.client.ui.TrackpadController.PointerSample
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

private class RecordingTrackpadSink : TrackpadSink {
    data class MouseEvt(val dx: Int, val dy: Int, val wx: Int, val wy: Int, val buttons: Int)
    data class KeyEvt(val sc: Int, val ext: Boolean, val down: Boolean)

    val mouseEvents = mutableListOf<MouseEvt>()
    val keyEvents = mutableListOf<KeyEvt>()
    val gestures = mutableListOf<Int>()

    override fun sendMouseRelative(dx: Int, dy: Int, wheelX: Int, wheelY: Int, buttonsMask: Int) {
        mouseEvents.add(MouseEvt(dx, dy, wheelX, wheelY, buttonsMask))
    }

    override fun sendKeyboardScancode(scancode: Int, extended: Boolean, pressed: Boolean) {
        keyEvents.add(KeyEvt(scancode, extended, pressed))
    }

    override fun sendHostGesture(gestureId: Int) {
        gestures.add(gestureId)
    }
}

class TrackpadControllerTest {
    @Test
    fun singleTapProducesLeftClickAndTwoFingerTapProducesRightClick() {
        var now = 1000L
        val sink = RecordingTrackpadSink()
        val pad = TrackpadController(sink, density = 2f) { now }

        pad.onTouchSamples(MotionEvent.ACTION_DOWN, listOf(PointerSample(100f, 100f)))
        now += 60L
        pad.onTouchSamples(MotionEvent.ACTION_UP, listOf(PointerSample(102f, 101f)))

        assertEquals(2, sink.mouseEvents.size)
        assertEquals(MouseButtons.LEFT, sink.mouseEvents[0].buttons)
        assertEquals(0, sink.mouseEvents[1].buttons)

        sink.mouseEvents.clear()
        now += 500L
        pad.onTouchSamples(MotionEvent.ACTION_DOWN, listOf(PointerSample(100f, 100f)))
        pad.onTouchSamples(MotionEvent.ACTION_POINTER_DOWN, listOf(PointerSample(100f, 100f), PointerSample(160f, 100f)))
        now += 70L
        pad.onTouchSamples(MotionEvent.ACTION_UP, listOf(PointerSample(101f, 100f)))

        assertEquals(2, sink.mouseEvents.size)
        assertEquals(MouseButtons.RIGHT, sink.mouseEvents[0].buttons)
        assertEquals(0, sink.mouseEvents[1].buttons)
    }

    @Test
    fun doubleTapAndHoldDragsWithLeftButtonPressedUntilRelease() {
        var now = 2000L
        val sink = RecordingTrackpadSink()
        val pad = TrackpadController(sink, density = 2f) { now }

        pad.onTouchSamples(MotionEvent.ACTION_DOWN, listOf(PointerSample(200f, 200f)))
        now += 50L
        pad.onTouchSamples(MotionEvent.ACTION_UP, listOf(PointerSample(200f, 200f)))

        sink.mouseEvents.clear()
        now += 120L
        pad.onTouchSamples(MotionEvent.ACTION_DOWN, listOf(PointerSample(205f, 202f)))
        now += 80L
        pad.onTouchSamples(MotionEvent.ACTION_MOVE, listOf(PointerSample(260f, 220f)))
        now += 40L
        pad.onTouchSamples(MotionEvent.ACTION_UP, listOf(PointerSample(260f, 220f)))

        assertTrue(sink.mouseEvents.any { it.buttons == MouseButtons.LEFT && it.dx > 0 })
        assertEquals(0, sink.mouseEvents.last().buttons)
    }

    @Test
    fun threeAndFourFingerGesturesTriggerWindowsChords() {
        var now = 5000L
        val sink = RecordingTrackpadSink()
        val pad = TrackpadController(sink, density = 2f) { now }

        // 3-finger swipe up -> Task View
        pad.onTouchSamples(MotionEvent.ACTION_DOWN, listOf(PointerSample(300f, 400f)))
        pad.onTouchSamples(
            MotionEvent.ACTION_POINTER_DOWN,
            listOf(PointerSample(250f, 400f), PointerSample(300f, 400f), PointerSample(350f, 400f)),
        )
        now += 50L
        pad.onTouchSamples(
            MotionEvent.ACTION_MOVE,
            listOf(PointerSample(250f, 260f), PointerSample(300f, 260f), PointerSample(350f, 260f)),
        )
        pad.onTouchSamples(MotionEvent.ACTION_UP, listOf(PointerSample(300f, 260f)))
        assertEquals(listOf(HostGestureId.TASK_VIEW), sink.gestures)

        // 4-finger swipe right -> Desktop Right
        sink.gestures.clear()
        now += 500L
        pad.onTouchSamples(MotionEvent.ACTION_DOWN, listOf(PointerSample(200f, 300f)))
        pad.onTouchSamples(
            MotionEvent.ACTION_POINTER_DOWN,
            listOf(
                PointerSample(150f, 300f),
                PointerSample(200f, 300f),
                PointerSample(250f, 300f),
                PointerSample(300f, 300f),
            ),
        )
        now += 50L
        pad.onTouchSamples(
            MotionEvent.ACTION_MOVE,
            listOf(
                PointerSample(280f, 300f),
                PointerSample(330f, 300f),
                PointerSample(380f, 300f),
                PointerSample(430f, 300f),
            ),
        )
        pad.onTouchSamples(MotionEvent.ACTION_UP, listOf(PointerSample(430f, 300f)))
        assertEquals(listOf(HostGestureId.DESKTOP_RIGHT), sink.gestures)
    }
}
