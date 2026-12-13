package com.oxideplay.client.ui

import android.view.MotionEvent
import com.oxideplay.client.data.DisplayScalingHelper
import com.oxideplay.client.data.VideoViewportRect
import com.oxideplay.client.nativecore.PenFlags
import com.oxideplay.client.nativecore.TouchPhase
import kotlin.math.cos
import kotlin.math.roundToInt
import kotlin.math.sin

interface TouchPenSink {
    fun sendTouchFrame(ids: IntArray, xsNorm: IntArray, ysNorm: IntArray, phases: IntArray)
    fun sendPenFrame(
        xNorm: Int,
        yNorm: Int,
        pressure: Int,
        tiltX: Int,
        tiltY: Int,
        flags: Int,
    )
}

/**
 * Dispatches multi-finger Windows touch injection (`InjectTouchInput`) and Windows Ink
 * (`PT_PEN` pressure + tilt + barrel + eraser) from Android MotionEvents.
 */
class TouchPenHandler(
    private val sink: TouchPenSink,
) {
    fun handleMotionEvent(
        event: MotionEvent,
        viewport: VideoViewportRect,
        forceInkForTouch: Boolean = false,
    ): Boolean {
        val action = event.actionMasked
        val toolType = if (event.pointerCount > 0) event.getToolType(0) else MotionEvent.TOOL_TYPE_UNKNOWN
        val isStylus = toolType == MotionEvent.TOOL_TYPE_STYLUS ||
            toolType == MotionEvent.TOOL_TYPE_ERASER ||
            (forceInkForTouch && event.pointerCount == 1)

        if (isStylus) {
            return dispatchPenEvent(event, toolType, viewport)
        }
        return dispatchTouchEvent(event, viewport)
    }

    private fun dispatchPenEvent(
        event: MotionEvent,
        toolType: Int,
        viewport: VideoViewportRect,
    ): Boolean {
        val action = event.actionMasked
        val (nx, ny) = DisplayScalingHelper.viewToNormalized(event.x, event.y, viewport)
        val rawPressure = event.pressure.coerceIn(0f, 1f)
        val pressure1024 = (rawPressure * 1024f).roundToInt().coerceIn(0, 1024)

        val tiltRad = event.getAxisValue(MotionEvent.AXIS_TILT).coerceIn(0f, (Math.PI / 2).toFloat())
        val orientRad = event.getAxisValue(MotionEvent.AXIS_ORIENTATION)
        val tiltDeg = Math.toDegrees(tiltRad.toDouble())
        val tiltX = (sin(orientRad.toDouble()) * tiltDeg).roundToInt().coerceIn(-90, 90)
        val tiltY = (-cos(orientRad.toDouble()) * tiltDeg).roundToInt().coerceIn(-90, 90)

        var flags = 0
        if ((event.buttonState and MotionEvent.BUTTON_STYLUS_PRIMARY) != 0) {
            flags = flags or PenFlags.BARREL
        }
        if (toolType == MotionEvent.TOOL_TYPE_ERASER || (event.buttonState and MotionEvent.BUTTON_STYLUS_SECONDARY) != 0) {
            flags = flags or PenFlags.ERASER
        }

        when (action) {
            MotionEvent.ACTION_HOVER_ENTER,
            MotionEvent.ACTION_HOVER_MOVE -> {
                flags = flags or PenFlags.IN_RANGE
            }
            MotionEvent.ACTION_HOVER_EXIT -> {
                flags = flags or PenFlags.UP
            }
            MotionEvent.ACTION_DOWN,
            MotionEvent.ACTION_MOVE -> {
                flags = flags or PenFlags.IN_RANGE or PenFlags.IN_CONTACT
            }
            MotionEvent.ACTION_UP,
            MotionEvent.ACTION_CANCEL -> {
                flags = flags or PenFlags.UP
            }
            else -> return false
        }

        sink.sendPenFrame(
            xNorm = nx,
            yNorm = ny,
            pressure = if ((flags and PenFlags.IN_CONTACT) != 0) pressure1024.coerceAtLeast(1) else 0,
            tiltX = tiltX,
            tiltY = tiltY,
            flags = flags,
        )
        return true
    }

    private fun dispatchTouchEvent(
        event: MotionEvent,
        viewport: VideoViewportRect,
    ): Boolean {
        val action = event.actionMasked
        if (action == MotionEvent.ACTION_HOVER_ENTER ||
            action == MotionEvent.ACTION_HOVER_MOVE ||
            action == MotionEvent.ACTION_HOVER_EXIT
        ) {
            return false
        }

        val count = event.pointerCount.coerceAtMost(10)
        if (count == 0) return false
        val actionIndex = event.actionIndex

        val ids = IntArray(count)
        val xs = IntArray(count)
        val ys = IntArray(count)
        val phases = IntArray(count)

        for (i in 0 until count) {
            ids[i] = event.getPointerId(i)
            val (nx, ny) = DisplayScalingHelper.viewToNormalized(event.getX(i), event.getY(i), viewport)
            xs[i] = nx
            ys[i] = ny
            phases[i] = when (action) {
                MotionEvent.ACTION_DOWN -> TouchPhase.DOWN
                MotionEvent.ACTION_POINTER_DOWN -> if (i == actionIndex) TouchPhase.DOWN else TouchPhase.MOVE
                MotionEvent.ACTION_MOVE -> TouchPhase.MOVE
                MotionEvent.ACTION_POINTER_UP -> if (i == actionIndex) TouchPhase.UP else TouchPhase.MOVE
                MotionEvent.ACTION_UP -> TouchPhase.UP
                MotionEvent.ACTION_CANCEL -> TouchPhase.CANCEL
                else -> TouchPhase.MOVE
            }
        }
        sink.sendTouchFrame(ids, xs, ys, phases)
        return true
    }
}
