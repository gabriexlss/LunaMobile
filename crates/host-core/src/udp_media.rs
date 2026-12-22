//! Canal UDP de tempo real criptografado com `ChaCha20-Poly1305` e anti-replay.
//!
//! Layout do datagrama na rede (máximo estrito `MAX_UDP_PACKET_BYTES = 1200`):
//! `[UdpPacketHeader: 12 B (AAD em claro)][ciphertext: <= 1172 B][Poly1305 tag: 16 B]`
//! Nonce de 12 bytes: `[session_id (24-bit em u32 BE): 4 B][packet_seq (u64 BE): 8 B]`.

use bytes::{Bytes, BytesMut};
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce, Tag};
use luna_protocol::{
    AudioFramePacket, PacketType, ProtocolError, TouchBatchPacket, UdpPacketHeader, VideoFragment,
    AEAD_TAG_BYTES, MAX_UDP_PACKET_BYTES, UDP_HEADER_AAD_BYTES,
};
use rand::rngs::OsRng;
use rand::RngCore;
use socket2::{Domain, Protocol, Socket, Type};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use thiserror::Error;

pub const MAX_SESSION_ID_24BIT: u32 = 0x00FF_FFFF;
pub const AEAD_KEY_BYTES: usize = 32;
pub const AEAD_NONCE_BYTES: usize = 12;
pub const REPLAY_WINDOW_SIZE: u64 = 64;
/// DSCP 46 (Expedited Forwarding) -> TOS `0xB8` para fila Wi-Fi WMM de baixa latência.
pub const UDP_DSCP_EF_TOS: u32 = 0xB8;
pub const UDP_SOCKET_BUFFER_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum UdpMediaError {
    #[error("session_id excede 24 bits ({0:#x} > {MAX_SESSION_ID_24BIT:#x})")]
    InvalidSessionId(u32),
    #[error("datagrama excede MTU seguro ({actual} > {MAX_UDP_PACKET_BYTES})")]
    MtuExceeded { actual: usize },
    #[error("datagrama UDP truncado: {actual} bytes")]
    TruncatedDatagram { actual: usize },
    #[error("session_id divergente: esperado {expected:#x}, recebido {actual:#x}")]
    SessionMismatch { expected: u32, actual: u32 },
    #[error("pacote UDP rejeitado pela janela anti-replay (seq={packet_seq})")]
    ReplayDetected { packet_seq: u64 },
    #[error("falha de autenticação AEAD ChaCha20-Poly1305")]
    AeadAuthFailed,
    #[error("erro de protocolo: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("erro de I/O no socket UDP: {0}")]
    Io(#[from] std::io::Error),
}

/// Gera uma chave simétrica aleatória de 256 bits via CSPRNG do SO.
pub fn generate_session_key() -> [u8; AEAD_KEY_BYTES] {
    let mut key = [0u8; AEAD_KEY_BYTES];
    OsRng.fill_bytes(&mut key);
    key
}

/// Deriva o nonce de 12 bytes a partir de `session_id` (4B BE) e `packet_seq` (8B BE).
pub fn derive_aead_nonce(session_id: u32, packet_seq: u64) -> [u8; AEAD_NONCE_BYTES] {
    let mut nonce = [0u8; AEAD_NONCE_BYTES];
    nonce[..4].copy_from_slice(&(session_id & MAX_SESSION_ID_24BIT).to_be_bytes());
    nonce[4..12].copy_from_slice(&packet_seq.to_be_bytes());
    nonce
}

/// Janela deslizante anti-replay de 64 pacotes (RFC 6479 simplificada).
#[derive(Debug, Clone, Default)]
pub struct ReplayWindow {
    initialized: bool,
    max_seq: u64,
    bitmap: u64,
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apenas consulta se `seq` seria aceito, sem mutar a janela antes da autenticação AEAD.
    pub fn is_acceptable(&self, seq: u64) -> bool {
        if !self.initialized {
            return true;
        }
        if seq > self.max_seq {
            return true;
        }
        let diff = self.max_seq - seq;
        if diff >= REPLAY_WINDOW_SIZE {
            return false;
        }
        (self.bitmap & (1u64 << diff)) == 0
    }

    /// Registra `seq` como visto **após** a validação da tag Poly1305.
    pub fn record(&mut self, seq: u64) {
        if !self.initialized {
            self.initialized = true;
            self.max_seq = seq;
            self.bitmap = 1;
            return;
        }
        if seq > self.max_seq {
            let shift = seq - self.max_seq;
            if shift >= REPLAY_WINDOW_SIZE {
                self.bitmap = 1;
            } else {
                self.bitmap = (self.bitmap << shift) | 1;
            }
            self.max_seq = seq;
        } else {
            let diff = self.max_seq - seq;
            if diff < REPLAY_WINDOW_SIZE {
                self.bitmap |= 1u64 << diff;
            }
        }
    }

    /// Testa e registra em uma única chamada (para pacotes já autenticados e testes).
    pub fn check_and_record(&mut self, seq: u64) -> bool {
        if !self.is_acceptable(seq) {
            return false;
        }
        self.record(seq);
        true
    }
}

/// Cifrador/decifrador `ChaCha20-Poly1305` vinculado a um `session_id` de 24 bits.
pub struct UdpCipher {
    session_id: u32,
    cipher: ChaCha20Poly1305,
}

impl UdpCipher {
    pub fn new(session_id: u32, key: [u8; AEAD_KEY_BYTES]) -> Result<Self, UdpMediaError> {
        if session_id > MAX_SESSION_ID_24BIT {
            return Err(UdpMediaError::InvalidSessionId(session_id));
        }
        Ok(Self {
            session_id,
            cipher: ChaCha20Poly1305::new((&key).into()),
        })
    }

    pub fn session_id(&self) -> u32 {
        self.session_id
    }

    /// Cifra `plaintext` autenticando o `UdpPacketHeader` (12 bytes) como AAD em claro.
    pub fn seal(
        &self,
        packet_type: PacketType,
        packet_seq: u64,
        plaintext: &[u8],
    ) -> Result<Bytes, UdpMediaError> {
        let total = UDP_HEADER_AAD_BYTES + plaintext.len() + AEAD_TAG_BYTES;
        if total > MAX_UDP_PACKET_BYTES {
            return Err(UdpMediaError::MtuExceeded { actual: total });
        }

        let mut buf = BytesMut::with_capacity(total);
        let header = UdpPacketHeader {
            packet_type,
            session_id: self.session_id,
            packet_seq,
        };
        header.encode(&mut buf);
        buf.extend_from_slice(plaintext);

        let nonce = derive_aead_nonce(self.session_id, packet_seq);
        let (aad, payload) = buf.split_at_mut(UDP_HEADER_AAD_BYTES);
        let tag = self
            .cipher
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), aad, payload)
            .map_err(|_| UdpMediaError::AeadAuthFailed)?;
        buf.extend_from_slice(tag.as_slice());

        Ok(buf.freeze())
    }

    /// Verifica MTU, AAD, `session_id`, anti-replay e tag Poly1305, retornando `(header, plaintext)`.
    ///
    /// A janela anti-replay só é atualizada **depois** da autenticação AEAD bem-sucedida,
    /// impedindo que pacotes forjados com `packet_seq` alto avancem a janela.
    pub fn open(
        &self,
        datagram: &[u8],
        replay: &mut ReplayWindow,
    ) -> Result<(UdpPacketHeader, Bytes), UdpMediaError> {
        if datagram.len() > MAX_UDP_PACKET_BYTES {
            return Err(UdpMediaError::MtuExceeded {
                actual: datagram.len(),
            });
        }
        if datagram.len() < UDP_HEADER_AAD_BYTES + AEAD_TAG_BYTES {
            return Err(UdpMediaError::TruncatedDatagram {
                actual: datagram.len(),
            });
        }

        let aad = &datagram[..UDP_HEADER_AAD_BYTES];
        let mut header_slice = aad;
        let header = UdpPacketHeader::decode(&mut header_slice)?;
        if header.session_id != self.session_id {
            return Err(UdpMediaError::SessionMismatch {
                expected: self.session_id,
                actual: header.session_id,
            });
        }
        if !replay.is_acceptable(header.packet_seq) {
            return Err(UdpMediaError::ReplayDetected {
                packet_seq: header.packet_seq,
            });
        }

        let ct_and_tag = &datagram[UDP_HEADER_AAD_BYTES..];
        let ct_len = ct_and_tag.len() - AEAD_TAG_BYTES;
        let mut plaintext = ct_and_tag[..ct_len].to_vec();
        let tag = Tag::from_slice(&ct_and_tag[ct_len..]);
        let nonce = derive_aead_nonce(self.session_id, header.packet_seq);

        self.cipher
            .decrypt_in_place_detached(Nonce::from_slice(&nonce), aad, &mut plaintext, tag)
            .map_err(|_| UdpMediaError::AeadAuthFailed)?;

        replay.record(header.packet_seq);
        Ok((header, Bytes::from(plaintext)))
    }
}

/// Configura socket UDP via `socket2` com buffers amplos e `TOS / DSCP = 0xB8` (EF).
pub fn configure_low_latency_udp_socket(
    bind_addr: SocketAddr,
) -> Result<std::net::UdpSocket, UdpMediaError> {
    let domain = if bind_addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;

    if let Err(err) = socket.set_recv_buffer_size(UDP_SOCKET_BUFFER_BYTES) {
        tracing::debug!(?err, "não foi possível ampliar SO_RCVBUF para 4 MiB");
    }
    if let Err(err) = socket.set_send_buffer_size(UDP_SOCKET_BUFFER_BYTES) {
        tracing::debug!(?err, "não foi possível ampliar SO_SNDBUF para 4 MiB");
    }
    if bind_addr.is_ipv4() {
        if let Err(err) = socket.set_tos(UDP_DSCP_EF_TOS) {
            tracing::debug!(?err, "não foi possível aplicar DSCP EF (TOS 0xB8)");
        }
    }

    socket.set_nonblocking(true)?;
    socket.bind(&bind_addr.into())?;
    Ok(socket.into())
}

/// Socket UDP assíncrono Tokio protegido por `ChaCha20-Poly1305` e `ReplayWindow`.
pub struct EncryptedUdpMediaSocket {
    socket: tokio::net::UdpSocket,
    cipher: UdpCipher,
    replay: Mutex<ReplayWindow>,
    next_tx_seq: AtomicU64,
}

impl EncryptedUdpMediaSocket {
    pub fn bind(
        bind_addr: SocketAddr,
        session_id: u32,
        key: [u8; AEAD_KEY_BYTES],
    ) -> Result<Self, UdpMediaError> {
        let std_socket = configure_low_latency_udp_socket(bind_addr)?;
        let socket = tokio::net::UdpSocket::from_std(std_socket)?;
        let cipher = UdpCipher::new(session_id, key)?;
        Ok(Self {
            socket,
            cipher,
            replay: Mutex::new(ReplayWindow::new()),
            next_tx_seq: AtomicU64::new(0),
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, UdpMediaError> {
        Ok(self.socket.local_addr()?)
    }

    pub fn session_id(&self) -> u32 {
        self.cipher.session_id()
    }

    /// Cifra e envia um payload genérico retornando o `packet_seq` utilizado.
    pub async fn send_packet(
        &self,
        packet_type: PacketType,
        plaintext: &[u8],
        dst: SocketAddr,
    ) -> Result<u64, UdpMediaError> {
        let seq = self.next_tx_seq.fetch_add(1, Ordering::Relaxed);
        let wire = self.cipher.seal(packet_type, seq, plaintext)?;
        self.socket.send_to(&wire, dst).await?;
        Ok(seq)
    }

    /// Cifra e envia um datagrama já selado (útil em testes de replay).
    pub async fn send_raw_datagram(
        &self,
        raw: &[u8],
        dst: SocketAddr,
    ) -> Result<(), UdpMediaError> {
        self.socket.send_to(raw, dst).await?;
        Ok(())
    }

    /// Permite selar manualmente um datagrama com a chave e `packet_seq` da sessão.
    pub fn seal_packet(
        &self,
        packet_type: PacketType,
        packet_seq: u64,
        plaintext: &[u8],
    ) -> Result<Bytes, UdpMediaError> {
        self.cipher.seal(packet_type, packet_seq, plaintext)
    }

    /// Envia todos os fragmentos de vídeo garantindo `<= 1200 B` por datagrama.
    pub async fn send_video_fragments(
        &self,
        fragments: &[VideoFragment],
        dst: SocketAddr,
    ) -> Result<usize, UdpMediaError> {
        let mut payload_buf = BytesMut::with_capacity(MAX_UDP_PACKET_BYTES);
        for frag in fragments {
            payload_buf.clear();
            frag.encode_payload(&mut payload_buf)?;
            self.send_packet(PacketType::VideoFrag, &payload_buf, dst)
                .await?;
        }
        Ok(fragments.len())
    }

    pub async fn send_audio_frame(
        &self,
        audio: &AudioFramePacket,
        dst: SocketAddr,
    ) -> Result<u64, UdpMediaError> {
        let mut payload_buf = BytesMut::with_capacity(MAX_UDP_PACKET_BYTES);
        audio.encode_payload(&mut payload_buf)?;
        self.send_packet(PacketType::AudioFrame, &payload_buf, dst)
            .await
    }

    pub async fn send_touch_batch(
        &self,
        touch: &TouchBatchPacket,
        dst: SocketAddr,
    ) -> Result<u64, UdpMediaError> {
        let mut payload_buf = BytesMut::with_capacity(128);
        touch.encode_payload(&mut payload_buf)?;
        self.send_packet(PacketType::TouchBatch, &payload_buf, dst)
            .await
    }

    /// Recebe, autentica e verifica anti-replay do próximo datagrama UDP.
    pub async fn recv_packet(&self) -> Result<(SocketAddr, UdpPacketHeader, Bytes), UdpMediaError> {
        let mut recv_buf = [0u8; MAX_UDP_PACKET_BYTES + 64];
        let (len, src) = self.socket.recv_from(&mut recv_buf).await?;
        let mut replay = self.replay.lock().expect("replay window mutex poisoned");
        let (header, plaintext) = self.cipher.open(&recv_buf[..len], &mut replay)?;
        Ok((src, header, plaintext))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luna_protocol::{packetize_video_frame, MAX_CIPHERTEXT_PAYLOAD_BYTES};

    #[test]
    fn nonce_derivation_uses_big_endian_session_and_seq() {
        let nonce = derive_aead_nonce(0x00AB_CDEF, 0x0102_0304_0506_0708);
        assert_eq!(
            nonce,
            [0x00, 0xAB, 0xCD, 0xEF, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]
        );
    }

    #[test]
    fn replay_window_handles_seq_zero_reorder_duplicates_and_jumps() {
        let mut win = ReplayWindow::new();
        assert!(win.check_and_record(0));
        assert!(!win.check_and_record(0)); // duplicado

        assert!(win.check_and_record(5));
        assert!(win.check_and_record(3)); // fora de ordem dentro da janela
        assert!(!win.check_and_record(3)); // duplicado antigo
        assert!(win.check_and_record(63));
        assert!(win.check_and_record(1)); // diff = 62 -> ainda dentro da janela
        assert!(win.check_and_record(64));
        assert!(!win.check_and_record(0)); // diff = 64 -> expirado

        // Salto grande limpa a janela corretamente
        assert!(win.check_and_record(500));
        assert!(!win.check_and_record(436)); // diff = 64
        assert!(win.check_and_record(437)); // diff = 63
        assert!(!win.check_and_record(437));
    }

    #[test]
    fn cipher_authenticates_aad_enforces_mtu_and_protects_replay_window() {
        let key = generate_session_key();
        let cipher = UdpCipher::new(0x0012_3456, key).expect("cipher");
        let mut replay = ReplayWindow::new();

        let datagram = cipher
            .seal(PacketType::TouchBatch, 10, b"hello-luna")
            .expect("seal");
        assert!(datagram.len() <= MAX_UDP_PACKET_BYTES);
        assert_eq!(
            datagram.len(),
            UDP_HEADER_AAD_BYTES + b"hello-luna".len() + AEAD_TAG_BYTES
        );

        // Adultera 1 byte do AAD (packet_seq muito alto!)
        let mut tampered_aad = datagram.to_vec();
        tampered_aad[4] ^= 0xFF;
        assert!(matches!(
            cipher.open(&tampered_aad, &mut replay),
            Err(UdpMediaError::AeadAuthFailed)
        ));
        // A janela anti-replay NÃO pode ter avançado após falha AEAD!
        assert!(replay.is_acceptable(10));

        // Adultera tag Poly1305
        let mut tampered_tag = datagram.to_vec();
        let last = tampered_tag.len() - 1;
        tampered_tag[last] ^= 0x01;
        assert!(matches!(
            cipher.open(&tampered_tag, &mut replay),
            Err(UdpMediaError::AeadAuthFailed)
        ));

        // Pacote válido passa uma vez e é bloqueado no replay
        let (hdr, pt) = cipher.open(&datagram, &mut replay).expect("open valid");
        assert_eq!(hdr.packet_type, PacketType::TouchBatch);
        assert_eq!(hdr.session_id, 0x0012_3456);
        assert_eq!(hdr.packet_seq, 10);
        assert_eq!(&pt[..], b"hello-luna");

        assert!(matches!(
            cipher.open(&datagram, &mut replay),
            Err(UdpMediaError::ReplayDetected { packet_seq: 10 })
        ));

        // MTU máximo exato passa; +1 byte falha
        let exact_max = vec![0xAA; MAX_CIPHERTEXT_PAYLOAD_BYTES];
        assert_eq!(
            cipher
                .seal(PacketType::VideoFrag, 11, &exact_max)
                .expect("exact max mtu")
                .len(),
            MAX_UDP_PACKET_BYTES
        );
        let too_big = vec![0xAA; MAX_CIPHERTEXT_PAYLOAD_BYTES + 1];
        assert!(matches!(
            cipher.seal(PacketType::VideoFrag, 12, &too_big),
            Err(UdpMediaError::MtuExceeded { .. })
        ));

        // session_id > 24 bits rejeitado
        assert!(matches!(
            UdpCipher::new(0x0100_0000, key),
            Err(UdpMediaError::InvalidSessionId(0x0100_0000))
        ));
    }

    #[tokio::test]
    async fn encrypted_udp_socket_transfers_fragmented_video_and_blocks_replay() {
        let key = generate_session_key();
        let sid = 0x0044_5566;
        let host = EncryptedUdpMediaSocket::bind("127.0.0.1:0".parse().unwrap(), sid, key)
            .expect("host socket");
        let client = EncryptedUdpMediaSocket::bind("127.0.0.1:0".parse().unwrap(), sid, key)
            .expect("client socket");

        let client_addr = client.local_addr().unwrap();
        let nal = Bytes::from(vec![0x77u8; 3200]);
        let frags = packetize_video_frame(9, 33_333, true, false, nal.clone()).unwrap();
        assert_eq!(frags.len(), 3);

        let sent = host
            .send_video_fragments(&frags, client_addr)
            .await
            .expect("send frags");
        assert_eq!(sent, 3);

        let mut reassembled = Vec::new();
        for _ in 0..sent {
            let (_src, hdr, plain) = client.recv_packet().await.expect("recv frag");
            assert_eq!(hdr.packet_type, PacketType::VideoFrag);
            let frag = VideoFragment::decode_payload(plain).unwrap();
            reassembled.extend_from_slice(&frag.payload);
        }
        assert_eq!(reassembled, &nal[..]);

        let raw_replay = host.seal_packet(PacketType::FastFeedback, 1, b"x").unwrap();
        host.send_raw_datagram(&raw_replay, client_addr)
            .await
            .unwrap();
        assert!(matches!(
            client.recv_packet().await,
            Err(UdpMediaError::ReplayDetected { packet_seq: 1 })
        ));
    }
}
