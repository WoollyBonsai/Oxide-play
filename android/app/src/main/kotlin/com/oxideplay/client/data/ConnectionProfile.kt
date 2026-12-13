package com.oxideplay.client.data

import kotlinx.serialization.Serializable
import java.util.UUID
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

@Serializable
enum class ScaleMode(val label: String) {
    FIT("Fit"),
    FILL("Fill / Crop"),
    STRETCH("Stretch"),
}

@Serializable
enum class InputMode(val label: String) {
    TOUCH_INK("Touch & Ink"),
    TRACKPAD("Trackpad"),
}

@Serializable
enum class CodecPreference(val code: Int, val label: String) {
    AUTO(0, "Auto"),
    H264(1, "H.264"),
    HEVC(2, "HEVC (H.265)"),
}

@Serializable
enum class ResolutionPreset(val label: String) {
    RECOMMENDED("Best Fit (Auto)"),
    NATIVE("Host Native"),
    FHD_1080P("1920x1080"),
    HD_720P("1280x720"),
    CUSTOM("Custom"),
}

@Serializable
data class ConnectionProfile(
    val id: String = UUID.randomUUID().toString(),
    val name: String = "",
    val host: String = "",
    val port: Int = 48010,
    val username: String = "",
    val password: String = "",
    val scaleMode: ScaleMode = ScaleMode.FIT,
    val resolutionPreset: ResolutionPreset = ResolutionPreset.RECOMMENDED,
    val customWidth: Int = 1920,
    val customHeight: Int = 1080,
    val scalePercent: Int = 100,
    val fps: Int = 60,
    val bitrateMbps: Int = 20,
    val codec: CodecPreference = CodecPreference.AUTO,
    val defaultInputMode: InputMode = InputMode.TRACKPAD,
    val rumbleEnabled: Boolean = true,
    val lastConnectedEpochMs: Long = 0L,
)

data class VideoViewportRect(
    val left: Float,
    val top: Float,
    val width: Float,
    val height: Float,
)

object DisplayScalingHelper {
    /**
     * Suggests a landscape stream resolution matched to the device screen aspect ratio
     * (capped cleanly to 1080p-tier bandwidth while preserving exact widescreen/ultrawide ratios).
     */
    fun computeBestResolution(screenW: Int, screenH: Int): Pair<Int, Int> {
        val longSide = max(screenW, screenH).coerceAtLeast(1280)
        val shortSide = min(screenW, screenH).coerceAtLeast(720)
        val ratio = longSide.toDouble() / shortSide.toDouble()
        val targetH = when {
            shortSide <= 820 -> 720
            else -> 1080
        }
        val rawW = (targetH * ratio).roundToInt().coerceIn(854, 2560)
        val alignedW = (rawW and 1.inv()).coerceAtLeast(640)
        val alignedH = (targetH and 1.inv()).coerceAtLeast(360)
        return alignedW to alignedH
    }

    fun applyScalePercent(width: Int, height: Int, percent: Int): Pair<Int, Int> {
        if (width <= 0 || height <= 0) return 0 to 0
        val factor = percent.coerceIn(40, 100) / 100.0
        val w = ((width * factor).roundToInt() and 1.inv()).coerceAtLeast(640)
        val h = ((height * factor).roundToInt() and 1.inv()).coerceAtLeast(360)
        return w to h
    }

    fun resolveBaseResolution(
        preset: ResolutionPreset,
        screenW: Int,
        screenH: Int,
        customW: Int,
        customH: Int,
    ): Pair<Int, Int> = when (preset) {
        ResolutionPreset.RECOMMENDED -> computeBestResolution(screenW, screenH)
        ResolutionPreset.NATIVE -> 0 to 0
        ResolutionPreset.FHD_1080P -> 1920 to 1080
        ResolutionPreset.HD_720P -> 1280 to 720
        ResolutionPreset.CUSTOM -> {
            val w = (customW.coerceIn(640, 3840) and 1.inv())
            val h = (customH.coerceIn(360, 2160) and 1.inv())
            w to h
        }
    }

    fun resolveRequestedStreamSize(
        profile: ConnectionProfile,
        screenW: Int,
        screenH: Int,
    ): Pair<Int, Int> {
        val (baseW, baseH) = resolveBaseResolution(
            preset = profile.resolutionPreset,
            screenW = screenW,
            screenH = screenH,
            customW = profile.customWidth,
            customH = profile.customHeight,
        )
        return applyScalePercent(baseW, baseH, profile.scalePercent)
    }

    fun computeViewportRect(
        containerW: Float,
        containerH: Float,
        videoW: Int,
        videoH: Int,
        scaleMode: ScaleMode,
    ): VideoViewportRect {
        if (containerW <= 0f || containerH <= 0f || videoW <= 0 || videoH <= 0) {
            return VideoViewportRect(0f, 0f, containerW.coerceAtLeast(1f), containerH.coerceAtLeast(1f))
        }
        if (scaleMode == ScaleMode.STRETCH) {
            return VideoViewportRect(0f, 0f, containerW, containerH)
        }
        val videoAspect = videoW.toFloat() / videoH.toFloat()
        val viewAspect = containerW / containerH
        val (drawW, drawH) = when (scaleMode) {
            ScaleMode.FIT -> {
                if (viewAspect > videoAspect) {
                    (containerH * videoAspect) to containerH
                } else {
                    containerW to (containerW / videoAspect)
                }
            }
            ScaleMode.FILL -> {
                if (viewAspect > videoAspect) {
                    containerW to (containerW / videoAspect)
                } else {
                    (containerH * videoAspect) to containerH
                }
            }
            ScaleMode.STRETCH -> containerW to containerH
        }
        val left = (containerW - drawW) * 0.5f
        val top = (containerH - drawH) * 0.5f
        return VideoViewportRect(left, top, drawW, drawH)
    }

    /**
     * Maps view pixel coordinates (x, y) into 0..65535 normalized host desktop coordinates.
     */
    fun viewToNormalized(
        viewX: Float,
        viewY: Float,
        viewport: VideoViewportRect,
    ): Pair<Int, Int> {
        val nx = ((viewX - viewport.left) / viewport.width.coerceAtLeast(1f)).coerceIn(0f, 1f)
        val ny = ((viewY - viewport.top) / viewport.height.coerceAtLeast(1f)).coerceIn(0f, 1f)
        return (nx * 65535f).roundToInt().coerceIn(0, 65535) to
            (ny * 65535f).roundToInt().coerceIn(0, 65535)
    }

    fun aspectLabel(width: Int, height: Int): String {
        if (width <= 0 || height <= 0) return "Host"
        val r = width.toDouble() / height.toDouble()
        return when {
            abs(r - 16.0 / 9.0) < 0.04 -> "16:9"
            abs(r - 16.0 / 10.0) < 0.04 -> "16:10"
            abs(r - 20.0 / 9.0) < 0.06 -> "20:9"
            abs(r - 21.0 / 9.0) < 0.08 -> "21:9"
            abs(r - 4.0 / 3.0) < 0.05 -> "4:3"
            else -> String.format("%.2f:1", r)
        }
    }
}
