//! Captura Direct3D 11 (`Windows.Graphics.Capture`) e Codificação Multi-GPU (`crates/capture-video`).
//!
//! Captura o `render_wnd` como textura `ID3D11Texture2D` na VRAM (compatível com jogos
//! renderizados em Vulkan ou DX11 dentro do emulador) e envia zero-copy para:
//! - `NvidiaNvenc` (`nvEncodeAPI64.dll` direto para menor latência possível em GPUs GeForce/RTX)
//! - `WindowsMfHardwareAmd` (`IMFDXGIDeviceManager` + Hardware MFT Low-Latency em GPUs AMD Radeon)
//! - `WindowsMfHardwareIntel` (`IMFDXGIDeviceManager` + Hardware MFT Low-Latency em GPUs Intel QuickSync/Arc)

use bytes::Bytes;
use luna_protocol::VideoCodecId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VideoCaptureError {
    #[error("superfície HWND inválida para captura: 0x{0:X}")]
    InvalidTargetHwnd(usize),
    #[error("nenhum codificador de hardware compatível disponível para {0:?}")]
    NoHardwareEncoderAvailable(VideoCodecId),
    #[error("falha na sessão de captura/encode GPU: {0}")]
    PipelineFailure(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuVendorBackend {
    NvidiaNvenc,
    AmdMediaFoundationHw,
    IntelMediaFoundationHw,
    SoftwareOpenH264Fallback,
}

impl GpuVendorBackend {
    pub fn display_label(&self) -> &'static str {
        match self {
            Self::NvidiaNvenc => "NVIDIA NVENC (DirectX 11 Zero-Copy)",
            Self::AmdMediaFoundationHw => "AMD Radeon VCN (Media Foundation HW DX11)",
            Self::IntelMediaFoundationHw => "Intel QuickSync / Arc (Media Foundation HW DX11)",
            Self::SoftwareOpenH264Fallback => "Software Fallback (CPU)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoPipelineConfig {
    pub target_render_hwnd: usize,
    pub width: u16,
    pub height: u16,
    pub target_fps: u8,
    pub bitrate_kbps: u32,
    pub codec: VideoCodecId,
    /// Intervalo mínimo do `IGraphicsCaptureSession5::MinUpdateInterval` para destravar 120-144 Hz no Win11 24H2+.
    pub min_update_interval_us: u64,
}

impl VideoPipelineConfig {
    pub fn new_low_latency(
        target_render_hwnd: usize,
        width: u16,
        height: u16,
        target_fps: u8,
        bitrate_kbps: u32,
        codec: VideoCodecId,
    ) -> Self {
        let fps = target_fps.max(1) as u64;
        Self {
            target_render_hwnd,
            width,
            height,
            target_fps,
            bitrate_kbps,
            codec,
            min_update_interval_us: 1_000_000 / fps,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EncodedVideoAccessUnit {
    pub frame_id: u32,
    pub pts_us: u64,
    pub is_keyframe: bool,
    pub is_codec_config: bool,
    pub data: Bytes,
}

/// Trait agnóstica de fabricante de GPU para captura + encode zero-copy.
pub trait GpuCaptureEncoder: Send + Sync {
    fn active_backend(&self) -> GpuVendorBackend;
    fn start(&mut self, config: VideoPipelineConfig) -> Result<(), VideoCaptureError>;
    fn force_idr_keyframe(&mut self) -> Result<(), VideoCaptureError>;
    fn update_bitrate(
        &mut self,
        bitrate_kbps: u32,
        target_fps: u8,
    ) -> Result<(), VideoCaptureError>;
    fn stop(&mut self) -> Result<(), VideoCaptureError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_120hz_min_update_interval_for_win11_24h2() {
        let cfg = VideoPipelineConfig::new_low_latency(
            0x00B3_0C7A,
            2340,
            1080,
            120,
            20_000,
            VideoCodecId::Hevc,
        );
        assert_eq!(cfg.min_update_interval_us, 8333);
    }
}
