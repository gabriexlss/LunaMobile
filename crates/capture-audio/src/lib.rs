//! Captura de Áudio Isolada por Processo via WASAPI Process Loopback (`crates/capture-audio`).
//!
//! Captura exclusivamente a árvore de processos da Máquina Android (`target_pid`), evitando
//! misturar sons de Discord/navegador do PC, e codifica em quadros Opus 48 kHz estéreo (10 ms).

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use thiserror::Error;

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
