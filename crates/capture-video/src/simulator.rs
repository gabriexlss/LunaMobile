//! Simulador multiplataforma de captura e codificação de vídeo (`SimulatedGpuCaptureEncoder`).
//!
//! Usado em Linux/CI e em testes automatizados para validar todo o ciclo de vida
//! do `GpuCaptureEncoder` (start/stop, reconfiguração dinâmica de bitrate/FPS,
//! `force_idr_keyframe`, seleção de backend por `VendorId`) gerando NALs Annex-B
//! reais compatíveis com `luna_protocol::packetize_video_frame`.

use crate::annexb::{build_simulated_idr_frame, build_simulated_p_frame};
use crate::{
    select_backend_for_vendor, EncodedVideoAccessUnit, GpuCaptureEncoder, GpuVendorBackend,
    VideoCaptureError, VideoPipelineConfig,
};

#[derive(Debug, Clone)]
pub struct SimulatedGpuCaptureEncoder {
    backend: GpuVendorBackend,
    running: bool,
    config: Option<VideoPipelineConfig>,
    next_frame_id: u32,
    pending_force_idr: bool,
    current_pts_us: u64,
}

impl Default for SimulatedGpuCaptureEncoder {
    fn default() -> Self {
        Self::new(GpuVendorBackend::SoftwareOpenH264Fallback)
    }
}

impl SimulatedGpuCaptureEncoder {
    pub fn new(backend: GpuVendorBackend) -> Self {
        Self {
            backend,
            running: false,
            config: None,
            next_frame_id: 0,
            pending_force_idr: true,
            current_pts_us: 0,
        }
    }

    /// Cria um simulador configurando o backend com base no `VendorId` PCI (NVIDIA/AMD/Intel).
    pub fn for_vendor_id(vendor_id: u32, nvenc_available: bool) -> Self {
        Self::new(select_backend_for_vendor(vendor_id, false, nvenc_available))
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn current_config(&self) -> Option<&VideoPipelineConfig> {
        self.config.as_ref()
    }

    /// Produz o próximo `EncodedVideoAccessUnit` Annex-B (SPS/PPS + IDR ou P-frame).
    pub fn generate_next_frame(&mut self) -> Result<EncodedVideoAccessUnit, VideoCaptureError> {
        if !self.running {
            return Err(VideoCaptureError::PipelineFailure(
                "encoder simulado não está em execução".into(),
            ));
        }

        let cfg = self.config.as_ref().ok_or_else(|| {
            VideoCaptureError::PipelineFailure("configuração ausente no encoder simulado".into())
        })?;

        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1);

        let pts_us = self.current_pts_us;
        let frame_step_us = 1_000_000u64 / cfg.target_fps.max(1) as u64;
        self.current_pts_us = self.current_pts_us.saturating_add(frame_step_us);

        let is_keyframe = self.pending_force_idr || frame_id == 0;
        self.pending_force_idr = false;

        let (data, is_codec_config) = if is_keyframe {
            (
                build_simulated_idr_frame(
                    cfg.codec,
                    cfg.width,
                    cfg.height,
                    frame_id,
                    cfg.bitrate_kbps,
                ),
                true,
            )
        } else {
            (
                build_simulated_p_frame(cfg.codec, frame_id, cfg.bitrate_kbps),
                false,
            )
        };

        Ok(EncodedVideoAccessUnit {
            frame_id,
            pts_us,
            is_keyframe,
            is_codec_config,
            data,
        })
    }
}

impl GpuCaptureEncoder for SimulatedGpuCaptureEncoder {
    fn active_backend(&self) -> GpuVendorBackend {
        self.backend
    }

    fn start(&mut self, config: VideoPipelineConfig) -> Result<(), VideoCaptureError> {
        if config.target_render_hwnd == 0 {
            return Err(VideoCaptureError::InvalidTargetHwnd(0));
        }
        if config.width == 0 || config.height == 0 {
            return Err(VideoCaptureError::PipelineFailure(format!(
                "dimensões inválidas para vídeo: {}x{}",
                config.width, config.height
            )));
        }
        if config.target_fps == 0 || config.bitrate_kbps == 0 {
            return Err(VideoCaptureError::PipelineFailure(
                "target_fps e bitrate_kbps devem ser maiores que zero".into(),
            ));
        }

        self.config = Some(config);
        self.running = true;
        self.next_frame_id = 0;
        self.current_pts_us = 0;
        self.pending_force_idr = true;
        Ok(())
    }

    fn force_idr_keyframe(&mut self) -> Result<(), VideoCaptureError> {
        if !self.running {
            return Err(VideoCaptureError::PipelineFailure(
                "não é possível forçar IDR com o pipeline parado".into(),
            ));
        }
        self.pending_force_idr = true;
        Ok(())
    }

    fn update_bitrate(
        &mut self,
        bitrate_kbps: u32,
        target_fps: u8,
    ) -> Result<(), VideoCaptureError> {
        if !self.running {
            return Err(VideoCaptureError::PipelineFailure(
                "não é possível reconfigurar bitrate com o pipeline parado".into(),
            ));
        }
        if bitrate_kbps == 0 || target_fps == 0 {
            return Err(VideoCaptureError::PipelineFailure(
                "bitrate_kbps e target_fps devem ser maiores que zero".into(),
            ));
        }
        if let Some(cfg) = self.config.as_mut() {
            cfg.bitrate_kbps = bitrate_kbps;
            cfg.target_fps = target_fps;
            cfg.min_update_interval_us = 1_000_000 / target_fps as u64;
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), VideoCaptureError> {
        self.running = false;
        Ok(())
    }

    fn poll_encoded_frame(&mut self) -> Result<Option<EncodedVideoAccessUnit>, VideoCaptureError> {
        if !self.running {
            return Ok(None);
        }
        self.generate_next_frame().map(Some)
    }
}
