//! Captura Direct3D 11 via `Windows.Graphics.Capture` (`render_wnd` -> `ID3D11Texture2D`).
//!
//! Usa `IGraphicsCaptureItemInterop::CreateForWindow`, `Direct3D11CaptureFramePool::CreateFreeThreaded`,
//! desativa a borda amarela (`SetIsBorderRequired(false)`) e o cursor (`SetIsCursorCaptureEnabled(false)`),
//! e aplica `SetMinUpdateInterval(TimeSpan)` para destravar 120–144 Hz no Windows 11 24H2+.

use crate::{VideoCaptureError, VideoPipelineConfig};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::{IInspectable, Interface, Ref};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

/// Quadro D3D11 recém-capturado na VRAM da GPU.
pub struct CapturedD3d11Frame {
    pub texture: ID3D11Texture2D,
    pub width: i32,
    pub height: i32,
    pub system_relative_time_100ns: i64,
}

/// Converte microssegundos (`min_update_interval_us`) em ticks de 100 ns para `Windows::Foundation::TimeSpan`.
pub fn micros_to_winrt_timespan(interval_us: u64) -> TimeSpan {
    let ticks = interval_us.saturating_mul(10).min(i64::MAX as u64) as i64;
    TimeSpan { Duration: ticks }
}

/// Sessão ativa de captura `Windows.Graphics.Capture` em cima de um `HWND`.
pub struct WgcCaptureSession {
    winrt_device: IDirect3DDevice,
    _item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    frame_arrived_token: i64,
    frame_ready_flag: Arc<AtomicBool>,
    last_size: SizeInt32,
    closed: bool,
}

impl WgcCaptureSession {
    /// Cria e inicia a captura D3D11 para `config.target_render_hwnd`.
    pub fn start_for_window(
        d3d_device: &ID3D11Device,
        config: &VideoPipelineConfig,
    ) -> Result<Self, VideoCaptureError> {
        if config.target_render_hwnd == 0 {
            return Err(VideoCaptureError::InvalidTargetHwnd(0));
        }

        let dxgi_device: IDXGIDevice = d3d_device.cast().map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "cast ID3D11Device -> IDXGIDevice falhou: {e}"
            ))
        })?;

        let inspectable =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }.map_err(|e| {
                VideoCaptureError::PipelineFailure(format!(
                    "CreateDirect3D11DeviceFromDXGIDevice falhou: {e}"
                ))
            })?;
        let winrt_device: IDirect3DDevice = inspectable.cast().map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "cast para IDirect3DDevice WinRT falhou: {e}"
            ))
        })?;

        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| {
                VideoCaptureError::PipelineFailure(format!(
                    "factory IGraphicsCaptureItemInterop falhou: {e}"
                ))
            })?;

        let hwnd = HWND(config.target_render_hwnd as *mut c_void);
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForWindow(hwnd) }.map_err(|err| {
                tracing::warn!(
                    hwnd = format_args!("0x{:X}", config.target_render_hwnd),
                    error = %err,
                    "IGraphicsCaptureItemInterop::CreateForWindow falhou"
                );
                VideoCaptureError::InvalidTargetHwnd(config.target_render_hwnd)
            })?;

        let item_size = item.Size().unwrap_or(SizeInt32 {
            Width: config.width as i32,
            Height: config.height as i32,
        });
        let capture_size = SizeInt32 {
            Width: if item_size.Width > 0 {
                item_size.Width
            } else {
                config.width.max(1) as i32
            },
            Height: if item_size.Height > 0 {
                item_size.Height
            } else {
                config.height.max(1) as i32
            },
        };

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            capture_size,
        )
        .map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "Direct3D11CaptureFramePool::CreateFreeThreaded falhou: {e}"
            ))
        })?;

        let session = frame_pool.CreateCaptureSession(&item).map_err(|e| {
            VideoCaptureError::PipelineFailure(format!("CreateCaptureSession falhou: {e}"))
        })?;

        // Desativa borda amarela e cursor do Windows quando suportado pela versão do SO.
        if let Err(err) = session.SetIsBorderRequired(false) {
            tracing::debug!(
                error = %err,
                "SetIsBorderRequired(false) não suportado ou negado neste build do Windows"
            );
        }
        if let Err(err) = session.SetIsCursorCaptureEnabled(false) {
            tracing::debug!(
                error = %err,
                "SetIsCursorCaptureEnabled(false) não suportado neste build do Windows"
            );
        }

        // Destrava 120–144 Hz no Windows 11 24H2+ via IGraphicsCaptureSession5::MinUpdateInterval.
        apply_min_update_interval(&session, config.min_update_interval_us);

        let frame_ready_flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&frame_ready_flag);
        let handler = TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
            move |_pool: Ref<'_, Direct3D11CaptureFramePool>, _args: Ref<'_, IInspectable>| {
                flag_clone.store(true, Ordering::Release);
                Ok(())
            },
        );
        let frame_arrived_token = frame_pool.FrameArrived(&handler).map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "Direct3D11CaptureFramePool::FrameArrived falhou: {e}"
            ))
        })?;

        session.StartCapture().map_err(|e| {
            let _ = frame_pool.RemoveFrameArrived(frame_arrived_token);
            VideoCaptureError::PipelineFailure(format!(
                "GraphicsCaptureSession::StartCapture falhou: {e}"
            ))
        })?;

        tracing::info!(
            hwnd = format_args!("0x{:X}", config.target_render_hwnd),
            width = capture_size.Width,
            height = capture_size.Height,
            min_update_interval_us = config.min_update_interval_us,
            "Sessão Windows.Graphics.Capture D3D11 iniciada"
        );

        Ok(Self {
            winrt_device,
            _item: item,
            frame_pool,
            session,
            frame_arrived_token,
            frame_ready_flag,
            last_size: capture_size,
            closed: false,
        })
    }

    /// Atualiza `MinUpdateInterval` dinamicamente ao alterar o FPS alvo em tempo de execução.
    pub fn set_min_update_interval_us(&self, interval_us: u64) {
        apply_min_update_interval(&self.session, interval_us);
    }

    /// Indica se o callback `FrameArrived` sinalizou novos quadros no pool.
    pub fn has_pending_frame(&self) -> bool {
        self.frame_ready_flag.load(Ordering::Acquire)
    }

    /// Retira o próximo quadro D3D11 disponível do pool (sem bloquear) e recria o pool se a janela redimensionar.
    pub fn try_acquire_next_frame(
        &mut self,
    ) -> Result<Option<CapturedD3d11Frame>, VideoCaptureError> {
        self.frame_ready_flag.store(false, Ordering::Release);

        let frame = match self.frame_pool.TryGetNextFrame() {
            Ok(frame) => frame,
            Err(_) => return Ok(None),
        };

        let content_size = frame.ContentSize().unwrap_or(self.last_size);
        if content_size.Width > 0
            && content_size.Height > 0
            && (content_size.Width != self.last_size.Width
                || content_size.Height != self.last_size.Height)
        {
            self.last_size = content_size;
            let _ = self.frame_pool.Recreate(
                &self.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                content_size,
            );
        }

        let surface = frame.Surface().map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "Direct3D11CaptureFrame::Surface falhou: {e}"
            ))
        })?;

        let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "cast para IDirect3DDxgiInterfaceAccess falhou: {e}"
            ))
        })?;

        let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "IDirect3DDxgiInterfaceAccess::GetInterface<ID3D11Texture2D> falhou: {e}"
            ))
        })?;

        let system_relative_time_100ns = frame
            .SystemRelativeTime()
            .map(|ts| ts.Duration)
            .unwrap_or(0);

        let _ = frame.Close();

        Ok(Some(CapturedD3d11Frame {
            texture,
            width: content_size.Width,
            height: content_size.Height,
            system_relative_time_100ns,
        }))
    }

    /// Encerra a sessão de captura e libera os recursos WGC de forma determinística.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let _ = self.frame_pool.RemoveFrameArrived(self.frame_arrived_token);
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

impl Drop for WgcCaptureSession {
    fn drop(&mut self) {
        self.close();
    }
}

fn apply_min_update_interval(session: &GraphicsCaptureSession, min_update_interval_us: u64) {
    let ts = micros_to_winrt_timespan(min_update_interval_us);
    if let Err(err) = session.SetMinUpdateInterval(ts) {
        tracing::debug!(
            min_update_interval_us,
            ticks_100ns = ts.Duration,
            error = %err,
            "SetMinUpdateInterval indisponível (requer Windows 11 24H2+); mantendo cadência padrão WGC"
        );
    }
}
