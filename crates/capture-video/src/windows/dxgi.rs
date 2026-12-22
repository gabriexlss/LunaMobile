//! Enumeração DXGI Multi-GPU e criação de `ID3D11Device` protegido para multithreading.

use crate::{select_backend_for_vendor, select_best_adapter, GpuAdapterInfo, VideoCaptureError};
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_ERROR_NOT_FOUND,
};

/// Contexto Direct3D 11 associado a um adaptador DXGI específico.
pub struct D3d11GpuContext {
    pub adapter: IDXGIAdapter1,
    pub adapter_info: GpuAdapterInfo,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub feature_level: D3D_FEATURE_LEVEL,
}

fn utf16_array_to_string(wide: &[u16]) -> String {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end]).trim().to_string()
}

/// Enumera todas as GPUs expostas pelo DXGI (`IDXGIFactory1::EnumAdapters1`).
pub fn enumerate_dxgi_adapters() -> Result<Vec<GpuAdapterInfo>, VideoCaptureError> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(|e| {
        VideoCaptureError::PipelineFailure(format!("CreateDXGIFactory1 falhou: {e}"))
    })?;

    let nvenc_available = crate::windows::nvenc::probe_nvenc_runtime().dll_loaded;
    let mut adapters = Vec::new();
    let mut index = 0u32;

    loop {
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Ok(a) => a,
            Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(err) => {
                return Err(VideoCaptureError::PipelineFailure(format!(
                    "IDXGIFactory1::EnumAdapters1({index}) falhou: {err}"
                )));
            }
        };

        let desc = unsafe { adapter.GetDesc1() }.map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "IDXGIAdapter1::GetDesc1({index}) falhou: {e}"
            ))
        })?;

        let is_software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
        let description = utf16_array_to_string(&desc.Description);
        let dedicated_video_memory_mb = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
        let recommended_backend =
            select_backend_for_vendor(desc.VendorId, is_software, nvenc_available);

        adapters.push(GpuAdapterInfo {
            adapter_index: index,
            vendor_id: desc.VendorId,
            device_id: desc.DeviceId,
            description,
            dedicated_video_memory_mb,
            is_software,
            recommended_backend,
        });

        index += 1;
    }

    Ok(adapters)
}

/// Cria um `ID3D11Device` no adaptador solicitado (ou no melhor adaptador de hardware DXGI),
/// habilitando `D3D11_CREATE_DEVICE_BGRA_SUPPORT` e `ID3D10Multithread::SetMultithreadProtected(true)`.
pub fn create_d3d11_device_for_adapter(
    preferred_adapter_index: Option<u32>,
) -> Result<D3d11GpuContext, VideoCaptureError> {
    let adapters = enumerate_dxgi_adapters()?;
    let chosen_info = if let Some(idx) = preferred_adapter_index {
        adapters
            .iter()
            .find(|a| a.adapter_index == idx)
            .cloned()
            .ok_or_else(|| {
                VideoCaptureError::PipelineFailure(format!(
                    "adaptador DXGI índice {idx} não encontrado"
                ))
            })?
    } else {
        select_best_adapter(&adapters).cloned().ok_or_else(|| {
            VideoCaptureError::PipelineFailure("nenhum adaptador DXGI encontrado no host".into())
        })?
    };

    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(|e| {
        VideoCaptureError::PipelineFailure(format!("CreateDXGIFactory1 falhou: {e}"))
    })?;

    let adapter = unsafe { factory.EnumAdapters1(chosen_info.adapter_index) }.map_err(|e| {
        VideoCaptureError::PipelineFailure(format!(
            "EnumAdapters1({}) falhou: {e}",
            chosen_info.adapter_index
        ))
    })?;

    let base_adapter: IDXGIAdapter = adapter.cast().map_err(|e| {
        VideoCaptureError::PipelineFailure(format!(
            "cast IDXGIAdapter1 -> IDXGIAdapter falhou: {e}"
        ))
    })?;

    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    let mut feature_level = D3D_FEATURE_LEVEL_11_0;

    // Tenta primeiro com BGRA + VIDEO_SUPPORT (necessário para encode DX11 em alguns drivers);
    // faz fallback para apenas BGRA_SUPPORT em adaptadores virtuais/WARP sem suporte a vídeo.
    let flags_with_video = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
    let create_res = unsafe {
        D3D11CreateDevice(
            &base_adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            flags_with_video,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut feature_level),
            Some(&mut context),
        )
    };

    if let Err(first_err) = create_res {
        tracing::debug!(
            gpu = %chosen_info.description,
            error = %first_err,
            "D3D11CreateDevice com VIDEO_SUPPORT falhou; tentando com D3D11_CREATE_DEVICE_BGRA_SUPPORT"
        );
        unsafe {
            D3D11CreateDevice(
                &base_adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut feature_level),
                Some(&mut context),
            )
        }
        .map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "D3D11CreateDevice falhou na GPU '{}': {e}",
                chosen_info.description
            ))
        })?;
    }

    let device = device.ok_or_else(|| {
        VideoCaptureError::PipelineFailure("D3D11CreateDevice retornou device nulo".into())
    })?;
    let context = context.ok_or_else(|| {
        VideoCaptureError::PipelineFailure("D3D11CreateDevice retornou context nulo".into())
    })?;

    // Protege acesso concorrente entre captura WGC (FreeThreaded) e encode HW (NVENC / Media Foundation).
    let multithread: ID3D10Multithread = device.cast().map_err(|e| {
        VideoCaptureError::PipelineFailure(format!(
            "falha ao obter ID3D10Multithread do ID3D11Device: {e}"
        ))
    })?;
    let _ = unsafe { multithread.SetMultithreadProtected(true) };

    tracing::info!(
        adapter_index = chosen_info.adapter_index,
        vendor_id = format_args!("0x{:04X}", chosen_info.vendor_id),
        gpu = %chosen_info.description,
        vram_mb = chosen_info.dedicated_video_memory_mb,
        backend = ?chosen_info.recommended_backend,
        "ID3D11Device inicializado com BGRA + MultithreadProtected"
    );

    Ok(D3d11GpuContext {
        adapter,
        adapter_info: chosen_info,
        device,
        context,
        feature_level,
    })
}
