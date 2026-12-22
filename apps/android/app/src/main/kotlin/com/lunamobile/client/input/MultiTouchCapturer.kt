package com.lunamobile.client.input

import android.view.MotionEvent
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.TouchAction
import com.lunamobile.client.protocol.TouchBatchPacket
import com.lunamobile.client.protocol.TouchPointer
import java.nio.ByteBuffer
import kotlin.math.roundToInt

/**
 * Retângulo ativo onde o vídeo do stream é renderizado dentro do container/`SurfaceView`
 * mantendo a proporção original (letterbox vertical ou pillarbox horizontal).
 */
data class ViewportRect(
    val offsetX: Float,
    val offsetY: Float,
    val contentWidth: Float,
    val contentHeight: Float,
)

/**
 * Coordenada já mapeada para o espaço inteiro do frame remoto (`0..frameWidth`, `0..frameHeight`).
 */
data class MappedPoint(
    val x: Int,
    val y: Int,
)

/**
 * Snapshot puro (sem dependência do Android SDK) de um ponteiro individual para testes JVM
 * e conversão determinística de lotes multi-touch.
 */
data class PointerSnapshot(
    val pointerId: Int,
    val toolType: Int = LunaProtocolConstants.TOUCH_TOOL_TYPE_FINGER,
    val x: Float,
    val y: Float,
    val pressure: Float = 1f,
)

/**
 * Snapshot puro de um evento multi-touch com até 10 dedos simultâneos.
 */
data class TouchEventSnapshot(
    val action: TouchAction,
    val actionIndex: Int,
    val pointers: List<PointerSnapshot>,
)

/**
 * Mapeador proporcional entre o espaço visual da `SurfaceView` (ou container pai) e a resolução
 * do stream remoto, lidando com telas de qualquer aspect ratio (letterbox/pillarbox).
 */
object ViewportMapper {
    fun computeViewportRect(
        viewWidth: Int,
        viewHeight: Int,
        frameWidth: Int,
        frameHeight: Int,
        preserveAspectRatio: Boolean = true,
    ): ViewportRect {
        val safeViewW = viewWidth.coerceAtLeast(1).toFloat()
        val safeViewH = viewHeight.coerceAtLeast(1).toFloat()
        if (!preserveAspectRatio || frameWidth <= 0 || frameHeight <= 0) {
            return ViewportRect(
                offsetX = 0f,
                offsetY = 0f,
                contentWidth = safeViewW,
                contentHeight = safeViewH,
            )
        }

        val frameAspect = frameWidth.toFloat() / frameHeight.toFloat()
        val viewAspect = safeViewW / safeViewH

        return when {
            viewAspect > frameAspect -> {
                // Tela mais larga que o stream: barras pretas laterais (pillarbox).
                val contentW = (safeViewH * frameAspect).coerceAtLeast(1f)
                val offsetX = (safeViewW - contentW) / 2f
                ViewportRect(
                    offsetX = offsetX,
                    offsetY = 0f,
                    contentWidth = contentW,
                    contentHeight = safeViewH,
                )
            }
            viewAspect < frameAspect -> {
                // Tela mais alta que o stream: barras pretas superior/inferior (letterbox).
                val contentH = (safeViewW / frameAspect).coerceAtLeast(1f)
                val offsetY = (safeViewH - contentH) / 2f
                ViewportRect(
                    offsetX = 0f,
                    offsetY = offsetY,
                    contentWidth = safeViewW,
                    contentHeight = contentH,
                )
            }
            else -> ViewportRect(
                offsetX = 0f,
                offsetY = 0f,
                contentWidth = safeViewW,
                contentHeight = safeViewH,
            )
        }
    }

    fun mapPoint(
        rawX: Float,
        rawY: Float,
        viewWidth: Int,
        viewHeight: Int,
        frameWidth: Int,
        frameHeight: Int,
        preserveAspectRatio: Boolean = true,
    ): MappedPoint {
        val safeFrameW = frameWidth.coerceIn(1, 0xFFFF)
        val safeFrameH = frameHeight.coerceIn(1, 0xFFFF)
        val rect = computeViewportRect(
            viewWidth = viewWidth,
            viewHeight = viewHeight,
            frameWidth = safeFrameW,
            frameHeight = safeFrameH,
            preserveAspectRatio = preserveAspectRatio,
        )
        return mapPointWithRect(
            rawX = rawX,
            rawY = rawY,
            rect = rect,
            frameWidth = safeFrameW,
            frameHeight = safeFrameH,
        )
    }

    fun mapPointWithRect(
        rawX: Float,
        rawY: Float,
        rect: ViewportRect,
        frameWidth: Int,
        frameHeight: Int,
    ): MappedPoint {
        val safeFrameW = frameWidth.coerceIn(1, 0xFFFF)
        val safeFrameH = frameHeight.coerceIn(1, 0xFFFF)
        val safeX = if (rawX.isFinite()) rawX else rect.offsetX
        val safeY = if (rawY.isFinite()) rawY else rect.offsetY
        val normX = ((safeX - rect.offsetX) / rect.contentWidth.coerceAtLeast(1f)).coerceIn(0f, 1f)
        val normY = ((safeY - rect.offsetY) / rect.contentHeight.coerceAtLeast(1f)).coerceIn(0f, 1f)
        return MappedPoint(
            x = (normX * safeFrameW).roundToInt().coerceIn(0, safeFrameW),
            y = (normY * safeFrameH).roundToInt().coerceIn(0, safeFrameH),
        )
    }
}

/**
 * Converte `MotionEvent` multi-touch (até 10 `pointerId` simultâneos) em `TouchBatchPacket`
 * mantendo `activePointersBitmask` de 16 bits para recuperação anti-dedo-preso no host e mapeamento
 * proporcional com preservação de aspect ratio (letterbox/pillarbox).
 */
class MultiTouchCapturer(
    private var frameWidth: Int = 1920,
    private var frameHeight: Int = 1080,
    private var preserveAspectRatio: Boolean = true,
) {
    private var batchSeq: Int = 0

    fun updateFrameDimensions(width: Int, height: Int) {
        frameWidth = width.coerceIn(1, 0xFFFF)
        frameHeight = height.coerceIn(1, 0xFFFF)
    }

    fun setPreserveAspectRatio(preserve: Boolean) {
        preserveAspectRatio = preserve
    }

    fun resetSequence() {
        batchSeq = 0
    }

    fun computeViewportRect(viewWidth: Int, viewHeight: Int): ViewportRect =
        ViewportMapper.computeViewportRect(
            viewWidth = viewWidth,
            viewHeight = viewHeight,
            frameWidth = frameWidth,
            frameHeight = frameHeight,
            preserveAspectRatio = preserveAspectRatio,
        )

    /**
     * Captura um `MotionEvent` e produz um `TouchBatchPacket` mapeado para `(frameWidth, frameHeight)`.
     * Retorna `null` para ações não suportadas ou quando nenhum ponteiro válido (`0..9`) está presente.
     */
    fun capture(
        event: MotionEvent,
        viewWidth: Int,
        viewHeight: Int,
    ): TouchBatchPacket? {
        val action = mapMotionAction(event.actionMasked) ?: return null
        val pointerCount = event.pointerCount
        if (pointerCount <= 0) return null

        val actionIndex = event.actionIndex.coerceIn(0, pointerCount - 1)
        val rawActionPointerId = event.getPointerId(actionIndex)
        val isSinglePointerAction =
            action == TouchAction.Down ||
                action == TouchAction.PointerDown ||
                action == TouchAction.Up ||
                action == TouchAction.PointerUp
        if (isSinglePointerAction && !isValidPointerId(rawActionPointerId)) {
            return null
        }

        val rect = computeViewportRect(viewWidth, viewHeight)
        val pointers = ArrayList<TouchPointer>(
            minOf(pointerCount, LunaProtocolConstants.MAX_TOUCH_POINTERS),
        )
        var activeBitmask = 0
        var resolvedActionPointerId = if (isValidPointerId(rawActionPointerId)) {
            rawActionPointerId
        } else {
            -1
        }

        for (i in 0 until pointerCount) {
            val pointerId = event.getPointerId(i)
            if (!isValidPointerId(pointerId)) continue
            if (resolvedActionPointerId < 0) {
                resolvedActionPointerId = pointerId
            }

            val mapped = ViewportMapper.mapPointWithRect(
                rawX = event.getX(i),
                rawY = event.getY(i),
                rect = rect,
                frameWidth = frameWidth,
                frameHeight = frameHeight,
            )
            val pressureU16 = pressureToU16(event.getPressure(i))

            pointers.add(
                TouchPointer(
                    pointerId = pointerId,
                    toolType = mapToolType(event.getToolType(i)),
                    x = mapped.x,
                    y = mapped.y,
                    pressureU16 = pressureU16,
                ),
            )

            if (!isPointerLeaving(action, pointerId, resolvedActionPointerId)) {
                activeBitmask = activeBitmask or (1 shl pointerId)
            }
        }

        if (pointers.isEmpty() || resolvedActionPointerId < 0) return null

        return TouchBatchPacket(
            batchSeq = nextSeq(),
            action = action,
            actionPointerId = resolvedActionPointerId,
            activePointersBitmask = activeBitmask,
            pointers = pointers,
        )
    }

    /**
     * Caminho puro JVM para validação em testes unitários sem `MotionEvent` mockado.
     */
    fun captureSnapshot(
        snapshot: TouchEventSnapshot,
        viewWidth: Int,
        viewHeight: Int,
    ): TouchBatchPacket? {
        val rawPointers = snapshot.pointers
        if (rawPointers.isEmpty()) return null

        val action = snapshot.action
        val actionIndex = snapshot.actionIndex.coerceIn(0, rawPointers.size - 1)
        val rawActionPointerId = rawPointers[actionIndex].pointerId
        val isSinglePointerAction =
            action == TouchAction.Down ||
                action == TouchAction.PointerDown ||
                action == TouchAction.Up ||
                action == TouchAction.PointerUp
        if (isSinglePointerAction && !isValidPointerId(rawActionPointerId)) {
            return null
        }

        val rect = computeViewportRect(viewWidth, viewHeight)
        val pointers = ArrayList<TouchPointer>(
            minOf(rawPointers.size, LunaProtocolConstants.MAX_TOUCH_POINTERS),
        )
        var activeBitmask = 0
        var resolvedActionPointerId = if (isValidPointerId(rawActionPointerId)) {
            rawActionPointerId
        } else {
            -1
        }

        for (i in rawPointers.indices) {
            val p = rawPointers[i]
            if (!isValidPointerId(p.pointerId)) continue
            if (resolvedActionPointerId < 0) {
                resolvedActionPointerId = p.pointerId
            }

            val mapped = ViewportMapper.mapPointWithRect(
                rawX = p.x,
                rawY = p.y,
                rect = rect,
                frameWidth = frameWidth,
                frameHeight = frameHeight,
            )
            val pressureU16 = pressureToU16(p.pressure)

            pointers.add(
                TouchPointer(
                    pointerId = p.pointerId,
                    toolType = p.toolType,
                    x = mapped.x,
                    y = mapped.y,
                    pressureU16 = pressureU16,
                ),
            )

            if (!isPointerLeaving(action, p.pointerId, resolvedActionPointerId)) {
                activeBitmask = activeBitmask or (1 shl p.pointerId)
            }
        }

        if (pointers.isEmpty() || resolvedActionPointerId < 0) return null

        return TouchBatchPacket(
            batchSeq = nextSeq(),
            action = action,
            actionPointerId = resolvedActionPointerId,
            activePointersBitmask = activeBitmask,
            pointers = pointers,
        )
    }

    /**
     * Caminho rápido sem lista intermediária para gravação direta em `ByteBuffer` reutilizado.
     * Retorna a quantidade de bytes escritos ou `0` se o evento for ignorado.
     */
    fun encodeIntoBuffer(
        event: MotionEvent,
        viewWidth: Int,
        viewHeight: Int,
        dst: ByteBuffer,
    ): Int {
        val action = mapMotionAction(event.actionMasked) ?: return 0
        val pointerCount = event.pointerCount
        if (pointerCount <= 0) return 0

        val actionIndex = event.actionIndex.coerceIn(0, pointerCount - 1)
        val rawActionPointerId = event.getPointerId(actionIndex)
        val isSinglePointerAction =
            action == TouchAction.Down ||
                action == TouchAction.PointerDown ||
                action == TouchAction.Up ||
                action == TouchAction.PointerUp
        if (isSinglePointerAction && !isValidPointerId(rawActionPointerId)) return 0

        var validCount = 0
        var activeBitmask = 0
        var resolvedActionPointerId = if (isValidPointerId(rawActionPointerId)) {
            rawActionPointerId
        } else {
            -1
        }
        for (i in 0 until pointerCount) {
            val pointerId = event.getPointerId(i)
            if (!isValidPointerId(pointerId)) continue
            if (resolvedActionPointerId < 0) {
                resolvedActionPointerId = pointerId
            }
            validCount++
            if (!isPointerLeaving(action, pointerId, resolvedActionPointerId)) {
                activeBitmask = activeBitmask or (1 shl pointerId)
            }
        }
        if (validCount == 0 || resolvedActionPointerId < 0) return 0

        val needed = LunaProtocolConstants.TOUCH_BATCH_HEADER_BYTES +
            (validCount * LunaProtocolConstants.TOUCH_POINTER_BYTES)
        if (dst.remaining() < needed) return 0

        val rect = computeViewportRect(viewWidth, viewHeight)
        val startPos = dst.position()
        TouchBatchPacket.writeHeader(
            dst = dst,
            batchSeq = nextSeq(),
            action = action,
            actionPointerId = resolvedActionPointerId,
            pointerCount = validCount,
            activePointersBitmask = activeBitmask,
        )

        for (i in 0 until pointerCount) {
            val pointerId = event.getPointerId(i)
            if (!isValidPointerId(pointerId)) continue
            val mapped = ViewportMapper.mapPointWithRect(
                rawX = event.getX(i),
                rawY = event.getY(i),
                rect = rect,
                frameWidth = frameWidth,
                frameHeight = frameHeight,
            )
            val pressureU16 = pressureToU16(event.getPressure(i))
            TouchBatchPacket.writePointer(
                dst = dst,
                pointerId = pointerId,
                toolType = mapToolType(event.getToolType(i)),
                x = mapped.x,
                y = mapped.y,
                pressureU16 = pressureU16,
            )
        }
        return dst.position() - startPos
    }

    /**
     * Variante zero-list do caminho rápido para testes unitários JVM de serialização direta.
     */
    fun encodeSnapshotIntoBuffer(
        snapshot: TouchEventSnapshot,
        viewWidth: Int,
        viewHeight: Int,
        dst: ByteBuffer,
    ): Int {
        val rawPointers = snapshot.pointers
        if (rawPointers.isEmpty()) return 0

        val action = snapshot.action
        val actionIndex = snapshot.actionIndex.coerceIn(0, rawPointers.size - 1)
        val rawActionPointerId = rawPointers[actionIndex].pointerId
        val isSinglePointerAction =
            action == TouchAction.Down ||
                action == TouchAction.PointerDown ||
                action == TouchAction.Up ||
                action == TouchAction.PointerUp
        if (isSinglePointerAction && !isValidPointerId(rawActionPointerId)) return 0

        var validCount = 0
        var activeBitmask = 0
        var resolvedActionPointerId = if (isValidPointerId(rawActionPointerId)) {
            rawActionPointerId
        } else {
            -1
        }
        for (i in rawPointers.indices) {
            val pointerId = rawPointers[i].pointerId
            if (!isValidPointerId(pointerId)) continue
            if (resolvedActionPointerId < 0) {
                resolvedActionPointerId = pointerId
            }
            validCount++
            if (!isPointerLeaving(action, pointerId, resolvedActionPointerId)) {
                activeBitmask = activeBitmask or (1 shl pointerId)
            }
        }
        if (validCount == 0 || resolvedActionPointerId < 0) return 0

        val needed = LunaProtocolConstants.TOUCH_BATCH_HEADER_BYTES +
            (validCount * LunaProtocolConstants.TOUCH_POINTER_BYTES)
        if (dst.remaining() < needed) return 0

        val rect = computeViewportRect(viewWidth, viewHeight)
        val startPos = dst.position()
        TouchBatchPacket.writeHeader(
            dst = dst,
            batchSeq = nextSeq(),
            action = action,
            actionPointerId = resolvedActionPointerId,
            pointerCount = validCount,
            activePointersBitmask = activeBitmask,
        )

        for (i in rawPointers.indices) {
            val p = rawPointers[i]
            if (!isValidPointerId(p.pointerId)) continue
            val mapped = ViewportMapper.mapPointWithRect(
                rawX = p.x,
                rawY = p.y,
                rect = rect,
                frameWidth = frameWidth,
                frameHeight = frameHeight,
            )
            val pressureU16 = pressureToU16(p.pressure)
            TouchBatchPacket.writePointer(
                dst = dst,
                pointerId = p.pointerId,
                toolType = p.toolType,
                x = mapped.x,
                y = mapped.y,
                pressureU16 = pressureU16,
            )
        }
        return dst.position() - startPos
    }

    private fun pressureToU16(pressure: Float): Int {
        val safe = if (pressure.isFinite()) pressure.coerceIn(0f, 1f) else 0f
        return (safe * 65535f).roundToInt()
    }

    private fun nextSeq(): Int {
        val seq = batchSeq
        batchSeq = (batchSeq + 1) and 0xFFFF
        return seq
    }

    private fun isValidPointerId(pointerId: Int): Boolean =
        pointerId in 0 until LunaProtocolConstants.MAX_TOUCH_POINTERS

    private fun isPointerLeaving(
        action: TouchAction,
        pointerId: Int,
        actionPointerId: Int,
    ): Boolean =
        action == TouchAction.Up ||
            action == TouchAction.Cancel ||
            (action == TouchAction.PointerUp && pointerId == actionPointerId)

    private fun mapMotionAction(actionMasked: Int): TouchAction? = when (actionMasked) {
        MotionEvent.ACTION_DOWN -> TouchAction.Down
        MotionEvent.ACTION_UP -> TouchAction.Up
        MotionEvent.ACTION_MOVE -> TouchAction.Move
        MotionEvent.ACTION_CANCEL -> TouchAction.Cancel
        MotionEvent.ACTION_POINTER_DOWN -> TouchAction.PointerDown
        MotionEvent.ACTION_POINTER_UP -> TouchAction.PointerUp
        else -> null
    }

    private fun mapToolType(toolType: Int): Int = when (toolType) {
        MotionEvent.TOOL_TYPE_STYLUS -> 2
        MotionEvent.TOOL_TYPE_MOUSE -> 3
        else -> LunaProtocolConstants.TOUCH_TOOL_TYPE_FINGER
    }
}
