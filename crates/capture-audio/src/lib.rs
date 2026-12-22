//! Captura de Áudio Isolada por Processo via WASAPI Process Loopback (`crates/capture-audio`).
//!
//! Captura exclusivamente a árvore de processos da Máquina Android (`target_pid`), evitando
//! misturar sons de Discord/navegador do PC, e empacota quadros 48 kHz estéreo (10 ms) em Rust puro
//! (sem depender de `audiopus_sys` / CMake externo no Windows CI).

pub mod codec;
pub mod simulated;
#[cfg(target_os = "windows")]
pub mod windows_wasapi;

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use codec::{
    decode_pcm_opus_toc_packet, opus_toc_for, AudioCodecEncoder, PcmFrameChunker,
    PcmOpusTocEncoder, LUNA_ADPCM_MAGIC, MAX_AUDIO_PAYLOAD_BYTES, OPUS_TOC_FB_10MS_MONO,
    OPUS_TOC_FB_10MS_STEREO, OPUS_TOC_FB_20MS_MONO, OPUS_TOC_FB_20MS_STEREO,
};
pub use simulated::SimulatedAudioCapturer;
#[cfg(target_os = "windows")]
pub use windows_wasapi::{set_process_tree_mute, WindowsWasapiCapturer};

#[derive(Debug, Error)]
pub enum AudioCaptureError {
    #[error("PID de processo inválido para captura WASAPI: {0}")]
    InvalidProcessId(u32),
    #[error("falha no pipeline de áudio WASAPI/Opus: {0}")]
    StreamFailure(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessAudioConfig {
    pub target_pid: u32,
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub frame_duration_ms: u8,
    pub bitrate_bps: u32,
    pub mute_host_local_playback: bool,
}

impl ProcessAudioConfig {
    pub fn low_latency_default(target_pid: u32, mute_host_local_playback: bool) -> Self {
        Self {
            target_pid,
            sample_rate_hz: 48_000,
            channels: 2,
            frame_duration_ms: 10,
            bitrate_bps: 96_000,
            mute_host_local_playback,
        }
    }
}

/// Validates process audio parameters shared across Windows WASAPI and simulated capturers.
pub(crate) fn validate_audio_config(config: &ProcessAudioConfig) -> Result<(), AudioCaptureError> {
    if config.target_pid == 0 {
        return Err(AudioCaptureError::InvalidProcessId(config.target_pid));
    }
    if config.sample_rate_hz != 48_000 {
        return Err(AudioCaptureError::StreamFailure(format!(
            "taxa de amostragem não suportada: {} Hz (esperado 48000 Hz)",
            config.sample_rate_hz
        )));
    }
    if !matches!(config.channels, 1 | 2) {
        return Err(AudioCaptureError::StreamFailure(format!(
            "contagem de canais inválida: {} (esperado 1 ou 2)",
            config.channels
        )));
    }
    if !matches!(config.frame_duration_ms, 10 | 20) {
        return Err(AudioCaptureError::StreamFailure(format!(
            "duração de quadro inválida: {} ms (esperado 10 ou 20)",
            config.frame_duration_ms
        )));
    }
    if config.bitrate_bps == 0 {
        return Err(AudioCaptureError::StreamFailure(
            "bitrate de áudio deve ser maior que zero".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct EncodedOpusFrame {
    pub seq: u16,
    pub pts_us: u64,
    pub opus_payload: Bytes,
}

pub trait ProcessAudioCapturer: Send + Sync {
    fn start(&mut self, config: ProcessAudioConfig) -> Result<(), AudioCaptureError>;
    fn set_host_mute(&mut self, muted: bool) -> Result<(), AudioCaptureError>;
    fn stop(&mut self) -> Result<(), AudioCaptureError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;
    use std::time::Duration;

    #[test]
    fn encodes_10ms_and_20ms_frames_within_tailscale_mtu_budget() {
        let mut enc_10_stereo = PcmOpusTocEncoder::new(48_000, 2, 10, 96_000).unwrap();
        let pkt_10_stereo = enc_10_stereo.encode_pcm_i16(&vec![0i16; 480 * 2]).unwrap();
        assert_eq!(pkt_10_stereo[0], OPUS_TOC_FB_10MS_STEREO);
        assert_eq!(&pkt_10_stereo[1..4], &LUNA_ADPCM_MAGIC);
        assert_eq!(pkt_10_stereo.len(), 495);
        assert!(pkt_10_stereo.len() <= MAX_AUDIO_PAYLOAD_BYTES);

        let mut enc_20_stereo = PcmOpusTocEncoder::new(48_000, 2, 20, 96_000).unwrap();
        let pkt_20_stereo = enc_20_stereo.encode_pcm_i16(&vec![0i16; 960 * 2]).unwrap();
        assert_eq!(pkt_20_stereo[0], OPUS_TOC_FB_20MS_STEREO);
        assert_eq!(pkt_20_stereo.len(), 975);
        assert!(pkt_20_stereo.len() <= MAX_AUDIO_PAYLOAD_BYTES);

        let mut enc_10_mono = PcmOpusTocEncoder::new(48_000, 1, 10, 64_000).unwrap();
        let pkt_10_mono = enc_10_mono.encode_pcm_i16(&vec![0i16; 480]).unwrap();
        assert_eq!(pkt_10_mono[0], OPUS_TOC_FB_10MS_MONO);
        assert_eq!(pkt_10_mono.len(), 251);
        assert!(pkt_10_mono.len() <= MAX_AUDIO_PAYLOAD_BYTES);
    }

    #[test]
    fn adpcm_roundtrip_preserves_sine_fidelity_and_stereo_separation() {
        let mut enc = PcmOpusTocEncoder::new(48_000, 2, 10, 96_000).unwrap();
        let frames = 480usize;
        let mut pcm = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let left = ((i as f32 / 48_000.0) * TAU * 1_000.0).sin() * 14_000.0;
            pcm.push(left as i16);
            pcm.push(0); // right channel silent to verify independent channel state
        }

        let encoded = enc.encode_pcm_i16(&pcm).unwrap();
        let (channels, decoded) = decode_pcm_opus_toc_packet(&encoded).unwrap();
        assert_eq!(channels, 2);
        assert_eq!(decoded.len(), pcm.len());

        let mut signal_energy = 0.0f64;
        let mut noise_energy = 0.0f64;
        let mut right_peak = 0i32;
        for i in 0..frames {
            let orig_l = pcm[i * 2] as f64;
            let dec_l = decoded[i * 2] as f64;
            signal_energy += orig_l * orig_l;
            noise_energy += (orig_l - dec_l) * (orig_l - dec_l);
            right_peak = right_peak.max((decoded[i * 2 + 1] as i32).abs());
        }
        let snr_db = 10.0 * (signal_energy / noise_energy.max(1.0)).log10();
        assert!(snr_db > 20.0, "expected SNR > 20 dB, got {snr_db:.2} dB");
        assert!(right_peak <= 16, "silent right channel bled: {right_peak}");
    }

    #[test]
    fn frame_chunker_reassembles_arbitrary_wasapi_packet_sizes() {
        let mut chunker = PcmFrameChunker::new(480, 2);
        assert!(chunker.push_samples(&vec![1i16; 120 * 2]).is_empty());
        assert!(chunker.push_samples(&vec![2i16; 200 * 2]).is_empty());

        let ready = chunker.push_samples(&vec![3i16; 300 * 2]);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].len(), 480 * 2);
        assert_eq!(ready[0][0], 1);
        assert_eq!(ready[0][120 * 2], 2);
        assert_eq!(ready[0][320 * 2], 3);
        assert_eq!(chunker.buffered_samples(), 140 * 2);

        let silence_ready = chunker.push_silence(340 * 2);
        assert_eq!(silence_ready.len(), 1);
        assert_eq!(silence_ready[0][0], 3);
        assert_eq!(silence_ready[0][140 * 2], 0);
        assert_eq!(chunker.buffered_samples(), 0);
    }

    #[test]
    fn rejects_invalid_pid_and_audio_parameters() {
        let mut cap = SimulatedAudioCapturer::new();
        let bad_pid = ProcessAudioConfig::low_latency_default(0, true);
        assert!(matches!(
            cap.start(bad_pid),
            Err(AudioCaptureError::InvalidProcessId(0))
        ));

        let mut bad_rate = ProcessAudioConfig::low_latency_default(1234, false);
        bad_rate.sample_rate_hz = 44_100;
        assert!(matches!(
            cap.start(bad_rate),
            Err(AudioCaptureError::StreamFailure(_))
        ));

        let mut bad_ch = ProcessAudioConfig::low_latency_default(1234, false);
        bad_ch.channels = 6;
        assert!(matches!(
            cap.start(bad_ch),
            Err(AudioCaptureError::StreamFailure(_))
        ));

        let mut bad_dur = ProcessAudioConfig::low_latency_default(1234, false);
        bad_dur.frame_duration_ms = 5;
        assert!(matches!(
            cap.start(bad_dur),
            Err(AudioCaptureError::StreamFailure(_))
        ));
    }

    #[tokio::test]
    async fn simulated_capturer_streams_frames_and_toggles_host_mute() {
        let mut cap = SimulatedAudioCapturer::with_capacity(32);
        let mut rx = cap.take_frame_receiver().expect("receiver must exist once");
        assert!(cap.take_frame_receiver().is_none());

        let cfg = ProcessAudioConfig::low_latency_default(4242, true);
        cap.start(cfg).unwrap();
        assert!(cap.is_running());
        assert!(cap.is_host_muted());

        let f0 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for frame 0")
            .expect("channel unexpectedly closed");
        let f1 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for frame 1")
            .expect("channel unexpectedly closed");

        assert!(f1.seq > f0.seq);
        assert!(f1.pts_us > f0.pts_us);
        assert_eq!(f1.pts_us - f0.pts_us, 10_000);
        assert_eq!(f0.opus_payload[0], OPUS_TOC_FB_10MS_STEREO);
        assert!(f0.opus_payload.len() <= MAX_AUDIO_PAYLOAD_BYTES);

        let (ch, pcm) = decode_pcm_opus_toc_packet(&f0.opus_payload).unwrap();
        assert_eq!(ch, 2);
        assert_eq!(pcm.len(), 480 * 2);

        cap.set_host_mute(false).unwrap();
        assert!(!cap.is_host_muted());
        cap.set_host_mute(true).unwrap();
        assert!(cap.is_host_muted());

        cap.stop().unwrap();
        assert!(!cap.is_running());
        assert!(!cap.is_host_muted());
    }
}
