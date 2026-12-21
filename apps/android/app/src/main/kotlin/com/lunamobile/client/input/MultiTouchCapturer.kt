package com.lunamobile.client.input

import android.view.MotionEvent
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.TouchAction
import com.lunamobile.client.protocol.TouchBatchPacket
import com.lunamobile.client.protocol.TouchPointer
import java.nio.ByteBuffer

/**
 * Converte `MotionEvent` multi-touch (até 10 `pointerId` simultâneos) em `TouchBatchPacket`
 * mantendo `activePointersBitmask` de 16 bits para recuperação anti-dedo-preso no host.
 *
 * Esqueleto pronto para `@worker-android-stream` conectar diretamente ao socket UDP AEAD na Onda 1.
 */
class MultiTouchCapturer(
    private var frameWidth: Int = 1920,
    private var frameHeight: Int = 1080,
) {
    private var batchSeq: Int = 0

    fun updateFrameDimensions(width: Int, height: Int) {
        frameWidth = width.coerceIn(1, 0xFFFF)
        frameHeight = height.coerceIn(1, 0xFFFF)
    }

    fun resetSequence() {
        batchSeq = 0
    }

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
        val safeViewW = viewWidth.coerceAtLeast(1).toFloat()
        val safeViewH = viewHeight.coerceAtLeast(1).toFloat()

        val actionIndex = event.actionIndex.coerceIn(0, (event.pointerCount - 1).coerceAtLeast(0))
        val rawActionPointerId = if (event.pointerCount > 0) event.getPointerId(actionIndex) else 0
        if (rawActionPointerId !in 0 until LunaProtocolConstants.MAX_TOUCH_POINTERS) {
            return null
        }

        val pointers = ArrayList<TouchPointer>(
            minOf(event.pointerCount, LunaProtocolConstants.MAX_TOUCH_POINTERS),
        )
        var activeBitmask = 0

        for (i in 0 until event.pointerCount) {
            val pointerId = event.getPointerId(i)
            if (pointerId !in 0 until LunaProtocolConstants.MAX_TOUCH_POINTERS) continue

            val mappedX = ((event.getX(i) / safeViewW) * frameWidth)
                .toInt()
                .coerceIn(0, frameWidth)
            val mappedY = ((event.getY(i) / safeViewH) * frameHeight)
                .toInt()
                .coerceIn(0, frameHeight)
            val pressureU16 = (event.getPressure(i).coerceIn(0f, 1f) * 65535f).toInt()

            pointers.add(
                TouchPointer(
                    pointerId = pointerId,
                    toolType = mapToolType(event.getToolType(i)),
                    x = mappedX,
                    y = mappedY,
                    pressureU16 = pressureU16,
                ),
            )

            val isPointerLeaving =
                action == TouchAction.Up ||
                    action == TouchAction.Cancel ||
                    (action == TouchAction.PointerUp && pointerId == rawActionPointerId)
            if (!isPointerLeaving) {
                activeBitmask = activeBitmask or (1 shl pointerId)
            }
        }

        if (pointers.isEmpty()) return null

        val seq = batchSeq
        batchSeq = (batchSeq + 1) and 0xFFFF

        return TouchBatchPacket(
            batchSeq = seq,
            action = action,
            actionPointerId = rawActionPointerId,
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
        if (event.pointerCount <= 0) return 0

        val safeViewW = viewWidth.coerceAtLeast(1).toFloat()
        val safeViewH = viewHeight.coerceAtLeast(1).toFloat()
        val actionIndex = event.actionIndex.coerceIn(0, event.pointerCount - 1)
        val rawActionPointerId = event.getPointerId(actionIndex)
        if (rawActionPointerId !in 0 until LunaProtocolConstants.MAX_TOUCH_POINTERS) return 0

        var validCount = 0
        var activeBitmask = 0
        for (i in 0 until event.pointerCount) {
            val pointerId = event.getPointerId(i)
            if (pointerId !in 0 until LunaProtocolConstants.MAX_TOUCH_POINTERS) continue
            validCount++
            val isPointerLeaving =
                action == TouchAction.Up ||
                    action == TouchAction.Cancel ||
                    (action == TouchAction.PointerUp && pointerId == rawActionPointerId)
            if (!isPointerLeaving) {
                activeBitmask = activeBitmask or (1 shl pointerId)
            }
        }
        if (validCount == 0) return 0

        val needed = LunaProtocolConstants.TOUCH_BATCH_HEADER_BYTES +
            (validCount * LunaProtocolConstants.TOUCH_POINTER_BYTES)
        if (dst.remaining() < needed) return 0

        val startPos = dst.position()
        val seq = batchSeq
        batchSeq = (batchSeq + 1) and 0xFFFF

        TouchBatchPacket.writeHeader(
            dst = dst,
            batchSeq = seq,
            action = action,
            actionPointerId = rawActionPointerId,
            pointerCount = validCount,
            activePointersBitmask = activeBitmask,
        )

        for (i in 0 until event.pointerCount) {
            val pointerId = event.getPointerId(i)
            if (pointerId !in 0 until LunaProtocolConstants.MAX_TOUCH_POINTERS) continue
            val mappedX = ((event.getX(i) / safeViewW) * frameWidth)
                .toInt()
                .coerceIn(0, frameWidth)
            val mappedY = ((event.getY(i) / safeViewH) * frameHeight)
                .toInt()
                .coerceIn(0, frameHeight)
            val pressureU16 = (event.getPressure(i).coerceIn(0f, 1f) * 65535f).toInt()
            TouchBatchPacket.writePointer(
                dst = dst,
                pointerId = pointerId,
                toolType = mapToolType(event.getToolType(i)),
                x = mappedX,
                y = mappedY,
                pressureU16 = pressureU16,
            )
        }
        return dst.position() - startPos
    }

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
