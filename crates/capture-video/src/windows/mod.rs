//! Implementações nativas Windows 11 (DXGI Multi-GPU, D3D11, WGC, NVENC e Media Foundation HW).

pub mod dxgi;
pub mod mf_encoder;
pub mod nvenc;
pub mod wgc;

use crate::VideoCaptureError;
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

pub use dxgi::{create_d3d11_device_for_adapter, enumerate_dxgi_adapters, D3d11GpuContext};
pub use mf_encoder::WindowsMfHwBackend;
pub use nvenc::{probe_nvenc_runtime, NvencBackend, NvencProbeResult};
pub use wgc::{CapturedD3d11Frame, WgcCaptureSession};

/// Guarda RAII para inicialização WinRT/COM em modo Multi-Threaded Apartment (MTA).
///
/// Caso a thread já esteja inicializada em STA (`RPC_E_CHANGED_MODE`), a guarda
/// evita chamar `RoUninitialize` no `Drop` para preservar o apartamento do chamador.
pub(crate) struct WinRtMtaGuard {
    should_uninitialize: bool,
}

impl WinRtMtaGuard {
    pub fn init() -> Result<Self, VideoCaptureError> {
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Ok(Self {
                should_uninitialize: true,
            }),
            Err(err) if err.code() == S_OK || err.code() == S_FALSE => Ok(Self {
                should_uninitialize: true,
            }),
            Err(err) if err.code() == RPC_E_CHANGED_MODE => Ok(Self {
                should_uninitialize: false,
            }),
            Err(err) => Err(VideoCaptureError::PipelineFailure(format!(
                "RoInitialize(RO_INIT_MULTITHREADED) falhou: {err}"
            ))),
        }
    }
}

impl Drop for WinRtMtaGuard {
    fn drop(&mut self) {
        if self.should_uninitialize {
            unsafe {
                RoUninitialize();
            }
        }
    }
}
