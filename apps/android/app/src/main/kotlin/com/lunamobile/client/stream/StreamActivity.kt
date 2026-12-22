package com.lunamobile.client.stream

import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.lunamobile.client.input.MultiTouchCapturer
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.TouchBatchPacket
import com.lunamobile.client.protocol.VideoCodecId
import java.util.Locale
import kotlin.math.roundToInt

/**
 * Parâmetros tipados de inicialização da sessão de streaming passados pela `MainActivity`.
 * Novos campos da Onda 2 possuem valores padrão para manter 100% de retrocompatibilidade.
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
    val certFingerprintSha256: String = "",
    val tailscaleAddress: String? = null,
    val launchPackage: String? = null,
    val targetDpi: Int = 0,
    val showLatencyStats: Boolean = false,
)

/**
 * Métricas opcionais fornecidas pela camada de rede para complementar o overlay de estatísticas.
 */
data class StreamOverlayStats(
    val renderedFps: Float,
    val decodeLatencyMs: Float,
    val bitrateKbps: Int,
    val codec: VideoCodecId,
    val lowLatencyEnabled: Boolean,
    val rttMs: Float? = null,
    val statusNote: String? = null,
)

/**
 * Contrato de pipeline de mídia/rede conectado pela sessão ativa ao `StreamActivity`.
 * Métodos adicionados na Onda 1 possuem implementação padrão vazia para retrocompatibilidade.
 */
interface StreamSessionCallbacks {
    fun onSurfaceReady(surface: Surface, width: Int, height: Int, args: StreamLaunchArgs)
    fun onSurfaceDestroyed()
    fun onTouchBatch(batch: TouchBatchPacket)

    fun onAndroidNavKey(keycode: Int) {}
    fun onRequestKeyframe() {}
    fun onDisconnectRequested(shutdownVm: Boolean) {}
    fun onStatsVisibilityChanged(visible: Boolean) {}
}

/**
 * Activity imersiva borda-a-borda com `SurfaceView` dedicada preservando aspect ratio,
 * captura multi-touch de até 10 dedos, pipeline `HardwareVideoDecoder` / `LowLatencyAudioPlayer`,
 * sessão E2E via `StreamSessionController` e HUD retrátil leve acionado pelo botão Voltar ou `≡`.
 */
class StreamActivity : ComponentActivity(), SurfaceHolder.Callback {
    private lateinit var launchArgs: StreamLaunchArgs
    private lateinit var rootLayout: FrameLayout
    private lateinit var surfaceView: SurfaceView
    private lateinit var hudToggleButton: TextView
    private lateinit var statsBadge: TextView
    private lateinit var statusPill: TextView
    private lateinit var hudScrim: View
    private lateinit var hudPanel: LinearLayout
    private lateinit var statsToggleButton: TextView

    private val touchCapturer = MultiTouchCapturer()
    private val mainHandler = Handler(Looper.getMainLooper())

    val videoDecoder = HardwareVideoDecoder()
    val audioPlayer = LowLatencyAudioPlayer()

    var sessionController: StreamSessionController? = null
        private set

    var sessionCallbacks: StreamSessionCallbacks? = null

    private var hudVisible = false
    private var statsVisible = false
    private var streamWidth = 1920
    private var streamHeight = 1080
    private var externalStatsOverride: StreamOverlayStats? = null
    private var disconnectedByUser = false

    private val statsRefreshRunnable = object : Runnable {
        override fun run() {
            if (!statsVisible || isDestroyed) return
            renderStatsText()
            mainHandler.postDelayed(this, STATS_REFRESH_MS)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        configureWindowMode()

        launchArgs = parseArgs(intent)
        streamWidth = launchArgs.targetWidth.coerceAtLeast(1)
        streamHeight = launchArgs.targetHeight.coerceAtLeast(1)
        touchCapturer.updateFrameDimensions(streamWidth, streamHeight)
        touchCapturer.setPreserveAspectRatio(true)

        buildViewHierarchy()
        setContentView(rootLayout)
        applySafeInsetsToHudControls()
        enableImmersiveFullscreen()

        if (sessionCallbacks == null) {
            val controller = StreamSessionController(
                context = applicationContext,
                args = launchArgs,
                videoDecoder = videoDecoder,
                audioPlayer = audioPlayer,
                onStatusChanged = { status ->
                    runOnUiThread { renderSessionStatus(status) }
                },
                onStatsUpdated = { stats ->
                    updateStreamStats(stats)
                },
                onViewportChanged = { width, height ->
                    updateStreamDimensions(width, height)
                },
            )
            sessionController = controller
            sessionCallbacks = controller.asCallbacks()
        }

        if (launchArgs.showLatencyStats) {
            toggleStats(true)
        }

        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    toggleHud(!hudVisible)
                }
            },
        )
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            enableImmersiveFullscreen()
        }
    }

    override fun onResume() {
        super.onResume()
        enableImmersiveFullscreen()
        if (statsVisible) {
            scheduleStatsRefresh()
        }
    }

    override fun onPause() {
        mainHandler.removeCallbacks(statsRefreshRunnable)
        super.onPause()
    }

    override fun onDestroy() {
        mainHandler.removeCallbacks(statsRefreshRunnable)
        if (!disconnectedByUser) {
            sessionController?.close()
        }
        sessionController = null
        videoDecoder.stop()
        audioPlayer.stop()
        super.onDestroy()
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        HardwareVideoDecoder.applySurfaceFrameRate(holder.surface, launchArgs.targetFps)
        sessionCallbacks?.onSurfaceReady(
            surface = holder.surface,
            width = surfaceView.width,
            height = surfaceView.height,
            args = launchArgs,
        )
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        HardwareVideoDecoder.applySurfaceFrameRate(holder.surface, launchArgs.targetFps)
        touchCapturer.updateFrameDimensions(streamWidth, streamHeight)
        sessionCallbacks?.onSurfaceReady(
            surface = holder.surface,
            width = width,
            height = height,
            args = launchArgs,
        )
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        videoDecoder.stop()
        sessionCallbacks?.onSurfaceDestroyed()
    }

    /**
     * Inicia/atualiza o decodificador de vídeo por hardware diretamente na `Surface` atual.
     */
    fun attachSurfaceToDecoder(
        surface: Surface,
        width: Int = streamWidth,
        height: Int = streamHeight,
    ): Boolean {
        updateStreamDimensions(width, height)
        return videoDecoder.start(
            surface = surface,
            width = streamWidth,
            height = streamHeight,
            targetFps = launchArgs.targetFps,
            codec = launchArgs.codec,
        )
    }

    /**
     * Atualiza a resolução alvo do stream (ex.: após evento `ViewportChanged` do host),
     * reajustando visualmente o letterbox/pillarbox e o mapeamento multi-touch.
     */
    fun updateStreamDimensions(width: Int, height: Int) {
        val safeW = width.coerceAtLeast(1)
        val safeH = height.coerceAtLeast(1)
        if (safeW == streamWidth && safeH == streamHeight) return
        streamWidth = safeW
        streamHeight = safeH
        touchCapturer.updateFrameDimensions(safeW, safeH)
        runOnUiThread {
            if (::rootLayout.isInitialized) {
                layoutSurfacePreservingAspect(rootLayout.width, rootLayout.height)
            }
        }
    }

    /**
     * Permite que a camada de rede atualize FPS/latência/bitrate/RTT exibidos no overlay de estatísticas.
     */
    fun updateStreamStats(stats: StreamOverlayStats) {
        externalStatsOverride = stats
        if (statsVisible) {
            runOnUiThread { renderStatsText() }
        }
    }

    private fun renderSessionStatus(status: StreamSessionStatus) {
        if (isDestroyed || !::statusPill.isInitialized) return
        when (status) {
            StreamSessionStatus.Idle,
            StreamSessionStatus.Stopped,
            is StreamSessionStatus.Streaming,
            -> {
                statusPill.visibility = View.GONE
            }

            StreamSessionStatus.ConnectingControl -> {
                showStatusPill("Conectando via TLS 1.3...", "#557C8CFF")
            }

            StreamSessionStatus.Negotiating -> {
                showStatusPill("Negociando sessão e chave AEAD...", "#5539D2B4")
            }

            is StreamSessionStatus.ReconnectingGraceHold -> {
                showStatusPill(
                    "Reconectando (GraceHold ${status.attempt}/${status.maxAttempts})...",
                    "#88F59E0B",
                )
            }

            is StreamSessionStatus.Failed -> {
                showStatusPill(status.message, "#88FF6B81")
            }
        }
    }

    private fun showStatusPill(message: String, strokeColorHex: String) {
        statusPill.text = message
        statusPill.background = createRoundedDrawable(
            fillColor = Color.parseColor("#D90D1422"),
            strokeColor = Color.parseColor(strokeColorHex),
            radiusDp = 12,
        )
        statusPill.visibility = View.VISIBLE
    }

    private fun configureWindowMode() {
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
        }
    }

    private fun enableImmersiveFullscreen() {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        val controller = WindowInsetsControllerCompat(window, window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }

    private fun buildViewHierarchy() {
        surfaceView = SurfaceView(this).apply {
            holder.addCallback(this@StreamActivity)
            setBackgroundColor(Color.BLACK)
            isClickable = false
            isFocusable = false
        }

        rootLayout = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            isFocusable = true
            isFocusableInTouchMode = true

            addView(
                surfaceView,
                FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    Gravity.CENTER,
                ),
            )

            addOnLayoutChangeListener { _, left, top, right, bottom, oldLeft, oldTop, oldRight, oldBottom ->
                val newW = right - left
                val newH = bottom - top
                if (newW != oldRight - oldLeft || newH != oldBottom - oldTop) {
                    layoutSurfacePreservingAspect(newW, newH)
                }
            }

            setOnTouchListener { view, event ->
                if (hudVisible) {
                    return@setOnTouchListener false
                }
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

        statusPill = TextView(this).apply {
            visibility = View.GONE
            setTextColor(Color.parseColor("#EAF0FA"))
            textSize = 12f
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
            maxWidth = dp(420)
            setPadding(dp(14), dp(8), dp(14), dp(8))
            background = createRoundedDrawable(
                fillColor = Color.parseColor("#D90D1422"),
                strokeColor = Color.parseColor("#557C8CFF"),
                radiusDp = 12,
            )
        }
        rootLayout.addView(
            statusPill,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.CENTER_HORIZONTAL,
            ).apply {
                setMargins(dp(16), dp(14), dp(16), dp(12))
            },
        )

        statsBadge = TextView(this).apply {
            visibility = View.GONE
            setTextColor(Color.parseColor("#EAF0FA"))
            textSize = 11f
            typeface = Typeface.MONOSPACE
            setPadding(dp(10), dp(6), dp(10), dp(6))
            background = createRoundedDrawable(
                fillColor = Color.parseColor("#CC0D1422"),
                strokeColor = Color.parseColor("#5539D2B4"),
                radiusDp = 8,
            )
        }
        rootLayout.addView(
            statsBadge,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.END,
            ).apply {
                setMargins(dp(12), dp(12), dp(12), dp(12))
            },
        )

        hudToggleButton = TextView(this).apply {
            text = "≡"
            setTextColor(Color.parseColor("#EAF0FA"))
            textSize = 16f
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
            contentDescription = "Abrir menu da sessão"
            background = createRoundedDrawable(
                fillColor = Color.parseColor("#990D1422"),
                strokeColor = Color.parseColor("#557C8CFF"),
                radiusDp = 18,
            )
            setOnClickListener { toggleHud(!hudVisible) }
        }
        rootLayout.addView(
            hudToggleButton,
            FrameLayout.LayoutParams(dp(36), dp(36), Gravity.TOP or Gravity.START).apply {
                setMargins(dp(12), dp(12), dp(12), dp(12))
            },
        )

        hudScrim = View(this).apply {
            visibility = View.GONE
            setBackgroundColor(Color.parseColor("#73000000"))
            alpha = 0f
            setOnClickListener { toggleHud(false) }
        }
        rootLayout.addView(
            hudScrim,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            ),
        )

        hudPanel = buildHudPanel()
        hudPanel.visibility = View.GONE
        hudPanel.alpha = 0f
        rootLayout.addView(
            hudPanel,
            FrameLayout.LayoutParams(dp(276), FrameLayout.LayoutParams.MATCH_PARENT, Gravity.START),
        )
    }

    private fun buildHudPanel(): LinearLayout {
        val panel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(18), dp(16), dp(18))
            background = GradientDrawable().apply {
                setColor(Color.parseColor("#F00D1422"))
                setStroke(dp(1), Color.parseColor("#387C8CFF"))
            }
            isClickable = true
        }

        val headerRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val titleBlock = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        }
        titleBlock.addView(
            TextView(this).apply {
                text = launchArgs.hostName
                setTextColor(Color.parseColor("#EAF0FA"))
                textSize = 15f
                typeface = Typeface.DEFAULT_BOLD
                maxLines = 1
            },
        )
        titleBlock.addView(
            TextView(this).apply {
                text = "${launchArgs.targetWidth}×${launchArgs.targetHeight} • " +
                    "${launchArgs.targetFps} FPS • ${codecLabel(launchArgs.codec)}"
                setTextColor(Color.parseColor("#9BA8C2"))
                textSize = 11f
            },
        )
        headerRow.addView(titleBlock)
        headerRow.addView(
            TextView(this).apply {
                text = "✕"
                setTextColor(Color.parseColor("#9BA8C2"))
                textSize = 16f
                gravity = Gravity.CENTER
                setPadding(dp(8), dp(4), dp(4), dp(4))
                contentDescription = "Fechar HUD"
                setOnClickListener { toggleHud(false) }
            },
        )
        panel.addView(headerRow)

        val scrollContent = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, dp(14), 0, 0)
        }

        scrollContent.addView(sectionLabel("Navegação Android"))
        val navRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply {
                bottomMargin = dp(12)
            }
        }
        navRow.addView(
            compactHudButton("Voltar") {
                sessionCallbacks?.onAndroidNavKey(KeyEvent.KEYCODE_BACK)
                toggleHud(false)
            },
            weightButtonParams(endMarginDp = 6),
        )
        navRow.addView(
            compactHudButton("Home") {
                sessionCallbacks?.onAndroidNavKey(KeyEvent.KEYCODE_HOME)
                toggleHud(false)
            },
            weightButtonParams(startMarginDp = 3, endMarginDp = 3),
        )
        navRow.addView(
            compactHudButton("Recentes") {
                sessionCallbacks?.onAndroidNavKey(KeyEvent.KEYCODE_APP_SWITCH)
                toggleHud(false)
            },
            weightButtonParams(startMarginDp = 6),
        )
        scrollContent.addView(navRow)

        scrollContent.addView(sectionLabel("Diagnóstico & Vídeo"))
        scrollContent.addView(
            actionHudButton("Pedir Keyframe", fillColor = "#1F2B42", strokeColor = "#447C8CFF") {
                sessionCallbacks?.onRequestKeyframe()
                toggleHud(false)
            },
        )
        statsToggleButton = actionHudButton(
            label = statsToggleLabel(),
            fillColor = "#1F2B42",
            strokeColor = "#4439D2B4",
        ) {
            toggleStats(!statsVisible)
        }
        scrollContent.addView(statsToggleButton)

        scrollContent.addView(sectionLabel("Sessão"))
        scrollContent.addView(
            actionHudButton(
                label = "Desconectar (Manter VM ligada)",
                fillColor = "#242D40",
                strokeColor = "#559BA8C2",
            ) {
                disconnectAndFinish(shutdownVm = false)
            },
        )
        scrollContent.addView(
            actionHudButton(
                label = "Desconectar e Desligar VM",
                fillColor = "#3B1E2A",
                strokeColor = "#88FF6B81",
            ) {
                disconnectAndFinish(shutdownVm = true)
            },
        )

        val scrollView = ScrollView(this).apply {
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                0,
                1f,
            )
            addView(scrollContent)
        }
        panel.addView(scrollView)
        return panel
    }

    private fun applySafeInsetsToHudControls() {
        ViewCompat.setOnApplyWindowInsetsListener(rootLayout) { _, insets ->
            val cutout = insets.getInsets(WindowInsetsCompat.Type.displayCutout())
            val safeLeft = cutout.left.coerceAtLeast(dp(10))
            val safeTop = cutout.top.coerceAtLeast(dp(10))
            val safeRight = cutout.right.coerceAtLeast(dp(10))

            (hudToggleButton.layoutParams as? FrameLayout.LayoutParams)?.let { lp ->
                lp.leftMargin = safeLeft + dp(4)
                lp.topMargin = safeTop + dp(4)
                hudToggleButton.layoutParams = lp
            }
            (statsBadge.layoutParams as? FrameLayout.LayoutParams)?.let { lp ->
                lp.rightMargin = safeRight + dp(4)
                lp.topMargin = safeTop + dp(4)
                statsBadge.layoutParams = lp
            }
            (statusPill.layoutParams as? FrameLayout.LayoutParams)?.let { lp ->
                lp.topMargin = safeTop + dp(4)
                statusPill.layoutParams = lp
            }
            hudPanel.setPadding(
                safeLeft + dp(12),
                safeTop + dp(12),
                dp(16),
                dp(16),
            )
            insets
        }
    }

    private fun layoutSurfacePreservingAspect(containerWidth: Int, containerHeight: Int) {
        if (containerWidth <= 0 || containerHeight <= 0) return
        val rect = touchCapturer.computeViewportRect(containerWidth, containerHeight)
        val targetW = rect.contentWidth.roundToInt().coerceAtLeast(1)
        val targetH = rect.contentHeight.roundToInt().coerceAtLeast(1)
        val lp = surfaceView.layoutParams as? FrameLayout.LayoutParams ?: return
        if (lp.width != targetW || lp.height != targetH || lp.gravity != Gravity.CENTER) {
            lp.width = targetW
            lp.height = targetH
            lp.gravity = Gravity.CENTER
            surfaceView.layoutParams = lp
        }
    }

    private fun toggleHud(show: Boolean) {
        if (hudVisible == show) return
        hudVisible = show
        val panelWidth = hudPanel.width.takeIf { it > 0 }?.toFloat() ?: dp(276).toFloat()

        hudScrim.animate().cancel()
        hudPanel.animate().cancel()

        if (show) {
            hudScrim.visibility = View.VISIBLE
            hudPanel.visibility = View.VISIBLE
            hudPanel.translationX = -panelWidth
            hudScrim.animate().alpha(1f).setDuration(HUD_ANIM_MS).start()
            hudPanel.animate()
                .translationX(0f)
                .alpha(1f)
                .setDuration(HUD_ANIM_MS)
                .start()
        } else {
            hudScrim.animate()
                .alpha(0f)
                .setDuration(HUD_ANIM_MS)
                .withEndAction { hudScrim.visibility = View.GONE }
                .start()
            hudPanel.animate()
                .translationX(-panelWidth)
                .alpha(0f)
                .setDuration(HUD_ANIM_MS)
                .withEndAction { hudPanel.visibility = View.GONE }
                .start()
            enableImmersiveFullscreen()
        }
    }

    private fun toggleStats(show: Boolean) {
        statsVisible = show
        statsBadge.visibility = if (show) View.VISIBLE else View.GONE
        statsToggleButton.text = statsToggleLabel()
        sessionCallbacks?.onStatsVisibilityChanged(show)
        if (show) {
            scheduleStatsRefresh()
        } else {
            mainHandler.removeCallbacks(statsRefreshRunnable)
        }
    }

    private fun scheduleStatsRefresh() {
        mainHandler.removeCallbacks(statsRefreshRunnable)
        renderStatsText()
        mainHandler.postDelayed(statsRefreshRunnable, STATS_REFRESH_MS)
    }

    private fun renderStatsText() {
        val ext = externalStatsOverride
        val decoder = videoDecoder.snapshotStats()

        val fps = ext?.renderedFps ?: decoder.renderedFps
        val decodeMs = ext?.decodeLatencyMs ?: decoder.decodeLatencyMs
        val bitrateKbps = ext?.bitrateKbps?.takeIf { it > 0 }
            ?: decoder.bitrateKbps.takeIf { it > 0 }
            ?: launchArgs.bitrateKbps
        val isMeasuredBitrate = (ext?.bitrateKbps ?: 0) > 0 || decoder.bitrateKbps > 0
        val codec = ext?.codec ?: if (decoder.isRunning) decoder.codec else launchArgs.codec
        val lowLatency = ext?.lowLatencyEnabled ?: decoder.lowLatencyEnabled
        val rttMs = ext?.rttMs
        val statusNote = ext?.statusNote

        val bitrateMbps = bitrateKbps / 1000f
        val bitrateSuffix = if (isMeasuredBitrate) "" else " alvo"
        val codecText = buildString {
            append(codecLabel(codec))
            if (lowLatency) append(" LL")
        }

        statsBadge.text = buildString {
            append(String.format(Locale.US, "%.1f FPS", fps))
            append(" | ")
            append(String.format(Locale.US, "%.1f ms", decodeMs))
            append(" | ")
            append(String.format(Locale.US, "%.1f Mbps%s", bitrateMbps, bitrateSuffix))
            append(" | ")
            append(codecText)
            if (rttMs != null) {
                append(String.format(Locale.US, " | RTT %.0f ms", rttMs))
            }
            if (!statusNote.isNullOrBlank()) {
                append(" | ")
                append(statusNote)
            }
        }
    }

    private fun disconnectAndFinish(shutdownVm: Boolean) {
        hudVisible = false
        disconnectedByUser = true
        sessionCallbacks?.onDisconnectRequested(shutdownVm = shutdownVm)
        finish()
    }

    private fun statsToggleLabel(): String =
        if (statsVisible) "Ocultar Estatísticas" else "Mostrar Estatísticas"

    private fun codecLabel(codec: VideoCodecId): String = when (codec) {
        VideoCodecId.H264 -> "H.264"
        VideoCodecId.Hevc -> "HEVC"
    }

    private fun sectionLabel(title: String): TextView = TextView(this).apply {
        text = title.uppercase(Locale.ROOT)
        setTextColor(Color.parseColor("#7C8CFF"))
        textSize = 10f
        typeface = Typeface.DEFAULT_BOLD
        letterSpacing = 0.08f
        setPadding(0, dp(4), 0, dp(6))
    }

    private fun compactHudButton(label: String, onClick: () -> Unit): TextView =
        TextView(this).apply {
            text = label
            setTextColor(Color.parseColor("#EAF0FA"))
            textSize = 12f
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
            setPadding(dp(6), dp(10), dp(6), dp(10))
            background = createRoundedDrawable(
                fillColor = Color.parseColor("#1B263B"),
                strokeColor = Color.parseColor("#447C8CFF"),
                radiusDp = 8,
            )
            setOnClickListener { onClick() }
        }

    private fun actionHudButton(
        label: String,
        fillColor: String,
        strokeColor: String,
        onClick: () -> Unit,
    ): TextView = TextView(this).apply {
        text = label
        setTextColor(Color.parseColor("#EAF0FA"))
        textSize = 13f
        typeface = Typeface.DEFAULT_BOLD
        gravity = Gravity.CENTER_VERTICAL
        setPadding(dp(12), dp(11), dp(12), dp(11))
        background = createRoundedDrawable(
            fillColor = Color.parseColor(fillColor),
            strokeColor = Color.parseColor(strokeColor),
            radiusDp = 8,
        )
        layoutParams = LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply {
            bottomMargin = dp(8)
        }
        setOnClickListener { onClick() }
    }

    private fun weightButtonParams(
        startMarginDp: Int = 0,
        endMarginDp: Int = 0,
    ): LinearLayout.LayoutParams = LinearLayout.LayoutParams(
        0,
        LinearLayout.LayoutParams.WRAP_CONTENT,
        1f,
    ).apply {
        leftMargin = dp(startMarginDp)
        rightMargin = dp(endMarginDp)
    }

    private fun createRoundedDrawable(
        fillColor: Int,
        strokeColor: Int,
        radiusDp: Int,
    ): GradientDrawable = GradientDrawable().apply {
        shape = GradientDrawable.RECTANGLE
        cornerRadius = dp(radiusDp).toFloat()
        setColor(fillColor)
        setStroke(dp(1), strokeColor)
    }

    private fun dp(value: Int): Int =
        (value * resources.displayMetrics.density).roundToInt()

    companion object {
        private const val HUD_ANIM_MS = 180L
        private const val STATS_REFRESH_MS = 500L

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
        const val EXTRA_CERT_FINGERPRINT = "extra_cert_fingerprint"
        const val EXTRA_TAILSCALE_ADDRESS = "extra_tailscale_address"
        const val EXTRA_LAUNCH_PACKAGE = "extra_launch_package"
        const val EXTRA_TARGET_DPI = "extra_target_dpi"
        const val EXTRA_SHOW_LATENCY_STATS = "extra_show_latency_stats"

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
                putExtra(EXTRA_CERT_FINGERPRINT, args.certFingerprintSha256)
                if (!args.tailscaleAddress.isNullOrBlank()) {
                    putExtra(EXTRA_TAILSCALE_ADDRESS, args.tailscaleAddress)
                }
                if (!args.launchPackage.isNullOrBlank()) {
                    putExtra(EXTRA_LAUNCH_PACKAGE, args.launchPackage)
                }
                if (args.targetDpi > 0) {
                    putExtra(EXTRA_TARGET_DPI, args.targetDpi)
                }
                putExtra(EXTRA_SHOW_LATENCY_STATS, args.showLatencyStats)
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
                certFingerprintSha256 = intent?.getStringExtra(EXTRA_CERT_FINGERPRINT).orEmpty(),
                tailscaleAddress = intent?.getStringExtra(EXTRA_TAILSCALE_ADDRESS),
                launchPackage = intent?.getStringExtra(EXTRA_LAUNCH_PACKAGE),
                targetDpi = intent?.getIntExtra(EXTRA_TARGET_DPI, 0) ?: 0,
                showLatencyStats = intent?.getBooleanExtra(EXTRA_SHOW_LATENCY_STATS, false) ?: false,
            )
        }
    }
}
