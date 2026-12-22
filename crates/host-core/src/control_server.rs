//! Servidor de Controle TCP + mTLS 1.3 (`tokio-rustls` com provider `ring`).
//!
//! Processa o framing `u32` Big-Endian + JSON definido em `luna_protocol` e integra
//! pareamento TOFU via PIN/HMAC, mTLS por fingerprint SHA-256, adaptação dinâmica de perfil
//! Android e eventos de sessão para o pipeline de vídeo/áudio/touch.

use crate::security::{build_tls_server_config, extract_peer_cert_fingerprint};
use crate::LunaHostOrchestrator;
use luna_protocol::{
    decode_control_frame, encode_control_frame, ClientCapabilities, ClientControlMessage,
    HostControlMessage, ProtocolError, StreamRequestConfig, VmRuntimeState,
};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

pub const MAX_CONTROL_FRAME_BYTES: usize = 1024 * 1024;
pub const CONTROL_UDP_EXPORTER_LABEL: &[u8] = b"EXPORTER-lunamobile-udp-aead-v1";

#[derive(Debug, Error)]
pub enum ControlServerError {
    #[error("erro de protocolo no plano de controle: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("frame de controle excede o limite máximo ({actual} > {MAX_CONTROL_FRAME_BYTES})")]
    FrameTooLarge { actual: usize },
    #[error("erro de segurança TLS: {0}")]
    Security(String),
    #[error("erro de I/O no servidor de controle: {0}")]
    Io(#[from] std::io::Error),
}

/// Parâmetros passados ao coordenador antes de responder `SessionReady`.
#[derive(Debug, Clone)]
pub struct StartSessionRequest {
    pub session_id: u32,
    pub udp_key: [u8; crate::udp_media::AEAD_KEY_BYTES],
    pub config: StreamRequestConfig,
    pub peer_addr: SocketAddr,
}

/// Gancho assíncrono opcional permitindo ao runtime iniciar/controlar mídia antes do `SessionReady`.
pub trait SessionCoordinator: Send + Sync {
    fn on_start_session(
        &self,
        req: StartSessionRequest,
    ) -> Pin<Box<dyn Future<Output = Result<u16, String>> + Send + '_>>;

    fn on_reconfigure_stream(&self, bitrate_kbps: u32, target_fps: u8);

    fn on_request_keyframe(&self);

    fn on_android_nav_key(&self, keycode: u16) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;

    fn on_stop_session(&self, shutdown_vm: bool) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// Eventos emitidos pelo servidor de controle para os pipelines de mídia e controle ADB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlEvent {
    DevicePaired {
        device_id: String,
        device_name: String,
    },
    ClientHello {
        capabilities: ClientCapabilities,
    },
    SessionStarted {
        session_id: u32,
        udp_port: u16,
        udp_key: [u8; crate::udp_media::AEAD_KEY_BYTES],
        config: StreamRequestConfig,
    },
    StreamReconfigured {
        bitrate_kbps: u32,
        target_fps: u8,
    },
    KeyframeRequested,
    AndroidNavKey {
        keycode: u16,
    },
    SessionStopped {
        shutdown_vm: bool,
    },
}

/// Configuração de inicialização do servidor TCP/mTLS 1.3.
#[derive(Debug, Clone)]
pub struct ControlServerConfig {
    pub bind_addr: SocketAddr,
    pub media_udp_port: u16,
    pub host_name: String,
    pub installed_packages: Vec<String>,
    pub require_pairing: bool,
}

impl Default for ControlServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::from(([0, 0, 0, 0], crate::DEFAULT_CONTROL_PORT)),
            media_udp_port: crate::DEFAULT_MEDIA_UDP_PORT,
            host_name: "LunaMobile-Host".to_string(),
            installed_packages: Vec::new(),
            require_pairing: true,
        }
    }
}

/// Handle do servidor em execução permitindo consultar endereço real e desligamento limpo.
pub struct ControlServerHandle {
    local_addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    join_handle: JoinHandle<()>,
}

impl ControlServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.join_handle.await;
    }
}

/// Serializa e envia uma mensagem de controle usando `luna_protocol::encode_control_frame`.
pub async fn write_control_frame<S, T>(stream: &mut S, msg: &T) -> Result<(), ControlServerError>
where
    S: AsyncWrite + Unpin,
    T: Serialize,
{
    let frame = encode_control_frame(msg)?;
    if frame.len() > MAX_CONTROL_FRAME_BYTES + 4 {
        return Err(ControlServerError::FrameTooLarge {
            actual: frame.len().saturating_sub(4),
        });
    }
    stream.write_all(&frame).await?;
    stream.flush().await?;
    Ok(())
}

/// Lê e desserializa um frame `u32 BE + JSON` usando `luna_protocol::decode_control_frame`.
///
/// Retorna `Ok(None)` quando o peer encerra a conexão exatamente na fronteira de frame.
pub async fn read_control_frame<S, T>(stream: &mut S) -> Result<Option<T>, ControlServerError>
where
    S: AsyncRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut len_buf = [0u8; 4];
    match stream.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(ControlServerError::Io(err)),
    }

    let payload_len = u32::from_be_bytes(len_buf) as usize;
    if payload_len > MAX_CONTROL_FRAME_BYTES {
        return Err(ControlServerError::FrameTooLarge {
            actual: payload_len,
        });
    }

    let mut frame = vec![0u8; 4 + payload_len];
    frame[..4].copy_from_slice(&len_buf);
    stream.read_exact(&mut frame[4..]).await?;

    let msg = decode_control_frame(&frame)?;
    Ok(Some(msg))
}

/// Deriva material de chave de 32 bytes via TLS 1.3 Keying Material Exporter (RFC 8446).
pub fn export_udp_session_key(
    conn: &rustls::ConnectionCommon<impl rustls::SideData>,
) -> Result<[u8; crate::udp_media::AEAD_KEY_BYTES], ControlServerError> {
    let mut key = [0u8; crate::udp_media::AEAD_KEY_BYTES];
    conn.export_keying_material(&mut key, CONTROL_UDP_EXPORTER_LABEL, None)
        .map_err(|e| ControlServerError::Security(format!("falha ao exportar chave TLS: {e}")))?;
    Ok(key)
}

/// Sobe o servidor TCP/TLS 1.3 e retorna seu handle assíncrono.
pub async fn spawn_control_server(
    config: ControlServerConfig,
    orchestrator: Arc<LunaHostOrchestrator>,
    events_tx: Option<mpsc::Sender<ControlEvent>>,
) -> Result<ControlServerHandle, ControlServerError> {
    spawn_control_server_with_coordinator(config, orchestrator, events_tx, None).await
}

/// Sobe o servidor TCP/TLS 1.3 acoplado a um [`SessionCoordinator`] opcional.
pub async fn spawn_control_server_with_coordinator(
    config: ControlServerConfig,
    orchestrator: Arc<LunaHostOrchestrator>,
    events_tx: Option<mpsc::Sender<ControlEvent>>,
    coordinator: Option<Arc<dyn SessionCoordinator>>,
) -> Result<ControlServerHandle, ControlServerError> {
    let tls_config = build_tls_server_config(orchestrator.host_identity())
        .map_err(|e| ControlServerError::Security(e.to_string()))?;
    let acceptor = TlsAcceptor::from(tls_config);
    let listener = TcpListener::bind(config.bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let config = Arc::new(config);

    let join_handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((tcp_stream, peer_addr)) => {
                            let _ = tcp_stream.set_nodelay(true);
                            let acceptor = acceptor.clone();
                            let orch = orchestrator.clone();
                            let cfg = config.clone();
                            let tx = events_tx.clone();
                            let coord = coordinator.clone();
                            tokio::spawn(async move {
                                if let Err(err) = handle_client_connection(
                                    tcp_stream,
                                    peer_addr,
                                    acceptor,
                                    orch,
                                    cfg,
                                    tx,
                                    coord,
                                ).await {
                                    tracing::debug!(%peer_addr, ?err, "conexão de controle encerrada com erro");
                                }
                            });
                        }
                        Err(err) => {
                            tracing::warn!(?err, "erro ao aceitar conexão TCP de controle");
                        }
                    }
                }
            }
        }
    });

    Ok(ControlServerHandle {
        local_addr,
        shutdown_tx,
        join_handle,
    })
}

struct ConnectionContext {
    peer_addr: SocketAddr,
    peer_cert_fingerprint: Option<String>,
    authenticated: bool,
    device_name: Option<String>,
    active_session_id: Option<u32>,
    last_resolution: Option<String>,
}

async fn handle_client_connection(
    tcp_stream: TcpStream,
    peer_addr: SocketAddr,
    acceptor: TlsAcceptor,
    orchestrator: Arc<LunaHostOrchestrator>,
    config: Arc<ControlServerConfig>,
    events_tx: Option<mpsc::Sender<ControlEvent>>,
    coordinator: Option<Arc<dyn SessionCoordinator>>,
) -> Result<(), ControlServerError> {
    let mut tls_stream = acceptor.accept(tcp_stream).await?;
    let (_, server_conn) = tls_stream.get_ref();
    let peer_cert_fingerprint = extract_peer_cert_fingerprint(server_conn);
    let pre_trusted = peer_cert_fingerprint
        .as_deref()
        .is_some_and(|fp| orchestrator.is_device_fingerprint_trusted(fp));

    let mut ctx = ConnectionContext {
        peer_addr,
        peer_cert_fingerprint,
        authenticated: !config.require_pairing || pre_trusted,
        device_name: None,
        active_session_id: None,
        last_resolution: None,
    };

    while let Some(msg) = read_control_frame::<_, ClientControlMessage>(&mut tls_stream).await? {
        if let Some(reply) = process_client_message(
            msg,
            &mut ctx,
            &orchestrator,
            &config,
            &events_tx,
            &coordinator,
        )
        .await
        {
            write_control_frame(&mut tls_stream, &reply).await?;
        }
    }

    if ctx.active_session_id.is_some() {
        if let Some(coord) = &coordinator {
            coord.on_stop_session(false).await;
        } else {
            orchestrator.mark_session_stopped(false);
        }
        emit_event(
            &events_tx,
            ControlEvent::SessionStopped { shutdown_vm: false },
        )
        .await;
    }

    Ok(())
}

async fn process_client_message(
    msg: ClientControlMessage,
    ctx: &mut ConnectionContext,
    orchestrator: &LunaHostOrchestrator,
    config: &ControlServerConfig,
    events_tx: &Option<mpsc::Sender<ControlEvent>>,
    coordinator: &Option<Arc<dyn SessionCoordinator>>,
) -> Option<HostControlMessage> {
    match msg {
        ClientControlMessage::Ping { client_ts_us } => Some(HostControlMessage::Pong {
            client_ts_us,
            host_ts_us: unix_timestamp_us(),
        }),

        ClientControlMessage::PairRequest {
            device_name,
            pin_hmac_hex,
        } => {
            let trimmed_name = device_name.trim();
            if trimmed_name.is_empty() {
                return Some(HostControlMessage::PairResponse {
                    accepted: false,
                    reason: Some("nome do dispositivo inválido".into()),
                });
            }

            match orchestrator.verify_and_pair_device(
                trimmed_name,
                &pin_hmac_hex,
                ctx.peer_cert_fingerprint.as_deref(),
                ctx.last_resolution.as_deref(),
            ) {
                Ok(record) => {
                    ctx.authenticated = true;
                    ctx.device_name = Some(record.device_name.clone());
                    emit_event(
                        events_tx,
                        ControlEvent::DevicePaired {
                            device_id: record.device_id,
                            device_name: record.device_name,
                        },
                    )
                    .await;
                    Some(HostControlMessage::PairResponse {
                        accepted: true,
                        reason: None,
                    })
                }
                Err(reason) => Some(HostControlMessage::PairResponse {
                    accepted: false,
                    reason: Some(reason),
                }),
            }
        }

        other => {
            if !ctx.authenticated {
                return Some(HostControlMessage::Error {
                    message: "cliente não autenticado: conclua o pareamento TOFU antes de enviar comandos"
                        .into(),
                });
            }
            handle_authenticated_message(other, ctx, orchestrator, config, events_tx, coordinator)
                .await
        }
    }
}

async fn handle_authenticated_message(
    msg: ClientControlMessage,
    ctx: &mut ConnectionContext,
    orchestrator: &LunaHostOrchestrator,
    config: &ControlServerConfig,
    events_tx: &Option<mpsc::Sender<ControlEvent>>,
    coordinator: &Option<Arc<dyn SessionCoordinator>>,
) -> Option<HostControlMessage> {
    match msg {
        ClientControlMessage::Hello { capabilities } => {
            ctx.last_resolution = Some(format!(
                "{}x{}",
                capabilities.viewport_width, capabilities.viewport_height
            ));
            if ctx.device_name.is_none() {
                ctx.device_name = Some(capabilities.device_model.clone());
            }
            orchestrator.adapt_profile_to_client(&capabilities);
            let snap = orchestrator.snapshot();
            let installed_packages = orchestrator
                .list_installed_apps()
                .ok()
                .filter(|apps| !apps.is_empty())
                .map(|apps| apps.into_iter().map(|a| a.package_name).collect())
                .unwrap_or_else(|| config.installed_packages.clone());
            emit_event(events_tx, ControlEvent::ClientHello { capabilities }).await;
            Some(HostControlMessage::HostInfo {
                host_name: config.host_name.clone(),
                gpu_name: snap.gpu_encoder.clone(),
                encoder_backend: snap.gpu_encoder,
                vm_state: snap.vm_state,
                installed_packages,
            })
        }

        ClientControlMessage::StartSession { config: stream_cfg } => {
            let session_id = orchestrator.allocate_session_id();
            let udp_key = crate::udp_media::generate_session_key();
            let udp_key_hex = hex::encode(udp_key);
            let client_label = ctx
                .device_name
                .clone()
                .unwrap_or_else(|| ctx.peer_addr.to_string());

            let bound_udp_port = if let Some(coord) = coordinator {
                match coord
                    .on_start_session(StartSessionRequest {
                        session_id,
                        udp_key,
                        config: stream_cfg.clone(),
                        peer_addr: ctx.peer_addr,
                    })
                    .await
                {
                    Ok(port) => port,
                    Err(reason) => {
                        return Some(HostControlMessage::Error {
                            message: format!("falha ao iniciar pipeline de mídia: {reason}"),
                        });
                    }
                }
            } else {
                config.media_udp_port
            };

            let snap = orchestrator.mark_session_streaming(
                client_label,
                stream_cfg.target_width,
                stream_cfg.target_height,
                stream_cfg.target_fps,
            );
            ctx.active_session_id = Some(session_id);
            let codec = stream_cfg.codec;
            emit_event(
                events_tx,
                ControlEvent::SessionStarted {
                    session_id,
                    udp_port: bound_udp_port,
                    udp_key,
                    config: stream_cfg,
                },
            )
            .await;
            Some(HostControlMessage::SessionReady {
                session_id,
                udp_port: bound_udp_port,
                actual_width: snap.profile.width,
                actual_height: snap.profile.height,
                codec,
                udp_key_hex,
            })
        }

        ClientControlMessage::ReconfigureStream {
            bitrate_kbps,
            target_fps,
        } => {
            if let Some(coord) = coordinator {
                coord.on_reconfigure_stream(bitrate_kbps, target_fps);
            }
            let snap = orchestrator.snapshot();
            emit_event(
                events_tx,
                ControlEvent::StreamReconfigured {
                    bitrate_kbps,
                    target_fps,
                },
            )
            .await;
            Some(HostControlMessage::Telemetry {
                vm_state: snap.vm_state,
                host_ram_pct: 0,
                encode_fps: target_fps,
                is_tailscale_direct: None,
            })
        }

        ClientControlMessage::RequestKeyframe => {
            if let Some(coord) = coordinator {
                coord.on_request_keyframe();
            }
            emit_event(events_tx, ControlEvent::KeyframeRequested).await;
            None
        }

        ClientControlMessage::AndroidNavKey { keycode } => {
            if let Some(coord) = coordinator {
                coord.on_android_nav_key(keycode).await;
            }
            emit_event(events_tx, ControlEvent::AndroidNavKey { keycode }).await;
            None
        }

        ClientControlMessage::StopSession { shutdown_vm } => {
            ctx.active_session_id = None;
            let target_state = if let Some(coord) = coordinator {
                coord.on_stop_session(shutdown_vm).await;
                orchestrator.snapshot().vm_state
            } else {
                let snap = orchestrator.mark_session_stopped(shutdown_vm);
                if shutdown_vm {
                    VmRuntimeState::Stopped
                } else {
                    snap.vm_state
                }
            };
            emit_event(events_tx, ControlEvent::SessionStopped { shutdown_vm }).await;
            Some(HostControlMessage::Telemetry {
                vm_state: target_state,
                host_ram_pct: 0,
                encode_fps: 0,
                is_tailscale_direct: None,
            })
        }

        ClientControlMessage::Ping { .. } | ClientControlMessage::PairRequest { .. } => None,
    }
}

async fn emit_event(events_tx: &Option<mpsc::Sender<ControlEvent>>, event: ControlEvent) {
    if let Some(tx) = events_tx {
        let _ = tx.send(event).await;
    }
}

fn unix_timestamp_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::{compute_pin_hmac_hex, sha256_hex, HostIdentity};
    use crate::udp_media::{generate_session_key, EncryptedUdpMediaSocket, UdpMediaError};
    use bytes::Bytes;
    use luna_protocol::{
        packetize_video_frame, PacketType, TouchAction, TouchBatchPacket, TouchPointer,
        VideoCodecId, VideoFragment, MAX_UDP_PACKET_BYTES,
    };
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::crypto::{
        verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms,
    };
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};
    use tokio_rustls::TlsConnector;

    /// Verificador TLS restrito a testes que fixa o fingerprint SHA-256 esperado do servidor (TOFU).
    #[derive(Debug)]
    struct PinnedTestServerVerifier {
        expected_fingerprint_sha256: String,
        algorithms: WebPkiSupportedAlgorithms,
    }

    impl PinnedTestServerVerifier {
        fn new(expected_fingerprint_sha256: String) -> Self {
            Self {
                expected_fingerprint_sha256,
                algorithms: crate::security::ring_crypto_provider()
                    .signature_verification_algorithms,
            }
        }
    }

    impl ServerCertVerifier for PinnedTestServerVerifier {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            let actual = sha256_hex(end_entity.as_ref());
            if actual == self.expected_fingerprint_sha256 {
                Ok(ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::General(format!(
                    "fingerprint divergente: esperado {}, recebido {actual}",
                    self.expected_fingerprint_sha256
                )))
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

    fn build_test_client_config(
        expected_host_fp: &str,
        client_identity: Option<&HostIdentity>,
    ) -> Arc<rustls::ClientConfig> {
        let provider = Arc::new(crate::security::ring_crypto_provider());
        let builder = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("tls 1.3")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedTestServerVerifier::new(
                expected_host_fp.to_string(),
            )));

        let cfg = match client_identity {
            Some(id) => builder
                .with_client_auth_cert(vec![id.cert_der.clone()], id.key_der.clone_key())
                .expect("client cert auth"),
            None => builder.with_no_client_auth(),
        };
        Arc::new(cfg)
    }

    #[tokio::test]
    async fn end_to_end_tls13_pairing_session_video_touch_and_replay_protection() {
        let orchestrator = Arc::new(LunaHostOrchestrator::default());
        let host_fp = orchestrator.host_cert_fingerprint_sha256().to_string();
        let challenge = orchestrator.generate_pairing_challenge("127.0.0.1", None);
        let valid_pin = challenge.pin_code.clone();

        let udp_key = generate_session_key();
        let session_placeholder_udp = EncryptedUdpMediaSocket::bind(
            "127.0.0.1:0".parse().unwrap(),
            1, // placeholder para reservar porta antes do StartSession
            udp_key,
        )
        .expect("bind temp udp port");
        let reserved_udp_port = session_placeholder_udp.local_addr().unwrap().port();
        drop(session_placeholder_udp);

        let (events_tx, mut events_rx) = mpsc::channel(32);
        let server = spawn_control_server(
            ControlServerConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                media_udp_port: reserved_udp_port,
                host_name: "LunaTestPC".into(),
                installed_packages: vec!["com.example.game".into()],
                require_pairing: true,
            },
            orchestrator.clone(),
            Some(events_tx),
        )
        .await
        .expect("spawn control server");

        let server_addr = server.local_addr();
        let connector = TlsConnector::from(build_test_client_config(&host_fp, None));
        let tcp = TcpStream::connect(server_addr).await.expect("tcp connect");
        let server_name = ServerName::try_from("localhost").unwrap();
        let mut tls_client = connector
            .connect(server_name, tcp)
            .await
            .expect("tls 1.3 connect");

        // 1. Hello antes de parear deve ser bloqueado
        let caps = ClientCapabilities {
            device_model: "Galaxy S24 Ultra".into(),
            android_sdk_int: 35,
            viewport_width: 2400,
            viewport_height: 1080,
            density_dpi: 420,
            max_refresh_hz: 120,
            supported_codecs: vec![VideoCodecId::Hevc, VideoCodecId::H264],
            supports_low_latency_mediacodec: true,
        };
        write_control_frame(
            &mut tls_client,
            &ClientControlMessage::Hello {
                capabilities: caps.clone(),
            },
        )
        .await
        .unwrap();
        let unauth_reply: HostControlMessage =
            read_control_frame(&mut tls_client).await.unwrap().unwrap();
        assert!(matches!(unauth_reply, HostControlMessage::Error { .. }));

        // 2. PairRequest com PIN inválido deve ser rejeitado
        let bad_hmac = compute_pin_hmac_hex("000000", b"Galaxy S24 Ultra");
        write_control_frame(
            &mut tls_client,
            &ClientControlMessage::PairRequest {
                device_name: "Galaxy S24 Ultra".into(),
                pin_hmac_hex: bad_hmac,
            },
        )
        .await
        .unwrap();
        let bad_pair: HostControlMessage =
            read_control_frame(&mut tls_client).await.unwrap().unwrap();
        assert!(matches!(
            bad_pair,
            HostControlMessage::PairResponse {
                accepted: false,
                reason: Some(_)
            }
        ));

        // 3. PairRequest com PIN válido deve ser aceito
        let good_hmac = compute_pin_hmac_hex(&valid_pin, b"Galaxy S24 Ultra");
        write_control_frame(
            &mut tls_client,
            &ClientControlMessage::PairRequest {
                device_name: "Galaxy S24 Ultra".into(),
                pin_hmac_hex: good_hmac,
            },
        )
        .await
        .unwrap();
        let good_pair: HostControlMessage =
            read_control_frame(&mut tls_client).await.unwrap().unwrap();
        assert_eq!(
            good_pair,
            HostControlMessage::PairResponse {
                accepted: true,
                reason: None
            }
        );
        assert_eq!(orchestrator.snapshot().paired_devices.len(), 1);
        assert!(matches!(
            events_rx.recv().await,
            Some(ControlEvent::DevicePaired { .. })
        ));

        // 4. Ping -> Pong
        write_control_frame(
            &mut tls_client,
            &ClientControlMessage::Ping {
                client_ts_us: 123_456,
            },
        )
        .await
        .unwrap();
        let pong: HostControlMessage = read_control_frame(&mut tls_client).await.unwrap().unwrap();
        assert!(matches!(
            pong,
            HostControlMessage::Pong {
                client_ts_us: 123_456,
                host_ts_us
            } if host_ts_us > 0
        ));

        // 5. Hello adapta resolução/FPS do host e retorna HostInfo
        write_control_frame(
            &mut tls_client,
            &ClientControlMessage::Hello { capabilities: caps },
        )
        .await
        .unwrap();
        let host_info: HostControlMessage =
            read_control_frame(&mut tls_client).await.unwrap().unwrap();
        assert!(matches!(
            host_info,
            HostControlMessage::HostInfo {
                host_name,
                installed_packages,
                ..
            } if host_name == "LunaTestPC" && installed_packages == vec!["com.example.game".to_string()]
        ));
        assert!(matches!(
            events_rx.recv().await,
            Some(ControlEvent::ClientHello { .. })
        ));

        // 6. StartSession retorna session_id 24-bit e porta UDP
        write_control_frame(
            &mut tls_client,
            &ClientControlMessage::StartSession {
                config: StreamRequestConfig {
                    target_width: 2400,
                    target_height: 1080,
                    target_dpi: 420,
                    target_fps: 120,
                    codec: VideoCodecId::Hevc,
                    bitrate_kbps: 18_000,
                    mute_host_speakers: true,
                    launch_package: Some("com.example.game".into()),
                },
            },
        )
        .await
        .unwrap();
        let session_ready: HostControlMessage =
            read_control_frame(&mut tls_client).await.unwrap().unwrap();
        let (session_id, udp_port, udp_key) = match session_ready {
            HostControlMessage::SessionReady {
                session_id,
                udp_port,
                actual_width,
                actual_height,
                codec,
                udp_key_hex,
            } => {
                assert_eq!(actual_width, 2400);
                assert_eq!(actual_height, 1080);
                assert_eq!(codec, VideoCodecId::Hevc);
                assert!(session_id > 0 && session_id <= 0x00FF_FFFF);
                assert_eq!(udp_key_hex.len(), 64);
                let decoded_key: [u8; 32] = hex::decode(&udp_key_hex)
                    .expect("valid hex key")
                    .try_into()
                    .expect("32-byte key");
                (session_id, udp_port, decoded_key)
            }
            other => panic!("esperado SessionReady, recebido {other:?}"),
        };
        assert_eq!(orchestrator.snapshot().vm_state, VmRuntimeState::Streaming);
        assert!(matches!(
            events_rx.recv().await,
            Some(ControlEvent::SessionStarted {
                udp_key: event_key,
                ..
            }) if event_key == udp_key
        ));

        // 7. ReconfigureStream, RequestKeyframe e AndroidNavKey
        write_control_frame(
            &mut tls_client,
            &ClientControlMessage::ReconfigureStream {
                bitrate_kbps: 12_000,
                target_fps: 90,
            },
        )
        .await
        .unwrap();
        let reconf_reply: HostControlMessage =
            read_control_frame(&mut tls_client).await.unwrap().unwrap();
        assert!(matches!(reconf_reply, HostControlMessage::Telemetry { .. }));
        assert!(matches!(
            events_rx.recv().await,
            Some(ControlEvent::StreamReconfigured {
                bitrate_kbps: 12_000,
                target_fps: 90
            })
        ));

        write_control_frame(&mut tls_client, &ClientControlMessage::RequestKeyframe)
            .await
            .unwrap();
        assert!(matches!(
            events_rx.recv().await,
            Some(ControlEvent::KeyframeRequested)
        ));

        write_control_frame(
            &mut tls_client,
            &ClientControlMessage::AndroidNavKey { keycode: 4 },
        )
        .await
        .unwrap();
        assert!(matches!(
            events_rx.recv().await,
            Some(ControlEvent::AndroidNavKey { keycode: 4 })
        ));

        // 8. Canal UDP ChaCha20-Poly1305: vídeo fragmentado (<= 1200B) Host -> Cliente
        let host_udp = EncryptedUdpMediaSocket::bind(
            SocketAddr::from(([127, 0, 0, 1], udp_port)),
            session_id,
            udp_key,
        )
        .expect("bind host media udp");
        let client_udp =
            EncryptedUdpMediaSocket::bind("127.0.0.1:0".parse().unwrap(), session_id, udp_key)
                .expect("bind client media udp");

        let original_nal = Bytes::from((0..3500usize).map(|i| (i % 251) as u8).collect::<Vec<_>>());
        let frags = packetize_video_frame(42, 16_666, true, false, original_nal.clone()).unwrap();
        assert_eq!(frags.len(), 4);
        host_udp
            .send_video_fragments(&frags, client_udp.local_addr().unwrap())
            .await
            .expect("send encrypted video");

        let mut reassembled = Vec::new();
        for expected_idx in 0..frags.len() {
            let (_src, hdr, plain) = client_udp.recv_packet().await.expect("recv encrypted frag");
            assert_eq!(hdr.packet_type, PacketType::VideoFrag);
            assert_eq!(hdr.session_id, session_id);
            let frag = VideoFragment::decode_payload(plain).unwrap();
            assert_eq!(frag.frame_id, 42);
            assert_eq!(frag.frag_index as usize, expected_idx);
            assert!(
                12 + 15 + frag.payload.len() + 16 <= MAX_UDP_PACKET_BYTES,
                "fragmento excedeu 1200B"
            );
            reassembled.extend_from_slice(&frag.payload);
        }
        assert_eq!(reassembled, &original_nal[..]);

        // 9. TouchBatch cifrado de 3 dedos Cliente -> Host + bloqueio anti-replay
        let touch = TouchBatchPacket {
            batch_seq: 99,
            action: TouchAction::Move,
            action_pointer_id: 1,
            active_pointers_bitmask: 0b0111,
            pointers: vec![
                TouchPointer {
                    pointer_id: 0,
                    tool_type: 1,
                    x: 120,
                    y: 450,
                    pressure_u16: 65535,
                },
                TouchPointer {
                    pointer_id: 1,
                    tool_type: 1,
                    x: 1180,
                    y: 640,
                    pressure_u16: 54000,
                },
                TouchPointer {
                    pointer_id: 2,
                    tool_type: 1,
                    x: 2150,
                    y: 900,
                    pressure_u16: 48000,
                },
            ],
        };
        let mut touch_payload = bytes::BytesMut::new();
        touch.encode_payload(&mut touch_payload).unwrap();
        let raw_touch_datagram = client_udp
            .seal_packet(PacketType::TouchBatch, 7, &touch_payload)
            .unwrap();
        client_udp
            .send_raw_datagram(&raw_touch_datagram, host_udp.local_addr().unwrap())
            .await
            .unwrap();

        let (_src, touch_hdr, plain_touch) = host_udp.recv_packet().await.expect("recv touch");
        assert_eq!(touch_hdr.packet_type, PacketType::TouchBatch);
        assert_eq!(touch_hdr.session_id, session_id);
        let decoded_touch = TouchBatchPacket::decode_payload(&plain_touch).unwrap();
        assert_eq!(decoded_touch, touch);

        // Replay exato deve ser bloqueado
        client_udp
            .send_raw_datagram(&raw_touch_datagram, host_udp.local_addr().unwrap())
            .await
            .unwrap();
        assert!(matches!(
            host_udp.recv_packet().await,
            Err(UdpMediaError::ReplayDetected { packet_seq: 7 })
        ));

        // 10. StopSession encerra sessão e limpa active_client
        write_control_frame(
            &mut tls_client,
            &ClientControlMessage::StopSession { shutdown_vm: true },
        )
        .await
        .unwrap();
        let stop_reply: HostControlMessage =
            read_control_frame(&mut tls_client).await.unwrap().unwrap();
        assert!(matches!(
            stop_reply,
            HostControlMessage::Telemetry {
                vm_state: VmRuntimeState::Stopped,
                ..
            }
        ));
        assert!(orchestrator.snapshot().active_client.is_none());
        assert!(matches!(
            events_rx.recv().await,
            Some(ControlEvent::SessionStopped { shutdown_vm: true })
        ));

        drop(tls_client);
        server.shutdown().await;
    }

    #[tokio::test]
    async fn mtls13_trusted_client_certificate_reconnects_without_re_pairing() {
        let orchestrator = Arc::new(LunaHostOrchestrator::default());
        let host_fp = orchestrator.host_cert_fingerprint_sha256().to_string();
        let client_identity = HostIdentity::generate("Android-Client-Key").expect("client cert");
        let challenge = orchestrator.generate_pairing_challenge("127.0.0.1", None);

        let server = spawn_control_server(
            ControlServerConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                media_udp_port: 47998,
                host_name: "LunaMtlsHost".into(),
                installed_packages: vec![],
                require_pairing: true,
            },
            orchestrator.clone(),
            None,
        )
        .await
        .unwrap();

        let addr = server.local_addr();
        let connector =
            TlsConnector::from(build_test_client_config(&host_fp, Some(&client_identity)));

        // Primeira conexão: pareia via PIN e grava fingerprint do certificado do cliente
        {
            let tcp = TcpStream::connect(addr).await.unwrap();
            let mut tls = connector
                .connect(ServerName::try_from("localhost").unwrap(), tcp)
                .await
                .unwrap();
            let hmac = compute_pin_hmac_hex(&challenge.pin_code, b"Pixel 9 Pro");
            write_control_frame(
                &mut tls,
                &ClientControlMessage::PairRequest {
                    device_name: "Pixel 9 Pro".into(),
                    pin_hmac_hex: hmac,
                },
            )
            .await
            .unwrap();
            let resp: HostControlMessage = read_control_frame(&mut tls).await.unwrap().unwrap();
            assert_eq!(
                resp,
                HostControlMessage::PairResponse {
                    accepted: true,
                    reason: None
                }
            );
        }

        // Segunda conexão: mesmo certificado já é confiável (mTLS 1.3), Hello passa direto
        {
            let tcp = TcpStream::connect(addr).await.unwrap();
            let mut tls = connector
                .connect(ServerName::try_from("localhost").unwrap(), tcp)
                .await
                .unwrap();
            write_control_frame(
                &mut tls,
                &ClientControlMessage::Hello {
                    capabilities: ClientCapabilities {
                        device_model: "Pixel 9 Pro".into(),
                        android_sdk_int: 35,
                        viewport_width: 2856,
                        viewport_height: 1280,
                        density_dpi: 480,
                        max_refresh_hz: 120,
                        supported_codecs: vec![VideoCodecId::Hevc],
                        supports_low_latency_mediacodec: true,
                    },
                },
            )
            .await
            .unwrap();
            let resp: HostControlMessage = read_control_frame(&mut tls).await.unwrap().unwrap();
            assert!(matches!(resp, HostControlMessage::HostInfo { .. }));
        }

        assert!(orchestrator.is_device_fingerprint_trusted(&client_identity.fingerprint_sha256));
        server.shutdown().await;
    }
}
