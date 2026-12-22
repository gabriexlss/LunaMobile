//! Captura Direct3D 11 (`Windows.Graphics.Capture`) e Codificação Multi-GPU (`crates/capture-video`).
//!
//! Captura o `render_wnd` como textura `ID3D11Texture2D` na VRAM (compatível com jogos
//! renderizados em Vulkan ou DX11 dentro do emulador) e envia zero-copy para:
//! - `NvidiaNvenc` (`nvEncodeAPI64.dll` direto para menor latência possível em GPUs GeForce/RTX)
//! - `AmdMediaFoundationHw` (`IMFDXGIDeviceManager` + Hardware MFT Low-Latency em GPUs AMD Radeon)
//! - `IntelMediaFoundationHw` (`IMFDXGIDeviceManager` + Hardware MFT Low-Latency em GPUs Intel QuickSync/Arc)

pub mod annexb;
pub mod simulator;

#[cfg(target_os = "windows")]
pub mod windows;

pub use simulator::SimulatedGpuCaptureEncoder;

#[cfg(target_os = "windows")]
pub use crate::windows::{
    create_d3d11_device_for_adapter, enumerate_dxgi_adapters, probe_nvenc_runtime,
    CapturedD3d11Frame, D3d11GpuContext, NvencBackend, NvencProbeResult, WgcCaptureSession,
    WindowsMfHwBackend,
};

use bytes::Bytes;
use luna_protocol::VideoCodecId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// PCI Vendor IDs oficiais de GPUs suportadas.
pub const PCI_VENDOR_NVIDIA: u32 = 0x10DE;
pub const PCI_VENDOR_AMD: u32 = 0x1002;
pub const PCI_VENDOR_INTEL: u32 = 0x8086;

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

/// Metadados de um adaptador gráfico descoberto via DXGI no host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuAdapterInfo {
    pub adapter_index: u32,
    pub vendor_id: u32,
    pub device_id: u32,
    pub description: String,
    pub dedicated_video_memory_mb: u64,
    pub is_software: bool,
    pub recommended_backend: GpuVendorBackend,
}

/// Seleciona o backend de codificação ideal a partir do `VendorId` PCI e disponibilidade do NVENC.
pub fn select_backend_for_vendor(
    vendor_id: u32,
    is_software: bool,
    nvenc_available: bool,
) -> GpuVendorBackend {
    if is_software {
        return GpuVendorBackend::SoftwareOpenH264Fallback;
    }
    match vendor_id {
        PCI_VENDOR_NVIDIA if nvenc_available => GpuVendorBackend::NvidiaNvenc,
        // GPU NVIDIA sem nvEncodeAPI64.dll ainda usa `NvencBackend`, que aciona fallback
        // transparente para `WindowsMfHwBackend` em runtime.
        PCI_VENDOR_NVIDIA => GpuVendorBackend::NvidiaNvenc,
        PCI_VENDOR_AMD => GpuVendorBackend::AmdMediaFoundationHw,
        PCI_VENDOR_INTEL => GpuVendorBackend::IntelMediaFoundationHw,
        _ => GpuVendorBackend::SoftwareOpenH264Fallback,
    }
}

fn backend_priority(backend: GpuVendorBackend) -> u8 {
    match backend {
        GpuVendorBackend::NvidiaNvenc => 3,
        GpuVendorBackend::AmdMediaFoundationHw => 2,
        GpuVendorBackend::IntelMediaFoundationHw => 1,
        GpuVendorBackend::SoftwareOpenH264Fallback => 0,
    }
}

/// Escolhe o melhor adaptador em sistemas multi-GPU (ex.: notebook Intel iGPU + NVIDIA/AMD dGPU).
///
/// Prioriza adaptadores de hardware sobre adaptadores de software (WARP / Microsoft Basic Render Driver),
/// seguido pela prioridade do encoder (NVIDIA > AMD > Intel) e maior VRAM dedicada.
pub fn select_best_adapter(adapters: &[GpuAdapterInfo]) -> Option<&GpuAdapterInfo> {
    adapters.iter().max_by_key(|a| {
        (
            !a.is_software,
            backend_priority(a.recommended_backend),
            a.dedicated_video_memory_mb,
            std::cmp::Reverse(a.adapter_index),
        )
    })
}

/// Enumera os adaptadores DXGI do host no Windows (retorna lista vazia em ambientes não-Windows).
pub fn enumerate_gpu_adapters() -> Result<Vec<GpuAdapterInfo>, VideoCaptureError> {
    #[cfg(target_os = "windows")]
    {
        crate::windows::enumerate_dxgi_adapters()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(Vec::new())
    }
}

/// Detecta o melhor backend de codificação de hardware disponível no host atual.
pub fn detect_preferred_backend() -> GpuVendorBackend {
    enumerate_gpu_adapters()
        .ok()
        .and_then(|adapters| select_best_adapter(&adapters).map(|a| a.recommended_backend))
        .unwrap_or(GpuVendorBackend::SoftwareOpenH264Fallback)
}

/// Instancia o melhor `GpuCaptureEncoder` disponível para a plataforma e GPU atual.
pub fn create_capture_encoder() -> Box<dyn GpuCaptureEncoder> {
    #[cfg(target_os = "windows")]
    {
        if let Ok(adapters) = enumerate_gpu_adapters() {
            if let Some(best) = select_best_adapter(&adapters) {
                return match best.recommended_backend {
                    GpuVendorBackend::NvidiaNvenc => {
                        Box::new(NvencBackend::new(Some(best.adapter_index)))
                    }
                    GpuVendorBackend::AmdMediaFoundationHw => {
                        Box::new(WindowsMfHwBackend::for_amd(Some(best.adapter_index)))
                    }
                    GpuVendorBackend::IntelMediaFoundationHw => {
                        Box::new(WindowsMfHwBackend::for_intel(Some(best.adapter_index)))
                    }
                    GpuVendorBackend::SoftwareOpenH264Fallback => {
                        Box::new(SimulatedGpuCaptureEncoder::default())
                    }
                };
            }
        }
        Box::new(SimulatedGpuCaptureEncoder::default())
    }
    #[cfg(not(target_os = "windows"))]
    {
        Box::new(SimulatedGpuCaptureEncoder::default())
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

    /// Retorna o próximo Access Unit Annex-B codificado quando disponível sem bloquear.
    fn poll_encoded_frame(&mut self) -> Result<Option<EncodedVideoAccessUnit>, VideoCaptureError> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annexb::inspect_annex_b;
    use bytes::BytesMut;
    use luna_protocol::{
        packetize_video_frame, VideoFragment, AEAD_TAG_BYTES, MAX_UDP_PACKET_BYTES,
        UDP_HEADER_AAD_BYTES, VIDEO_FLAG_CODEC_CONFIG, VIDEO_FLAG_END_OF_FRAME,
        VIDEO_FLAG_KEYFRAME,
    };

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

    #[test]
    fn selects_hardware_backend_by_pci_vendor_id_and_multi_gpu_priority() {
        assert_eq!(
            select_backend_for_vendor(PCI_VENDOR_NVIDIA, false, true),
            GpuVendorBackend::NvidiaNvenc
        );
        assert_eq!(
            select_backend_for_vendor(PCI_VENDOR_AMD, false, false),
            GpuVendorBackend::AmdMediaFoundationHw
        );
        assert_eq!(
            select_backend_for_vendor(PCI_VENDOR_INTEL, false, false),
            GpuVendorBackend::IntelMediaFoundationHw
        );
        assert_eq!(
            select_backend_for_vendor(PCI_VENDOR_NVIDIA, true, true),
            GpuVendorBackend::SoftwareOpenH264Fallback
        );
        assert_eq!(
            select_backend_for_vendor(0x1414, true, false),
            GpuVendorBackend::SoftwareOpenH264Fallback
        );

        let laptop_adapters = vec![
            GpuAdapterInfo {
                adapter_index: 0,
                vendor_id: PCI_VENDOR_INTEL,
                device_id: 0x46A6,
                description: "Intel(R) Iris(R) Xe Graphics".into(),
                dedicated_video_memory_mb: 128,
                is_software: false,
                recommended_backend: GpuVendorBackend::IntelMediaFoundationHw,
            },
            GpuAdapterInfo {
                adapter_index: 1,
                vendor_id: PCI_VENDOR_NVIDIA,
                device_id: 0x28A0,
                description: "NVIDIA GeForce RTX 4060 Laptop GPU".into(),
                dedicated_video_memory_mb: 8192,
                is_software: false,
                recommended_backend: GpuVendorBackend::NvidiaNvenc,
            },
            GpuAdapterInfo {
                adapter_index: 2,
                vendor_id: 0x1414,
                device_id: 0x008C,
                description: "Microsoft Basic Render Driver".into(),
                dedicated_video_memory_mb: 0,
                is_software: true,
                recommended_backend: GpuVendorBackend::SoftwareOpenH264Fallback,
            },
        ];

        let best = select_best_adapter(&laptop_adapters).expect("best adapter");
        assert_eq!(best.vendor_id, PCI_VENDOR_NVIDIA);
        assert_eq!(best.adapter_index, 1);
    }

    #[test]
    fn simulated_encoder_lifecycle_bitrate_reconfig_and_force_idr() {
        let mut enc = SimulatedGpuCaptureEncoder::for_vendor_id(PCI_VENDOR_AMD, false);
        assert_eq!(enc.active_backend(), GpuVendorBackend::AmdMediaFoundationHw);
        assert!(!enc.is_running());

        // Rejeita comandos antes do start e rejeita HWND nulo.
        assert!(enc.force_idr_keyframe().is_err());
        assert!(enc.update_bitrate(15_000, 90).is_err());
        let bad_cfg =
            VideoPipelineConfig::new_low_latency(0, 1920, 1080, 60, 12_000, VideoCodecId::H264);
        assert!(matches!(
            enc.start(bad_cfg),
            Err(VideoCaptureError::InvalidTargetHwnd(0))
        ));

        let cfg = VideoPipelineConfig::new_low_latency(
            0x001A_4F20,
            2340,
            1080,
            120,
            18_000,
            VideoCodecId::H264,
        );
        enc.start(cfg).expect("start succeeds");
        assert!(enc.is_running());

        // Frame 0: IDR com SPS/PPS
        let f0 = enc.poll_encoded_frame().unwrap().expect("frame 0");
        assert_eq!(f0.frame_id, 0);
        assert!(f0.is_keyframe);
        assert!(f0.is_codec_config);
        let i0 = inspect_annex_b(VideoCodecId::H264, &f0.data);
        assert!(i0.has_codec_config);
        assert!(i0.has_idr);
        assert!(i0.nal_count >= 3);

        // Frame 1: P-frame
        let f1 = enc.poll_encoded_frame().unwrap().expect("frame 1");
        assert_eq!(f1.frame_id, 1);
        assert!(!f1.is_keyframe);
        assert!(!f1.is_codec_config);
        assert_eq!(f1.pts_us, 8333);
        let i1 = inspect_annex_b(VideoCodecId::H264, &f1.data);
        assert!(!i1.has_idr);
        assert!(!i1.has_codec_config);
        assert_eq!(i1.nal_count, 1);

        // Reconfiguração dinâmica de bitrate e FPS para 144 Hz + force_idr_keyframe
        enc.update_bitrate(32_000, 144).expect("update_bitrate");
        let active_cfg = enc.current_config().expect("active config");
        assert_eq!(active_cfg.bitrate_kbps, 32_000);
        assert_eq!(active_cfg.target_fps, 144);
        assert_eq!(active_cfg.min_update_interval_us, 1_000_000 / 144);

        enc.force_idr_keyframe().expect("force_idr");
        let f2 = enc.poll_encoded_frame().unwrap().expect("frame 2");
        assert_eq!(f2.frame_id, 2);
        assert!(f2.is_keyframe);
        assert!(f2.is_codec_config);
        let i2 = inspect_annex_b(VideoCodecId::H264, &f2.data);
        assert!(i2.has_idr && i2.has_codec_config);

        // Frame 3 volta a ser P-frame com passo temporal de 144 Hz (6944 us)
        let f3 = enc.poll_encoded_frame().unwrap().expect("frame 3");
        assert!(!f3.is_keyframe);
        assert_eq!(f3.pts_us - f2.pts_us, 1_000_000 / 144);

        enc.stop().expect("stop");
        assert!(!enc.is_running());
        assert!(enc.poll_encoded_frame().unwrap().is_none());
        assert!(enc.force_idr_keyframe().is_err());
    }

    #[test]
    fn simulated_h264_and_hevc_frames_packetize_within_tailscale_mtu() {
        for codec in [VideoCodecId::H264, VideoCodecId::Hevc] {
            let mut enc = SimulatedGpuCaptureEncoder::for_vendor_id(PCI_VENDOR_NVIDIA, true);
            let cfg =
                VideoPipelineConfig::new_low_latency(0xDEAD_BEEF, 2400, 1080, 120, 24_000, codec);
            enc.start(cfg).unwrap();

            let idr = enc.generate_next_frame().unwrap();
            let p_frame = enc.generate_next_frame().unwrap();

            let idr_insp = inspect_annex_b(codec, &idr.data);
            assert!(idr_insp.has_idr, "IDR missing for {codec:?}");
            assert!(idr_insp.has_codec_config, "SPS/PPS missing for {codec:?}");

            for au in [idr, p_frame] {
                let frags = packetize_video_frame(
                    au.frame_id,
                    au.pts_us,
                    au.is_keyframe,
                    au.is_codec_config,
                    au.data.clone(),
                )
                .expect("packetize_video_frame must succeed");
                assert!(!frags.is_empty());

                let mut reassembled = BytesMut::new();
                for (idx, frag) in frags.iter().enumerate() {
                    let mut wire = BytesMut::new();
                    frag.encode_payload(&mut wire).unwrap();
                    let total_udp = UDP_HEADER_AAD_BYTES + wire.len() + AEAD_TAG_BYTES;
                    assert!(
                        total_udp <= MAX_UDP_PACKET_BYTES,
                        "fragment {idx} exceeded 1200B MTU: {total_udp}"
                    );
                    let decoded = VideoFragment::decode_payload(wire.freeze()).unwrap();
                    assert_eq!(&decoded, frag);
                    reassembled.extend_from_slice(&decoded.payload);
                }
                assert_eq!(reassembled.freeze(), au.data);
                let last = frags.last().unwrap();
                assert_ne!(last.flags & VIDEO_FLAG_END_OF_FRAME, 0);
                if au.is_keyframe {
                    assert_ne!(last.flags & VIDEO_FLAG_KEYFRAME, 0);
                }
                if au.is_codec_config {
                    assert_ne!(last.flags & VIDEO_FLAG_CODEC_CONFIG, 0);
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_dxgi_enumeration_and_nvenc_probe_do_not_panic() {
        let adapters = enumerate_gpu_adapters().expect("DXGI enumeration should work on Windows");
        assert!(
            !adapters.is_empty(),
            "Windows runner should expose at least Microsoft Basic Render Driver via DXGI"
        );
        let probe = probe_nvenc_runtime();
        if !probe.dll_loaded {
            assert_eq!(probe.raw_api_version, 0);
        }
        let ts = crate::windows::wgc::micros_to_winrt_timespan(8333);
        assert_eq!(ts.Duration, 83_330);
    }
}
