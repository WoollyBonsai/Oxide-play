package com.oxideplay.client.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.oxideplay.client.nativecore.X360Buttons
import kotlin.math.hypot
import kotlin.math.roundToInt

data class VirtualGamepadState(
    val buttons: Int = 0,
    val lx: Int = 0,
    val ly: Int = 0,
    val rx: Int = 0,
    val ry: Int = 0,
    val lt: Int = 0,
    val rt: Int = 0,
)

/**
 * Translucent Xbox 360 style virtual gamepad overlay with independent multi-touch
 * controls for Dual Analog Sticks, D-Pad, ABXY diamond, Bumpers, Triggers, and Menu buttons.
 */
@Composable
fun XboxControllerOverlay(
    opacity: Float = 0.72f,
    onStateChanged: (VirtualGamepadState) -> Unit,
    modifier: Modifier = Modifier,
) {
    var maskButtons by remember { mutableIntStateOf(0) }
    var lx by remember { mutableIntStateOf(0) }
    var ly by remember { mutableIntStateOf(0) }
    var rx by remember { mutableIntStateOf(0) }
    var ry by remember { mutableIntStateOf(0) }
    var lt by remember { mutableIntStateOf(0) }
    var rt by remember { mutableIntStateOf(0) }

    val activeButtonBits = remember { LinkedHashMap<Any, Int>() }

    fun emit() {
        var combined = 0
        for (bits in activeButtonBits.values) combined = combined or bits
        maskButtons = combined
        onStateChanged(VirtualGamepadState(combined, lx, ly, rx, ry, lt, rt))
    }

    fun setBit(tag: String, bits: Int, pressed: Boolean) {
        if (pressed) activeButtonBits[tag] = bits else activeButtonBits.remove(tag)
        emit()
    }

    Box(modifier = modifier.fillMaxSize().padding(horizontal = 16.dp, vertical = 14.dp)) {
        // Top row: LT / LB on left, Back / Xbox / Start center, RB / RT on right
        Row(
            modifier = Modifier.fillMaxWidth().align(Alignment.TopCenter),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                PadPillButton("LT", active = lt > 0, accent = Color(0xFF8AB4F8), opacity = opacity) { pressed ->
                    lt = if (pressed) 255 else 0
                    emit()
                }
                PadPillButton("LB", active = (maskButtons and X360Buttons.LEFT_SHOULDER) != 0, accent = Color(0xFF4CD6B0), opacity = opacity) { pressed ->
                    setBit("LB", X360Buttons.LEFT_SHOULDER, pressed)
                }
            }

            Row(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                PadPillButton("BACK", active = (maskButtons and X360Buttons.BACK) != 0, compact = true, opacity = opacity) {
                    setBit("BACK", X360Buttons.BACK, it)
                }
                PadPillButton("XBOX", active = (maskButtons and X360Buttons.GUIDE) != 0, accent = Color(0xFF52D17C), compact = true, opacity = opacity) {
                    setBit("GUIDE", X360Buttons.GUIDE, it)
                }
                PadPillButton("START", active = (maskButtons and X360Buttons.START) != 0, compact = true, opacity = opacity) {
                    setBit("START", X360Buttons.START, it)
                }
            }

            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                PadPillButton("RB", active = (maskButtons and X360Buttons.RIGHT_SHOULDER) != 0, accent = Color(0xFF4CD6B0), opacity = opacity) { pressed ->
                    setBit("RB", X360Buttons.RIGHT_SHOULDER, pressed)
                }
                PadPillButton("RT", active = rt > 0, accent = Color(0xFF8AB4F8), opacity = opacity) { pressed ->
                    rt = if (pressed) 255 else 0
                    emit()
                }
            }
        }

        // Left side: Left Stick (top-ish) + D-pad + L3 click
        Row(
            modifier = Modifier.align(Alignment.BottomStart).padding(bottom = 8.dp),
            verticalAlignment = Alignment.Bottom,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                VirtualThumbstick(
                    label = "LS",
                    opacity = opacity,
                    onVector = { nx, ny ->
                        lx = (nx * 32767f).roundToInt().coerceIn(-32768, 32767)
                        ly = (-ny * 32767f).roundToInt().coerceIn(-32768, 32767)
                        emit()
                    },
                )
                PadPillButton("L3", active = (maskButtons and X360Buttons.LEFT_THUMB) != 0, compact = true, opacity = opacity) {
                    setBit("L3", X360Buttons.LEFT_THUMB, it)
                }
            }
            VirtualDpad(opacity = opacity) { dpadBits ->
                if (dpadBits == 0) activeButtonBits.remove("DPAD") else activeButtonBits["DPAD"] = dpadBits
                emit()
            }
        }

        // Right side: R3 + Right Stick + ABXY diamond
        Row(
            modifier = Modifier.align(Alignment.BottomEnd).padding(bottom = 8.dp),
            verticalAlignment = Alignment.Bottom,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                VirtualThumbstick(
                    label = "RS",
                    opacity = opacity,
                    onVector = { nx, ny ->
                        rx = (nx * 32767f).roundToInt().coerceIn(-32768, 32767)
                        ry = (-ny * 32767f).roundToInt().coerceIn(-32768, 32767)
                        emit()
                    },
                )
                PadPillButton("R3", active = (maskButtons and X360Buttons.RIGHT_THUMB) != 0, compact = true, opacity = opacity) {
                    setBit("R3", X360Buttons.RIGHT_THUMB, it)
                }
            }
            VirtualAbxyPad(opacity = opacity) { abxyBits ->
                if (abxyBits == 0) activeButtonBits.remove("ABXY") else activeButtonBits["ABXY"] = abxyBits
                emit()
            }
        }
    }
}

@Composable
private fun PadPillButton(
    label: String,
    active: Boolean,
    accent: Color = Color.White,
    compact: Boolean = false,
    opacity: Float,
    onPressedChanged: (Boolean) -> Unit,
) {
    val bg = if (active) accent.copy(alpha = 0.45f * opacity) else Color(0xFF141824).copy(alpha = 0.65f * opacity)
    val border = if (active) accent else Color.White.copy(alpha = 0.28f * opacity)
    Box(
        modifier = Modifier
            .clip(RoundedCornerShape(14.dp))
            .background(bg)
            .border(1.2.dp, border, RoundedCornerShape(14.dp))
            .pointerInput(label) {
                awaitPointerEventScope {
                    var wasDown = false
                    try {
                        while (true) {
                            val ev = awaitPointerEvent()
                            val anyDown = ev.changes.any { it.pressed }
                            ev.changes.forEach { it.consume() }
                            if (anyDown != wasDown) {
                                wasDown = anyDown
                                onPressedChanged(anyDown)
                            }
                        }
                    } finally {
                        if (wasDown) onPressedChanged(false)
                    }
                }
            }
            .padding(
                horizontal = if (compact) 10.dp else 18.dp,
                vertical = if (compact) 6.dp else 10.dp,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = label,
            color = Color.White.copy(alpha = 0.92f),
            fontSize = if (compact) 11.sp else 13.sp,
            fontWeight = FontWeight.SemiBold,
        )
    }
}

@Composable
private fun VirtualThumbstick(
    label: String,
    opacity: Float,
    onVector: (Float, Float) -> Unit,
) {
    var boxSize by remember { mutableStateOf(IntSize.Zero) }
    var knobOffset by remember { mutableStateOf(Offset.Zero) }
    var engaged by remember { mutableStateOf(false) }

    Box(
        modifier = Modifier
            .size(124.dp)
            .onSizeChanged { boxSize = it }
            .pointerInput(label) {
                awaitPointerEventScope {
                    var trackedId: Long? = null
                    while (true) {
                        val ev = awaitPointerEvent()
                        val radius = (boxSize.width.coerceAtLeast(1) * 0.36f)
                        val center = Offset(boxSize.width / 2f, boxSize.height / 2f)

                        val active = ev.changes.firstOrNull { c ->
                            (trackedId == null && c.pressed) || c.id.value == trackedId
                        }
                        if (active != null && active.pressed) {
                            trackedId = active.id.value
                            active.consume()
                            engaged = true
                            val dx = active.position.x - center.x
                            val dy = active.position.y - center.y
                            val dist = hypot(dx, dy)
                            val clamped = if (dist > radius && dist > 0f) {
                                Offset(dx * (radius / dist), dy * (radius / dist))
                            } else {
                                Offset(dx, dy)
                            }
                            knobOffset = clamped
                            onVector(
                                (clamped.x / radius).coerceIn(-1f, 1f),
                                (clamped.y / radius).coerceIn(-1f, 1f),
                            )
                        } else if (trackedId != null || ev.type == PointerEventType.Release) {
                            trackedId = null
                            engaged = false
                            knobOffset = Offset.Zero
                            onVector(0f, 0f)
                        }
                    }
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        Canvas(modifier = Modifier.fillMaxSize()) {
            val baseR = size.minDimension * 0.46f
            drawCircle(
                color = Color(0xFF141824).copy(alpha = 0.50f * opacity),
                radius = baseR,
            )
            drawCircle(
                color = (if (engaged) Color(0xFF4CD6B0) else Color.White).copy(alpha = 0.32f * opacity),
                radius = baseR,
                style = Stroke(width = 2.dp.toPx()),
            )
            drawCircle(
                color = (if (engaged) Color(0xFF4CD6B0) else Color(0xFFE7ECF5)).copy(alpha = 0.60f * opacity),
                radius = baseR * 0.42f,
                center = center + knobOffset,
            )
        }
        if (!engaged) {
            Text(
                text = label,
                color = Color.Black.copy(alpha = 0.65f),
                fontSize = 11.sp,
                fontWeight = FontWeight.Bold,
            )
        }
    }
}

@Composable
private fun VirtualDpad(
    opacity: Float,
    onBits: (Int) -> Unit,
) {
    var boxSize by remember { mutableStateOf(IntSize.Zero) }
    var currentMask by remember { mutableIntStateOf(0) }

    Box(
        modifier = Modifier
            .size(116.dp)
            .onSizeChanged { boxSize = it }
            .pointerInput("dpad") {
                awaitPointerEventScope {
                    while (true) {
                        val ev = awaitPointerEvent()
                        var mask = 0
                        val cx = boxSize.width / 2f
                        val cy = boxSize.height / 2f
                        val dead = minOf(boxSize.width, boxSize.height) * 0.14f
                        for (c in ev.changes) {
                            if (c.pressed) {
                                c.consume()
                                val dx = c.position.x - cx
                                val dy = c.position.y - cy
                                if (dy < -dead) mask = mask or X360Buttons.DPAD_UP
                                if (dy > dead) mask = mask or X360Buttons.DPAD_DOWN
                                if (dx < -dead) mask = mask or X360Buttons.DPAD_LEFT
                                if (dx > dead) mask = mask or X360Buttons.DPAD_RIGHT
                            }
                        }
                        if (mask != currentMask) {
                            currentMask = mask
                            onBits(mask)
                        }
                    }
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            DpadCap("▲", (currentMask and X360Buttons.DPAD_UP) != 0, opacity)
            Row(verticalAlignment = Alignment.CenterVertically) {
                DpadCap("◀", (currentMask and X360Buttons.DPAD_LEFT) != 0, opacity)
                Spacer(Modifier.size(32.dp))
                DpadCap("▶", (currentMask and X360Buttons.DPAD_RIGHT) != 0, opacity)
            }
            DpadCap("▼", (currentMask and X360Buttons.DPAD_DOWN) != 0, opacity)
        }
    }
}

@Composable
private fun DpadCap(symbol: String, active: Boolean, opacity: Float) {
    Box(
        modifier = Modifier
            .size(34.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(
                if (active) Color(0xFF4CD6B0).copy(alpha = 0.55f * opacity)
                else Color(0xFF141824).copy(alpha = 0.55f * opacity),
            )
            .border(1.dp, Color.White.copy(alpha = 0.28f * opacity), RoundedCornerShape(8.dp)),
        contentAlignment = Alignment.Center,
    ) {
        Text(symbol, color = Color.White.copy(alpha = 0.9f), fontSize = 12.sp)
    }
}

@Composable
private fun VirtualAbxyPad(
    opacity: Float,
    onBits: (Int) -> Unit,
) {
    var boxSize by remember { mutableStateOf(IntSize.Zero) }
    var currentMask by remember { mutableIntStateOf(0) }

    Box(
        modifier = Modifier
            .size(134.dp)
            .onSizeChanged { boxSize = it }
            .pointerInput("abxy") {
                awaitPointerEventScope {
                    while (true) {
                        val ev = awaitPointerEvent()
                        var mask = 0
                        val w = boxSize.width.toFloat().coerceAtLeast(1f)
                        val h = boxSize.height.toFloat().coerceAtLeast(1f)
                        val hitR = w * 0.28f
                        val centers = listOf(
                            X360Buttons.Y to Offset(w * 0.50f, h * 0.20f),
                            X360Buttons.X to Offset(w * 0.20f, h * 0.50f),
                            X360Buttons.B to Offset(w * 0.80f, h * 0.50f),
                            X360Buttons.A to Offset(w * 0.50f, h * 0.80f),
                        )
                        for (c in ev.changes) {
                            if (c.pressed) {
                                c.consume()
                                for ((bit, pos) in centers) {
                                    if (hypot(c.position.x - pos.x, c.position.y - pos.y) <= hitR) {
                                        mask = mask or bit
                                    }
                                }
                            }
                        }
                        if (mask != currentMask) {
                            currentMask = mask
                            onBits(mask)
                        }
                    }
                }
            },
    ) {
        AbxyCap("Y", Color(0xFFF3C64F), (currentMask and X360Buttons.Y) != 0, opacity, Modifier.align(Alignment.TopCenter))
        AbxyCap("X", Color(0xFF5DA9FF), (currentMask and X360Buttons.X) != 0, opacity, Modifier.align(Alignment.CenterStart))
        AbxyCap("B", Color(0xFFF06464), (currentMask and X360Buttons.B) != 0, opacity, Modifier.align(Alignment.CenterEnd))
        AbxyCap("A", Color(0xFF52D17C), (currentMask and X360Buttons.A) != 0, opacity, Modifier.align(Alignment.BottomCenter))
    }
}

@Composable
private fun AbxyCap(
    letter: String,
    tint: Color,
    active: Boolean,
    opacity: Float,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier = modifier
            .size(44.dp)
            .clip(CircleShape)
            .background(
                if (active) tint.copy(alpha = 0.65f * opacity)
                else Color(0xFF141824).copy(alpha = 0.58f * opacity),
            )
            .border(1.5.dp, tint.copy(alpha = if (active) 1f else 0.7f * opacity), CircleShape),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = letter,
            color = if (active) Color.Black else tint,
            fontWeight = FontWeight.Bold,
            fontSize = 15.sp,
        )
    }
}
