//! Contrato de protocolo binário e controle do LunaMobile (`crates/protocol`).
//!
//! Projetado para zero-allocation nos hot-paths (vídeo, áudio e multi-touch) e
//! compatibilidade estrita com o MTU de 1280 bytes do WireGuard/Tailscale
//! (`MAX_UDP_PACKET_BYTES = 1200`).

use bytes::{Buf, BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PROTOCOL_VERSION: u8 = 1;
pub const MAX_UDP_PACKET_BYTES: usize = 1200;
pub const UDP_HEADER_AAD_BYTES: usize = 12;
pub const AEAD_TAG_BYTES: usize = 16;
pub const MAX_CIPHERTEXT_PAYLOAD_BYTES: usize =
    MAX_UDP_PACKET_BYTES - UDP_HEADER_AAD_BYTES - AEAD_TAG_BYTES;
pub const VIDEO_FRAG_HEADER_BYTES: usize = 15;
pub const MAX_VIDEO_NAL_CHUNK_BYTES: usize = MAX_CIPHERTEXT_PAYLOAD_BYTES - VIDEO_FRAG_HEADER_BYTES;
pub const AUDIO_FRAME_HEADER_BYTES: usize = 10;
pub const TOUCH_BATCH_HEADER_BYTES: usize = 8;
pub const TOUCH_POINTER_BYTES: usize = 8;
pub const MAX_TOUCH_POINTERS: usize = 10;

pub const VIDEO_FLAG_KEYFRAME: u8 = 0x01;
pub const VIDEO_FLAG_CODEC_CONFIG: u8 = 0x02;
pub const VIDEO_FLAG_END_OF_FRAME: u8 = 0x04;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("versão de protocolo inválida: esperada {PROTOCOL_VERSION}, recebida {0}")]
    UnsupportedVersion(u8),
    #[error("tipo de pacote desconhecido: {0}")]
    UnknownPacketType(u8),
    #[error("pacote truncado: esperados ao menos {expected} bytes, recebidos {actual}")]
    TruncatedPacket { expected: usize, actual: usize },
    #[error("pacote excede o MTU seguro ({actual} > {MAX_UDP_PACKET_BYTES})")]
    MtuExceeded { actual: usize },
    #[error("quantidade inválida de ponteiros touch: {0}")]
    InvalidPointerCount(u8),
    #[error("ação de touch inválida: {0}")]
    InvalidTouchAction(u8),
    #[error("frame de vídeo grande demais para fragmentar ({0} fragmentos > 255)")]
    TooManyFragments(usize),
    #[error("erro de serialização JSON no plano de controle: {0}")]
    ControlJson(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum PacketType {
    VideoFrag = 1,
    AudioFrame = 2,
    TouchBatch = 3,
    FastFeedback = 4,
}

impl PacketType {
    pub fn from_u8(val: u8) -> Result<Self, ProtocolError> {
        match val {
            1 => Ok(Self::VideoFrag),
            2 => Ok(Self::AudioFrame),
            3 => Ok(Self::TouchBatch),
            4 => Ok(Self::FastFeedback),
            other => Err(ProtocolError::UnknownPacketType(other)),
        }
    }
}

/// Cabeçalho AAD (12 bytes em claro) de todo datagrama UDP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpPacketHeader {
    pub packet_type: PacketType,
    pub session_id: u32, // 24 bits inferiores utilizados
    pub packet_seq: u64,
}

impl UdpPacketHeader {
    pub fn encode(&self, dst: &mut BytesMut) {
        let ver_type = (PROTOCOL_VERSION << 4) | (self.packet_type as u8 & 0x0F);
        dst.put_u8(ver_type);
        dst.put_u8(((self.session_id >> 16) & 0xFF) as u8);
        dst.put_u8(((self.session_id >> 8) & 0xFF) as u8);
        dst.put_u8((self.session_id & 0xFF) as u8);
        dst.put_u64(self.packet_seq);
    }

    pub fn decode(src: &mut &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < UDP_HEADER_AAD_BYTES {
            return Err(ProtocolError::TruncatedPacket {
                expected: UDP_HEADER_AAD_BYTES,
                actual: src.len(),
            });
        }
        let ver_type = src.get_u8();
        let version = ver_type >> 4;
        if version != PROTOCOL_VERSION {
            return Err(ProtocolError::UnsupportedVersion(version));
        }
        let packet_type = PacketType::from_u8(ver_type & 0x0F)?;
        let b2 = src.get_u8() as u32;
        let b1 = src.get_u8() as u32;
        let b0 = src.get_u8() as u32;
        let session_id = (b2 << 16) | (b1 << 8) | b0;
        let packet_seq = src.get_u64();
        Ok(Self {
            packet_type,
            session_id,
            packet_seq,
        })
    }
}

/// Fatia de um quadro de vídeo H.264 ou HEVC dimensionada para MTU <= 1200 B.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFragment {
    pub frame_id: u32,
    pub pts_us: u64,
    pub flags: u8,
    pub frag_index: u8,
    pub frag_count: u8,
    pub payload: Bytes,
}

impl VideoFragment {
    pub fn encode_payload(&self, dst: &mut BytesMut) -> Result<(), ProtocolError> {
        let total = VIDEO_FRAG_HEADER_BYTES + self.payload.len();
        if total > MAX_CIPHERTEXT_PAYLOAD_BYTES {
            return Err(ProtocolError::MtuExceeded {
                actual: UDP_HEADER_AAD_BYTES + total + AEAD_TAG_BYTES,
            });
        }
        dst.put_u32(self.frame_id);
        dst.put_u64(self.pts_us);
        dst.put_u8(self.flags);
        dst.put_u8(self.frag_index);
        dst.put_u8(self.frag_count);
        dst.extend_from_slice(&self.payload);
        Ok(())
    }

    pub fn decode_payload(mut src: Bytes) -> Result<Self, ProtocolError> {
        if src.len() < VIDEO_FRAG_HEADER_BYTES {
            return Err(ProtocolError::TruncatedPacket {
                expected: VIDEO_FRAG_HEADER_BYTES,
                actual: src.len(),
            });
        }
        let frame_id = src.get_u32();
        let pts_us = src.get_u64();
        let flags = src.get_u8();
        let frag_index = src.get_u8();
        let frag_count = src.get_u8();
        Ok(Self {
            frame_id,
            pts_us,
            flags,
            frag_index,
            frag_count,
            payload: src,
        })
    }
}

/// Fragmenta um Access Unit / NAL completo em pacotes `VideoFragment` MTU-safe.
pub fn packetize_video_frame(
    frame_id: u32,
    pts_us: u64,
    is_keyframe: bool,
    is_codec_config: bool,
    nal_data: Bytes,
) -> Result<Vec<VideoFragment>, ProtocolError> {
    let base_flags = (if is_keyframe { VIDEO_FLAG_KEYFRAME } else { 0 })
        | (if is_codec_config {
            VIDEO_FLAG_CODEC_CONFIG
        } else {
            0
        });

    if nal_data.is_empty() {
        return Ok(vec![VideoFragment {
            frame_id,
            pts_us,
            flags: base_flags | VIDEO_FLAG_END_OF_FRAME,
            frag_index: 0,
            frag_count: 1,
            payload: Bytes::new(),
        }]);
    }

    let total_frags = nal_data.len().div_ceil(MAX_VIDEO_NAL_CHUNK_BYTES);
    if total_frags > u8::MAX as usize {
        return Err(ProtocolError::TooManyFragments(total_frags));
    }

    let mut out = Vec::with_capacity(total_frags);
    for idx in 0..total_frags {
        let start = idx * MAX_VIDEO_NAL_CHUNK_BYTES;
        let end = ((idx + 1) * MAX_VIDEO_NAL_CHUNK_BYTES).min(nal_data.len());
        let is_last = idx + 1 == total_frags;
        let flags = if is_last {
            base_flags | VIDEO_FLAG_END_OF_FRAME
        } else {
            base_flags
        };
        out.push(VideoFragment {
            frame_id,
            pts_us,
            flags,
            frag_index: idx as u8,
            frag_count: total_frags as u8,
            payload: nal_data.slice(start..end),
        });
    }
    Ok(out)
}

/// Quadro atômico de áudio Opus (tipicamente 10 ms ou 20 ms @ 48 kHz estéreo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFramePacket {
    pub audio_seq: u16,
    pub pts_us: u64,
    pub opus_data: Bytes,
}

impl AudioFramePacket {
    pub fn encode_payload(&self, dst: &mut BytesMut) -> Result<(), ProtocolError> {
        let total = AUDIO_FRAME_HEADER_BYTES + self.opus_data.len();
        if total > MAX_CIPHERTEXT_PAYLOAD_BYTES {
            return Err(ProtocolError::MtuExceeded {
                actual: UDP_HEADER_AAD_BYTES + total + AEAD_TAG_BYTES,
            });
        }
        dst.put_u16(self.audio_seq);
        dst.put_u64(self.pts_us);
        dst.extend_from_slice(&self.opus_data);
        Ok(())
    }

    pub fn decode_payload(mut src: Bytes) -> Result<Self, ProtocolError> {
        if src.len() < AUDIO_FRAME_HEADER_BYTES {
            return Err(ProtocolError::TruncatedPacket {
                expected: AUDIO_FRAME_HEADER_BYTES,
                actual: src.len(),
            });
        }
        let audio_seq = src.get_u16();
        let pts_us = src.get_u64();
        Ok(Self {
            audio_seq,
            pts_us,
            opus_data: src,
        })
    }
}

/// Ações de toque espelhando `android.view.MotionEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum TouchAction {
    Down = 0,
    Up = 1,
    Move = 2,
    Cancel = 3,
    PointerDown = 5,
    PointerUp = 6,
}

impl TouchAction {
    pub fn from_u8(val: u8) -> Result<Self, ProtocolError> {
        match val {
            0 => Ok(Self::Down),
            1 => Ok(Self::Up),
            2 => Ok(Self::Move),
            3 => Ok(Self::Cancel),
            5 => Ok(Self::PointerDown),
            6 => Ok(Self::PointerUp),
            other => Err(ProtocolError::InvalidTouchAction(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TouchPointer {
    pub pointer_id: u8,
    pub tool_type: u8,
    pub x: u16,
    pub y: u16,
    pub pressure_u16: u16,
}

/// Lote compacto de multi-touch (24 a 88 bytes) com bitmask anti-dedo-preso.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TouchBatchPacket {
    pub batch_seq: u16,
    pub action: TouchAction,
    pub action_pointer_id: u8,
    pub active_pointers_bitmask: u16,
    pub pointers: Vec<TouchPointer>,
}

impl TouchBatchPacket {
    pub fn encode_payload(&self, dst: &mut BytesMut) -> Result<(), ProtocolError> {
        if self.pointers.is_empty() || self.pointers.len() > MAX_TOUCH_POINTERS {
            return Err(ProtocolError::InvalidPointerCount(self.pointers.len() as u8));
        }
        dst.put_u16(self.batch_seq);
        dst.put_u8(self.action as u8);
        dst.put_u8(self.action_pointer_id);
        dst.put_u8(self.pointers.len() as u8);
        dst.put_u8(0); // reservado
        dst.put_u16(self.active_pointers_bitmask);
        for p in &self.pointers {
            dst.put_u8(p.pointer_id);
            dst.put_u8(p.tool_type);
            dst.put_u16(p.x);
            dst.put_u16(p.y);
            dst.put_u16(p.pressure_u16);
        }
        Ok(())
    }

    pub fn decode_payload(mut src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < TOUCH_BATCH_HEADER_BYTES {
            return Err(ProtocolError::TruncatedPacket {
                expected: TOUCH_BATCH_HEADER_BYTES,
                actual: src.len(),
            });
        }
        let batch_seq = src.get_u16();
        let action = TouchAction::from_u8(src.get_u8())?;
        let action_pointer_id = src.get_u8();
        let pointer_count = src.get_u8();
        let _reserved = src.get_u8();
        let active_pointers_bitmask = src.get_u16();

        if pointer_count == 0 || pointer_count as usize > MAX_TOUCH_POINTERS {
            return Err(ProtocolError::InvalidPointerCount(pointer_count));
        }
        let needed = pointer_count as usize * TOUCH_POINTER_BYTES;
        if src.len() < needed {
            return Err(ProtocolError::TruncatedPacket {
                expected: TOUCH_BATCH_HEADER_BYTES + needed,
                actual: TOUCH_BATCH_HEADER_BYTES + src.len(),
            });
        }

        let mut pointers = Vec::with_capacity(pointer_count as usize);
        for _ in 0..pointer_count {
            pointers.push(TouchPointer {
                pointer_id: src.get_u8(),
                tool_type: src.get_u8(),
                x: src.get_u16(),
                y: src.get_u16(),
                pressure_u16: src.get_u16(),
            });
        }

        Ok(Self {
            batch_seq,
            action,
            action_pointer_id,
            active_pointers_bitmask,
            pointers,
        })
    }

    /// Detecta ponteiros que ficaram "presos" no host por perda de pacote `Up`/`PointerUp` no UDP.
    pub fn find_orphaned_pointers(host_active_mask: u16, packet_active_mask: u16) -> Vec<u8> {
        let orphaned_bits = host_active_mask & !packet_active_mask;
        let mut released = Vec::new();
        for id in 0..(MAX_TOUCH_POINTERS as u8) {
            if (orphaned_bits & (1u16 << id)) != 0 {
                released.push(id);
            }
        }
        released
    }
}

// ============================================================================
// Plano de Controle (TCP + mTLS 1.3) — Compatibilidade Universal Android
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodecId {
    H264,
    Hevc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientCapabilities {
    pub device_model: String,
    pub android_sdk_int: u32,
    pub viewport_width: u16,
    pub viewport_height: u16,
    pub density_dpi: u16,
    pub max_refresh_hz: u16,
    pub supported_codecs: Vec<VideoCodecId>,
    pub supports_low_latency_mediacodec: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamRequestConfig {
    pub target_width: u16,
    pub target_height: u16,
    pub target_dpi: u16,
    pub target_fps: u8,
    pub codec: VideoCodecId,
    pub bitrate_kbps: u32,
    pub mute_host_speakers: bool,
    pub launch_package: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmRuntimeState {
    Stopped,
    Starting,
    RunningVirtualDisplay,
    Streaming,
    GraceHold,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientControlMessage {
    PairRequest {
        device_name: String,
        pin_hmac_hex: String,
    },
    Hello {
        capabilities: ClientCapabilities,
    },
    StartSession {
        config: StreamRequestConfig,
    },
    ReconfigureStream {
        bitrate_kbps: u32,
        target_fps: u8,
    },
    RequestKeyframe,
    AndroidNavKey {
        keycode: u16,
    },
    StopSession {
        shutdown_vm: bool,
    },
    Ping {
        client_ts_us: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostControlMessage {
    PairResponse {
        accepted: bool,
        reason: Option<String>,
    },
    HostInfo {
        host_name: String,
        gpu_name: String,
        encoder_backend: String,
        vm_state: VmRuntimeState,
        installed_packages: Vec<String>,
    },
    SessionReady {
        session_id: u32,
        udp_port: u16,
        actual_width: u16,
        actual_height: u16,
        codec: VideoCodecId,
        #[serde(default)]
        udp_key_hex: String,
    },
    ViewportChanged {
        width: u16,
        height: u16,
        rotation_degrees: u16,
    },
    Telemetry {
        vm_state: VmRuntimeState,
        host_ram_pct: u8,
        encode_fps: u8,
        is_tailscale_direct: Option<bool>,
    },
    Pong {
        client_ts_us: u64,
        host_ts_us: u64,
    },
    Error {
        message: String,
    },
}

/// Serializa mensagem de controle com prefixo `u32` Big-Endian.
pub fn encode_control_frame<T: Serialize>(msg: &T) -> Result<Bytes, ProtocolError> {
    let json = serde_json::to_vec(msg).map_err(|e| ProtocolError::ControlJson(e.to_string()))?;
    let mut buf = BytesMut::with_capacity(4 + json.len());
    buf.put_u32(json.len() as u32);
    buf.extend_from_slice(&json);
    Ok(buf.freeze())
}

pub fn decode_control_frame<T: for<'de> Deserialize<'de>>(
    mut frame_with_len: &[u8],
) -> Result<T, ProtocolError> {
    if frame_with_len.len() < 4 {
        return Err(ProtocolError::TruncatedPacket {
            expected: 4,
            actual: frame_with_len.len(),
        });
    }
    let len = frame_with_len.get_u32() as usize;
    if frame_with_len.len() < len {
        return Err(ProtocolError::TruncatedPacket {
            expected: 4 + len,
            actual: 4 + frame_with_len.len(),
        });
    }
    serde_json::from_slice(&frame_with_len[..len])
        .map_err(|e| ProtocolError::ControlJson(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn udp_header_roundtrip_and_golden_bytes() {
        let hdr = UdpPacketHeader {
            packet_type: PacketType::TouchBatch,
            session_id: 0x00AB_CDEF,
            packet_seq: 0x0102_0304_0506_0708,
        };
        let mut buf = BytesMut::new();
        hdr.encode(&mut buf);
        assert_eq!(
            &buf[..],
            &[
                0x13, // v1 (0x10) | TouchBatch (0x03)
                0xAB, 0xCD, 0xEF, // 24-bit session_id
                0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08 // seq
            ]
        );
        let mut slice = &buf[..];
        let decoded = UdpPacketHeader::decode(&mut slice).unwrap();
        assert_eq!(decoded, hdr);
    }

    #[test]
    fn video_packetizer_respects_tailscale_mtu_1200() {
        let fake_idr = Bytes::from(vec![0x42; 3500]);
        let frags = packetize_video_frame(7, 16_666, true, false, fake_idr).unwrap();
        assert_eq!(frags.len(), 4);
        for (i, frag) in frags.iter().enumerate() {
            let mut payload_buf = BytesMut::new();
            frag.encode_payload(&mut payload_buf).unwrap();
            let total_wire = UDP_HEADER_AAD_BYTES + payload_buf.len() + AEAD_TAG_BYTES;
            assert!(
                total_wire <= MAX_UDP_PACKET_BYTES,
                "fragment {i} exceeded 1200B MTU: {total_wire}"
            );
            let parsed = VideoFragment::decode_payload(payload_buf.freeze()).unwrap();
            assert_eq!(&parsed, frag);
        }
        assert_ne!(frags[3].flags & VIDEO_FLAG_END_OF_FRAME, 0);
        assert_eq!(frags[0].flags & VIDEO_FLAG_END_OF_FRAME, 0);
    }

    #[test]
    fn multi_touch_three_fingers_and_orphan_recovery() {
        let pkt = TouchBatchPacket {
            batch_seq: 512,
            action: TouchAction::Move,
            action_pointer_id: 0,
            active_pointers_bitmask: 0b0000_0101, // dedos 0 e 2 ativos; dedo 1 soltou!
            pointers: vec![
                TouchPointer {
                    pointer_id: 0,
                    tool_type: 1,
                    x: 340,
                    y: 820,
                    pressure_u16: 65535,
                },
                TouchPointer {
                    pointer_id: 2,
                    tool_type: 1,
                    x: 1980,
                    y: 740,
                    pressure_u16: 48000,
                },
            ],
        };

        let mut buf = BytesMut::new();
        pkt.encode_payload(&mut buf).unwrap();
        assert_eq!(buf.len(), 8 + 2 * 8); // apenas 24 bytes!

        let decoded = TouchBatchPacket::decode_payload(&buf).unwrap();
        assert_eq!(decoded, pkt);

        // Simula perda de pacote ACTION_POINTER_UP do dedo 1 quando host achava que 0, 1 e 2 estavam ativos:
        let orphaned =
            TouchBatchPacket::find_orphaned_pointers(0b0000_0111, decoded.active_pointers_bitmask);
        assert_eq!(orphaned, vec![1]);
    }

    #[test]
    fn session_ready_udp_key_hex_roundtrip_and_default_compat() {
        let key_hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let msg = HostControlMessage::SessionReady {
            session_id: 42,
            udp_port: 47998,
            actual_width: 2340,
            actual_height: 1080,
            codec: VideoCodecId::Hevc,
            udp_key_hex: key_hex.to_string(),
        };
        let frame = encode_control_frame(&msg).expect("encode SessionReady");
        let decoded: HostControlMessage =
            decode_control_frame(&frame).expect("decode SessionReady");
        assert_eq!(decoded, msg);

        // Compatibilidade retroativa: JSON sem `udp_key_hex` deve desserializar como "".
        let legacy_json = r#"{"type":"session_ready","session_id":7,"udp_port":47998,"actual_width":1920,"actual_height":1080,"codec":"h264"}"#;
        let legacy: HostControlMessage =
            serde_json::from_str(legacy_json).expect("decode legacy SessionReady");
        assert!(matches!(
            legacy,
            HostControlMessage::SessionReady {
                session_id: 7,
                udp_key_hex,
                ..
            } if udp_key_hex.is_empty()
        ));
    }
}
