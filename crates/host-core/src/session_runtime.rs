//! Motor de Sessão E2E (`StreamingSessionRuntime`).
//!
//! Integra de ponta a ponta:
//! - `ControlServer` (TLS 1.3 / mTLS em `0.0.0.0:47984`)
//! - `UdpMediaChannel` (`ChaCha20-Poly1305` com AAD 12B e anti-replay de 64 pacotes)
//! - `capture-video` (`create_capture_encoder` -> `packetize_video_frame` `<= 1200 B`)
//! - `capture-audio` (`WASAPI Process Loopback` no Windows / `SimulatedAudioCapturer` fallback)
//! - `adb-touch` (`ScrcpyControlBridge` em loopback estrito `127.0.0.1:<adb_port>`)
//! - Watchdog periódico de proteção de RAM (16 GB) e Auto-Stop após desconexão (`GraceHold`).

use crate::control_server::{
    spawn_control_server_with_coordinator, ControlEvent, ControlServerConfig, ControlServerError,
    ControlServerHandle, SessionCoordinator, StartSessionRequest,
};
use crate::udp_media::{EncryptedUdpMediaSocket, UdpMediaError};
use crate::LunaHostOrchestrator;
use luna_adb_touch::{ScrcpyControlBridge, ScrcpyControlConfig, DEFAULT_MUMU_ADB_PORT};
use luna_capture_audio::{
    EncodedOpusFrame, ProcessAudioCapturer, ProcessAudioConfig, SimulatedAudioCapturer,
};
use luna_capture_video::{
    create_capture_encoder, GpuCaptureEncoder, SimulatedGpuCaptureEncoder, VideoPipelineConfig,
};
use luna_protocol::{
    packetize_video_frame, AudioFramePacket, PacketType, TouchBatchPacket, VideoCodecId,
};
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;

/// Alias semântico do canal UDP autenticado por `ChaCha20-Poly1305`.
pub type UdpMediaChannel = EncryptedUdpMediaSocket;

pub type RamUsageProvider = Arc<dyn Fn() -> u8 + Send + Sync>;

/// Configuração de execução do runtime de streaming do host.
#[derive(Clone)]
pub struct SessionRuntimeConfig {
    pub control_config: ControlServerConfig,
    pub media_bind_addr: SocketAddr,
    pub adb_tunnel_addr: Option<SocketAddr>,
    pub adb_port: u16,
    pub scrcpy_jar_path: Option<PathBuf>,
    pub initial_client_udp_addr: Option<SocketAddr>,
    pub use_simulated_media: bool,
    pub auto_stop_poll_interval: Duration,
    pub ram_usage_provider: Option<RamUsageProvider>,
}

impl Default for SessionRuntimeConfig {
    fn default() -> Self {
        Self {
            control_config: ControlServerConfig::default(),
            media_bind_addr: SocketAddr::from(([0, 0, 0, 0], crate::DEFAULT_MEDIA_UDP_PORT)),
            adb_tunnel_addr: None,
            adb_port: DEFAULT_MUMU_ADB_PORT,
            scrcpy_jar_path: None,
            initial_client_udp_addr: None,
            use_simulated_media: false,
            auto_stop_poll_interval: Duration::from_secs(5),
            ram_usage_provider: None,
        }
    }
}

enum AudioCaptureHandle {
    #[cfg(target_os = "windows")]
    Wasapi(luna_capture_audio::WindowsWasapiCapturer),
    Simulated(SimulatedAudioCapturer),
}

impl AudioCaptureHandle {
    fn stop(&mut self) {
        match self {
            #[cfg(target_os = "windows")]
            Self::Wasapi(cap) => {
                let _ = cap.stop();
            }
            Self::Simulated(cap) => {
                let _ = cap.stop();
            }
        }
    }
}

struct ActiveStreamingSession {
    session_id: u32,
    udp_port: u16,
    encoder: Arc<StdMutex<Box<dyn GpuCaptureEncoder>>>,
    audio: Option<AudioCaptureHandle>,
    touch_bridge: Arc<AsyncMutex<Option<ScrcpyControlBridge>>>,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl ActiveStreamingSession {
    async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
        if let Ok(mut enc) = self.encoder.lock() {
            let _ = enc.stop();
        }
        if let Some(mut audio) = self.audio.take() {
            audio.stop();
        }
        if let Some(mut bridge) = self.touch_bridge.lock().await.take() {
            let _ = bridge.shutdown().await;
        }
    }
}

/// Runtime coordenando vídeo, áudio, multi-touch ADB e watchdog de memória/auto-stop.
pub struct StreamingSessionRuntime {
    orchestrator: Arc<LunaHostOrchestrator>,
    config: SessionRuntimeConfig,
    active_session: AsyncMutex<Option<ActiveStreamingSession>>,
}

impl StreamingSessionRuntime {
    pub fn new(orchestrator: Arc<LunaHostOrchestrator>, config: SessionRuntimeConfig) -> Arc<Self> {
        Arc::new(Self {
            orchestrator,
            config,
            active_session: AsyncMutex::new(None),
        })
    }

    pub async fn active_session_udp_port(&self) -> Option<u16> {
        self.active_session
            .lock()
            .await
            .as_ref()
            .map(|s| s.udp_port)
    }

    pub async fn active_session_id(&self) -> Option<u32> {
        self.active_session
            .lock()
            .await
            .as_ref()
            .map(|s| s.session_id)
    }

    pub async fn shutdown_active_session(&self) {
        if let Some(session) = self.active_session.lock().await.take() {
            session.shutdown().await;
        }
    }

    fn build_video_encoder(&self) -> Box<dyn GpuCaptureEncoder> {
        if self.config.use_simulated_media {
            Box::new(SimulatedGpuCaptureEncoder::default())
        } else {
            create_capture_encoder()
        }
    }

    fn start_audio_capture(
        &self,
        pid: u32,
        mute_host_speakers: bool,
    ) -> Result<(AudioCaptureHandle, mpsc::Receiver<EncodedOpusFrame>), String> {
        let cfg = ProcessAudioConfig::low_latency_default(pid.max(1), mute_host_speakers);

        #[cfg(target_os = "windows")]
        if !self.config.use_simulated_media && pid > 0 {
            let mut wasapi = luna_capture_audio::WindowsWasapiCapturer::new();
            let rx_opt = wasapi.take_frame_receiver();
            match wasapi.start(cfg.clone()) {
                Ok(()) => {
                    if let Some(rx) = rx_opt {
                        return Ok((AudioCaptureHandle::Wasapi(wasapi), rx));
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        ?err,
                        "WASAPI Process Loopback indisponível; usando áudio simulado"
                    );
                }
            }
        }

        let mut sim = SimulatedAudioCapturer::new();
        let rx = sim
            .take_frame_receiver()
            .ok_or_else(|| "falha ao obter canal de frames de áudio".to_string())?;
        sim.start(cfg).map_err(|e| e.to_string())?;
        Ok((AudioCaptureHandle::Simulated(sim), rx))
    }

    async fn connect_touch_bridge(
        &self,
        adb_port: u16,
        width: u16,
        height: u16,
    ) -> Option<ScrcpyControlBridge> {
        let jar_path = self
            .config
            .scrcpy_jar_path
            .clone()
            .unwrap_or_else(luna_env_checker::scrcpy::scrcpy_server_path);
        let scrcpy_cfg = ScrcpyControlConfig::new(adb_port, jar_path.clone(), width, height);

        if let Some(tunnel_addr) = self.config.adb_tunnel_addr {
            match ScrcpyControlBridge::connect_loopback(tunnel_addr, scrcpy_cfg).await {
                Ok(bridge) => return Some(bridge),
                Err(err) => {
                    tracing::warn!(?err, %tunnel_addr, "falha ao conectar ao túnel scrcpy loopback");
                    return None;
                }
            }
        }

        if !self.config.use_simulated_media && jar_path.is_file() && adb_port > 0 {
            match ScrcpyControlBridge::start(scrcpy_cfg).await {
                Ok(bridge) => return Some(bridge),
                Err(err) => {
                    tracing::warn!(?err, adb_port, "falha ao iniciar scrcpy-server via adb");
                }
            }
        }

        None
    }

    async fn start_session_internal(&self, req: StartSessionRequest) -> Result<u16, String> {
        // Libera a porta UDP e recursos de qualquer sessão anterior antes de fazer bind novamente.
        self.shutdown_active_session().await;

        let vm_info = self.orchestrator.active_vm_info();
        let render_hwnd = vm_info.as_ref().and_then(|i| i.render_hwnd()).unwrap_or(1);
        let target_pid = vm_info
            .as_ref()
            .and_then(|i| i.pid)
            .unwrap_or_else(std::process::id);
        let adb_port = vm_info
            .as_ref()
            .and_then(|i| i.adb_port)
            .unwrap_or(self.config.adb_port);

        let udp_channel = Arc::new(
            UdpMediaChannel::bind(self.config.media_bind_addr, req.session_id, req.udp_key)
                .map_err(|e| format!("falha ao abrir canal UDP AEAD: {e}"))?,
        );
        let udp_port = udp_channel
            .local_addr()
            .map_err(|e| format!("falha ao ler porta UDP local: {e}"))?
            .port();

        let video_cfg = VideoPipelineConfig::new_low_latency(
            render_hwnd,
            req.config.target_width,
            req.config.target_height,
            req.config.target_fps,
            req.config.bitrate_kbps,
            req.config.codec,
        );
        let mut encoder = self.build_video_encoder();
        if let Err(err) = encoder.start(video_cfg.clone()) {
            tracing::warn!(
                ?err,
                backend = ?encoder.active_backend(),
                "falha no encoder primário; usando fallback simulado"
            );
            let mut sim = SimulatedGpuCaptureEncoder::default();
            sim.start(video_cfg)
                .map_err(|e| format!("falha ao iniciar encoder de vídeo: {e}"))?;
            encoder = Box::new(sim);
        }
        let encoder = Arc::new(StdMutex::new(encoder));

        let (audio_handle, audio_rx) =
            self.start_audio_capture(target_pid, req.config.mute_host_speakers)?;

        let bridge = self
            .connect_touch_bridge(adb_port, req.config.target_width, req.config.target_height)
            .await;
        let touch_bridge = Arc::new(AsyncMutex::new(bridge));

        let client_udp_addr = Arc::new(StdMutex::new(self.config.initial_client_udp_addr));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let video_task = spawn_video_loop(
            encoder.clone(),
            udp_channel.clone(),
            client_udp_addr.clone(),
            req.config.target_fps,
            shutdown_rx.clone(),
        );
        let audio_task = spawn_audio_loop(
            audio_rx,
            udp_channel.clone(),
            client_udp_addr.clone(),
            shutdown_rx.clone(),
        );
        let touch_task = spawn_udp_rx_loop(
            udp_channel,
            client_udp_addr,
            touch_bridge.clone(),
            shutdown_rx,
        );

        let mut slot = self.active_session.lock().await;
        *slot = Some(ActiveStreamingSession {
            session_id: req.session_id,
            udp_port,
            encoder,
            audio: Some(audio_handle),
            touch_bridge,
            shutdown_tx,
            tasks: vec![video_task, audio_task, touch_task],
        });

        Ok(udp_port)
    }
}

impl SessionCoordinator for StreamingSessionRuntime {
    fn on_start_session(
        &self,
        req: StartSessionRequest,
    ) -> Pin<Box<dyn Future<Output = Result<u16, String>> + Send + '_>> {
        Box::pin(async move { self.start_session_internal(req).await })
    }

    fn on_reconfigure_stream(&self, bitrate_kbps: u32, target_fps: u8) {
        if let Ok(slot) = self.active_session.try_lock() {
            if let Some(session) = slot.as_ref() {
                if let Ok(mut enc) = session.encoder.lock() {
                    if let Err(err) = enc.update_bitrate(bitrate_kbps, target_fps) {
                        tracing::debug!(?err, "falha ao reconfigurar bitrate/FPS");
                    }
                }
            }
        }
    }

    fn on_request_keyframe(&self) {
        if let Ok(slot) = self.active_session.try_lock() {
            if let Some(session) = slot.as_ref() {
                if let Ok(mut enc) = session.encoder.lock() {
                    if let Err(err) = enc.force_idr_keyframe() {
                        tracing::debug!(?err, "falha ao forçar IDR keyframe");
                    }
                }
            }
        }
    }

    fn on_android_nav_key(&self, keycode: u16) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let bridge_arc = {
                let slot = self.active_session.lock().await;
                slot.as_ref().map(|s| s.touch_bridge.clone())
            };
            if let Some(bridge_arc) = bridge_arc {
                let mut guard = bridge_arc.lock().await;
                if let Some(bridge) = guard.as_mut() {
                    if let Err(err) = bridge.inject_android_keycode(keycode).await {
                        tracing::debug!(?err, keycode, "falha ao injetar AndroidNavKey via scrcpy");
                    }
                }
            }
        })
    }

    fn on_stop_session(&self, shutdown_vm: bool) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            self.shutdown_active_session().await;
            if shutdown_vm {
                if let Err(err) = self.orchestrator.stop_vm() {
                    tracing::warn!(?err, "falha ao desligar VM no StopSession");
                }
            } else {
                self.orchestrator.mark_session_grace_hold();
            }
        })
    }
}

fn spawn_video_loop(
    encoder: Arc<StdMutex<Box<dyn GpuCaptureEncoder>>>,
    udp: Arc<UdpMediaChannel>,
    client_udp_addr: Arc<StdMutex<Option<SocketAddr>>>,
    target_fps: u8,
    mut shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    let fps = target_fps.clamp(1, 144) as u64;
    let interval_us = (1_000_000 / fps).max(1_000);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_micros(interval_us));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let target_addr = match client_udp_addr.lock() {
                        Ok(g) => *g,
                        Err(_) => break,
                    };
                    let Some(dst) = target_addr else {
                        continue;
                    };

                    let next_au = match encoder.lock() {
                        Ok(mut enc) => enc.poll_encoded_frame(),
                        Err(_) => break,
                    };

                    match next_au {
                        Ok(Some(au)) => {
                            match packetize_video_frame(
                                au.frame_id,
                                au.pts_us,
                                au.is_keyframe,
                                au.is_codec_config,
                                au.data,
                            ) {
                                Ok(frags) => {
                                    if let Err(err) = udp.send_video_fragments(&frags, dst).await {
                                        tracing::debug!(?err, "erro ao enviar fragmentos de vídeo");
                                    }
                                }
                                Err(err) => {
                                    tracing::warn!(?err, "erro ao fragmentar Access Unit de vídeo");
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::debug!(?err, "erro ao obter frame do encoder de vídeo");
                        }
                    }
                }
            }
        }
    })
}

fn spawn_audio_loop(
    mut audio_rx: mpsc::Receiver<EncodedOpusFrame>,
    udp: Arc<UdpMediaChannel>,
    client_udp_addr: Arc<StdMutex<Option<SocketAddr>>>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                maybe_frame = audio_rx.recv() => {
                    let Some(frame) = maybe_frame else {
                        break;
                    };
                    let target_addr = match client_udp_addr.lock() {
                        Ok(g) => *g,
                        Err(_) => break,
                    };
                    let Some(dst) = target_addr else {
                        continue;
                    };
                    let pkt = AudioFramePacket {
                        audio_seq: frame.seq,
                        pts_us: frame.pts_us,
                        opus_data: frame.opus_payload,
                    };
                    if let Err(err) = udp.send_audio_frame(&pkt, dst).await {
                        tracing::debug!(?err, "erro ao enviar quadro de áudio UDP");
                    }
                }
            }
        }
    })
}

fn spawn_udp_rx_loop(
    udp: Arc<UdpMediaChannel>,
    client_udp_addr: Arc<StdMutex<Option<SocketAddr>>>,
    touch_bridge: Arc<AsyncMutex<Option<ScrcpyControlBridge>>>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                res = udp.recv_packet() => {
                    match res {
                        Ok((src, header, plaintext)) => {
                            // Atualiza o destino apenas após autenticação AEAD bem-sucedida.
                            if let Ok(mut guard) = client_udp_addr.lock() {
                                *guard = Some(src);
                            }
                            if header.packet_type == PacketType::TouchBatch {
                                match TouchBatchPacket::decode_payload(&plaintext) {
                                    Ok(batch) => {
                                        let mut guard = touch_bridge.lock().await;
                                        if let Some(bridge) = guard.as_mut() {
                                            if let Err(err) = bridge.inject_touch_batch(&batch).await {
                                                tracing::debug!(?err, "erro ao injetar TouchBatch no scrcpy");
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        tracing::debug!(?err, "TouchBatch inválido recebido");
                                    }
                                }
                            }
                        }
                        Err(UdpMediaError::ReplayDetected { packet_seq }) => {
                            tracing::debug!(packet_seq, "datagrama UDP duplicado bloqueado");
                        }
                        Err(UdpMediaError::AeadAuthFailed) => {
                            tracing::debug!("datagrama UDP rejeitado por falha AEAD");
                        }
                        Err(err) => {
                            tracing::debug!(?err, "erro ao receber datagrama UDP");
                        }
                    }
                }
            }
        }
    })
}

/// Handle completo do host em execução (`ControlServer` + `StreamingSessionRuntime` + watchdog).
pub struct HostRuntimeHandle {
    control: ControlServerHandle,
    runtime: Arc<StreamingSessionRuntime>,
    watchdog_shutdown: watch::Sender<bool>,
    watchdog_handle: JoinHandle<()>,
}

impl HostRuntimeHandle {
    pub fn control_addr(&self) -> SocketAddr {
        self.control.local_addr()
    }

    pub fn session_runtime(&self) -> &Arc<StreamingSessionRuntime> {
        &self.runtime
    }

    pub async fn shutdown(self) {
        let _ = self.watchdog_shutdown.send(true);
        self.control.shutdown().await;
        self.runtime.shutdown_active_session().await;
        let _ = self.watchdog_handle.await;
    }
}

/// Inicializa `ControlServer` (TLS 1.3), `StreamingSessionRuntime` e watchdog de RAM / Auto-Stop.
pub async fn spawn_host_runtime(
    orchestrator: Arc<LunaHostOrchestrator>,
    config: SessionRuntimeConfig,
    events_tx: Option<mpsc::Sender<ControlEvent>>,
) -> Result<HostRuntimeHandle, ControlServerError> {
    let runtime = StreamingSessionRuntime::new(orchestrator.clone(), config.clone());
    let control = spawn_control_server_with_coordinator(
        config.control_config,
        orchestrator.clone(),
        events_tx,
        Some(runtime.clone()),
    )
    .await?;

    let (watchdog_shutdown, mut watchdog_rx) = watch::channel(false);
    let poll_interval = config
        .auto_stop_poll_interval
        .max(Duration::from_millis(20));
    let ram_provider = config.ram_usage_provider;
    let watchdog_handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(poll_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = watchdog_rx.changed() => {
                    if *watchdog_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let ram_pct = ram_provider.as_ref().map(|f| f()).unwrap_or(0);
                    let _ = orchestrator.evaluate_host_health_tick(ram_pct, Instant::now());
                }
            }
        }
    });

    Ok(HostRuntimeHandle {
        control,
        runtime,
        watchdog_shutdown,
        watchdog_handle,
    })
}

/// Constrói uma configuração padrão de codec + tamanho para testes auxiliares.
pub fn default_stream_request(
    width: u16,
    height: u16,
    fps: u8,
    codec: VideoCodecId,
) -> luna_protocol::StreamRequestConfig {
    luna_protocol::StreamRequestConfig {
        target_width: width,
        target_height: height,
        target_dpi: 420,
        target_fps: fps,
        codec,
        bitrate_kbps: 15_000,
        mute_host_speakers: true,
        launch_package: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_server::{read_control_frame, write_control_frame};
    use crate::security::{compute_pin_hmac_hex, sha256_hex};
    use luna_adb_touch::{SCRCPY_INJECT_KEYCODE_MSG_LEN, SCRCPY_INJECT_TOUCH_MSG_LEN};
    use luna_capture_audio::{decode_pcm_opus_toc_packet, LUNA_ADPCM_MAGIC};
    use luna_protocol::{
        ClientCapabilities, ClientControlMessage, HostControlMessage, TouchAction, TouchPointer,
        VideoFragment, VmRuntimeState, MAX_UDP_PACKET_BYTES,
    };
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::crypto::{
        verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms,
    };
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::TlsConnector;

    #[derive(Debug)]
    struct TestPinVerifier {
        expected_fp: String,
        algorithms: WebPkiSupportedAlgorithms,
    }

    impl ServerCertVerifier for TestPinVerifier {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            if sha256_hex(end_entity.as_ref()) == self.expected_fp {
                Ok(ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::General("fingerprint mismatch".into()))
            }
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            verify_tls12_signature(message, cert, dss, &self.algorithms)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            verify_tls13_signature(message, cert, dss, &self.algorithms)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.algorithms.supported_schemes()
        }
    }

    #[tokio::test]
    async fn full_e2e_session_streams_video_la1_audio_and_injects_touch_to_mock_scrcpy() {
        // 1. Sobe servidor mock scrcpy-server em 127.0.0.1:0 (envia dummy byte 0x00)
        let mock_scrcpy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_scrcpy_addr = mock_scrcpy.local_addr().unwrap();
        let (scrcpy_rx_tx, mut scrcpy_rx_rx) = mpsc::channel::<Vec<u8>>(32);
        let mock_task = tokio::spawn(async move {
            let (mut sock, _) = mock_scrcpy.accept().await.unwrap();
            sock.write_all(&[0x00]).await.unwrap(); // dummy byte esperado pelo ScrcpyControlBridge
            let mut buf = [0u8; 512];
            while let Ok(n) = sock.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let _ = scrcpy_rx_tx.send(buf[..n].to_vec()).await;
            }
        });

        // 2. Sobe host runtime completo (TLS 1.3 + UDP AEAD + vídeo + áudio LA1 + touch)
        let orchestrator = Arc::new(LunaHostOrchestrator::default());
        orchestrator.start_vm().expect("start simulated VM");
        let host_fp = orchestrator.host_cert_fingerprint_sha256().to_string();
        let challenge = orchestrator.generate_pairing_challenge("127.0.0.1", None);

        let runtime_cfg = SessionRuntimeConfig {
            control_config: ControlServerConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                media_udp_port: 0,
                host_name: "LunaE2EHost".into(),
                installed_packages: vec!["com.example.e2e".into()],
                require_pairing: true,
            },
            media_bind_addr: "127.0.0.1:0".parse().unwrap(),
            adb_tunnel_addr: Some(mock_scrcpy_addr),
            adb_port: mock_scrcpy_addr.port(),
            scrcpy_jar_path: None,
            initial_client_udp_addr: None, // será aprendido pelo primeiro pacote AEAD do cliente!
            use_simulated_media: true,
            auto_stop_poll_interval: Duration::from_millis(50),
            ram_usage_provider: None,
        };

        let host_handle = spawn_host_runtime(orchestrator.clone(), runtime_cfg, None)
            .await
            .expect("spawn host runtime");

        // 3. Conecta cliente TLS 1.3 com pinning do certificado do host
        let provider = Arc::new(crate::security::ring_crypto_provider());
        let client_tls_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(TestPinVerifier {
                    expected_fp: host_fp,
                    algorithms: crate::security::ring_crypto_provider()
                        .signature_verification_algorithms,
                }))
                .with_no_client_auth(),
        );
        let tcp = TcpStream::connect(host_handle.control_addr())
            .await
            .unwrap();
        let mut tls = TlsConnector::from(client_tls_cfg)
            .connect(ServerName::try_from("localhost").unwrap(), tcp)
            .await
            .unwrap();

        // Pareia via PIN HMAC
        let hmac = compute_pin_hmac_hex(&challenge.pin_code, b"E2E-Phone");
        write_control_frame(
            &mut tls,
            &ClientControlMessage::PairRequest {
                device_name: "E2E-Phone".into(),
                pin_hmac_hex: hmac,
            },
        )
        .await
        .unwrap();
        let pair_resp: HostControlMessage = read_control_frame(&mut tls).await.unwrap().unwrap();
        assert_eq!(
            pair_resp,
            HostControlMessage::PairResponse {
                accepted: true,
                reason: None
            }
        );

        // Hello
        write_control_frame(
            &mut tls,
            &ClientControlMessage::Hello {
                capabilities: ClientCapabilities {
                    device_model: "E2E-Phone".into(),
                    android_sdk_int: 35,
                    viewport_width: 2340,
                    viewport_height: 1080,
                    density_dpi: 420,
                    max_refresh_hz: 120,
                    supported_codecs: vec![VideoCodecId::H264, VideoCodecId::Hevc],
                    supports_low_latency_mediacodec: true,
                },
            },
        )
        .await
        .unwrap();
        let host_info: HostControlMessage = read_control_frame(&mut tls).await.unwrap().unwrap();
        assert!(matches!(host_info, HostControlMessage::HostInfo { .. }));

        // StartSession -> recebe udp_port e udp_key_hex (32B CSPRNG)
        write_control_frame(
            &mut tls,
            &ClientControlMessage::StartSession {
                config: default_stream_request(2340, 1080, 60, VideoCodecId::H264),
            },
        )
        .await
        .unwrap();
        let ready: HostControlMessage = read_control_frame(&mut tls).await.unwrap().unwrap();
        let (session_id, udp_port, udp_key) = match ready {
            HostControlMessage::SessionReady {
                session_id,
                udp_port,
                udp_key_hex,
                ..
            } => {
                assert!(udp_port > 0);
                assert_eq!(udp_key_hex.len(), 64);
                let key: [u8; 32] = hex::decode(&udp_key_hex)
                    .unwrap()
                    .try_into()
                    .expect("32-byte udp key");
                (session_id, udp_port, key)
            }
            other => panic!("esperado SessionReady, recebido {other:?}"),
        };

        // 4. Cliente abre socket UDP AEAD e envia TouchBatch cifrado (que também informa seu endereço ao host!)
        let host_udp_addr = SocketAddr::from(([127, 0, 0, 1], udp_port));
        let client_udp = UdpMediaChannel::bind("127.0.0.1:0".parse().unwrap(), session_id, udp_key)
            .expect("client udp bind");
        let touch = TouchBatchPacket {
            batch_seq: 1,
            action: TouchAction::Down,
            action_pointer_id: 0,
            active_pointers_bitmask: 0b0001,
            pointers: vec![TouchPointer {
                pointer_id: 0,
                tool_type: 1,
                x: 500,
                y: 600,
                pressure_u16: 65535,
            }],
        };
        client_udp
            .send_touch_batch(&touch, host_udp_addr)
            .await
            .unwrap();

        // Verifica se o TouchBatch cifrado chegou no mock scrcpy-server como frame de 32B
        let touch_bytes = tokio::time::timeout(Duration::from_secs(3), scrcpy_rx_rx.recv())
            .await
            .expect("timeout aguardando touch no scrcpy mock")
            .expect("canal mock fechado");
        assert_eq!(touch_bytes.len(), SCRCPY_INJECT_TOUCH_MSG_LEN);
        assert_eq!(touch_bytes[0], 2); // INJECT_TOUCH_EVENT

        // 5. Recebe ao menos 1 VideoFrag Annex-B cifrado e 1 AudioFrame LA1 cifrado
        let mut saw_video = false;
        let mut saw_la1_audio = false;
        let deadline = Instant::now() + Duration::from_secs(4);
        while !(saw_video && saw_la1_audio) && Instant::now() < deadline {
            let (_src, hdr, plain) =
                tokio::time::timeout(Duration::from_secs(2), client_udp.recv_packet())
                    .await
                    .expect("timeout aguardando mídia UDP cifrada")
                    .expect("erro decriptando mídia UDP");
            assert_eq!(hdr.session_id, session_id);
            match hdr.packet_type {
                PacketType::VideoFrag => {
                    let frag = VideoFragment::decode_payload(plain).unwrap();
                    assert!(12 + 15 + frag.payload.len() + 16 <= MAX_UDP_PACKET_BYTES);
                    saw_video = true;
                }
                PacketType::AudioFrame => {
                    let audio = AudioFramePacket::decode_payload(plain).unwrap();
                    assert_eq!(&audio.opus_data[1..4], &LUNA_ADPCM_MAGIC);
                    let (ch, pcm) = decode_pcm_opus_toc_packet(&audio.opus_data).unwrap();
                    assert_eq!(ch, 2);
                    assert_eq!(pcm.len(), 480 * 2);
                    saw_la1_audio = true;
                }
                _ => {}
            }
        }
        assert!(saw_video, "deve receber ao menos 1 VideoFrag cifrado");
        assert!(
            saw_la1_audio,
            "deve receber ao menos 1 AudioFrame LA1 cifrado"
        );

        // 6. Testa RequestKeyframe, ReconfigureStream e AndroidNavKey (HOME=3)
        write_control_frame(&mut tls, &ClientControlMessage::RequestKeyframe)
            .await
            .unwrap();
        write_control_frame(
            &mut tls,
            &ClientControlMessage::ReconfigureStream {
                bitrate_kbps: 22_000,
                target_fps: 90,
            },
        )
        .await
        .unwrap();
        let reconf_reply: HostControlMessage = read_control_frame(&mut tls).await.unwrap().unwrap();
        assert!(matches!(reconf_reply, HostControlMessage::Telemetry { .. }));

        write_control_frame(
            &mut tls,
            &ClientControlMessage::AndroidNavKey { keycode: 3 },
        )
        .await
        .unwrap();
        let key_bytes = tokio::time::timeout(Duration::from_secs(3), scrcpy_rx_rx.recv())
            .await
            .expect("timeout aguardando HOME no scrcpy mock")
            .expect("canal mock fechado");
        assert_eq!(key_bytes.len(), SCRCPY_INJECT_KEYCODE_MSG_LEN * 2);

        // 7. StopSession(shutdown_vm = true) encerra mídia e VM
        write_control_frame(
            &mut tls,
            &ClientControlMessage::StopSession { shutdown_vm: true },
        )
        .await
        .unwrap();
        let stop_reply: HostControlMessage = read_control_frame(&mut tls).await.unwrap().unwrap();
        assert!(matches!(
            stop_reply,
            HostControlMessage::Telemetry {
                vm_state: VmRuntimeState::Stopped,
                ..
            }
        ));
        assert_eq!(orchestrator.snapshot().vm_state, VmRuntimeState::Stopped);

        drop(tls);
        host_handle.shutdown().await;
        mock_task.abort();
    }
}
