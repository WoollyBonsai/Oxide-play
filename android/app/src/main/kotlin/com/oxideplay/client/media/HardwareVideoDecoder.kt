package com.oxideplay.client.media

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.thread
import kotlin.concurrent.withLock

class HardwareVideoDecoder(
    private val onOutputSizeChanged: (width: Int, height: Int) -> Unit,
) {
    private data class QueuedFrame(
        val data: ByteArray,
        val timestampUs: Long,
        val isKeyframe: Boolean,
    )

    private val lock = ReentrantLock()
    private val stateChanged = lock.newCondition()
    private val frameQueue = LinkedBlockingQueue<QueuedFrame>(24)

    @Volatile
    private var running = false

    @Volatile
    private var surface: Surface? = null

    private var codecId: Int = 0 // 0=H264, 1=HEVC
    private var width: Int = 1280
    private var height: Int = 720
    private var configured: Boolean = false
    private var needReconfigure: Boolean = false
    private var awaitingKeyframe: Boolean = true
    private var codec: MediaCodec? = null
    private var workerThread: Thread? = null

    fun configure(codecId: Int, width: Int, height: Int) {
        lock.withLock {
            val w = width.coerceAtLeast(320)
            val h = height.coerceAtLeast(240)
            val changed = !configured || this.codecId != codecId || this.width != w || this.height != h
            this.codecId = codecId
            this.width = w
            this.height = h
            configured = true
            if (changed) {
                needReconfigure = true
                awaitingKeyframe = true
                frameQueue.clear()
                stateChanged.signalAll()
            }
        }
        startIfNeeded()
    }

    fun attachSurface(newSurface: Surface?) {
        lock.withLock {
            if (surface !== newSurface) {
                surface = newSurface
                needReconfigure = true
                awaitingKeyframe = true
                frameQueue.clear()
                stateChanged.signalAll()
            }
        }
        if (newSurface != null) startIfNeeded()
    }

    fun submitFrame(data: ByteArray, timestampUs: Long, isKeyframe: Boolean) {
        if (!running) return
        if (frameQueue.remainingCapacity() == 0) {
            // Drop older non-keyframes to preserve live gaming latency.
            if (isKeyframe) {
                frameQueue.clear()
            } else {
                frameQueue.poll()
            }
        }
        frameQueue.offer(QueuedFrame(data, timestampUs, isKeyframe))
    }

    fun release() {
        running = false
        lock.withLock {
            surface = null
            frameQueue.clear()
            stateChanged.signalAll()
        }
        workerThread?.join(500)
        workerThread = null
        releaseCodecInternal()
    }

    private fun startIfNeeded() {
        lock.withLock {
            if (running) return
            running = true
        }
        workerThread = thread(name = "oxide-mediacodec") {
            decoderLoop()
        }
    }

    private fun decoderLoop() {
        val bufferInfo = MediaCodec.BufferInfo()
        while (running) {
            var activeSurface: Surface?
            var targetCodecId: Int
            var targetW: Int
            var targetH: Int
            var shouldInit: Boolean

            lock.withLock {
                while (running && (surface == null || !configured)) {
                    stateChanged.await(100, TimeUnit.MILLISECONDS)
                }
                if (!running) break
                activeSurface = surface
                targetCodecId = codecId
                targetW = width
                targetH = height
                shouldInit = needReconfigure || codec == null
                if (shouldInit) needReconfigure = false
            }

            if (shouldInit) {
                activeSurface?.let { outSurface ->
                    releaseCodecInternal()
                    codec = createAndStartCodec(targetCodecId, targetW, targetH, outSurface)
                    awaitingKeyframe = true
                }
            }

            val mc = codec
            if (mc == null) {
                Thread.sleep(25)
                continue
            }

            val pkt = frameQueue.poll(12, TimeUnit.MILLISECONDS)
            if (pkt != null) {
                if (awaitingKeyframe) {
                    if (!pkt.isKeyframe) continue
                    awaitingKeyframe = false
                }
                feedInput(mc, pkt)
            }
            drainOutput(mc, bufferInfo)
        }
        releaseCodecInternal()
    }

    private fun createAndStartCodec(
        codecId: Int,
        width: Int,
        height: Int,
        outputSurface: Surface,
    ): MediaCodec? {
        val mime = when (codecId) {
            1 -> MediaFormat.MIMETYPE_VIDEO_HEVC
            else -> MediaFormat.MIMETYPE_VIDEO_AVC
        }
        return try {
            val format = MediaFormat.createVideoFormat(mime, width, height).apply {
                setInteger(MediaFormat.KEY_MAX_WIDTH, maxOf(width, 2560))
                setInteger(MediaFormat.KEY_MAX_HEIGHT, maxOf(height, 1440))
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
            }
            val mc = MediaCodec.createDecoderByType(mime)
            try {
                mc.configure(format, outputSurface, null, 0)
            } catch (e: Exception) {
                // Retry without aggressive low-latency keys on strict chipsets.
                val safeFormat = MediaFormat.createVideoFormat(mime, width, height)
                mc.reset()
                mc.configure(safeFormat, outputSurface, null, 0)
            }
            mc.start()
            onOutputSizeChanged(width, height)
            mc
        } catch (t: Throwable) {
            Log.e(TAG, "Failed creating MediaCodec ($mime ${width}x${height})", t)
            null
        }
    }

    private fun feedInput(mc: MediaCodec, frame: QueuedFrame) {
        try {
            val idx = mc.dequeueInputBuffer(8_000)
            if (idx < 0) return
            val buf: ByteBuffer = mc.getInputBuffer(idx) ?: return
            buf.clear()
            if (frame.data.size > buf.capacity()) {
                mc.queueInputBuffer(idx, 0, 0, frame.timestampUs, 0)
                return
            }
            buf.put(frame.data)
            val flags = if (frame.isKeyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
            mc.queueInputBuffer(idx, 0, frame.data.size, frame.timestampUs, flags)
        } catch (e: Exception) {
            Log.w(TAG, "feedInput failed; resetting decoder", e)
            lock.withLock { needReconfigure = true }
        }
    }

    private fun drainOutput(mc: MediaCodec, info: MediaCodec.BufferInfo) {
        try {
            while (true) {
                val outIdx = mc.dequeueOutputBuffer(info, 0)
                when {
                    outIdx >= 0 -> mc.releaseOutputBuffer(outIdx, true)
                    outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                        val fmt = mc.outputFormat
                        val w = fmt.getIntegerOrDefault(MediaFormat.KEY_WIDTH, width)
                        val h = fmt.getIntegerOrDefault(MediaFormat.KEY_HEIGHT, height)
                        if (w > 0 && h > 0) {
                            onOutputSizeChanged(w, h)
                        }
                    }
                    else -> break
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "drainOutput failed; resetting decoder", e)
            lock.withLock { needReconfigure = true }
        }
    }

    private fun releaseCodecInternal() {
        codec?.let { mc ->
            runCatching { mc.stop() }
            runCatching { mc.release() }
        }
        codec = null
    }

    private fun MediaFormat.getIntegerOrDefault(key: String, fallback: Int): Int =
        if (containsKey(key)) runCatching { getInteger(key) }.getOrDefault(fallback) else fallback

    companion object {
        private const val TAG = "OxideVideoDecoder"
    }
}
