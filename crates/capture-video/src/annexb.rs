//! Utilitários Annex-B (H.264 / HEVC) compartilhados entre os encoders de hardware e o simulador.
//!
//! Fornece inspeção rápida de unidades NAL (detecção de IDR e headers SPS/PPS/VPS)
//! bem como geração de frames Annex-B sinteticamente válidos para testes multiplataforma
//! integrados ao fragmentador MTU-safe `luna_protocol::packetize_video_frame`.

use bytes::{BufMut, Bytes, BytesMut};
use luna_protocol::VideoCodecId;

/// Prefix padrão Annex-B de 4 bytes (`00 00 00 01`).
pub const ANNEX_B_START_CODE_4: [u8; 4] = [0x00, 0x00, 0x00, 0x01];

/// Tipos NAL H.264 (RFC 6184 / ITU-T H.264 Table 7-1).
pub const H264_NAL_NON_IDR: u8 = 1;
pub const H264_NAL_IDR: u8 = 5;
pub const H264_NAL_SPS: u8 = 7;
pub const H264_NAL_PPS: u8 = 8;

/// Tipos NAL HEVC (ITU-T H.265 Table 7-1, extraídos via `(header0 >> 1) & 0x3F`).
pub const HEVC_NAL_TRAIL_R: u8 = 1;
pub const HEVC_NAL_IDR_W_RADL: u8 = 19;
pub const HEVC_NAL_IDR_N_LP: u8 = 20;
pub const HEVC_NAL_CRA_NUT: u8 = 21;
pub const HEVC_NAL_VPS: u8 = 32;
pub const HEVC_NAL_SPS: u8 = 33;
pub const HEVC_NAL_PPS: u8 = 34;

/// Resultado da varredura de um Access Unit Annex-B.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnnexBInspection {
    pub nal_count: usize,
    pub has_idr: bool,
    pub has_codec_config: bool,
}

/// Inspeciona um buffer Annex-B (H.264 ou HEVC) e identifica presença de IDR e SPS/PPS/VPS.
pub fn inspect_annex_b(codec: VideoCodecId, data: &[u8]) -> AnnexBInspection {
    let mut inspection = AnnexBInspection::default();
    let mut i = 0;

    while i + 3 < data.len() {
        let start_len = if data[i] == 0x00 && data[i + 1] == 0x00 {
            if data[i + 2] == 0x01 {
                3
            } else if i + 4 < data.len() && data[i + 2] == 0x00 && data[i + 3] == 0x01 {
                4
            } else {
                0
            }
        } else {
            0
        };

        if start_len == 0 {
            i += 1;
            continue;
        }

        let nal_idx = i + start_len;
        if nal_idx >= data.len() {
            break;
        }

        inspection.nal_count += 1;
        let hdr = data[nal_idx];

        match codec {
            VideoCodecId::H264 => {
                let nal_type = hdr & 0x1F;
                if nal_type == H264_NAL_IDR {
                    inspection.has_idr = true;
                } else if nal_type == H264_NAL_SPS || nal_type == H264_NAL_PPS {
                    inspection.has_codec_config = true;
                }
            }
            VideoCodecId::Hevc => {
                let nal_type = (hdr >> 1) & 0x3F;
                if matches!(
                    nal_type,
                    HEVC_NAL_IDR_W_RADL | HEVC_NAL_IDR_N_LP | HEVC_NAL_CRA_NUT
                ) {
                    inspection.has_idr = true;
                } else if matches!(nal_type, HEVC_NAL_VPS | HEVC_NAL_SPS | HEVC_NAL_PPS) {
                    inspection.has_codec_config = true;
                }
            }
        }

        i = nal_idx + 1;
    }

    inspection
}

/// Anexa bytes de payload RBSP aplicando emulation prevention (`00 00 03`) para evitar
/// falsos start codes Annex-B (`00 00 00`, `00 00 01`, `00 00 02`, `00 00 03`).
fn append_emulation_prevented(dst: &mut BytesMut, src: &[u8]) {
    let mut zeros = 0u8;
    for &b in src {
        if zeros >= 2 && b <= 0x03 {
            dst.put_u8(0x03);
            zeros = 0;
        }
        dst.put_u8(b);
        if b == 0x00 {
            zeros = zeros.saturating_add(1);
        } else {
            zeros = 0;
        }
    }
}

/// Gera cabeçalhos de configuração Annex-B (SPS+PPS em H.264; VPS+SPS+PPS em HEVC).
pub fn build_simulated_codec_config(codec: VideoCodecId, width: u16, height: u16) -> Bytes {
    let mut buf = BytesMut::with_capacity(96);
    let mut dims = [0u8; 4];
    dims[0..2].copy_from_slice(&width.to_be_bytes());
    dims[2..4].copy_from_slice(&height.to_be_bytes());

    match codec {
        VideoCodecId::H264 => {
            // NAL 7 (SPS - High profile marker + dimensões com emulation prevention)
            buf.extend_from_slice(&ANNEX_B_START_CODE_4);
            buf.put_u8(0x67); // nal_ref_idc=3, type=7 (SPS)
            buf.extend_from_slice(&[0x64, 0x00, 0x2A, 0xAC, 0xD9, 0x40]);
            append_emulation_prevented(&mut buf, &dims);

            // NAL 8 (PPS)
            buf.extend_from_slice(&ANNEX_B_START_CODE_4);
            buf.put_u8(0x68); // nal_ref_idc=3, type=8 (PPS)
            buf.extend_from_slice(&[0xEB, 0xE3, 0xCB, 0x22, 0xC0]);
        }
        VideoCodecId::Hevc => {
            // NAL 32 (VPS): (32 << 1) = 0x40, tid = 0x01
            buf.extend_from_slice(&ANNEX_B_START_CODE_4);
            buf.extend_from_slice(&[0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF, 0x01, 0x60]);

            // NAL 33 (SPS): (33 << 1) = 0x42, tid = 0x01
            buf.extend_from_slice(&ANNEX_B_START_CODE_4);
            buf.extend_from_slice(&[0x42, 0x01, 0x01, 0x01, 0x60, 0x00]);
            append_emulation_prevented(&mut buf, &dims);

            // NAL 34 (PPS): (34 << 1) = 0x44, tid = 0x01
            buf.extend_from_slice(&ANNEX_B_START_CODE_4);
            buf.extend_from_slice(&[0x44, 0x01, 0xC1, 0x72, 0xB4, 0x62, 0x40]);
        }
    }
    buf.freeze()
}

/// Constrói um Access Unit IDR completo em Annex-B contendo SPS/PPS (+VPS) seguido da fatia IDR.
///
/// O tamanho escala proporcionalmente ao `bitrate_kbps` (limitado para sempre caber
/// em `packetize_video_frame`, que suporta até 255 fragmentos de ~1157 B).
pub fn build_simulated_idr_frame(
    codec: VideoCodecId,
    width: u16,
    height: u16,
    frame_id: u32,
    bitrate_kbps: u32,
) -> Bytes {
    let config = build_simulated_codec_config(codec, width, height);
    let payload_len = ((bitrate_kbps / 10).clamp(1_600, 12_000)) as usize;
    let mut buf = BytesMut::with_capacity(config.len() + 20 + payload_len);
    buf.extend_from_slice(&config);

    // Fatia IDR Annex-B
    buf.extend_from_slice(&ANNEX_B_START_CODE_4);
    match codec {
        VideoCodecId::H264 => {
            buf.put_u8(0x65); // nal_ref_idc=3, type=5 (IDR)
        }
        VideoCodecId::Hevc => {
            buf.extend_from_slice(&[(HEVC_NAL_IDR_W_RADL << 1), 0x01]);
        }
    }
    append_emulation_prevented(&mut buf, &frame_id.to_be_bytes());
    // Preenchimento livre de start-codes acidentais (0xA5 nunca forma 00 00 01)
    buf.put_bytes(0xA5, payload_len);
    buf.freeze()
}

/// Constrói um Access Unit P-frame (non-IDR) em Annex-B.
pub fn build_simulated_p_frame(codec: VideoCodecId, frame_id: u32, bitrate_kbps: u32) -> Bytes {
    let payload_len = ((bitrate_kbps / 40).clamp(400, 3_200)) as usize;
    let mut buf = BytesMut::with_capacity(20 + payload_len);
    buf.extend_from_slice(&ANNEX_B_START_CODE_4);
    match codec {
        VideoCodecId::H264 => {
            buf.put_u8(0x41); // nal_ref_idc=2, type=1 (Non-IDR P-slice)
        }
        VideoCodecId::Hevc => {
            buf.extend_from_slice(&[(HEVC_NAL_TRAIL_R << 1), 0x01]);
        }
    }
    append_emulation_prevented(&mut buf, &frame_id.to_be_bytes());
    buf.put_bytes(0x5A, payload_len);
    buf.freeze()
}
