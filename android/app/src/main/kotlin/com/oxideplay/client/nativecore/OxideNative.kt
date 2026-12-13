package com.oxideplay.client.nativecore

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

interface OxideSessionCallback {
    fun onSessionReady(codecId: Int, width: Int, height: Int, fps: Int)
    fun onVideoFrame(annexB: ByteArray, timestampUs: Long, isKeyframe: Boolean)
    fun onAudioPcm(pcm16: ShortArray)
    fun onRumble(slot: Int, largeMotor: Int, smallMotor: Int)
    fun onStats(fps: Float, mbps: Float, rttMs: Float)
    fun onClipboardText(text: String)
    fun onDisconnected(reason: String)
}

@Serializable
data class DiscoveredHost(
    @SerialName("host_name") val hostName: String = "",
    val ip: String = "",
    @SerialName("game_port") val gamePort: Int = 48010,
    val backend: String = "",
    @SerialName("target_fps") val targetFps: Int = 60,
)

object HostGestureId {
    const val TASK_VIEW = 0
    const val SHOW_DESKTOP = 1
    const val SWITCH_APP_NEXT = 2
    const val SWITCH_APP_PREV = 3
    const val DESKTOP_LEFT = 4
    const val DESKTOP_RIGHT = 5
    const val MAXIMIZE_WINDOW = 6
    const val MINIMIZE_WINDOW = 7
    const val ACTION_CENTER = 8
    const val SEARCH = 9
}

object PenFlags {
    const val IN_RANGE = 0x01
    const val IN_CONTACT = 0x02
    const val BARREL = 0x04
    const val ERASER = 0x08
    const val UP = 0x10
}

object TouchPhase {
    const val DOWN = 0
    const val MOVE = 1
    const val UP = 2
    const val CANCEL = 3
}

object MouseButtons {
    const val LEFT = 0x01
    const val RIGHT = 0x02
    const val MIDDLE = 0x04
    const val X1 = 0x08
    const val X2 = 0x10
}

object X360Buttons {
    const val DPAD_UP = 0x0001
    const val DPAD_DOWN = 0x0002
    const val DPAD_LEFT = 0x0004
    const val DPAD_RIGHT = 0x0008
    const val START = 0x0010
    const val BACK = 0x0020
    const val LEFT_THUMB = 0x0040
    const val RIGHT_THUMB = 0x0080
    const val LEFT_SHOULDER = 0x0100
    const val RIGHT_SHOULDER = 0x0200
    const val GUIDE = 0x0400
    const val A = 0x1000
    const val B = 0x2000
    const val X = 0x4000
    const val Y = 0x8000
}

object OxideNative {
    @Volatile
    private var loaded: Boolean = false

    fun ensureLoaded(): Boolean {
        if (!loaded) {
            synchronized(this) {
                if (!loaded) {
                    System.loadLibrary("oxide_android_core")
                    initLogger()
                    loaded = true
                }
            }
        }
        return loaded
    }

    external fun initLogger()

    external fun recommendResolution(screenW: Int, screenH: Int): IntArray

    external fun discoverHosts(broadcastAddr: String): String

    external fun connectSession(
        host: String,
        port: Int,
        username: String,
        password: String,
        prefW: Int,
        prefH: Int,
        prefFps: Int,
        bitrateKbps: Int,
        codecMode: Int,
        callback: OxideSessionCallback,
    ): Long

    external fun disconnectSession(handle: Long)

    external fun sendMouseRelative(
        handle: Long,
        dx: Int,
        dy: Int,
        wheelX: Int,
        wheelY: Int,
        buttonsMask: Int,
    )

    external fun sendMouseAbsolute(handle: Long, xNorm: Int, yNorm: Int, buttonsMask: Int)

    external fun sendKeyboardScancode(
        handle: Long,
        scancode: Int,
        extended: Boolean,
        pressed: Boolean,
    )

    external fun sendTouchFrame(
        handle: Long,
        ids: IntArray,
        xsNorm: IntArray,
        ysNorm: IntArray,
        phases: IntArray,
    )

    external fun sendPenFrame(
        handle: Long,
        xNorm: Int,
        yNorm: Int,
        pressure: Int,
        tiltX: Int,
        tiltY: Int,
        flags: Int,
    )

    external fun sendHostGesture(handle: Long, gestureId: Int)

    external fun sendGamepadConnect(handle: Long, slot: Int, kind: Int)

    external fun sendGamepadDisconnect(handle: Long, slot: Int)

    external fun sendGamepadState(
        handle: Long,
        slot: Int,
        buttons: Int,
        lx: Int,
        ly: Int,
        rx: Int,
        ry: Int,
        lt: Int,
        rt: Int,
    )

    external fun sendStreamConfig(
        handle: Long,
        width: Int,
        height: Int,
        fps: Int,
        bitrateKbps: Int,
    )

    external fun requestIdr(handle: Long)

    external fun sendClipboardText(handle: Long, text: String)
}
