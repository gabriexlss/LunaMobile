package com.lunamobile.client.input

import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.TouchAction
import com.lunamobile.client.protocol.TouchBatchPacket
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder

class MultiTouchCapturerTest {

    @Test
    fun mapsExactAspectRatioWithoutBars() {
        val rect = ViewportMapper.computeViewportRect(
            viewWidth = 2340,
            viewHeight = 1080,
            frameWidth = 2340,
            frameHeight = 1080,
        )
        assertEquals(0f, rect.offsetX, 0.001f)
        assertEquals(0f, rect.offsetY, 0.001f)
        assertEquals(2340f, rect.contentWidth, 0.001f)
        assertEquals(1080f, rect.contentHeight, 0.001f)

        val center = ViewportMapper.mapPoint(1170f, 540f, 2340, 1080, 2340, 1080)
        assertEquals(MappedPoint(1170, 540), center)

        val bottomRight = ViewportMapper.mapPoint(2340f, 1080f, 2340, 1080, 2340, 1080)
        assertEquals(MappedPoint(2340, 1080), bottomRight)
    }

    @Test
    fun mapsPillarboxOnUltraWidePhoneScreen() {
        // Stream 16:9 (1920x1080) em tela 20:9 / 2400x1080 -> barras laterais de 240 px cada lado.
        val rect = ViewportMapper.computeViewportRect(
            viewWidth = 2400,
            viewHeight = 1080,
            frameWidth = 1920,
            frameHeight = 1080,
        )
        assertEquals(240f, rect.offsetX, 0.01f)
        assertEquals(0f, rect.offsetY, 0.01f)
        assertEquals(1920f, rect.contentWidth, 0.01f)
        assertEquals(1080f, rect.contentHeight, 0.01f)

        // Toque na barra preta esquerda deve clampar para X = 0.
        assertEquals(
            MappedPoint(0, 540),
            ViewportMapper.mapPoint(50f, 540f, 2400, 1080, 1920, 1080),
        )
        // Borda esquerda exata do vídeo.
        assertEquals(
            MappedPoint(0, 0),
            ViewportMapper.mapPoint(240f, 0f, 2400, 1080, 1920, 1080),
        )
        // Centro exato da tela.
        assertEquals(
            MappedPoint(960, 540),
            ViewportMapper.mapPoint(1200f, 540f, 2400, 1080, 1920, 1080),
        )
        // Borda direita exata do vídeo e barra preta direita.
        assertEquals(
            MappedPoint(1920, 1080),
            ViewportMapper.mapPoint(2160f, 1080f, 2400, 1080, 1920, 1080),
        )
        assertEquals(
            MappedPoint(1920, 1080),
            ViewportMapper.mapPoint(2395f, 1080f, 2400, 1080, 1920, 1080),
        )
    }

    @Test
    fun mapsLetterboxOnTabletScreen() {
        // Stream 16:9 (1920x1080) em tablet 16:10 (2560x1600):
        // largura total 2560 -> altura ativa = 1440, barras de 80 px em cima e embaixo.
        val rect = ViewportMapper.computeViewportRect(
            viewWidth = 2560,
            viewHeight = 1600,
            frameWidth = 1920,
            frameHeight = 1080,
        )
        assertEquals(0f, rect.offsetX, 0.01f)
        assertEquals(80f, rect.offsetY, 0.01f)
        assertEquals(2560f, rect.contentWidth, 0.01f)
        assertEquals(1440f, rect.contentHeight, 0.01f)

        // Barra preta superior -> Y = 0.
        assertEquals(
            MappedPoint(960, 0),
            ViewportMapper.mapPoint(1280f, 20f, 2560, 1600, 1920, 1080),
        )
        // Borda superior ativa -> Y = 0.
        assertEquals(
            MappedPoint(0, 0),
            ViewportMapper.mapPoint(0f, 80f, 2560, 1600, 1920, 1080),
        )
        // Meio do vídeo -> (960, 540).
        assertEquals(
            MappedPoint(960, 540),
            ViewportMapper.mapPoint(1280f, 800f, 2560, 1600, 1920, 1080),
        )
        // Barra preta inferior -> Y = 1080.
        assertEquals(
            MappedPoint(1920, 1080),
            ViewportMapper.mapPoint(2560f, 1590f, 2560, 1600, 1920, 1080),
        )
    }

    @Test
    fun mapsStretchModeWhenAspectPreservationDisabled() {
        val point = ViewportMapper.mapPoint(
            rawX = 600f,
            rawY = 540f,
            viewWidth = 2400,
            viewHeight = 1080,
            frameWidth = 1920,
            frameHeight = 1080,
            preserveAspectRatio = false,
        )
        // 600 / 2400 = 0.25 -> 0.25 * 1920 = 480
        assertEquals(MappedPoint(480, 540), point)
    }

    @Test
    fun handlesActivePointersBitmaskAcrossTenFingerLifecycle() {
        val capturer = MultiTouchCapturer(frameWidth = 2340, frameHeight = 1080)

        // 1. Primeiro dedo (pointerId = 0) toca a tela -> bitmask 0b0000_0000_0001
        val down = capturer.captureSnapshot(
            snapshot = TouchEventSnapshot(
                action = TouchAction.Down,
                actionIndex = 0,
                pointers = listOf(PointerSnapshot(pointerId = 0, x = 234f, y = 540f, pressure = 1f)),
            ),
            viewWidth = 2340,
            viewHeight = 1080,
        )
        assertNotNull(down)
        assertEquals(0, down!!.batchSeq)
        assertEquals(0b0000_0000_0001, down.activePointersBitmask)
        assertEquals(234, down.pointers[0].x)
        assertEquals(540, down.pointers[0].y)
        assertEquals(65535, down.pointers[0].pressureU16)

        // 2. Todos os 10 dedos (0..9) ativos em PointerDown do dedo 9 -> 0b11_1111_1111
        val tenPointers = (0 until LunaProtocolConstants.MAX_TOUCH_POINTERS).map { id ->
            PointerSnapshot(pointerId = id, x = id * 200f, y = 500f, pressure = 0.5f)
        }
        val downAll = capturer.captureSnapshot(
            snapshot = TouchEventSnapshot(
                action = TouchAction.PointerDown,
                actionIndex = 9,
                pointers = tenPointers,
            ),
            viewWidth = 2340,
            viewHeight = 1080,
        )
        assertNotNull(downAll)
        assertEquals(1, downAll!!.batchSeq)
        assertEquals(9, downAll.actionPointerId)
        assertEquals(10, downAll.pointers.size)
        assertEquals(0b0000_0011_1111_1111, downAll.activePointersBitmask)

        // 3. Dedo 3 levanta (PointerUp) -> bit 3 deve ser limpo e os outros 9 permanecem ativos.
        val up3 = capturer.captureSnapshot(
            snapshot = TouchEventSnapshot(
                action = TouchAction.PointerUp,
                actionIndex = 3,
                pointers = tenPointers,
            ),
            viewWidth = 2340,
            viewHeight = 1080,
        )
        assertNotNull(up3)
        assertEquals(3, up3!!.actionPointerId)
        assertEquals(0b0000_0011_1111_0111, up3.activePointersBitmask)

        // 4. Dedo 3 já solto, move dos demais 9 dedos (sem pointerId=3) detecta orfandade corretamente.
        val remaining = tenPointers.filterNot { it.pointerId == 3 }
        val moveRemaining = capturer.captureSnapshot(
            snapshot = TouchEventSnapshot(
                action = TouchAction.Move,
                actionIndex = 0,
                pointers = remaining,
            ),
            viewWidth = 2340,
            viewHeight = 1080,
        )
        assertNotNull(moveRemaining)
        assertEquals(0b0000_0011_1111_0111, moveRemaining!!.activePointersBitmask)
        assertEquals(
            listOf(3),
            TouchBatchPacket.findOrphanedPointers(
                hostActiveMask = downAll.activePointersBitmask,
                packetActiveMask = moveRemaining.activePointersBitmask,
            ),
        )

        // 5. ACTION_CANCEL zera todos os bits ativos.
        val cancel = capturer.captureSnapshot(
            snapshot = TouchEventSnapshot(
                action = TouchAction.Cancel,
                actionIndex = 0,
                pointers = remaining,
            ),
            viewWidth = 2340,
            viewHeight = 1080,
        )
        assertNotNull(cancel)
        assertEquals(0, cancel!!.activePointersBitmask)

        // 6. ACTION_UP do último dedo também zera a bitmask.
        val upLast = capturer.captureSnapshot(
            snapshot = TouchEventSnapshot(
                action = TouchAction.Up,
                actionIndex = 0,
                pointers = listOf(PointerSnapshot(pointerId = 0, x = 100f, y = 200f, pressure = 0f)),
            ),
            viewWidth = 2340,
            viewHeight = 1080,
        )
        assertNotNull(upLast)
        assertEquals(0, upLast!!.activePointersBitmask)
    }

    @Test
    fun filtersPointersOutsideRangeZeroToNineWithoutDroppingValidMove() {
        val capturer = MultiTouchCapturer(frameWidth = 1920, frameHeight = 1080)

        // PointerDown do 11º dedo (pointerId = 10) deve ser ignorado.
        val invalidDown = capturer.captureSnapshot(
            snapshot = TouchEventSnapshot(
                action = TouchAction.PointerDown,
                actionIndex = 1,
                pointers = listOf(
                    PointerSnapshot(pointerId = 0, x = 100f, y = 100f),
                    PointerSnapshot(pointerId = 10, x = 200f, y = 200f),
                ),
            ),
            viewWidth = 1920,
            viewHeight = 1080,
        )
        assertNull(invalidDown)

        // ACTION_MOVE onde o índice 0 é pointerId = 10 NÃO deve descartar os dedos válidos (1 e 4).
        val moveMixed = capturer.captureSnapshot(
            snapshot = TouchEventSnapshot(
                action = TouchAction.Move,
                actionIndex = 0,
                pointers = listOf(
                    PointerSnapshot(pointerId = 10, x = 100f, y = 100f),
                    PointerSnapshot(pointerId = 1, x = 960f, y = 540f),
                    PointerSnapshot(pointerId = 4, x = 1920f, y = 1080f),
                ),
            ),
            viewWidth = 1920,
            viewHeight = 1080,
        )
        assertNotNull(moveMixed)
        assertEquals(1, moveMixed!!.actionPointerId)
        assertEquals(2, moveMixed.pointers.size)
        assertEquals(0b0001_0010, moveMixed.activePointersBitmask)
    }

    @Test
    fun encodeSnapshotIntoBufferMatchesDecodedPacketAndZeroAllocLength() {
        val capturer = MultiTouchCapturer(frameWidth = 1920, frameHeight = 1080)
        val buf = ByteBuffer.allocate(LunaProtocolConstants.MAX_TOUCH_BATCH_PAYLOAD_BYTES)
            .order(ByteOrder.BIG_ENDIAN)

        val snapshot = TouchEventSnapshot(
            action = TouchAction.PointerDown,
            actionIndex = 1,
            pointers = listOf(
                PointerSnapshot(pointerId = 0, x = 240f, y = 540f, pressure = 0.75f),
                PointerSnapshot(pointerId = 2, x = 1200f, y = 0f, pressure = 1f),
            ),
        )
        // Em tela pillarbox 2400x1080 com stream 1920x1080 (offsetX = 240):
        val written = capturer.encodeSnapshotIntoBuffer(
            snapshot = snapshot,
            viewWidth = 2400,
            viewHeight = 1080,
            dst = buf,
        )
        assertEquals(24, written)
        buf.flip()

        val decoded = TouchBatchPacket.decodePayload(buf)
        assertEquals(0, decoded.batchSeq)
        assertEquals(TouchAction.PointerDown, decoded.action)
        assertEquals(2, decoded.actionPointerId)
        assertEquals(0b0101, decoded.activePointersBitmask)
        assertEquals(0, decoded.pointers[0].x)
        assertEquals(540, decoded.pointers[0].y)
        assertEquals(960, decoded.pointers[1].x)
        assertEquals(0, decoded.pointers[1].y)
        assertTrue(decoded.pointers[0].pressureU16 in 49150..49153)
    }
}
