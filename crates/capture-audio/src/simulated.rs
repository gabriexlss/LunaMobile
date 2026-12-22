//! Cross-platform simulated process loopback audio capturer for Linux CI and unit tests.

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::codec::{AudioCodecEncoder, PcmOpusTocEncoder};
use crate::{
    validate_audio_config, AudioCaptureError, EncodedOpusFrame, ProcessAudioCapturer,
    ProcessAudioConfig,
};

const DEFAULT_CHANNEL_CAPACITY: usize = 64;
const SIMULATED_TONE_HZ: f32 = 440.0;
const SIMULATED_AMPLITUDE: f32 = 8_000.0;

struct PumpCounters {
    seq: u16,
    pts_us: u64,
    phase: f32,
}

/// Multi-platform [`ProcessAudioCapturer`] that synthesizes 48 kHz PCM frames, encodes them
/// through an [`AudioCodecEncoder`], and streams [`EncodedOpusFrame`]s over a Tokio `mpsc` channel.
pub struct SimulatedAudioCapturer {
    config: Option<ProcessAudioConfig>,
    encoder: Arc<Mutex<Box<dyn AudioCodecEncoder>>>,
    counters: Arc<Mutex<PumpCounters>>,
    host_muted: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    tx: mpsc::Sender<EncodedOpusFrame>,
    rx: Option<mpsc::Receiver<EncodedOpusFrame>>,
    pump_handle: Option<JoinHandle<()>>,
}

impl Default for SimulatedAudioCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl SimulatedAudioCapturer {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_CHANNEL_CAPACITY)
    }

    pub fn with_capacity(channel_capacity: usize) -> Self {
        let encoder = PcmOpusTocEncoder::new(48_000, 2, 10, 96_000)
            .expect("default 48kHz stereo 10ms encoder config must be valid");
        Self::with_encoder(Box::new(encoder), channel_capacity)
    }

    pub fn with_encoder(encoder: Box<dyn AudioCodecEncoder>, channel_capacity: usize) -> Self {
        let (tx, rx) = mpsc::channel(channel_capacity.max(1));
        Self {
            config: None,
            encoder: Arc::new(Mutex::new(encoder)),
            counters: Arc::new(Mutex::new(PumpCounters {
                seq: 0,
                pts_us: 0,
                phase: 0.0,
            })),
            host_muted: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
            tx,
            rx: Some(rx),
            pump_handle: None,
        }
    }

    /// Takes ownership of the receiver yielding encoded audio frames.
    pub fn take_frame_receiver(&mut self) -> Option<mpsc::Receiver<EncodedOpusFrame>> {
        self.rx.take()
    }

    pub fn is_host_muted(&self) -> bool {
        self.host_muted.load(Ordering::Acquire)
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Encodes a caller-provided interleaved PCM16 block immediately and pushes it to the channel.
    pub fn emit_pcm_frame(
        &mut self,
        interleaved_pcm: &[i16],
    ) -> Result<EncodedOpusFrame, AudioCaptureError> {
        let cfg = self.config.as_ref().ok_or_else(|| {
            AudioCaptureError::StreamFailure("capturador simulado não foi iniciado".into())
        })?;
        let payload = self
            .encoder
            .lock()
            .map_err(|_| AudioCaptureError::StreamFailure("mutex do encoder envenenado".into()))?
            .encode_pcm_i16(interleaved_pcm)?;
        let (seq, pts_us) = {
            let mut c = self.counters.lock().map_err(|_| {
                AudioCaptureError::StreamFailure("mutex de contadores envenenado".into())
            })?;
            let seq = c.seq;
            let pts_us = c.pts_us;
            c.seq = c.seq.wrapping_add(1);
            c.pts_us = c
                .pts_us
                .saturating_add(cfg.frame_duration_ms as u64 * 1_000);
            (seq, pts_us)
        };
        let frame = EncodedOpusFrame {
            seq,
            pts_us,
            opus_payload: payload,
        };
        let _ = self.tx.try_send(frame.clone());
        Ok(frame)
    }
}

impl ProcessAudioCapturer for SimulatedAudioCapturer {
    fn start(&mut self, config: ProcessAudioConfig) -> Result<(), AudioCaptureError> {
        validate_audio_config(&config)?;
        if self.is_running() {
            self.stop()?;
        }

        // Reconfigure default encoder when starting with matching or updated format parameters.
        {
            let mut enc = self.encoder.lock().map_err(|_| {
                AudioCaptureError::StreamFailure("mutex do encoder envenenado".into())
            })?;
            if enc.sample_rate_hz() != config.sample_rate_hz
                || enc.channels() != config.channels
                || enc.frame_duration_ms() != config.frame_duration_ms
            {
                *enc = Box::new(PcmOpusTocEncoder::new(
                    config.sample_rate_hz,
                    config.channels,
                    config.frame_duration_ms,
                    config.bitrate_bps,
                )?);
            } else {
                enc.set_bitrate(config.bitrate_bps)?;
            }
        }

        self.host_muted
            .store(config.mute_host_local_playback, Ordering::Release);
        self.running.store(true, Ordering::Release);
        self.config = Some(config.clone());

        let running = Arc::clone(&self.running);
        let encoder = Arc::clone(&self.encoder);
        let counters = Arc::clone(&self.counters);
        let tx = self.tx.clone();
        let frame_duration = Duration::from_millis(config.frame_duration_ms as u64);
        let frames_per_block =
            (config.sample_rate_hz / 1000) as usize * config.frame_duration_ms as usize;
        let channels = config.channels as usize;
        let phase_step = TAU * SIMULATED_TONE_HZ / config.sample_rate_hz as f32;

        let handle = thread::Builder::new()
            .name("luna-sim-audio-capture".into())
            .spawn(move || {
                let mut pcm = vec![0i16; frames_per_block * channels];
                while running.load(Ordering::Acquire) {
                    let payload = {
                        let mut c = match counters.lock() {
                            Ok(guard) => guard,
                            Err(_) => break,
                        };
                        for f in 0..frames_per_block {
                            let sample = (c.phase.sin() * SIMULATED_AMPLITUDE) as i16;
                            c.phase = (c.phase + phase_step) % TAU;
                            for ch in 0..channels {
                                pcm[f * channels + ch] = sample;
                            }
                        }
                        let seq = c.seq;
                        let pts_us = c.pts_us;
                        c.seq = c.seq.wrapping_add(1);
                        c.pts_us = c
                            .pts_us
                            .saturating_add(config.frame_duration_ms as u64 * 1_000);
                        drop(c);

                        let encoded = match encoder.lock() {
                            Ok(mut enc) => enc.encode_pcm_i16(&pcm),
                            Err(_) => break,
                        };
                        match encoded {
                            Ok(bytes) => EncodedOpusFrame {
                                seq,
                                pts_us,
                                opus_payload: bytes,
                            },
                            Err(err) => {
                                tracing::warn!("simulated audio encode failed: {err}");
                                break;
                            }
                        }
                    };

                    if tx.try_send(payload).is_err() && tx.is_closed() {
                        break;
                    }
                    thread::sleep(frame_duration);
                }
            })
            .map_err(|e| {
                self.running.store(false, Ordering::Release);
                AudioCaptureError::StreamFailure(format!(
                    "falha ao iniciar thread de áudio simulado: {e}"
                ))
            })?;

        self.pump_handle = Some(handle);
        Ok(())
    }

    fn set_host_mute(&mut self, muted: bool) -> Result<(), AudioCaptureError> {
        self.host_muted.store(muted, Ordering::Release);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), AudioCaptureError> {
        self.running.store(false, Ordering::Release);
        if let Some(handle) = self.pump_handle.take() {
            let _ = handle.join();
        }
        self.host_muted.store(false, Ordering::Release);
        Ok(())
    }
}

impl Drop for SimulatedAudioCapturer {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
