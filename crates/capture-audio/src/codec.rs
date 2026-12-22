//! Pure-Rust low-latency audio encoding (`AudioCodecEncoder`) and PCM frame chunking.
//!
//! Avoids heavyweight C/CMake `libopus` builds on Windows CI while guaranteeing every packet
//! fits comfortably inside the 1200-byte Tailscale/WireGuard UDP MTU
//! (`MAX_AUDIO_PAYLOAD_BYTES = 1162`, matching `luna-protocol`'s `AudioFramePacket` budget).

use bytes::{BufMut, Bytes, BytesMut};

use crate::AudioCaptureError;

/// Maximum encoded audio payload allowed inside a single `luna_protocol::AudioFramePacket`
/// (`MAX_UDP_PACKET_BYTES 1200 - UDP_HEADER_AAD_BYTES 12 - AEAD_TAG_BYTES 16 - AUDIO_FRAME_HEADER_BYTES 10`).
pub const MAX_AUDIO_PAYLOAD_BYTES: usize = 1162;

/// RFC 6716 Opus TOC bytes hinting fullband 48 kHz CELT-only framing.
pub const OPUS_TOC_FB_10MS_MONO: u8 = 0xE8;
pub const OPUS_TOC_FB_10MS_STEREO: u8 = 0xEC;
pub const OPUS_TOC_FB_20MS_MONO: u8 = 0xF8;
pub const OPUS_TOC_FB_20MS_STEREO: u8 = 0xFC;

/// Magic marker immediately following the 1-byte Opus TOC hint identifying the pure-Rust
/// self-contained IMA-ADPCM frame format (`[toc][b"LA1"][channels][frames_be16][state...][nibbles...]`).
pub const LUNA_ADPCM_MAGIC: [u8; 3] = *b"LA1";

const HEADER_FIXED_BYTES: usize = 1 + LUNA_ADPCM_MAGIC.len() + 1 + 2; // 7 bytes
const CHANNEL_STATE_BYTES: usize = 4; // predictor (i16 BE) + step_index (u8) + reserved (u8)

const IMA_INDEX_TABLE: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// Returns the RFC 6716 Opus TOC byte matching the channel count and frame duration.
pub fn opus_toc_for(channels: u8, frame_duration_ms: u8) -> u8 {
    match (channels, frame_duration_ms) {
        (1, 10) => OPUS_TOC_FB_10MS_MONO,
        (2, 10) => OPUS_TOC_FB_10MS_STEREO,
        (1, 20) => OPUS_TOC_FB_20MS_MONO,
        _ => OPUS_TOC_FB_20MS_STEREO,
    }
}

/// Low-latency audio encoder interface allowing pure-Rust or future native Opus backends.
pub trait AudioCodecEncoder: Send + Sync {
    fn codec_name(&self) -> &'static str;
    fn sample_rate_hz(&self) -> u32;
    fn channels(&self) -> u8;
    fn frame_duration_ms(&self) -> u8;
    fn set_bitrate(&mut self, bitrate_bps: u32) -> Result<(), AudioCaptureError>;
    fn encode_pcm_i16(&mut self, interleaved_pcm: &[i16]) -> Result<Bytes, AudioCaptureError>;
}

#[derive(Debug, Clone, Copy, Default)]
struct ImaAdpcmChannelState {
    predictor: i32,
    step_index: usize,
}

impl ImaAdpcmChannelState {
    fn encode_sample(&mut self, sample: i16) -> u8 {
        let step = IMA_STEP_TABLE[self.step_index];
        let mut diff = sample as i32 - self.predictor;
        let mut nibble = 0u8;
        if diff < 0 {
            nibble = 8;
            diff = -diff;
        }

        let mut vpdiff = step >> 3;
        if diff >= step {
            nibble |= 4;
            diff -= step;
            vpdiff += step;
        }
        let step2 = step >> 1;
        if diff >= step2 {
            nibble |= 2;
            diff -= step2;
            vpdiff += step2;
        }
        let step4 = step >> 2;
        if diff >= step4 {
            nibble |= 1;
            vpdiff += step4;
        }

        if (nibble & 8) != 0 {
            self.predictor -= vpdiff;
        } else {
            self.predictor += vpdiff;
        }
        self.predictor = self.predictor.clamp(i16::MIN as i32, i16::MAX as i32);

        let next_idx = self.step_index as i32 + IMA_INDEX_TABLE[nibble as usize] as i32;
        self.step_index = next_idx.clamp(0, (IMA_STEP_TABLE.len() - 1) as i32) as usize;
        nibble & 0x0F
    }

    fn decode_nibble(&mut self, nibble: u8) -> i16 {
        let step = IMA_STEP_TABLE[self.step_index];
        let mut vpdiff = step >> 3;
        if (nibble & 4) != 0 {
            vpdiff += step;
        }
        if (nibble & 2) != 0 {
            vpdiff += step >> 1;
        }
        if (nibble & 1) != 0 {
            vpdiff += step >> 2;
        }
        if (nibble & 8) != 0 {
            self.predictor -= vpdiff;
        } else {
            self.predictor += vpdiff;
        }
        self.predictor = self.predictor.clamp(i16::MIN as i32, i16::MAX as i32);

        let next_idx = self.step_index as i32 + IMA_INDEX_TABLE[(nibble & 0x0F) as usize] as i32;
        self.step_index = next_idx.clamp(0, (IMA_STEP_TABLE.len() - 1) as i32) as usize;
        self.predictor as i16
    }
}

/// Pure-Rust low-latency PCM16 -> Opus-TOC + IMA-ADPCM 4-bit packer.
///
/// Each 10 ms 48 kHz stereo block (480 frames, 1920 bytes raw PCM16) compresses to
/// **495 bytes** (`<= 1162` bytes MTU budget) and embeds its own per-channel predictor state
/// so every UDP packet decodes independently without error propagation on packet loss.
#[derive(Debug, Clone)]
pub struct PcmOpusTocEncoder {
    sample_rate_hz: u32,
    channels: u8,
    frame_duration_ms: u8,
    bitrate_bps: u32,
    states: [ImaAdpcmChannelState; 2],
}

impl PcmOpusTocEncoder {
    pub fn new(
        sample_rate_hz: u32,
        channels: u8,
        frame_duration_ms: u8,
        bitrate_bps: u32,
    ) -> Result<Self, AudioCaptureError> {
        if sample_rate_hz != 48_000 {
            return Err(AudioCaptureError::StreamFailure(format!(
                "taxa de amostragem não suportada: {sample_rate_hz} Hz (esperado 48000 Hz)"
            )));
        }
        if !matches!(channels, 1 | 2) {
            return Err(AudioCaptureError::StreamFailure(format!(
                "contagem de canais inválida: {channels} (esperado 1 ou 2)"
            )));
        }
        if !matches!(frame_duration_ms, 10 | 20) {
            return Err(AudioCaptureError::StreamFailure(format!(
                "duração de quadro inválida: {frame_duration_ms} ms (esperado 10 ou 20)"
            )));
        }
        if bitrate_bps == 0 {
            return Err(AudioCaptureError::StreamFailure(
                "bitrate de áudio deve ser maior que zero".into(),
            ));
        }

        let frames = (sample_rate_hz / 1000) as usize * frame_duration_ms as usize;
        let expected_packet_len = HEADER_FIXED_BYTES
            + channels as usize * CHANNEL_STATE_BYTES
            + (frames * channels as usize).div_ceil(2);
        if expected_packet_len > MAX_AUDIO_PAYLOAD_BYTES {
            return Err(AudioCaptureError::StreamFailure(format!(
                "quadro codificado ({expected_packet_len} B) excede limite MTU ({MAX_AUDIO_PAYLOAD_BYTES} B)"
            )));
        }

        Ok(Self {
            sample_rate_hz,
            channels,
            frame_duration_ms,
            bitrate_bps,
            states: [ImaAdpcmChannelState::default(); 2],
        })
    }

    pub fn frames_per_packet(&self) -> usize {
        (self.sample_rate_hz / 1000) as usize * self.frame_duration_ms as usize
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps
    }
}

impl AudioCodecEncoder for PcmOpusTocEncoder {
    fn codec_name(&self) -> &'static str {
        "opus-toc-ima-adpcm-rust"
    }

    fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    fn channels(&self) -> u8 {
        self.channels
    }

    fn frame_duration_ms(&self) -> u8 {
        self.frame_duration_ms
    }

    fn set_bitrate(&mut self, bitrate_bps: u32) -> Result<(), AudioCaptureError> {
        if bitrate_bps == 0 {
            return Err(AudioCaptureError::StreamFailure(
                "bitrate de áudio deve ser maior que zero".into(),
            ));
        }
        self.bitrate_bps = bitrate_bps;
        Ok(())
    }

    fn encode_pcm_i16(&mut self, interleaved_pcm: &[i16]) -> Result<Bytes, AudioCaptureError> {
        let ch = self.channels as usize;
        let expected_frames = self.frames_per_packet();
        let expected_samples = expected_frames * ch;
        if interleaved_pcm.len() != expected_samples {
            return Err(AudioCaptureError::StreamFailure(format!(
                "bloco PCM com tamanho inválido: recebido {} amostras, esperado {}",
                interleaved_pcm.len(),
                expected_samples
            )));
        }

        let nibble_bytes = expected_samples.div_ceil(2);
        let total_bytes = HEADER_FIXED_BYTES + ch * CHANNEL_STATE_BYTES + nibble_bytes;
        if total_bytes > MAX_AUDIO_PAYLOAD_BYTES {
            return Err(AudioCaptureError::StreamFailure(format!(
                "payload de áudio ({total_bytes} B) excede o limite MTU ({MAX_AUDIO_PAYLOAD_BYTES} B)"
            )));
        }

        let mut out = BytesMut::with_capacity(total_bytes);
        out.put_u8(opus_toc_for(self.channels, self.frame_duration_ms));
        out.extend_from_slice(&LUNA_ADPCM_MAGIC);
        out.put_u8(self.channels);
        out.put_u16(expected_frames as u16);

        // Emit per-packet initial predictor state so packet loss never corrupts subsequent frames.
        for state in self.states.iter().take(ch) {
            out.put_i16(state.predictor as i16);
            out.put_u8(state.step_index as u8);
            out.put_u8(0);
        }

        let mut pending_low: Option<u8> = None;
        for (idx, &sample) in interleaved_pcm.iter().enumerate() {
            let nibble = self.states[idx % ch].encode_sample(sample);
            match pending_low {
                None => pending_low = Some(nibble),
                Some(low) => {
                    out.put_u8(low | (nibble << 4));
                    pending_low = None;
                }
            }
        }
        if let Some(low) = pending_low {
            out.put_u8(low);
        }

        Ok(out.freeze())
    }
}

/// Decodes a packet produced by [`PcmOpusTocEncoder`] back into `(channels, interleaved_pcm_i16)`.
pub fn decode_pcm_opus_toc_packet(packet: &[u8]) -> Result<(u8, Vec<i16>), AudioCaptureError> {
    if packet.len() < HEADER_FIXED_BYTES {
        return Err(AudioCaptureError::StreamFailure(
            "pacote de áudio truncado (cabeçalho menor que 7 bytes)".into(),
        ));
    }
    if packet[1..4] != LUNA_ADPCM_MAGIC {
        return Err(AudioCaptureError::StreamFailure(
            "marcador de formato de áudio inválido".into(),
        ));
    }

    let channels = packet[4];
    if !matches!(channels, 1 | 2) {
        return Err(AudioCaptureError::StreamFailure(format!(
            "contagem de canais inválida no pacote: {channels}"
        )));
    }
    let ch = channels as usize;
    let frames = u16::from_be_bytes([packet[5], packet[6]]) as usize;
    let state_end = HEADER_FIXED_BYTES + ch * CHANNEL_STATE_BYTES;
    if packet.len() < state_end {
        return Err(AudioCaptureError::StreamFailure(
            "pacote de áudio truncado (estado ADPCM incompleto)".into(),
        ));
    }

    let total_samples = frames * ch;
    let expected_nibble_bytes = total_samples.div_ceil(2);
    let data = &packet[state_end..];
    if data.len() < expected_nibble_bytes {
        return Err(AudioCaptureError::StreamFailure(format!(
            "pacote de áudio truncado: {} bytes de dados, esperado {expected_nibble_bytes}",
            data.len()
        )));
    }

    let mut states = [ImaAdpcmChannelState::default(); 2];
    for (c, state) in states.iter_mut().take(ch).enumerate() {
        let off = HEADER_FIXED_BYTES + c * CHANNEL_STATE_BYTES;
        state.predictor = i16::from_be_bytes([packet[off], packet[off + 1]]) as i32;
        let idx = packet[off + 2] as usize;
        if idx >= IMA_STEP_TABLE.len() {
            return Err(AudioCaptureError::StreamFailure(format!(
                "índice de passo ADPCM fora do intervalo: {idx}"
            )));
        }
        state.step_index = idx;
    }

    let mut pcm = Vec::with_capacity(total_samples);
    for i in 0..total_samples {
        let byte = data[i / 2];
        let nibble = if i % 2 == 0 { byte & 0x0F } else { byte >> 4 };
        pcm.push(states[i % ch].decode_nibble(nibble));
    }

    Ok((channels, pcm))
}

/// Accumulates arbitrarily sized WASAPI capture packets into fixed-size PCM16 frame blocks.
#[derive(Debug)]
pub struct PcmFrameChunker {
    block_samples: usize,
    pending: Vec<i16>,
}

impl PcmFrameChunker {
    pub fn new(frames_per_block: usize, channels: u8) -> Self {
        let block_samples = frames_per_block * channels as usize;
        Self {
            block_samples,
            pending: Vec::with_capacity(block_samples * 2),
        }
    }

    pub fn push_samples(&mut self, samples: &[i16]) -> Vec<Vec<i16>> {
        self.pending.extend_from_slice(samples);
        let mut ready = Vec::new();
        while self.pending.len() >= self.block_samples {
            let block = self.pending.drain(..self.block_samples).collect();
            ready.push(block);
        }
        ready
    }

    pub fn push_silence(&mut self, sample_count: usize) -> Vec<Vec<i16>> {
        let new_len = self.pending.len() + sample_count;
        self.pending.resize(new_len, 0);
        let mut ready = Vec::new();
        while self.pending.len() >= self.block_samples {
            let block = self.pending.drain(..self.block_samples).collect();
            ready.push(block);
        }
        ready
    }

    pub fn buffered_samples(&self) -> usize {
        self.pending.len()
    }
}
