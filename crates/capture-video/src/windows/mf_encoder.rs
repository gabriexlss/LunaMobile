//! Backend Universal Windows 11 de codificação de vídeo por hardware via Media Foundation (`WindowsMfHwBackend`).
//!
//! Suporta AMD Radeon VCN, Intel QuickSync/Arc e fallback de GPUs NVIDIA utilizando:
//! - `MFStartup` / `MFShutdown` (RAII)
//! - `MFCreateDXGIDeviceManager` + `IMFDXGIDeviceManager::ResetDevice`
//! - `MFTEnumEx` (`MFT_CATEGORY_VIDEO_ENCODER`, `MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER`)
//! - `ICodecAPI`: `CODECAPI_AVLowLatencyMode`, CBR bitrate (`CODECAPI_AVEncCommonMeanBitRate`), e `CODECAPI_AVEncVideoForceKeyFrame`
//! - Extração de `EncodedVideoAccessUnit` com flags `is_keyframe` e `is_codec_config` (SPS/PPS/VPS).

use crate::annexb::inspect_annex_b;
use crate::windows::dxgi::{create_d3d11_device_for_adapter, D3d11GpuContext};
use crate::windows::wgc::WgcCaptureSession;
use crate::windows::WinRtMtaGuard;
use crate::{
    EncodedVideoAccessUnit, GpuCaptureEncoder, GpuVendorBackend, VideoCaptureError,
    VideoPipelineConfig,
};
use bytes::Bytes;
use luna_protocol::VideoCodecId;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncVideoForceKeyFrame,
    CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFDXGIDeviceManager, IMFMediaType,
    IMFSample, IMFTransform, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFSampleExtension_CleanPoint, MFShutdown, MFStartup, MFTEnumEx, MFVideoFormat_ARGB32,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoFormat_RGB32,
    MFVideoInterlace_Progressive, MFSTARTUP_NOSOCKET, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

/// Guarda RAII para o ciclo de vida do Media Foundation na thread do encoder.
pub(crate) struct MfSessionGuard;

impl MfSessionGuard {
    pub fn startup() -> Result<Self, VideoCaptureError> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
            .map_err(|e| VideoCaptureError::PipelineFailure(format!("MFStartup falhou: {e}")))?;
        Ok(Self)
    }
}

impl Drop for MfSessionGuard {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

/// Núcleo Media Foundation Hardware MFT vinculado a um `ID3D11Device` via `IMFDXGIDeviceManager`.
pub struct MfHardwareEncoderCore {
    _mf_guard: MfSessionGuard,
    _dxgi_manager: IMFDXGIDeviceManager,
    transform: IMFTransform,
    codec_api: Option<ICodecAPI>,
    codec: VideoCodecId,
    provides_samples: bool,
    min_output_buffer_size: u32,
    frame_counter: u32,
    width: u16,
    height: u16,
    target_fps: u8,
}

impl MfHardwareEncoderCore {
    /// Inicializa o DXGI Device Manager, descobre o MFT de hardware via `MFTEnumEx` e ativa Low-Latency + CBR.
    pub fn new(
        d3d_device: &ID3D11Device,
        config: &VideoPipelineConfig,
    ) -> Result<Self, VideoCaptureError> {
        let mf_guard = MfSessionGuard::startup()?;

        let mut reset_token = 0u32;
        let mut manager_opt: Option<IMFDXGIDeviceManager> = None;
        unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut manager_opt) }.map_err(|e| {
            VideoCaptureError::PipelineFailure(format!("MFCreateDXGIDeviceManager falhou: {e}"))
        })?;
        let dxgi_manager = manager_opt.ok_or_else(|| {
            VideoCaptureError::PipelineFailure(
                "MFCreateDXGIDeviceManager retornou ponteiro nulo".into(),
            )
        })?;

        unsafe { dxgi_manager.ResetDevice(d3d_device, reset_token) }.map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "IMFDXGIDeviceManager::ResetDevice falhou: {e}"
            ))
        })?;

        let transform = discover_and_activate_hw_mft(config.codec)?;

        // MFTs de hardware assíncronos exigem desbloqueio explícito antes de configurar streams.
        if let Ok(attrs) = unsafe { transform.GetAttributes() } {
            let is_async = unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0);
            if is_async != 0 {
                let _ = unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) };
            }
        }

        // Vincula o IMFDXGIDeviceManager ao MFT para permitir texturas D3D11 zero-copy na VRAM.
        let manager_raw = dxgi_manager.as_raw() as usize;
        if let Err(err) =
            unsafe { transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager_raw) }
        {
            tracing::debug!(
                error = %err,
                "MFT_MESSAGE_SET_D3D_MANAGER rejeitado pelo MFT; continuando com negociação padrão"
            );
        }

        let codec_api: Option<ICodecAPI> = transform.cast().ok();
        if let Some(api) = &codec_api {
            configure_codec_api_low_latency(api, config.bitrate_kbps);
        }

        configure_mft_media_types(&transform, config)?;

        unsafe {
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }

        let out_info = unsafe { transform.GetOutputStreamInfo(0) }.unwrap_or_default();
        let provides_samples = (out_info.dwFlags
            & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32
                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32))
            != 0;
        let min_output_buffer_size = out_info.cbSize.max(512 * 1024);

        Ok(Self {
            _mf_guard: mf_guard,
            _dxgi_manager: dxgi_manager,
            transform,
            codec_api,
            codec: config.codec,
            provides_samples,
            min_output_buffer_size,
            frame_counter: 0,
            width: config.width,
            height: config.height,
            target_fps: config.target_fps.max(1),
        })
    }

    /// Solicita um keyframe IDR imediato via `CODECAPI_AVEncVideoForceKeyFrame`.
    pub fn force_idr_keyframe(&self) -> Result<(), VideoCaptureError> {
        let Some(api) = &self.codec_api else {
            return Err(VideoCaptureError::PipelineFailure(
                "ICodecAPI não suportado pelo MFT de hardware ativo".into(),
            ));
        };
        let val = VARIANT::from(1u32);
        unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &val) }.map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "ICodecAPI::SetValue(CODECAPI_AVEncVideoForceKeyFrame) falhou: {e}"
            ))
        })
    }

    /// Reconfigura bitrate CBR (`CODECAPI_AVEncCommonMeanBitRate`) e taxa de quadros alvo.
    pub fn update_bitrate(
        &mut self,
        bitrate_kbps: u32,
        target_fps: u8,
    ) -> Result<(), VideoCaptureError> {
        if bitrate_kbps == 0 || target_fps == 0 {
            return Err(VideoCaptureError::PipelineFailure(
                "bitrate_kbps e target_fps devem ser maiores que zero".into(),
            ));
        }
        self.target_fps = target_fps;

        if let Some(api) = &self.codec_api {
            let bitrate_bps = bitrate_kbps.saturating_mul(1000);
            let val = VARIANT::from(bitrate_bps);
            unsafe { api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &val) }.map_err(|e| {
                VideoCaptureError::PipelineFailure(format!(
                    "ICodecAPI::SetValue(CODECAPI_AVEncCommonMeanBitRate) falhou: {e}"
                ))
            })?;
        }
        Ok(())
    }

    /// Submete uma textura `ID3D11Texture2D` da captura WGC como `IMFSample` para o encoder HW.
    pub fn submit_d3d11_texture(
        &self,
        texture: &ID3D11Texture2D,
        pts_100ns: i64,
    ) -> Result<(), VideoCaptureError> {
        let buffer = unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false) }
            .map_err(|e| {
                VideoCaptureError::PipelineFailure(format!("MFCreateDXGISurfaceBuffer falhou: {e}"))
            })?;

        let sample: IMFSample = unsafe { MFCreateSample() }.map_err(|e| {
            VideoCaptureError::PipelineFailure(format!("MFCreateSample falhou: {e}"))
        })?;

        let duration_100ns = 10_000_000i64 / self.target_fps.max(1) as i64;
        unsafe {
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts_100ns)?;
            sample.SetSampleDuration(duration_100ns)?;
            self.transform.ProcessInput(0, &sample, 0)?;
        }
        Ok(())
    }

    /// Drena um `EncodedVideoAccessUnit` do MFT de hardware (retorna `Ok(None)` quando precisa mais entrada).
    pub fn poll_output_access_unit(
        &mut self,
    ) -> Result<Option<EncodedVideoAccessUnit>, VideoCaptureError> {
        let allocated_sample = if self.provides_samples {
            None
        } else {
            let sample = unsafe { MFCreateSample() }.map_err(|e| {
                VideoCaptureError::PipelineFailure(format!("MFCreateSample (saída) falhou: {e}"))
            })?;
            let buf =
                unsafe { MFCreateMemoryBuffer(self.min_output_buffer_size) }.map_err(|e| {
                    VideoCaptureError::PipelineFailure(format!(
                        "MFCreateMemoryBuffer (saída) falhou: {e}"
                    ))
                })?;
            unsafe {
                sample.AddBuffer(&buf)?;
            }
            Some(sample)
        };

        let mut output_buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(allocated_sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;

        let res = unsafe {
            self.transform
                .ProcessOutput(0, &mut output_buffers, &mut status)
        };

        // Recupera propriedade dos `ManuallyDrop` para nunca vazar referências COM.
        let out_sample = unsafe { ManuallyDrop::take(&mut output_buffers[0].pSample) };
        let _out_events = unsafe { ManuallyDrop::take(&mut output_buffers[0].pEvents) };

        match res {
            Ok(()) => {}
            Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // Reaplica tipo de saída quando o driver negocia novo formato de saída.
                if let Ok(new_type) = unsafe { self.transform.GetOutputAvailableType(0, 0) } {
                    let _ = unsafe { self.transform.SetOutputType(0, &new_type, 0) };
                }
                return Ok(None);
            }
            Err(err) => {
                return Err(VideoCaptureError::PipelineFailure(format!(
                    "IMFTransform::ProcessOutput falhou: {err}"
                )));
            }
        }

        let Some(sample) = out_sample else {
            return Ok(None);
        };

        let contiguous = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|e| {
            VideoCaptureError::PipelineFailure(format!("ConvertToContiguousBuffer falhou: {e}"))
        })?;

        let mut raw_ptr: *mut u8 = std::ptr::null_mut();
        let mut current_len = 0u32;
        unsafe {
            contiguous.Lock(&mut raw_ptr, None, Some(&mut current_len))?;
        }
        let bytes = if !raw_ptr.is_null() && current_len > 0 {
            let slice = unsafe { std::slice::from_raw_parts(raw_ptr, current_len as usize) };
            Bytes::copy_from_slice(slice)
        } else {
            Bytes::new()
        };
        let _ = unsafe { contiguous.Unlock() };

        let clean_point = unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) }.unwrap_or(0);
        let pts_100ns = unsafe { sample.GetSampleTime() }.unwrap_or(0);
        let pts_us = (pts_100ns.max(0) as u64) / 10;

        let inspection = inspect_annex_b(self.codec, &bytes);
        let is_keyframe = clean_point != 0 || inspection.has_idr;
        let is_codec_config = inspection.has_codec_config;

        let frame_id = self.frame_counter;
        self.frame_counter = self.frame_counter.wrapping_add(1);

        let _ = (self.width, self.height);

        Ok(Some(EncodedVideoAccessUnit {
            frame_id,
            pts_us,
            is_keyframe,
            is_codec_config,
            data: bytes,
        }))
    }

    pub fn flush_and_drain(&self) {
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) };
    }
}

impl Drop for MfHardwareEncoderCore {
    fn drop(&mut self) {
        self.flush_and_drain();
    }
}

/// Descobre um encoder MFT de hardware H.264 ou HEVC via `MFTEnumEx` e ativa a primeira instância válida.
fn discover_and_activate_hw_mft(codec: VideoCodecId) -> Result<IMFTransform, VideoCaptureError> {
    let subtype = match codec {
        VideoCodecId::H264 => MFVideoFormat_H264,
        VideoCodecId::Hevc => MFVideoFormat_HEVC,
    };

    let output_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };

    let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut activate_count = 0u32;

    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&output_type),
            &mut activates_ptr,
            &mut activate_count,
        )
    }
    .map_err(|e| VideoCaptureError::PipelineFailure(format!("MFTEnumEx(HARDWARE) falhou: {e}")))?;

    if activates_ptr.is_null() || activate_count == 0 {
        if !activates_ptr.is_null() {
            unsafe { CoTaskMemFree(Some(activates_ptr as *const c_void)) };
        }
        return Err(VideoCaptureError::NoHardwareEncoderAvailable(codec));
    }

    // Retira propriedade de todos os `IMFActivate` antes de liberar o array COM com `CoTaskMemFree`.
    let mut activates = Vec::with_capacity(activate_count as usize);
    for idx in 0..(activate_count as usize) {
        let slot = unsafe { activates_ptr.add(idx) };
        if let Some(act) = unsafe { (*slot).take() } {
            activates.push(act);
        }
    }
    unsafe { CoTaskMemFree(Some(activates_ptr as *const c_void)) };

    for activate in &activates {
        match unsafe { activate.ActivateObject::<IMFTransform>() } {
            Ok(transform) => return Ok(transform),
            Err(err) => {
                tracing::debug!(error = %err, "IMFActivate::ActivateObject falhou; tentando próximo MFT HW");
            }
        }
    }

    Err(VideoCaptureError::NoHardwareEncoderAvailable(codec))
}

fn configure_codec_api_low_latency(api: &ICodecAPI, bitrate_kbps: u32) {
    let low_latency = VARIANT::from(true);
    if let Err(err) = unsafe { api.SetValue(&CODECAPI_AVLowLatencyMode, &low_latency) } {
        tracing::debug!(error = %err, "CODECAPI_AVLowLatencyMode não aceito pelo driver MFT");
    }

    let cbr_mode = VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32);
    if let Err(err) = unsafe { api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &cbr_mode) } {
        tracing::debug!(error = %err, "CODECAPI_AVEncCommonRateControlMode(CBR) não aceito");
    }

    let bitrate_bps = VARIANT::from(bitrate_kbps.saturating_mul(1000));
    if let Err(err) = unsafe { api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &bitrate_bps) } {
        tracing::debug!(error = %err, "CODECAPI_AVEncCommonMeanBitRate não aceito");
    }
}

fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn configure_mft_media_types(
    transform: &IMFTransform,
    config: &VideoPipelineConfig,
) -> Result<(), VideoCaptureError> {
    let subtype = match config.codec {
        VideoCodecId::H264 => MFVideoFormat_H264,
        VideoCodecId::Hevc => MFVideoFormat_HEVC,
    };

    let output_type: IMFMediaType = unsafe { MFCreateMediaType() }.map_err(|e| {
        VideoCaptureError::PipelineFailure(format!("MFCreateMediaType(output) falhou: {e}"))
    })?;
    let frame_size = pack_u32_pair(config.width as u32, config.height as u32);
    let frame_rate = pack_u32_pair(config.target_fps.max(1) as u32, 1);
    let bitrate_bps = config.bitrate_kbps.saturating_mul(1000);

    unsafe {
        output_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        output_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        output_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
        output_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
        output_type.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
        output_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        transform.SetOutputType(0, &output_type, 0)?;
    }

    // Negocia o tipo de entrada preferindo NV12 / ARGB32 / RGB32 suportado pelo MFT.
    let preferred_inputs: [GUID; 3] = [
        MFVideoFormat_NV12,
        MFVideoFormat_ARGB32,
        MFVideoFormat_RGB32,
    ];
    let mut selected_input: Option<IMFMediaType> = None;

    for target_fmt in preferred_inputs {
        let mut idx = 0u32;
        while let Ok(candidate) = unsafe { transform.GetInputAvailableType(0, idx) } {
            if let Ok(fmt) = unsafe { candidate.GetGUID(&MF_MT_SUBTYPE) } {
                if fmt == target_fmt {
                    selected_input = Some(candidate);
                    break;
                }
            }
            idx += 1;
        }
        if selected_input.is_some() {
            break;
        }
    }

    let input_type = match selected_input {
        Some(t) => t,
        None => {
            let t = unsafe { MFCreateMediaType() }.map_err(|e| {
                VideoCaptureError::PipelineFailure(format!("MFCreateMediaType(input) falhou: {e}"))
            })?;
            unsafe {
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            }
            t
        }
    };

    unsafe {
        input_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
        input_type.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
        input_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        transform.SetInputType(0, &input_type, 0)?;
    }

    Ok(())
}

impl From<windows::core::Error> for VideoCaptureError {
    fn from(err: windows::core::Error) -> Self {
        Self::PipelineFailure(err.to_string())
    }
}

enum WorkerCommand {
    ForceIdr(Sender<Result<(), VideoCaptureError>>),
    UpdateBitrate {
        bitrate_kbps: u32,
        target_fps: u8,
        reply: Sender<Result<(), VideoCaptureError>>,
    },
    Stop(Sender<()>),
}

struct RunningWorker {
    cmd_tx: Sender<WorkerCommand>,
    frame_rx: Receiver<EncodedVideoAccessUnit>,
    join_handle: Option<JoinHandle<()>>,
}

/// Backend completo de captura WGC + encode Media Foundation HW executando em thread MTA dedicada.
pub struct WindowsMfHwBackend {
    backend_kind: GpuVendorBackend,
    preferred_adapter_index: Option<u32>,
    worker: Mutex<Option<RunningWorker>>,
}

impl WindowsMfHwBackend {
    pub fn new(backend_kind: GpuVendorBackend, preferred_adapter_index: Option<u32>) -> Self {
        Self {
            backend_kind,
            preferred_adapter_index,
            worker: Mutex::new(None),
        }
    }

    /// Cria um backend Media Foundation HW para GPUs AMD Radeon VCN.
    pub fn for_amd(adapter_index: Option<u32>) -> Self {
        Self::new(GpuVendorBackend::AmdMediaFoundationHw, adapter_index)
    }

    /// Cria um backend Media Foundation HW para GPUs Intel QuickSync / Arc.
    pub fn for_intel(adapter_index: Option<u32>) -> Self {
        Self::new(GpuVendorBackend::IntelMediaFoundationHw, adapter_index)
    }
}

impl GpuCaptureEncoder for WindowsMfHwBackend {
    fn active_backend(&self) -> GpuVendorBackend {
        self.backend_kind
    }

    fn start(&mut self, config: VideoPipelineConfig) -> Result<(), VideoCaptureError> {
        if config.target_render_hwnd == 0 {
            return Err(VideoCaptureError::InvalidTargetHwnd(0));
        }

        self.stop()?;

        let (init_tx, init_rx) = mpsc::channel::<Result<GpuVendorBackend, VideoCaptureError>>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
        let (frame_tx, frame_rx) = mpsc::sync_channel::<EncodedVideoAccessUnit>(8);
        let preferred_adapter = self.preferred_adapter_index;
        let fallback_kind = self.backend_kind;

        let handle = thread::Builder::new()
            .name("luna-mf-hw-encoder".into())
            .spawn(move || {
                run_mf_worker_loop(
                    preferred_adapter,
                    fallback_kind,
                    config,
                    init_tx,
                    cmd_rx,
                    frame_tx,
                );
            })
            .map_err(|e| {
                VideoCaptureError::PipelineFailure(format!(
                    "falha ao criar thread do WindowsMfHwBackend: {e}"
                ))
            })?;

        match init_rx.recv() {
            Ok(Ok(detected_kind)) => {
                self.backend_kind = detected_kind;
                let mut guard = self.worker.lock().map_err(|_| {
                    VideoCaptureError::PipelineFailure(
                        "mutex do WindowsMfHwBackend corrompido".into(),
                    )
                })?;
                *guard = Some(RunningWorker {
                    cmd_tx,
                    frame_rx,
                    join_handle: Some(handle),
                });
                Ok(())
            }
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(VideoCaptureError::PipelineFailure(
                    "thread do WindowsMfHwBackend encerrou durante inicialização".into(),
                ))
            }
        }
    }

    fn force_idr_keyframe(&mut self) -> Result<(), VideoCaptureError> {
        let guard = self.worker.lock().map_err(|_| {
            VideoCaptureError::PipelineFailure("mutex do WindowsMfHwBackend corrompido".into())
        })?;
        let Some(worker) = guard.as_ref() else {
            return Err(VideoCaptureError::PipelineFailure(
                "WindowsMfHwBackend não está em execução".into(),
            ));
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        worker
            .cmd_tx
            .send(WorkerCommand::ForceIdr(reply_tx))
            .map_err(|_| {
                VideoCaptureError::PipelineFailure("worker Media Foundation indisponível".into())
            })?;
        reply_rx.recv().map_err(|_| {
            VideoCaptureError::PipelineFailure(
                "worker Media Foundation encerrou sem responder force_idr_keyframe".into(),
            )
        })?
    }

    fn update_bitrate(
        &mut self,
        bitrate_kbps: u32,
        target_fps: u8,
    ) -> Result<(), VideoCaptureError> {
        let guard = self.worker.lock().map_err(|_| {
            VideoCaptureError::PipelineFailure("mutex do WindowsMfHwBackend corrompido".into())
        })?;
        let Some(worker) = guard.as_ref() else {
            return Err(VideoCaptureError::PipelineFailure(
                "WindowsMfHwBackend não está em execução".into(),
            ));
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        worker
            .cmd_tx
            .send(WorkerCommand::UpdateBitrate {
                bitrate_kbps,
                target_fps,
                reply: reply_tx,
            })
            .map_err(|_| {
                VideoCaptureError::PipelineFailure("worker Media Foundation indisponível".into())
            })?;
        reply_rx.recv().map_err(|_| {
            VideoCaptureError::PipelineFailure(
                "worker Media Foundation encerrou sem responder update_bitrate".into(),
            )
        })?
    }

    fn stop(&mut self) -> Result<(), VideoCaptureError> {
        let existing = {
            let mut guard = self.worker.lock().map_err(|_| {
                VideoCaptureError::PipelineFailure("mutex do WindowsMfHwBackend corrompido".into())
            })?;
            guard.take()
        };

        if let Some(mut worker) = existing {
            let (ack_tx, ack_rx) = mpsc::channel();
            let _ = worker.cmd_tx.send(WorkerCommand::Stop(ack_tx));
            let _ = ack_rx.recv_timeout(Duration::from_secs(2));
            if let Some(handle) = worker.join_handle.take() {
                let _ = handle.join();
            }
        }
        Ok(())
    }

    fn poll_encoded_frame(&mut self) -> Result<Option<EncodedVideoAccessUnit>, VideoCaptureError> {
        let guard = self.worker.lock().map_err(|_| {
            VideoCaptureError::PipelineFailure("mutex do WindowsMfHwBackend corrompido".into())
        })?;
        let Some(worker) = guard.as_ref() else {
            return Ok(None);
        };
        match worker.frame_rx.try_recv() {
            Ok(au) => Ok(Some(au)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(VideoCaptureError::PipelineFailure(
                "canal de frames do WindowsMfHwBackend encerrado".into(),
            )),
        }
    }
}

impl Drop for WindowsMfHwBackend {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn run_mf_worker_loop(
    preferred_adapter: Option<u32>,
    fallback_kind: GpuVendorBackend,
    config: VideoPipelineConfig,
    init_tx: Sender<Result<GpuVendorBackend, VideoCaptureError>>,
    cmd_rx: Receiver<WorkerCommand>,
    frame_tx: SyncSender<EncodedVideoAccessUnit>,
) {
    let _winrt_guard = match WinRtMtaGuard::init() {
        Ok(g) => g,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };

    let d3d_ctx: D3d11GpuContext = match create_d3d11_device_for_adapter(preferred_adapter) {
        Ok(ctx) => ctx,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };

    let mut encoder = match MfHardwareEncoderCore::new(&d3d_ctx.device, &config) {
        Ok(enc) => enc,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };

    let mut wgc = match WgcCaptureSession::start_for_window(&d3d_ctx.device, &config) {
        Ok(session) => session,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };

    let effective_kind = match d3d_ctx.adapter_info.recommended_backend {
        GpuVendorBackend::NvidiaNvenc => fallback_kind,
        other => other,
    };
    let _ = init_tx.send(Ok(effective_kind));

    loop {
        match cmd_rx.try_recv() {
            Ok(WorkerCommand::ForceIdr(reply)) => {
                let _ = reply.send(encoder.force_idr_keyframe());
            }
            Ok(WorkerCommand::UpdateBitrate {
                bitrate_kbps,
                target_fps,
                reply,
            }) => {
                let res = encoder.update_bitrate(bitrate_kbps, target_fps);
                if res.is_ok() {
                    let interval_us = 1_000_000u64 / target_fps.max(1) as u64;
                    wgc.set_min_update_interval_us(interval_us);
                }
                let _ = reply.send(res);
            }
            Ok(WorkerCommand::Stop(ack)) => {
                wgc.close();
                encoder.flush_and_drain();
                let _ = ack.send(());
                break;
            }
            Err(TryRecvError::Disconnected) => {
                wgc.close();
                encoder.flush_and_drain();
                break;
            }
            Err(TryRecvError::Empty) => {}
        }

        if wgc.has_pending_frame() {
            match wgc.try_acquire_next_frame() {
                Ok(Some(captured)) => {
                    if let Err(err) = encoder.submit_d3d11_texture(
                        &captured.texture,
                        captured.system_relative_time_100ns,
                    ) {
                        tracing::debug!(error = %err, "Falha transitória ao enviar textura D3D11 ao MFT");
                    }
                    while let Ok(Some(au)) = encoder.poll_output_access_unit() {
                        // Drop silencioso se o consumidor não drenou (evita backpressure/latência acumulada).
                        let _ = frame_tx.try_send(au);
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::debug!(error = %err, "Erro ao adquirir quadro WGC");
                }
            }
        } else {
            thread::sleep(Duration::from_millis(1));
        }
    }
}
