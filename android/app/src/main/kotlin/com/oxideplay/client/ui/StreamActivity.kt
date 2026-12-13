package com.oxideplay.client.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.pm.ActivityInfo
import android.os.Build
import android.os.Bundle
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.DisplaySettings
import androidx.compose.material.icons.filled.Draw
import androidx.compose.material.icons.filled.Keyboard
import androidx.compose.material.icons.filled.Mouse
import androidx.compose.material.icons.filled.PowerSettingsNew
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.SportsEsports
import androidx.compose.material.icons.filled.TouchApp
import androidx.compose.material.icons.filled.Tune
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.oxideplay.client.data.ConnectionProfile
import com.oxideplay.client.data.ConnectionRepository
import com.oxideplay.client.data.DisplayScalingHelper
import com.oxideplay.client.data.InputMode
import com.oxideplay.client.data.ResolutionPreset
import com.oxideplay.client.data.ScaleMode
import com.oxideplay.client.data.VideoViewportRect
import com.oxideplay.client.media.HardwareVideoDecoder
import com.oxideplay.client.media.LowLatencyAudioPlayer
import com.oxideplay.client.nativecore.OxideNative
import com.oxideplay.client.nativecore.OxideSessionCallback
import com.oxideplay.client.nativecore.X360Buttons
import com.oxideplay.client.ui.theme.OxidePlayTheme
import com.oxideplay.client.util.AndroidKeyMap
import kotlin.concurrent.thread
import kotlin.math.roundToInt

private enum class ActivePointerTool(val label: String) {
    TRACKPAD("Trackpad"),
    TOUCH("Touch"),
    INK("Ink Pen"),
}

class StreamActivity : ComponentActivity(), OxideSessionCallback {

    companion object {
        const val EXTRA_PROFILE_ID = "profile_id"
    }

    @Volatile
    private var nativeHandle: Long = 0L

    private lateinit var videoDecoder: HardwareVideoDecoder
    private lateinit var audioPlayer: LowLatencyAudioPlayer
    private lateinit var vibrator: Vibrator
    private lateinit var clipboardManager: ClipboardManager
    private lateinit var profile: ConnectionProfile

    private var streamInputView: StreamInputView? = null
    private var surfaceViewRef: SurfaceView? = null
    private var lastRumbleMs = 0L

    // Physical controller state
    private var physicalPadConnected = false
    private var physButtons = 0
    private var physLx = 0
    private var physLy = 0
    private var physRx = 0
    private var physRy = 0
    private var physLt = 0
    private var physRt = 0

    // Compose UI reactive state
    private var connectingState by mutableStateOf(true)
    private var errorText by mutableStateOf<String?>(null)
    private var streamWidth by mutableIntStateOf(1920)
    private var streamHeight by mutableIntStateOf(1080)
    private var statsFps by mutableFloatStateOf(0f)
    private var statsMbps by mutableFloatStateOf(0f)
    private var statsRtt by mutableFloatStateOf(0f)

    private var activeTool by mutableStateOf(ActivePointerTool.TRACKPAD)
    private var gamepadOverlayVisible by mutableStateOf(false)
    private var keyboardStripVisible by mutableStateOf(false)
    private var displaySheetVisible by mutableStateOf(false)
    private var scaleMode by mutableStateOf(ScaleMode.FIT)
    private var resolutionPreset by mutableStateOf(ResolutionPreset.RECOMMENDED)
    private var customW by mutableIntStateOf(1920)
    private var customH by mutableIntStateOf(1080)
    private var scalePercent by mutableIntStateOf(100)
    private var targetFps by mutableIntStateOf(60)
    private var bitrateMbps by mutableIntStateOf(20)
    private var currentViewport by mutableStateOf(VideoViewportRect(0f, 0f, 1920f, 1080f))

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        enableStickyImmersive()

        runCatching { OxideNative.ensureLoaded() }

        val repo = ConnectionRepository(this)
        val profileId = intent.getStringExtra(EXTRA_PROFILE_ID)
        val loaded = profileId?.let { repo.getProfile(it) }
        if (loaded == null) {
            finish()
            return
        }
        profile = loaded
        scaleMode = loaded.scaleMode
        resolutionPreset = loaded.resolutionPreset
        customW = loaded.customWidth
        customH = loaded.customHeight
        scalePercent = loaded.scalePercent
        targetFps = loaded.fps
        bitrateMbps = loaded.bitrateMbps
        activeTool = if (loaded.defaultInputMode == InputMode.TOUCH_INK) {
            ActivePointerTool.TOUCH
        } else {
            ActivePointerTool.TRACKPAD
        }

        clipboardManager = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        vibrator = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            (getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as VibratorManager).defaultVibrator
        } else {
            @Suppress("DEPRECATION")
            getSystemService(Context.VIBRATOR_SERVICE) as Vibrator
        }

        videoDecoder = HardwareVideoDecoder { w, h ->
            runOnUiThread {
                streamWidth = w
                streamHeight = h
            }
        }
        audioPlayer = LowLatencyAudioPlayer().apply { start() }

        val metrics = resources.displayMetrics
        val (prefW, prefH) = DisplayScalingHelper.resolveRequestedStreamSize(
            profile,
            metrics.widthPixels,
            metrics.heightPixels,
        )

        setContent {
            OxidePlayTheme {
                StreamRootScreen(
                    profile = profile,
                    screenW = metrics.widthPixels,
                    screenH = metrics.heightPixels,
                )
            }
        }

        thread(name = "oxide-connect") {
            val handle = OxideNative.connectSession(
                host = profile.host,
                port = profile.port,
                username = profile.username,
                password = profile.password,
                prefW = prefW,
                prefH = prefH,
                prefFps = profile.fps,
                bitrateKbps = profile.bitrateMbps * 1000,
                codecMode = profile.codec.code,
                callback = this,
            )
            nativeHandle = handle
            if (handle == 0L) {
                runOnUiThread {
                    connectingState = false
                    errorText = "Unable to initialize session"
                }
            }
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) enableStickyImmersive()
    }

    override fun onDestroy() {
        val h = nativeHandle
        nativeHandle = 0L
        if (h != 0L) {
            if (gamepadOverlayVisible || physicalPadConnected) {
                OxideNative.sendGamepadDisconnect(h, 0)
            }
            OxideNative.disconnectSession(h)
        }
        videoDecoder.release()
        audioPlayer.release()
        super.onDestroy()
    }

    private fun enableStickyImmersive() {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        WindowInsetsControllerCompat(window, window.decorView).apply {
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(WindowInsetsCompat.Type.systemBars())
        }
    }

    // ---- OxideSessionCallback (called on Rust QUIC thread) ----

    override fun onSessionReady(codecId: Int, width: Int, height: Int, fps: Int) {
        videoDecoder.configure(codecId, width, height)
        runOnUiThread {
            streamWidth = width
            streamHeight = height
            connectingState = false
            errorText = null
        }
    }

    override fun onVideoFrame(annexB: ByteArray, timestampUs: Long, isKeyframe: Boolean) {
        videoDecoder.submitFrame(annexB, timestampUs, isKeyframe)
    }

    override fun onAudioPcm(pcm16: ShortArray) {
        audioPlayer.writePcm(pcm16)
    }

    override fun onRumble(slot: Int, largeMotor: Int, smallMotor: Int) {
        if (!profile.rumbleEnabled || !vibrator.hasVibrator()) return
        val intensity = maxOf(largeMotor, smallMotor).coerceIn(0, 255)
        if (intensity < 16) return
        val now = System.currentTimeMillis()
        if (now - lastRumbleMs < 60) return
        lastRumbleMs = now
        val amp = intensity.coerceIn(1, 255)
        vibrator.vibrate(VibrationEffect.createOneShot(45L, amp))
    }

    override fun onStats(fps: Float, mbps: Float, rttMs: Float) {
        runOnUiThread {
            statsFps = fps
            statsMbps = mbps
            statsRtt = rttMs
        }
    }

    override fun onClipboardText(text: String) {
        runOnUiThread {
            clipboardManager.setPrimaryClip(ClipData.newPlainText("Oxide-play", text))
        }
    }

    override fun onDisconnected(reason: String) {
        runOnUiThread {
            connectingState = false
            if (nativeHandle != 0L) {
                errorText = reason
            }
        }
    }

    // ---- Hardware Keyboard & Physical Controller Forwarding ----

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val src = event.source
        if ((src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
            (src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
        ) {
            if (handlePhysicalGamepadKey(event)) return true
        }
        if (event.keyCode != KeyEvent.KEYCODE_BACK &&
            event.keyCode != KeyEvent.KEYCODE_VOLUME_UP &&
            event.keyCode != KeyEvent.KEYCODE_VOLUME_DOWN
        ) {
            val mapped = AndroidKeyMap.fromAndroidKeyCode(event.keyCode)
            if (mapped != null && (event.action == KeyEvent.ACTION_DOWN || event.action == KeyEvent.ACTION_UP)) {
                val down = event.action == KeyEvent.ACTION_DOWN
                sendMappedKey(mapped.scancode, mapped.extended, mapped.needsShift, down)
                return true
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun dispatchGenericMotionEvent(event: MotionEvent): Boolean {
        val src = event.source
        if ((src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK &&
            event.action == MotionEvent.ACTION_MOVE
        ) {
            val h = nativeHandle
            if (h != 0L) {
                if (!physicalPadConnected && !gamepadOverlayVisible) {
                    physicalPadConnected = true
                    OxideNative.sendGamepadConnect(h, 0, 0)
                }
                physLx = axisToI16(event.getAxisValue(MotionEvent.AXIS_X))
                physLy = axisToI16(-event.getAxisValue(MotionEvent.AXIS_Y))
                val rxRaw = event.getAxisValue(MotionEvent.AXIS_Z)
                val ryRaw = event.getAxisValue(MotionEvent.AXIS_RZ)
                physRx = axisToI16(rxRaw)
                physRy = axisToI16(-ryRaw)
                physLt = (event.getAxisValue(MotionEvent.AXIS_LTRIGGER).coerceIn(0f, 1f) * 255f).roundToInt()
                physRt = (event.getAxisValue(MotionEvent.AXIS_RTRIGGER).coerceIn(0f, 1f) * 255f).roundToInt()
                val hatX = event.getAxisValue(MotionEvent.AXIS_HAT_X)
                val hatY = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
                var dpad = 0
                if (hatY < -0.5f) dpad = dpad or X360Buttons.DPAD_UP
                if (hatY > 0.5f) dpad = dpad or X360Buttons.DPAD_DOWN
                if (hatX < -0.5f) dpad = dpad or X360Buttons.DPAD_LEFT
                if (hatX > 0.5f) dpad = dpad or X360Buttons.DPAD_RIGHT
                val dpadMask = X360Buttons.DPAD_UP or X360Buttons.DPAD_DOWN or X360Buttons.DPAD_LEFT or X360Buttons.DPAD_RIGHT
                physButtons = (physButtons and dpadMask.inv()) or dpad
                OxideNative.sendGamepadState(h, 0, physButtons, physLx, physLy, physRx, physRy, physLt, physRt)
                return true
            }
        }
        return super.dispatchGenericMotionEvent(event)
    }

    private fun handlePhysicalGamepadKey(event: KeyEvent): Boolean {
        val h = nativeHandle
        if (h == 0L) return false
        val bit = when (event.keyCode) {
            KeyEvent.KEYCODE_BUTTON_A -> X360Buttons.A
            KeyEvent.KEYCODE_BUTTON_B -> X360Buttons.B
            KeyEvent.KEYCODE_BUTTON_X -> X360Buttons.X
            KeyEvent.KEYCODE_BUTTON_Y -> X360Buttons.Y
            KeyEvent.KEYCODE_BUTTON_L1 -> X360Buttons.LEFT_SHOULDER
            KeyEvent.KEYCODE_BUTTON_R1 -> X360Buttons.RIGHT_SHOULDER
            KeyEvent.KEYCODE_BUTTON_START -> X360Buttons.START
            KeyEvent.KEYCODE_BUTTON_SELECT -> X360Buttons.BACK
            KeyEvent.KEYCODE_BUTTON_MODE -> X360Buttons.GUIDE
            KeyEvent.KEYCODE_BUTTON_THUMBL -> X360Buttons.LEFT_THUMB
            KeyEvent.KEYCODE_BUTTON_THUMBR -> X360Buttons.RIGHT_THUMB
            KeyEvent.KEYCODE_DPAD_UP -> X360Buttons.DPAD_UP
            KeyEvent.KEYCODE_DPAD_DOWN -> X360Buttons.DPAD_DOWN
            KeyEvent.KEYCODE_DPAD_LEFT -> X360Buttons.DPAD_LEFT
            KeyEvent.KEYCODE_DPAD_RIGHT -> X360Buttons.DPAD_RIGHT
            else -> return false
        }
        if (!physicalPadConnected && !gamepadOverlayVisible) {
            physicalPadConnected = true
            OxideNative.sendGamepadConnect(h, 0, 0)
        }
        physButtons = if (event.action == KeyEvent.ACTION_DOWN) physButtons or bit else physButtons and bit.inv()
        OxideNative.sendGamepadState(h, 0, physButtons, physLx, physLy, physRx, physRy, physLt, physRt)
        return true
    }

    private fun axisToI16(v: Float): Int {
        val clean = if (kotlin.math.abs(v) < 0.08f) 0f else v.coerceIn(-1f, 1f)
        return (clean * 32767f).roundToInt().coerceIn(-32768, 32767)
    }

    private fun sendMappedKey(scancode: Int, extended: Boolean, needsShift: Boolean, down: Boolean) {
        val h = nativeHandle
        if (h == 0L) return
        if (needsShift && down) {
            OxideNative.sendKeyboardScancode(h, AndroidKeyMap.SC_LEFT_SHIFT, false, true)
        }
        OxideNative.sendKeyboardScancode(h, scancode, extended, down)
        if (needsShift && !down) {
            OxideNative.sendKeyboardScancode(h, AndroidKeyMap.SC_LEFT_SHIFT, false, false)
        }
    }

    private fun typeAsciiText(text: CharSequence) {
        val h = nativeHandle
        if (h == 0L) return
        for (ch in text) {
            val mapped = AndroidKeyMap.fromAsciiChar(ch) ?: continue
            if (mapped.needsShift) {
                OxideNative.sendKeyboardScancode(h, AndroidKeyMap.SC_LEFT_SHIFT, false, true)
            }
            OxideNative.sendKeyboardScancode(h, mapped.scancode, mapped.extended, true)
            OxideNative.sendKeyboardScancode(h, mapped.scancode, mapped.extended, false)
            if (mapped.needsShift) {
                OxideNative.sendKeyboardScancode(h, AndroidKeyMap.SC_LEFT_SHIFT, false, false)
            }
        }
    }

    private fun toggleSoftKeyboard(show: Boolean) {
        val view = streamInputView ?: return
        val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
        if (show) {
            view.requestFocus()
            imm.showSoftInput(view, InputMethodManager.SHOW_IMPLICIT)
        } else {
            imm.hideSoftInputFromWindow(view.windowToken, 0)
            enableStickyImmersive()
        }
    }

    private fun applyLiveDisplayConfig(
        preset: ResolutionPreset,
        cW: Int,
        cH: Int,
        pct: Int,
        fps: Int,
        mbps: Int,
        screenW: Int,
        screenH: Int,
    ) {
        resolutionPreset = preset
        customW = cW
        customH = cH
        scalePercent = pct
        targetFps = fps
        bitrateMbps = mbps

        val h = nativeHandle
        if (h != 0L) {
            val (baseW, baseH) = DisplayScalingHelper.resolveBaseResolution(preset, screenW, screenH, cW, cH)
            val (reqW, reqH) = DisplayScalingHelper.applyScalePercent(baseW, baseH, pct)
            OxideNative.sendStreamConfig(h, reqW, reqH, fps, mbps * 1000)
        }
    }

    // ---- Compose Stream UI ----

    @Composable
    private fun StreamRootScreen(
        profile: ConnectionProfile,
        screenW: Int,
        screenH: Int,
    ) {
        val density = LocalDensity.current
        var toolbarExpanded by remember { mutableStateOf(false) }
        var pillX by remember { mutableFloatStateOf(24f) }
        var pillY by remember { mutableFloatStateOf(28f) }

        BoxWithConstraints(
            modifier = Modifier
                .fillMaxSize()
                .background(Color.Black),
        ) {
            val maxPxW = with(density) { maxWidth.toPx() }
            val maxPxH = with(density) { maxHeight.toPx() }
            val vp = DisplayScalingHelper.computeViewportRect(
                containerW = maxPxW,
                containerH = maxPxH,
                videoW = streamWidth,
                videoH = streamHeight,
                scaleMode = scaleMode,
            )
            currentViewport = vp

            // Hardware SurfaceView container scaled per Fit / Fill / Stretch
            AndroidView(
                modifier = Modifier.fillMaxSize(),
                factory = { ctx ->
                    FrameLayout(ctx).apply {
                        clipChildren = true
                        clipToPadding = true
                        val sv = SurfaceView(ctx).apply {
                            holder.addCallback(object : SurfaceHolder.Callback {
                                override fun surfaceCreated(holder: SurfaceHolder) {
                                    videoDecoder.attachSurface(holder.surface)
                                }

                                override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                                    videoDecoder.attachSurface(holder.surface)
                                }

                                override fun surfaceDestroyed(holder: SurfaceHolder) {
                                    videoDecoder.attachSurface(null)
                                }
                            })
                        }
                        surfaceViewRef = sv
                        addView(sv, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
                    }
                },
                update = { container ->
                    val sv = surfaceViewRef ?: return@AndroidView
                    val lp = (sv.layoutParams as? FrameLayout.LayoutParams)
                        ?: FrameLayout.LayoutParams(vp.width.roundToInt(), vp.height.roundToInt())
                    val targetW = vp.width.roundToInt().coerceAtLeast(1)
                    val targetH = vp.height.roundToInt().coerceAtLeast(1)
                    val targetL = vp.left.roundToInt()
                    val targetT = vp.top.roundToInt()
                    if (lp.width != targetW || lp.height != targetH || lp.leftMargin != targetL || lp.topMargin != targetT) {
                        lp.width = targetW
                        lp.height = targetH
                        lp.leftMargin = targetL
                        lp.topMargin = targetT
                        sv.layoutParams = lp
                    }
                },
            )

            // Fullscreen Touch / Pen / Precision Trackpad + IME Input Bridge
            AndroidView(
                modifier = Modifier.fillMaxSize(),
                factory = { ctx ->
                    StreamInputView(
                        context = ctx,
                        trackpadSink = object : TrackpadSink {
                            override fun sendMouseRelative(dx: Int, dy: Int, wheelX: Int, wheelY: Int, buttonsMask: Int) {
                                val h = nativeHandle
                                if (h != 0L) OxideNative.sendMouseRelative(h, dx, dy, wheelX, wheelY, buttonsMask)
                            }

                            override fun sendKeyboardScancode(scancode: Int, extended: Boolean, pressed: Boolean) {
                                val h = nativeHandle
                                if (h != 0L) OxideNative.sendKeyboardScancode(h, scancode, extended, pressed)
                            }

                            override fun sendHostGesture(gestureId: Int) {
                                val h = nativeHandle
                                if (h != 0L) OxideNative.sendHostGesture(h, gestureId)
                            }
                        },
                        touchPenSink = object : TouchPenSink {
                            override fun sendTouchFrame(ids: IntArray, xsNorm: IntArray, ysNorm: IntArray, phases: IntArray) {
                                val h = nativeHandle
                                if (h != 0L) OxideNative.sendTouchFrame(h, ids, xsNorm, ysNorm, phases)
                            }

                            override fun sendPenFrame(xNorm: Int, yNorm: Int, pressure: Int, tiltX: Int, tiltY: Int, flags: Int) {
                                val h = nativeHandle
                                if (h != 0L) OxideNative.sendPenFrame(h, xNorm, yNorm, pressure, tiltX, tiltY, flags)
                            }
                        },
                        onCommitAscii = { chars -> typeAsciiText(chars) },
                        onScancode = { sc, ext, down ->
                            val h = nativeHandle
                            if (h != 0L) OxideNative.sendKeyboardScancode(h, sc, ext, down)
                        },
                    ).also { streamInputView = it }
                },
                update = { view ->
                    view.tool = activeTool
                    view.viewport = vp
                },
            )

            // Virtual Xbox 360 Controller Overlay
            if (gamepadOverlayVisible) {
                XboxControllerOverlay(
                    onStateChanged = { st ->
                        val h = nativeHandle
                        if (h != 0L) {
                            OxideNative.sendGamepadState(h, 0, st.buttons, st.lx, st.ly, st.rx, st.ry, st.lt, st.rt)
                        }
                    },
                )
            }

            // Bottom Quick Keyboard Strip (modifiers, arrows, F-keys, Paste)
            AnimatedVisibility(
                visible = keyboardStripVisible,
                modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 8.dp),
            ) {
                QuickKeyboardStrip(
                    onScancode = { sc, ext, down ->
                        val h = nativeHandle
                        if (h != 0L) OxideNative.sendKeyboardScancode(h, sc, ext, down)
                    },
                    onOpenIme = { toggleSoftKeyboard(true) },
                    onPasteClipboard = {
                        val h = nativeHandle
                        if (h != 0L) {
                            val clip = clipboardManager.primaryClip?.getItemAt(0)?.coerceToText(this@StreamActivity)?.toString()
                            if (!clip.isNullOrEmpty()) {
                                OxideNative.sendClipboardText(h, clip)
                            }
                        }
                    },
                    onClose = {
                        keyboardStripVisible = false
                        toggleSoftKeyboard(false)
                    },
                )
            }

            // In-Session Display & Battery Scaling Popover
            if (displaySheetVisible) {
                InSessionDisplaySheet(
                    screenW = screenW,
                    screenH = screenH,
                    currentScaleMode = scaleMode,
                    currentPreset = resolutionPreset,
                    currentCustomW = customW,
                    currentCustomH = customH,
                    currentScalePct = scalePercent,
                    currentFps = targetFps,
                    currentBitrateMbps = bitrateMbps,
                    onScaleModeChanged = { scaleMode = it },
                    onApplyRemoteConfig = { p, cw, ch, pct, f, br ->
                        applyLiveDisplayConfig(p, cw, ch, pct, f, br, screenW, screenH)
                        displaySheetVisible = false
                    },
                    onDismiss = { displaySheetVisible = false },
                )
            }

            // Draggable Collapsible Floating Toolbar
            Box(
                modifier = Modifier
                    .offset {
                        IntOffset(
                            pillX.roundToInt().coerceIn(8, (maxPxW - 180f).roundToInt().coerceAtLeast(8)),
                            pillY.roundToInt().coerceIn(8, (maxPxH - 80f).roundToInt().coerceAtLeast(8)),
                        )
                    }
                    .pointerInput(Unit) {
                        detectDragGestures { change, dragAmount ->
                            change.consume()
                            pillX = (pillX + dragAmount.x).coerceIn(8f, (maxPxW - 180f).coerceAtLeast(8f))
                            pillY = (pillY + dragAmount.y).coerceIn(8f, (maxPxH - 80f).coerceAtLeast(8f))
                        }
                    },
            ) {
                Column(
                    modifier = Modifier
                        .clip(RoundedCornerShape(18.dp))
                        .background(Color(0xD8141824))
                        .border(1.dp, Color.White.copy(alpha = 0.16f), RoundedCornerShape(18.dp))
                        .padding(horizontal = 10.dp, vertical = 6.dp),
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        modifier = Modifier.clickable { toolbarExpanded = !toolbarExpanded },
                    ) {
                        Icon(
                            Icons.Default.Tune,
                            contentDescription = "Toolbar",
                            tint = MaterialTheme.colorScheme.primary,
                            modifier = Modifier.size(18.dp),
                        )
                        Text(
                            text = if (statsFps > 0.5f) {
                                "${activeTool.label} · ${statsFps.roundToInt()}fps · ${statsRtt.roundToInt()}ms"
                            } else {
                                activeTool.label
                            },
                            color = Color.White,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                        )
                    }

                    AnimatedVisibility(visible = toolbarExpanded) {
                        Row(
                            modifier = Modifier
                                .padding(top = 8.dp)
                                .horizontalScroll(rememberScrollState()),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            ToolbarChipButton(
                                icon = when (activeTool) {
                                    ActivePointerTool.TRACKPAD -> Icons.Default.Mouse
                                    ActivePointerTool.TOUCH -> Icons.Default.TouchApp
                                    ActivePointerTool.INK -> Icons.Default.Draw
                                },
                                label = activeTool.label,
                                active = true,
                                onClick = {
                                    activeTool = when (activeTool) {
                                        ActivePointerTool.TRACKPAD -> ActivePointerTool.TOUCH
                                        ActivePointerTool.TOUCH -> ActivePointerTool.INK
                                        ActivePointerTool.INK -> ActivePointerTool.TRACKPAD
                                    }
                                },
                            )
                            ToolbarChipButton(
                                icon = Icons.Default.SportsEsports,
                                label = "Xbox Pad",
                                active = gamepadOverlayVisible,
                                onClick = {
                                    val next = !gamepadOverlayVisible
                                    gamepadOverlayVisible = next
                                    val h = nativeHandle
                                    if (h != 0L) {
                                        if (next) OxideNative.sendGamepadConnect(h, 0, 0)
                                        else if (!physicalPadConnected) OxideNative.sendGamepadDisconnect(h, 0)
                                    }
                                },
                            )
                            ToolbarChipButton(
                                icon = Icons.Default.Keyboard,
                                label = "Keys",
                                active = keyboardStripVisible,
                                onClick = {
                                    val next = !keyboardStripVisible
                                    keyboardStripVisible = next
                                    toggleSoftKeyboard(next)
                                },
                            )
                            ToolbarChipButton(
                                icon = Icons.Default.DisplaySettings,
                                label = "Display",
                                active = displaySheetVisible,
                                onClick = { displaySheetVisible = !displaySheetVisible },
                            )
                            ToolbarChipButton(
                                icon = Icons.Default.Refresh,
                                label = "IDR",
                                active = false,
                                onClick = {
                                    val h = nativeHandle
                                    if (h != 0L) OxideNative.requestIdr(h)
                                },
                            )
                            ToolbarChipButton(
                                icon = Icons.Default.PowerSettingsNew,
                                label = "Exit",
                                active = false,
                                tint = MaterialTheme.colorScheme.error,
                                onClick = { finish() },
                            )
                        }
                    }
                }
            }

            // Connecting / Error Overlay
            if (connectingState || errorText != null) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(Color(0xCC0C0F16)),
                    contentAlignment = Alignment.Center,
                ) {
                    Surface(
                        shape = RoundedCornerShape(20.dp),
                        color = MaterialTheme.colorScheme.surface,
                        modifier = Modifier.padding(24.dp).widthIn(max = 360.dp),
                    ) {
                        Column(
                            modifier = Modifier.padding(24.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            if (errorText == null) {
                                CircularProgressIndicator()
                                Text("Connecting to ${profile.name}...", fontWeight = FontWeight.SemiBold)
                                Text(
                                    "${profile.host}:${profile.port}",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            } else {
                                Text("Disconnected", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
                                Text(errorText ?: "", style = MaterialTheme.typography.bodySmall)
                                Button(onClick = { finish() }) {
                                    Text("Back to Hosts")
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ToolbarChipButton(
    icon: ImageVector,
    label: String,
    active: Boolean,
    tint: Color = Color.White,
    onClick: () -> Unit,
) {
    val bg = if (active) MaterialTheme.colorScheme.primaryContainer else Color(0xFF1E2436)
    val fg = if (active) MaterialTheme.colorScheme.onPrimaryContainer else tint
    Row(
        modifier = Modifier
            .clip(RoundedCornerShape(12.dp))
            .background(bg)
            .clickable(onClick = onClick)
            .padding(horizontal = 10.dp, vertical = 7.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        Icon(icon, contentDescription = null, tint = fg, modifier = Modifier.size(16.dp))
        Text(label, color = fg, fontSize = 12.sp, fontWeight = FontWeight.Medium)
    }
}

@Composable
private fun QuickKeyboardStrip(
    onScancode: (Int, Boolean, Boolean) -> Unit,
    onOpenIme: () -> Unit,
    onPasteClipboard: () -> Unit,
    onClose: () -> Unit,
) {
    var ctrlHeld by remember { mutableStateOf(false) }
    var altHeld by remember { mutableStateOf(false) }
    var winHeld by remember { mutableStateOf(false) }
    var shiftHeld by remember { mutableStateOf(false) }

    fun tapKey(scancode: Int, extended: Boolean = false) {
        onScancode(scancode, extended, true)
        onScancode(scancode, extended, false)
    }

    Row(
        modifier = Modifier
            .clip(RoundedCornerShape(16.dp))
            .background(Color(0xE0141824))
            .border(1.dp, Color.White.copy(alpha = 0.16f), RoundedCornerShape(16.dp))
            .horizontalScroll(rememberScrollState())
            .padding(horizontal = 8.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        KeyStripButton("IME", highlighted = true) { onOpenIme() }
        KeyStripButton("Esc") { tapKey(0x01) }
        KeyStripButton("Tab") { tapKey(0x0F) }
        KeyStripButton("Ctrl", highlighted = ctrlHeld) {
            ctrlHeld = !ctrlHeld
            onScancode(AndroidKeyMap.SC_LEFT_CTRL, false, ctrlHeld)
        }
        KeyStripButton("Alt", highlighted = altHeld) {
            altHeld = !altHeld
            onScancode(AndroidKeyMap.SC_LEFT_ALT, false, altHeld)
        }
        KeyStripButton("Win", highlighted = winHeld) {
            winHeld = !winHeld
            onScancode(AndroidKeyMap.SC_LEFT_WIN, true, winHeld)
        }
        KeyStripButton("Shift", highlighted = shiftHeld) {
            shiftHeld = !shiftHeld
            onScancode(AndroidKeyMap.SC_LEFT_SHIFT, false, shiftHeld)
        }
        KeyStripButton("←") { tapKey(0x4B, true) }
        KeyStripButton("↑") { tapKey(0x48, true) }
        KeyStripButton("↓") { tapKey(0x50, true) }
        KeyStripButton("→") { tapKey(0x4D, true) }
        KeyStripButton("Del") { tapKey(0x53, true) }
        KeyStripButton("Paste") { onPasteClipboard() }
        for (i in 1..12) {
            val sc = if (i <= 10) 0x3A + i else 0x57 + (i - 11)
            KeyStripButton("F$i") { tapKey(sc) }
        }
        IconButton(onClick = onClose, modifier = Modifier.size(30.dp)) {
            Icon(Icons.Default.Close, contentDescription = "Close Keys", tint = Color.White, modifier = Modifier.size(16.dp))
        }
    }
}

@Composable
private fun KeyStripButton(
    label: String,
    highlighted: Boolean = false,
    onClick: () -> Unit,
) {
    Box(
        modifier = Modifier
            .clip(RoundedCornerShape(8.dp))
            .background(if (highlighted) Color(0xFF0F4D3F) else Color(0xFF232A3E))
            .clickable(onClick = onClick)
            .padding(horizontal = 10.dp, vertical = 6.dp),
    ) {
        Text(
            text = label,
            color = if (highlighted) Color(0xFFC2FBE8) else Color.White,
            fontSize = 12.sp,
            fontWeight = FontWeight.Medium,
        )
    }
}

@Composable
private fun InSessionDisplaySheet(
    screenW: Int,
    screenH: Int,
    currentScaleMode: ScaleMode,
    currentPreset: ResolutionPreset,
    currentCustomW: Int,
    currentCustomH: Int,
    currentScalePct: Int,
    currentFps: Int,
    currentBitrateMbps: Int,
    onScaleModeChanged: (ScaleMode) -> Unit,
    onApplyRemoteConfig: (ResolutionPreset, Int, Int, Int, Int, Int) -> Unit,
    onDismiss: () -> Unit,
) {
    var preset by remember { mutableStateOf(currentPreset) }
    var customWText by remember { mutableStateOf(currentCustomW.toString()) }
    var customHText by remember { mutableStateOf(currentCustomH.toString()) }
    var pct by remember { mutableIntStateOf(currentScalePct) }
    var fps by remember { mutableIntStateOf(currentFps) }
    var mbps by remember { mutableIntStateOf(currentBitrateMbps) }

    val (recW, recH) = remember(screenW, screenH) {
        DisplayScalingHelper.computeBestResolution(screenW, screenH)
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color(0x99000000))
            .clickable(onClick = onDismiss),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(20.dp),
            color = MaterialTheme.colorScheme.surface,
            modifier = Modifier
                .padding(24.dp)
                .widthIn(max = 460.dp)
                .clickable(enabled = false) {},
        ) {
            Column(
                modifier = Modifier
                    .padding(20.dp)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("Display & Scaling", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
                    IconButton(onClick = onDismiss) {
                        Icon(Icons.Default.Close, contentDescription = "Close")
                    }
                }

                Text("Screen Fit Mode (Instant)", style = MaterialTheme.typography.labelLarge)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    ScaleMode.entries.forEach { mode ->
                        FilterChip(
                            selected = currentScaleMode == mode,
                            onClick = { onScaleModeChanged(mode) },
                            label = { Text(mode.label) },
                        )
                    }
                }

                Text(
                    "Stream Resolution (Best: ${recW}x${recH})",
                    style = MaterialTheme.typography.labelLarge,
                    color = MaterialTheme.colorScheme.primary,
                )
                Row(
                    modifier = Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    ResolutionPreset.entries.forEach { p ->
                        FilterChip(
                            selected = preset == p,
                            onClick = { preset = p },
                            label = { Text(p.label) },
                        )
                    }
                }

                if (preset == ResolutionPreset.CUSTOM) {
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        OutlinedTextField(
                            value = customWText,
                            onValueChange = { customWText = it.filter { c -> c.isDigit() } },
                            label = { Text("Width") },
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                            singleLine = true,
                            modifier = Modifier.weight(1f),
                        )
                        OutlinedTextField(
                            value = customHText,
                            onValueChange = { customHText = it.filter { c -> c.isDigit() } },
                            label = { Text("Height") },
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                            singleLine = true,
                            modifier = Modifier.weight(1f),
                        )
                    }
                }

                Text("Battery Resolution Scale: $pct%", style = MaterialTheme.typography.labelLarge)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf(100, 75, 50).forEach { v ->
                        FilterChip(
                            selected = pct == v,
                            onClick = { pct = v },
                            label = { Text("$v%") },
                        )
                    }
                }

                Text("Frame Rate: ${fps}fps", style = MaterialTheme.typography.labelLarge)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf(30, 60, 90, 120).forEach { f ->
                        FilterChip(
                            selected = fps == f,
                            onClick = { fps = f },
                            label = { Text("${f}fps") },
                        )
                    }
                }

                Text("Bitrate: $mbps Mbps", style = MaterialTheme.typography.labelLarge)
                Slider(
                    value = mbps.toFloat(),
                    onValueChange = { mbps = it.roundToInt() },
                    valueRange = 4f..60f,
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.End,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    OutlinedButton(onClick = onDismiss) { Text("Close") }
                    Spacer(Modifier.width(10.dp))
                    Button(
                        onClick = {
                            onApplyRemoteConfig(
                                preset,
                                customWText.toIntOrNull()?.coerceIn(640, 3840) ?: recW,
                                customHText.toIntOrNull()?.coerceIn(360, 2160) ?: recH,
                                pct,
                                fps,
                                mbps,
                            )
                        },
                    ) {
                        Text("Apply")
                    }
                }
            }
        }
    }
}

private class StreamInputView(
    context: Context,
    trackpadSink: TrackpadSink,
    touchPenSink: TouchPenSink,
    private val onCommitAscii: (CharSequence) -> Unit,
    private val onScancode: (Int, Boolean, Boolean) -> Unit,
) : View(context) {

    var tool: ActivePointerTool = ActivePointerTool.TRACKPAD
    var viewport: VideoViewportRect = VideoViewportRect(0f, 0f, 1920f, 1080f)

    private val trackpad = TrackpadController(
        sink = trackpadSink,
        density = context.resources.displayMetrics.density,
    )
    private val touchPen = TouchPenHandler(touchPenSink)

    init {
        isFocusable = true
        isFocusableInTouchMode = true
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        return when (tool) {
            ActivePointerTool.TRACKPAD -> trackpad.onMotionEvent(event)
            ActivePointerTool.TOUCH -> touchPen.handleMotionEvent(event, viewport, forceInkForTouch = false)
            ActivePointerTool.INK -> touchPen.handleMotionEvent(event, viewport, forceInkForTouch = true)
        }
    }

    override fun onHoverEvent(event: MotionEvent): Boolean {
        if (event.pointerCount > 0 && (
                event.getToolType(0) == MotionEvent.TOOL_TYPE_STYLUS ||
                    event.getToolType(0) == MotionEvent.TOOL_TYPE_ERASER
                )
        ) {
            return touchPen.handleMotionEvent(event, viewport, forceInkForTouch = false)
        }
        return super.onHoverEvent(event)
    }

    override fun onCheckIsTextEditor(): Boolean = true

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        outAttrs.inputType = EditorInfo.TYPE_CLASS_TEXT or EditorInfo.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_ACTION_NONE
        return object : BaseInputConnection(this, false) {
            override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                if (!text.isNullOrEmpty()) {
                    onCommitAscii(text)
                }
                return true
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                repeat(beforeLength.coerceAtLeast(1).coerceAtMost(8)) {
                    onScancode(0x0E, false, true)
                    onScancode(0x0E, false, false)
                }
                return true
            }

            override fun performEditorAction(actionCode: Int): Boolean {
                onScancode(0x1C, false, true)
                onScancode(0x1C, false, false)
                return true
            }
        }
    }
}
