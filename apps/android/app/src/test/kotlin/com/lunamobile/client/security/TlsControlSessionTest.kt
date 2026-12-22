package com.lunamobile.client.security

import com.lunamobile.client.capabilities.ClientCapabilitiesDetector
import com.lunamobile.client.capabilities.DecoderCandidate
import com.lunamobile.client.capabilities.DeviceFormFactor
import com.lunamobile.client.protocol.ClientCapabilities
import com.lunamobile.client.protocol.ClientControlMessage
import com.lunamobile.client.protocol.HostControlMessage
import com.lunamobile.client.protocol.LunaControlCodec
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.StreamRequestConfig
import com.lunamobile.client.protocol.VideoCodecId
import com.lunamobile.client.protocol.VmRuntimeState
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.io.PipedInputStream
import java.io.PipedOutputStream
import java.security.KeyStore
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import javax.net.ssl.KeyManagerFactory
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLServerSocket
import javax.net.ssl.SSLSocket

class TlsControlSessionTest {

    private class InMemoryControlPipe : AutoCloseable {
        val clientOut = PipedOutputStream()
        val serverIn = PipedInputStream(clientOut, 65_536)
        val serverOut = PipedOutputStream()
        val clientIn = PipedInputStream(serverOut, 65_536)

        val transport: ControlTransport = object : ControlTransport {
            @Volatile
            private var open = true

            override val inputStream: InputStream = clientIn
            override val outputStream: OutputStream = clientOut
            override val peerAddress: String = "127.0.0.1"
            override val peerPort: Int = LunaProtocolConstants.DEFAULT_CONTROL_PORT
            override val negotiatedProtocol: String = SslSocketControlTransport.TLS_1_3
            override val peerCertFingerprintSha256: String = "a".repeat(64)
            override val isOpen: Boolean
                get() = open

            override fun close() {
                open = false
                runCatching { clientIn.close() }
                runCatching { clientOut.close() }
            }
        }

        override fun close() {
            transport.close()
            runCatching { serverIn.close() }
            runCatching { serverOut.close() }
        }
    }

    private fun generateSelfSignedKeyStore(alias: String = "host"): Pair<KeyStore, String> {
        val tempFile = File.createTempFile("luna-test-host-", ".p12")
        tempFile.delete()
        val password = "changeit"
        try {
            val process = ProcessBuilder(
                "keytool",
                "-genkeypair",
                "-alias",
                alias,
                "-keyalg",
                "EC",
                "-groupname",
                "secp256r1",
                "-sigalg",
                "SHA256withECDSA",
                "-dname",
                "CN=LunaMobile Test Host",
                "-validity",
                "2",
                "-storetype",
                "PKCS12",
                "-keystore",
                tempFile.absolutePath,
                "-storepass",
                password,
                "-keypass",
                password,
            ).redirectErrorStream(true).start()
            val exitCode = process.waitFor()
            check(exitCode == 0) {
                "keytool falhou (exit=$exitCode): ${process.inputStream.bufferedReader().readText()}"
            }

            val ks = KeyStore.getInstance("PKCS12")
            tempFile.inputStream().use { ks.load(it, password.toCharArray()) }
            val cert = ks.getCertificate(alias) as X509Certificate
            return ks to CertificateFingerprint.sha256Hex(cert)
        } finally {
            tempFile.delete()
        }
    }

    @Test
    fun clientIdentityFallbackGeneratesStableEcdsaP256FingerprintInJvm() {
        val client = TlsPairingClient(keyStoreAlias = "test-jvm-identity-alias")
        val fp1 = client.ensureClientIdentityKeyPair()
        val fp2 = client.ensureClientIdentityKeyPair()
        assertTrue(CertificateFingerprint.isValidSha256Hex(fp1))
        assertEquals(fp1, fp2)
        assertTrue(TlsPairingClient.isTailscaleCgnatIp("100.64.0.1"))
        assertTrue(TlsPairingClient.isTailscaleCgnatIp("100.127.255.254"))
        assertFalse(TlsPairingClient.isTailscaleCgnatIp("100.63.255.255"))
        assertFalse(TlsPairingClient.isTailscaleCgnatIp("192.168.1.50"))
    }

    @Test
    fun qrPayloadAndPinHmacHelperRemainCompatible() {
        val raw = """
            {"app":"LunaMobile","version":1,"lan_ip":"192.168.1.25","tailscale_ip":"100.100.10.2","port":47984,"pin":"654321"}
        """.trimIndent()
        val payload = TlsPairingClient.parseQrPayload(raw)
        assertEquals("192.168.1.25", payload.lanIp)
        assertEquals("100.100.10.2", payload.tailscaleIp)
        assertEquals(47984, payload.port)
        assertEquals("654321", payload.pin)

        val client = TlsPairingClient()
        val mac = client.computePinHmacHex("654321", "Galaxy Tab S9".encodeToByteArray())
        assertEquals(64, mac.length)
        assertTrue(mac.all { it in '0'..'9' || it in 'a'..'f' })
    }

    @Test
    fun realTls13TofuPairingPinningRejectionAndControlChannelHandshake() = runBlocking {
        val (hostKs, hostFingerprint) = generateSelfSignedKeyStore()
        val (wrongKs, _) = generateSelfSignedKeyStore("other")
        val pin = "482915"
        val deviceName = "Pixel 9 Pro"
        val client = TlsPairingClient(connectTimeoutMs = 3_000, handshakeTimeoutMs = 3_000)
        val expectedHmac = client.computePinHmacHex(pin, deviceName.encodeToByteArray())

        val kmf = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm()).apply {
            init(hostKs, "changeit".toCharArray())
        }
        val sslContext = SSLContext.getInstance("TLSv1.3").apply {
            init(kmf.keyManagers, null, null)
        }
        val serverSocket = (sslContext.serverSocketFactory.createServerSocket(0) as SSLServerSocket).apply {
            enabledProtocols = arrayOf("TLSv1.3")
            soTimeout = 5_000
        }

        val serverJob = launch(Dispatchers.IO) {
            // Conexão 1: pareamento TOFU com PIN válido
            (serverSocket.accept() as SSLSocket).use { s1 ->
                s1.startHandshake()
                val req = LunaControlCodec.decodeClientJson(LunaControlCodec.readControlFrameJson(s1.inputStream))
                assertTrue(req is ClientControlMessage.PairRequest)
                req as ClientControlMessage.PairRequest
                assertEquals(deviceName, req.deviceName)
                assertEquals(expectedHmac, req.pinHmacHex)
                LunaControlCodec.writeControlFrame(
                    s1.outputStream,
                    LunaControlCodec.encodeHostJson(HostControlMessage.PairResponse(accepted = true)),
                )
            }

            // Conexão 2: sessão de controle TLS 1.3 com pinning SHA-256 -> Ping/Pong
            (serverSocket.accept() as SSLSocket).use { s2 ->
                s2.startHandshake()
                assertEquals("TLSv1.3", s2.session.protocol)
                val ping = LunaControlCodec.decodeClientJson(LunaControlCodec.readControlFrameJson(s2.inputStream))
                assertTrue(ping is ClientControlMessage.Ping)
                ping as ClientControlMessage.Ping
                LunaControlCodec.writeControlFrame(
                    s2.outputStream,
                    LunaControlCodec.encodeHostJson(
                        HostControlMessage.Pong(
                            clientTsUs = ping.clientTsUs,
                            hostTsUs = ping.clientTsUs + 500L,
                        ),
                    ),
                )
            }
        }

        try {
            val paired = client.pairWithHost(
                hostAddress = "127.0.0.1",
                port = serverSocket.localPort,
                deviceName = deviceName,
                pinCode = pin,
            )
            assertEquals(hostFingerprint, paired.certFingerprintSha256)
            assertEquals(serverSocket.localPort, paired.controlPort)

            val managed = client.connectManagedControlSession(
                host = paired,
                reconnectConfig = GraceHoldReconnectConfig(enabled = false),
            )
            managed.use { session ->
                assertTrue(session.isConnected)
                val rttMs = session.measureRttMs(timeoutMs = 2_000L)
                assertTrue("RTT deve ser >= 0 ms, recebido=$rttMs", rttMs >= 0.0)
                assertNotNull(session.rttMs.value)
            }
            withTimeout(3_000L) { serverJob.join() }

            // Verifica que pinning SHA-256 rejeita imediatamente um certificado diferente (MITM)
            val wrongKmf = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm()).apply {
                init(wrongKs, "changeit".toCharArray())
            }
            val wrongCtx = SSLContext.getInstance("TLSv1.3").apply {
                init(wrongKmf.keyManagers, null, null)
            }
            val wrongServer = (wrongCtx.serverSocketFactory.createServerSocket(0) as SSLServerSocket).apply {
                enabledProtocols = arrayOf("TLSv1.3")
                soTimeout = 5_000
            }
            val wrongJob = launch(Dispatchers.IO) {
                runCatching {
                    (wrongServer.accept() as SSLSocket).use { it.startHandshake() }
                }
            }
            try {
                try {
                    client.connectControlChannel(paired.copy(controlPort = wrongServer.localPort))
                    fail("esperado rejeição por mismatch de fingerprint SHA-256")
                } catch (e: Exception) {
                    var cause: Throwable? = e
                    var foundCertError = false
                    while (cause != null) {
                        if (cause is CertificateException) foundCertError = true
                        cause = cause.cause
                    }
                    assertTrue("esperada CertificateException na cadeia, recebido=$e", foundCertError)
                }
            } finally {
                wrongServer.close()
                wrongJob.join()
            }
        } finally {
            serverSocket.close()
        }
    }

    @Test
    fun controlSessionMeasuresRttAndAutoReconnectsOnGraceHold() = runBlocking {
        val fakeClockUs = AtomicLong(100_000L)
        val pipe1 = InMemoryControlPipe()
        val pipe2 = InMemoryControlPipe()
        val connectCalls = AtomicInteger(0)

        val host = PairedHostRecord(
            id = "host-test",
            hostName = "PC Gamer",
            lanIp = "127.0.0.1",
            controlPort = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
            certFingerprintSha256 = "b".repeat(64),
            vmState = VmRuntimeState.Streaming,
        )

        val session = TlsControlSession(
            host = host,
            initialTransport = pipe1.transport,
            connector = {
                val attempt = connectCalls.incrementAndGet()
                if (attempt == 1) {
                    throw IOException("Wi-Fi oscilou temporariamente")
                }
                pipe2.transport
            },
            reconnectConfig = GraceHoldReconnectConfig(
                enabled = true,
                maxAttempts = 3,
                initialDelayMs = 10L,
                maxDelayMs = 30L,
                autoResumeSession = true,
            ),
            clockMicros = { fakeClockUs.get() },
        )

        val caps = ClientCapabilities(
            deviceModel = "Galaxy S24 Ultra",
            androidSdkInt = 35,
            viewportWidth = 2340,
            viewportHeight = 1080,
            densityDpi = 450,
            maxRefreshHz = 120,
            supportedCodecs = listOf(VideoCodecId.H264, VideoCodecId.Hevc),
            supportsLowLatencyMediacodec = true,
        )
        val streamCfg = StreamRequestConfig(
            targetWidth = 2340,
            targetHeight = 1080,
            targetDpi = 450,
            targetFps = 120,
            codec = VideoCodecId.Hevc,
            bitrateKbps = 25_000,
            muteHostSpeakers = true,
        )

        val serverPipe1Job = launch(Dispatchers.IO) {
            assertEquals(
                ClientControlMessage.Hello(caps),
                LunaControlCodec.decodeClientJson(LunaControlCodec.readControlFrameJson(pipe1.serverIn)),
            )
            assertEquals(
                ClientControlMessage.StartSession(streamCfg),
                LunaControlCodec.decodeClientJson(LunaControlCodec.readControlFrameJson(pipe1.serverIn)),
            )
            assertEquals(
                ClientControlMessage.ReconfigureStream(bitrateKbps = 18_000, targetFps = 90),
                LunaControlCodec.decodeClientJson(LunaControlCodec.readControlFrameJson(pipe1.serverIn)),
            )
            assertEquals(
                ClientControlMessage.AndroidNavKey(keycode = 4),
                LunaControlCodec.decodeClientJson(LunaControlCodec.readControlFrameJson(pipe1.serverIn)),
            )
            val ping = LunaControlCodec.decodeClientJson(
                LunaControlCodec.readControlFrameJson(pipe1.serverIn),
            ) as ClientControlMessage.Ping
            fakeClockUs.addAndGet(7_500L) // 7.5 ms RTT
            LunaControlCodec.writeControlFrame(
                pipe1.serverOut,
                LunaControlCodec.encodeHostJson(
                    HostControlMessage.Pong(clientTsUs = ping.clientTsUs, hostTsUs = ping.clientTsUs + 1_000L),
                ),
            )
            // Simula queda súbita de socket para acionar reconexão GraceHold
            pipe1.serverOut.close()
        }

        val resumedMessages = mutableListOf<ClientControlMessage>()
        val reconnected = CompletableDeferred<Boolean>()
        val receivedAfterReconnect = CompletableDeferred<HostControlMessage>()

        val serverPipe2Job = launch(Dispatchers.IO) {
            repeat(3) {
                resumedMessages.add(
                    LunaControlCodec.decodeClientJson(LunaControlCodec.readControlFrameJson(pipe2.serverIn)),
                )
            }
            LunaControlCodec.writeControlFrame(
                pipe2.serverOut,
                LunaControlCodec.encodeHostJson(
                    HostControlMessage.Telemetry(
                        vmState = VmRuntimeState.Streaming,
                        hostRamPct = 44,
                        encodeFps = 120,
                        isTailscaleDirect = false,
                    ),
                ),
            )
        }

        try {
            session.sendHello(caps)
            session.sendStartSession(streamCfg)
            session.sendReconfigureStream(bitrateKbps = 18_000, targetFps = 90)
            session.sendAndroidNavKey(keycode = 4)

            val rtt = session.measureRttMs(timeoutMs = 2_000L)
            assertEquals(7.5, rtt, 0.001)
            assertEquals(7.5, session.rttMs.value!!, 0.001)

            val loopJob = session.startReceivingLoop(
                scope = this,
                onMessage = { msg -> receivedAfterReconnect.complete(msg) },
                onReconnected = { reconnected.complete(true) },
            )

            assertTrue(withTimeout(3_000L) { reconnected.await() })
            val telemetry = withTimeout(3_000L) { receivedAfterReconnect.await() }
            assertTrue(telemetry is HostControlMessage.Telemetry)
            assertEquals(VmRuntimeState.Streaming, session.vmState.value)
            assertEquals(2, connectCalls.get())

            withTimeout(3_000L) {
                serverPipe1Job.join()
                serverPipe2Job.join()
            }
            assertEquals(
                listOf(
                    ClientControlMessage.Hello(caps),
                    ClientControlMessage.StartSession(streamCfg),
                    ClientControlMessage.RequestKeyframe,
                ),
                resumedMessages,
            )

            loopJob.cancel()
        } finally {
            session.close()
            pipe1.close()
            pipe2.close()
        }
    }

    @Test
    fun capabilitiesDetectorRanksHardwareDecodersFiltersSoftwareAndNormalizesRefreshRates() {
        val candidates = listOf(
            DecoderCandidate(
                name = "c2.android.avc.decoder",
                mimeType = "video/avc",
                isHardwareAccelerated = false,
                isSoftwareOnly = true,
            ),
            DecoderCandidate(
                name = "OMX.google.h264.decoder",
                mimeType = "video/avc",
                isHardwareAccelerated = false,
                isSoftwareOnly = false,
            ),
            DecoderCandidate(
                name = "OMX.qcom.video.decoder.avc",
                mimeType = "video/avc",
                isHardwareAccelerated = true,
                supportsLowLatency = false,
            ),
            DecoderCandidate(
                name = "c2.qti.avc.decoder",
                mimeType = "video/avc",
                isHardwareAccelerated = true,
                supportsLowLatency = true,
            ),
            DecoderCandidate(
                name = "c2.qti.avc.decoder.secure",
                mimeType = "video/avc",
                isHardwareAccelerated = true,
                supportsLowLatency = true,
            ),
            DecoderCandidate(
                name = "c2.exynos.hevc.decoder",
                mimeType = "video/hevc",
                isHardwareAccelerated = true,
                supportsLowLatency = false,
            ),
            DecoderCandidate(
                name = "c2.mtk.hevc.decoder",
                mimeType = "video/hevc",
                isHardwareAccelerated = true,
                supportsLowLatency = true,
            ),
            DecoderCandidate(
                name = "c2.google.hevc.decoder",
                mimeType = "video/hevc",
                isHardwareAccelerated = true,
                supportsLowLatency = false,
            ),
            DecoderCandidate(
                name = "OMX.MTK.VIDEO.DECODER.HEVC",
                mimeType = "video/hevc",
                isHardwareAccelerated = true,
                supportsLowLatency = false,
            ),
        )

        val ranked = ClientCapabilitiesDetector.rankHardwareDecoders(candidates)
        assertEquals(
            listOf("c2.qti.avc.decoder", "OMX.qcom.video.decoder.avc"),
            ranked[VideoCodecId.H264],
        )
        assertEquals(
            listOf(
                "c2.mtk.hevc.decoder",
                "c2.exynos.hevc.decoder",
                "c2.google.hevc.decoder",
                "OMX.MTK.VIDEO.DECODER.HEVC",
            ),
            ranked[VideoCodecId.Hevc],
        )
        assertTrue(ClientCapabilitiesDetector.isSoftwareDecoderName("c2.android.hevc.decoder"))
        assertTrue(ClientCapabilitiesDetector.isSoftwareDecoderName("OMX.google.h264.decoder"))
        assertFalse(ClientCapabilitiesDetector.isSoftwareDecoderName("c2.qti.hevc.decoder"))
        assertNull(ranked[VideoCodecId.H264]?.find { it.contains("secure") })

        val rates = ClientCapabilitiesDetector.normalizeRefreshRates(
            listOf(59.94f, 60.0f, 89.9f, 119.88f, 143.9f, 24.0f),
        )
        assertEquals(listOf(60, 90, 120, 144), rates)
        assertEquals(listOf(60), ClientCapabilitiesDetector.normalizeRefreshRates(emptyList()))

        assertEquals(
            DeviceFormFactor.Phone,
            ClientCapabilitiesDetector.detectFormFactor(2340, 1080, 420),
        )
        assertEquals(
            DeviceFormFactor.Tablet,
            ClientCapabilitiesDetector.detectFormFactor(2560, 1600, 320),
        )
        assertEquals(
            DeviceFormFactor.Foldable,
            ClientCapabilitiesDetector.detectFormFactor(2176, 1812, 374),
        )
    }
}
