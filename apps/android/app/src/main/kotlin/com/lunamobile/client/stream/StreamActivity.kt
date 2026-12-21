package com.lunamobile.client.stream

import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.WindowManager
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.lunamobile.client.input.MultiTouchCapturer
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.TouchBatchPacket
import com.lunamobile.client.protocol.VideoCodecId

/**
 * Parâmetros tipados de inicialização da sessão de streaming passados pela `MainActivity`.
 */
data class StreamLaunchArgs(
    val hostAddress: String,
    val hostName: String,
    val controlPort: Int = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
    val mediaUdpPort: Int = LunaProtocolConstants.DEFAULT_MEDIA_UDP_PORT,
    val targetWidth: Int = 1920,
    val targetHeight: Int = 1080,
    val targetFps: Int = 60,
    val bitrateKbps: Int = 20_000,
    val codec: VideoCodecId = VideoCodecId.H264,
    val muteHostSpeakers: Boolean = true,
)

/**
 * Contrato de pipeline de mídia/rede para `@worker-android-stream` conectar na Onda 1
 * (`MediaCodec` Low-Latency, `AudioTrack` Fast Track Opus e transporte UDP ChaCha20-Poly1305).
 */
interface StreamSessionCallbacks {
    fun onSurfaceReady(surface: Surface, width: Int, height: Int, args: StreamLaunchArgs)
    fun onSurfaceDestroyed()
    fun onTouchBatch(batch: TouchBatchPacket)
}

/**
 * Activity imersiva fullscreen com `SurfaceView` dedicada e captura multi-touch de até 10 dedos.
 */
class StreamActivity : ComponentActivity(), SurfaceHolder.Callback {
    private lateinit var launchArgs: StreamLaunchArgs
    private lateinit var surfaceView: SurfaceView
    private val touchCapturer = MultiTouchCapturer()

    var sessionCallbacks: StreamSessionCallbacks? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        launchArgs = parseArgs(intent)
        touchCapturer.updateFrameDimensions(launchArgs.targetWidth, launchArgs.targetHeight)

        surfaceView = SurfaceView(this).apply {
            holder.addCallback(this@StreamActivity)
            setBackgroundColor(Color.BLACK)
            isFocusable = true
            isFocusableInTouchMode = true
            setOnTouchListener { view, event ->
                val batch = touchCapturer.capture(
                    event = event,
                    viewWidth = view.width,
                    viewHeight = view.height,
                )
                if (batch != null) {
                    sessionCallbacks?.onTouchBatch(batch)
                }
                if (event.actionMasked == MotionEvent.ACTION_UP) {
                    view.performClick()
                }
                true
            }
        }

        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            addView(
                surfaceView,
                FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT,
                ),
            )
        }
        setContentView(root)
        enableImmersiveFullscreen()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            enableImmersiveFullscreen()
        }
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        sessionCallbacks?.onSurfaceReady(
            surface = holder.surface,
            width = surfaceView.width,
            height = surfaceView.height,
            args = launchArgs,
        )
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        touchCapturer.updateFrameDimensions(launchArgs.targetWidth, launchArgs.targetHeight)
        sessionCallbacks?.onSurfaceReady(
            surface = holder.surface,
            width = width,
            height = height,
            args = launchArgs,
        )
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        sessionCallbacks?.onSurfaceDestroyed()
    }

    private fun enableImmersiveFullscreen() {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        val controller = WindowInsetsControllerCompat(window, window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }

    companion object {
        const val EXTRA_HOST_ADDRESS = "extra_host_address"
        const val EXTRA_HOST_NAME = "extra_host_name"
        const val EXTRA_CONTROL_PORT = "extra_control_port"
        const val EXTRA_MEDIA_UDP_PORT = "extra_media_udp_port"
        const val EXTRA_TARGET_WIDTH = "extra_target_width"
        const val EXTRA_TARGET_HEIGHT = "extra_target_height"
        const val EXTRA_TARGET_FPS = "extra_target_fps"
        const val EXTRA_BITRATE_KBPS = "extra_bitrate_kbps"
        const val EXTRA_CODEC = "extra_codec"
        const val EXTRA_MUTE_HOST_SPEAKERS = "extra_mute_host_speakers"

        fun createIntent(context: Context, args: StreamLaunchArgs): Intent =
            Intent(context, StreamActivity::class.java).apply {
                putExtra(EXTRA_HOST_ADDRESS, args.hostAddress)
                putExtra(EXTRA_HOST_NAME, args.hostName)
                putExtra(EXTRA_CONTROL_PORT, args.controlPort)
                putExtra(EXTRA_MEDIA_UDP_PORT, args.mediaUdpPort)
                putExtra(EXTRA_TARGET_WIDTH, args.targetWidth)
                putExtra(EXTRA_TARGET_HEIGHT, args.targetHeight)
                putExtra(EXTRA_TARGET_FPS, args.targetFps)
                putExtra(EXTRA_BITRATE_KBPS, args.bitrateKbps)
                putExtra(EXTRA_CODEC, args.codec.name)
                putExtra(EXTRA_MUTE_HOST_SPEAKERS, args.muteHostSpeakers)
            }

        private fun parseArgs(intent: Intent?): StreamLaunchArgs {
            val codecName = intent?.getStringExtra(EXTRA_CODEC)
            val codec = if (codecName == VideoCodecId.Hevc.name) {
                VideoCodecId.Hevc
            } else {
                VideoCodecId.H264
            }
            return StreamLaunchArgs(
                hostAddress = intent?.getStringExtra(EXTRA_HOST_ADDRESS).orEmpty(),
                hostName = intent?.getStringExtra(EXTRA_HOST_NAME) ?: "Host LunaMobile",
                controlPort = intent?.getIntExtra(
                    EXTRA_CONTROL_PORT,
                    LunaProtocolConstants.DEFAULT_CONTROL_PORT,
                ) ?: LunaProtocolConstants.DEFAULT_CONTROL_PORT,
                mediaUdpPort = intent?.getIntExtra(
                    EXTRA_MEDIA_UDP_PORT,
                    LunaProtocolConstants.DEFAULT_MEDIA_UDP_PORT,
                ) ?: LunaProtocolConstants.DEFAULT_MEDIA_UDP_PORT,
                targetWidth = intent?.getIntExtra(EXTRA_TARGET_WIDTH, 1920) ?: 1920,
                targetHeight = intent?.getIntExtra(EXTRA_TARGET_HEIGHT, 1080) ?: 1080,
                targetFps = intent?.getIntExtra(EXTRA_TARGET_FPS, 60) ?: 60,
                bitrateKbps = intent?.getIntExtra(EXTRA_BITRATE_KBPS, 20_000) ?: 20_000,
                codec = codec,
                muteHostSpeakers = intent?.getBooleanExtra(EXTRA_MUTE_HOST_SPEAKERS, true) ?: true,
            )
        }
    }
}
