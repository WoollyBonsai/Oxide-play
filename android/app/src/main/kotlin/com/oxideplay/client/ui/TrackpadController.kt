package com.oxideplay.client.ui

import android.view.MotionEvent
import com.oxideplay.client.nativecore.HostGestureId
import com.oxideplay.client.nativecore.MouseButtons
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.roundToInt

interface TrackpadSink {
    fun sendMouseRelative(dx: Int, dy: Int, wheelX: Int, wheelY: Int, buttonsMask: Int)
    fun sendKeyboardScancode(scancode: Int, extended: Boolean, pressed: Boolean)
    fun sendHostGesture(gestureId: Int)
}

/**
 * Emulates a Windows Precision Touchpad with:
 * - 1-finger move
 * - 1-finger tap = Left click
 * - Double-tap & hold = Left-button drag
 * - 2-finger tap = Right click
 * - 2-finger drag = Smooth H/V scroll
 * - 2-finger pinch = Ctrl + wheel zoom
 * - 3-finger tap = Middle click
 * - 3-finger swipe = Task View (Up), Show Desktop (Down), Switch App Prev/Next (Left/Right)
 * - 4-finger tap = Action Center; 4-finger swipe = Desktop Left/Right, Maximize/Minimize
 */
class TrackpadController(
    private val sink: TrackpadSink,
    density: Float = 2.5f,
    private val timeProviderMs: () -> Long = { System.currentTimeMillis() },
) {
    private val touchSlopPx = 12f * density.coerceAtLeast(1f)
    private val swipeThresholdPx = 42f * density.coerceAtLeast(1f)
    private val doubleTapWindowMs = 275L
    private val tapMaxDurationMs = 260L

    private var gestureStartTimeMs = 0L
    private var lastTapUpTimeMs = 0L
    private var lastTapUpX = 0f
    private var lastTapUpY = 0f

    private var maxFingers = 0
    private var totalTravelPx = 0f
    private var draggingLeftButton = false
    private var swipeTriggered = false

    private var lastCentroidX = 0f
    private var lastCentroidY = 0f
    private var gestureStartCentroidX = 0f
    private var gestureStartCentroidY = 0f
    private var lastTwoFingerSpan = 0f
    private var scrollAccumX = 0f
    private var scrollAccumY = 0f
    private var pinchAccum = 0f

    private var heldButtonsMask = 0

    data class PointerSample(val x: Float, val y: Float)

    fun onMotionEvent(event: MotionEvent): Boolean {
        val count = event.pointerCount
        val samples = ArrayList<PointerSample>(count)
        for (i in 0 until count) {
            samples.add(PointerSample(event.getX(i), event.getY(i)))
        }
        return onTouchSamples(event.actionMasked, samples)
    }

    fun onTouchSamples(actionMasked: Int, pointers: List<PointerSample>): Boolean {
        if (pointers.isEmpty()) return true
        val (cx, cy) = centroid(pointers)
        val count = pointers.size
        val now = timeProviderMs()

        when (actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                gestureStartTimeMs = now
                maxFingers = 1
                totalTravelPx = 0f
                swipeTriggered = false
                scrollAccumX = 0f
                scrollAccumY = 0f
                pinchAccum = 0f
                lastCentroidX = cx
                lastCentroidY = cy
                gestureStartCentroidX = cx
                gestureStartCentroidY = cy

                val withinDoubleTap = (now - lastTapUpTimeMs) <= doubleTapWindowMs &&
                    hypot(cx - lastTapUpX, cy - lastTapUpY) <= touchSlopPx * 4f
                if (withinDoubleTap) {
                    draggingLeftButton = true
                    heldButtonsMask = heldButtonsMask or MouseButtons.LEFT
                    sink.sendMouseRelative(0, 0, 0, 0, heldButtonsMask)
                } else {
                    draggingLeftButton = false
                }
            }

            MotionEvent.ACTION_POINTER_DOWN -> {
                if (count > maxFingers) {
                    maxFingers = count
                }
                if (draggingLeftButton) {
                    draggingLeftButton = false
                    heldButtonsMask = heldButtonsMask and MouseButtons.LEFT.inv()
                    sink.sendMouseRelative(0, 0, 0, 0, heldButtonsMask)
                }
                lastCentroidX = cx
                lastCentroidY = cy
                gestureStartCentroidX = cx
                gestureStartCentroidY = cy
                if (count == 2) {
                    lastTwoFingerSpan = span(pointers[0], pointers[1])
                }
            }

            MotionEvent.ACTION_MOVE -> {
                val dx = cx - lastCentroidX
                val dy = cy - lastCentroidY
                totalTravelPx += hypot(dx, dy)
                lastCentroidX = cx
                lastCentroidY = cy

                when (maxFingers) {
                    1 -> {
                        val moveX = (dx * 1.45f).roundToInt()
                        val moveY = (dy * 1.45f).roundToInt()
                        if (moveX != 0 || moveY != 0) {
                            sink.sendMouseRelative(moveX, moveY, 0, 0, heldButtonsMask)
                        }
                    }

                    2 -> if (count >= 2) {
                        val currentSpan = span(pointers[0], pointers[1])
                        val deltaSpan = currentSpan - lastTwoFingerSpan
                        lastTwoFingerSpan = currentSpan
                        pinchAccum += deltaSpan

                        if (abs(pinchAccum) > swipeThresholdPx * 0.7f && abs(deltaSpan) > abs(dx) && abs(deltaSpan) > abs(dy)) {
                            val step = if (pinchAccum > 0) 1 else -1
                            pinchAccum = 0f
                            // Ctrl + Wheel Zoom
                            sink.sendKeyboardScancode(0x1D, false, true)
                            sink.sendMouseRelative(0, 0, 0, step * 120, heldButtonsMask)
                            sink.sendKeyboardScancode(0x1D, false, false)
                        } else {
                            // Natural two-finger scroll
                            scrollAccumX += dx
                            scrollAccumY += dy
                            val stepPx = touchSlopPx * 1.6f
                            var wx = 0
                            var wy = 0
                            if (abs(scrollAccumX) >= stepPx) {
                                wx = (scrollAccumX / stepPx).toInt() * 60
                                scrollAccumX %= stepPx
                            }
                            if (abs(scrollAccumY) >= stepPx) {
                                wy = (scrollAccumY / stepPx).toInt() * 60
                                scrollAccumY %= stepPx
                            }
                            if (wx != 0 || wy != 0) {
                                sink.sendMouseRelative(0, 0, wx, wy, heldButtonsMask)
                            }
                        }
                    }

                    3 -> if (!swipeTriggered) {
                        val netDx = cx - gestureStartCentroidX
                        val netDy = cy - gestureStartCentroidY
                        if (hypot(netDx, netDy) >= swipeThresholdPx) {
                            swipeTriggered = true
                            val gesture = if (abs(netDx) > abs(netDy)) {
                                if (netDx > 0) HostGestureId.SWITCH_APP_NEXT else HostGestureId.SWITCH_APP_PREV
                            } else {
                                if (netDy < 0) HostGestureId.TASK_VIEW else HostGestureId.SHOW_DESKTOP
                            }
                            sink.sendHostGesture(gesture)
                        }
                    }

                    else -> if (!swipeTriggered && maxFingers >= 4) {
                        val netDx = cx - gestureStartCentroidX
                        val netDy = cy - gestureStartCentroidY
                        if (hypot(netDx, netDy) >= swipeThresholdPx) {
                            swipeTriggered = true
                            val gesture = if (abs(netDx) > abs(netDy)) {
                                if (netDx > 0) HostGestureId.DESKTOP_RIGHT else HostGestureId.DESKTOP_LEFT
                            } else {
                                if (netDy < 0) HostGestureId.MAXIMIZE_WINDOW else HostGestureId.MINIMIZE_WINDOW
                            }
                            sink.sendHostGesture(gesture)
                        }
                    }
                }
            }

            MotionEvent.ACTION_POINTER_UP -> {
                // Re-anchor centroid cleanly for remaining fingers.
                lastCentroidX = cx
                lastCentroidY = cy
            }

            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                val duration = now - gestureStartTimeMs
                val wasTap = totalTravelPx <= touchSlopPx * 1.5f && duration <= tapMaxDurationMs

                if (draggingLeftButton) {
                    draggingLeftButton = false
                    heldButtonsMask = heldButtonsMask and MouseButtons.LEFT.inv()
                    sink.sendMouseRelative(0, 0, 0, 0, heldButtonsMask)
                    lastTapUpTimeMs = 0L
                } else if (wasTap && !swipeTriggered && actionMasked == MotionEvent.ACTION_UP) {
                    when (maxFingers) {
                        1 -> {
                            emitClick(MouseButtons.LEFT)
                            lastTapUpTimeMs = now
                            lastTapUpX = cx
                            lastTapUpY = cy
                        }
                        2 -> {
                            emitClick(MouseButtons.RIGHT)
                            lastTapUpTimeMs = 0L
                        }
                        3 -> {
                            emitClick(MouseButtons.MIDDLE)
                            lastTapUpTimeMs = 0L
                        }
                        else -> if (maxFingers >= 4) {
                            sink.sendHostGesture(HostGestureId.ACTION_CENTER)
                            lastTapUpTimeMs = 0L
                        }
                    }
                }
                maxFingers = 0
                swipeTriggered = false
            }
        }
        return true
    }

    fun releaseHeldButtons() {
        if (heldButtonsMask != 0) {
            heldButtonsMask = 0
            draggingLeftButton = false
            sink.sendMouseRelative(0, 0, 0, 0, 0)
        }
    }

    private fun emitClick(buttonBit: Int) {
        sink.sendMouseRelative(0, 0, 0, 0, heldButtonsMask or buttonBit)
        sink.sendMouseRelative(0, 0, 0, 0, heldButtonsMask)
    }

    private fun centroid(pointers: List<PointerSample>): Pair<Float, Float> {
        var sx = 0f
        var sy = 0f
        for (p in pointers) {
            sx += p.x
            sy += p.y
        }
        val n = pointers.size.coerceAtLeast(1)
        return (sx / n) to (sy / n)
    }

    private fun span(a: PointerSample, b: PointerSample): Float = hypot(a.x - b.x, a.y - b.y)
}
