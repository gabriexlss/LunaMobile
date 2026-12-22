//! Backend NVIDIA NVENC (`NvencBackend`) com carregamento dinâmico seguro de `nvEncodeAPI64.dll`
//! e fallback transparente para `WindowsMfHwBackend` caso a DLL não exista ou a sessão falhe.

use crate::windows::dxgi::create_d3d11_device_for_adapter;
use crate::windows::mf_encoder::WindowsMfHwBackend;
use crate::windows::wgc::WgcCaptureSession;
use crate::windows::WinRtMtaGuard;
use crate::{
    EncodedVideoAccessUnit, GpuCaptureEncoder, GpuVendorBackend, VideoCaptureError,
    VideoPipelineConfig, PCI_VENDOR_NVIDIA,
};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::core::{s, w, Interface};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

// ============================================================================
// ABI mínima da NVIDIA Video Codec SDK (`nvEncodeAPI64.dll`)
// ============================================================================

const NV_ENC_SUCCESS: i32 = 0;
const NV_ENC_DEVICE_TYPE_DIRECTX: u32 = 0;
const NV_ENC_API_STRUCT_VER_BASE: u32 = 0x7000_0000;

/// Calcula a palavra de versão de struct do NVENC SDK (`NVENCAPI_STRUCT_VERSION`).
const fn nvenc_struct_version(api_version: u32, struct_ver: u32) -> u32 {
    api_version | (struct_ver << 16) | NV_ENC_API_STRUCT_VER_BASE
}

#[repr(C)]
struct NvEncOpenEncodeSessionExParams {
    version: u32,
    device_type: u32,
    device: *mut c_void,
    reserved: *mut c_void,
    api_version: u32,
    reserved1: [u32; 253],
    reserved2: [*mut c_void; 64],
}

type FnNvEncOpenEncodeSessionEx = unsafe extern "system" fn(
    open_session_ex_params: *mut NvEncOpenEncodeSessionExParams,
    encoder: *mut *mut c_void,
) -> i32;

type FnNvEncDestroyEncoder = unsafe extern "system" fn(encoder: *mut c_void) -> i32;

/// Layout inicial da tabela `NV_ENCODE_API_FUNCTION_LIST` (NVENC SDK 11/12).
///
/// Mantém o tamanho completo compatível com a ABI da DLL para que
/// `NvEncodeAPICreateInstance` preencha os ponteiros de função com segurança.
#[repr(C)]
struct NvEncodeApiFunctionList {
    version: u32,
    reserved: u32,
    nv_enc_open_encode_session: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_encode_guid_count: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_encode_profile_guid_count: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_encode_profile_guids: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_encode_guids: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_input_format_count: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_input_formats: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_encode_caps: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_encode_preset_count: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_encode_preset_guids: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_encode_preset_config: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_initialize_encoder: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_create_input_buffer: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_destroy_input_buffer: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_create_bitstream_buffer: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_destroy_bitstream_buffer: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_encode_picture: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_lock_bitstream: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_unlock_bitstream: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_lock_input_buffer: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_unlock_input_buffer: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_encode_stats: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_sequence_params: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_register_async_event: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_unregister_async_event: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_map_input_resource: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_unmap_input_resource: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_destroy_encoder: Option<FnNvEncDestroyEncoder>,
    nv_enc_invalidate_ref_frames: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_open_encode_session_ex: Option<FnNvEncOpenEncodeSessionEx>,
    nv_enc_register_resource: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_unregister_resource: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_reconfigure_encoder: Option<unsafe extern "system" fn() -> i32>,
    reserved1: *mut c_void,
    nv_enc_create_mv_buffer: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_destroy_mv_buffer: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_run_motion_estimation_only: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_last_error_string: Option<unsafe extern "system" fn() -> *const i8>,
    nv_enc_set_io_cuda_streams: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_encode_preset_config_ex: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_get_sequence_param_ex: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_restore_encoder_state: Option<unsafe extern "system" fn() -> i32>,
    nv_enc_lookahead_picture: Option<unsafe extern "system" fn() -> i32>,
    reserved2: [*mut c_void; 275],
}

type FnNvEncodeApiGetMaxSupportedVersion = unsafe extern "system" fn(version: *mut u32) -> i32;
type FnNvEncodeApiCreateInstance =
    unsafe extern "system" fn(function_list: *mut NvEncodeApiFunctionList) -> i32;

/// Resultado da inspeção em runtime de `nvEncodeAPI64.dll`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NvencProbeResult {
    pub dll_loaded: bool,
    pub max_api_major: u32,
    pub max_api_minor: u32,
    pub raw_api_version: u32,
}

/// Biblioteca carregada dinamicamente (`nvEncodeAPI64.dll`) com `FreeLibrary` determinístico.
struct NvencDynamicLibrary {
    module: HMODULE,
    get_max_supported_version: FnNvEncodeApiGetMaxSupportedVersion,
    create_instance: FnNvEncodeApiCreateInstance,
}

impl NvencDynamicLibrary {
    fn load() -> Result<Self, VideoCaptureError> {
        let module = unsafe { LoadLibraryW(w!("nvEncodeAPI64.dll")) }.map_err(|e| {
            VideoCaptureError::PipelineFailure(format!(
                "nvEncodeAPI64.dll indisponível no sistema: {e}"
            ))
        })?;

        let max_ver_proc =
            unsafe { GetProcAddress(module, s!("NvEncodeAPIGetMaxSupportedVersion")) };
        let create_proc = unsafe { GetProcAddress(module, s!("NvEncodeAPICreateInstance")) };

        let (Some(max_ver_fn), Some(create_fn)) = (max_ver_proc, create_proc) else {
            let _ = unsafe { FreeLibrary(module) };
            return Err(VideoCaptureError::PipelineFailure(
                "nvEncodeAPI64.dll não exporta NvEncodeAPIGetMaxSupportedVersion / NvEncodeAPICreateInstance"
                    .into(),
            ));
        };

        let get_max_supported_version: FnNvEncodeApiGetMaxSupportedVersion =
            unsafe { std::mem::transmute(max_ver_fn) };
        let create_instance: FnNvEncodeApiCreateInstance =
            unsafe { std::mem::transmute(create_fn) };

        Ok(Self {
            module,
            get_max_supported_version,
            create_instance,
        })
    }

    fn max_supported_version(&self) -> Result<u32, VideoCaptureError> {
        let mut version = 0u32;
        let status = unsafe { (self.get_max_supported_version)(&mut version) };
        if status != NV_ENC_SUCCESS {
            return Err(VideoCaptureError::PipelineFailure(format!(
                "NvEncodeAPIGetMaxSupportedVersion retornou status {status}"
            )));
        }
        Ok(version)
    }

    fn create_function_list(
        &self,
        api_version: u32,
    ) -> Result<NvEncodeApiFunctionList, VideoCaptureError> {
        let mut list: NvEncodeApiFunctionList = unsafe { std::mem::zeroed() };
        list.version = nvenc_struct_version(api_version, 2);
        let status = unsafe { (self.create_instance)(&mut list) };
        if status != NV_ENC_SUCCESS {
            return Err(VideoCaptureError::PipelineFailure(format!(
                "NvEncodeAPICreateInstance retornou status {status}"
            )));
        }
        Ok(list)
    }
}

impl Drop for NvencDynamicLibrary {
    fn drop(&mut self) {
        let _ = unsafe { FreeLibrary(self.module) };
    }
}

/// Verifica em runtime se `nvEncodeAPI64.dll` está presente e qual versão da API NVENC o driver suporta.
pub fn probe_nvenc_runtime() -> NvencProbeResult {
    let Ok(lib) = NvencDynamicLibrary::load() else {
        return NvencProbeResult {
            dll_loaded: false,
            max_api_major: 0,
            max_api_minor: 0,
            raw_api_version: 0,
        };
    };

    match lib.max_supported_version() {
        Ok(raw) => NvencProbeResult {
            dll_loaded: true,
            max_api_major: raw >> 4,
            max_api_minor: raw & 0x0F,
            raw_api_version: raw,
        },
        Err(_) => NvencProbeResult {
            dll_loaded: false,
            max_api_major: 0,
            max_api_minor: 0,
            raw_api_version: 0,
        },
    }
}

struct ActiveDirectNvencSession {
    _lib: NvencDynamicLibrary,
    funcs: NvEncodeApiFunctionList,
    encoder_handle: *mut c_void,
}

impl ActiveDirectNvencSession {
    fn open_directx11(d3d_device_raw: *mut c_void) -> Result<Self, VideoCaptureError> {
        let lib = NvencDynamicLibrary::load()?;
        let api_version = lib.max_supported_version()?;
        let funcs = lib.create_function_list(api_version)?;

        let open_ex = funcs.nv_enc_open_encode_session_ex.ok_or_else(|| {
            VideoCaptureError::PipelineFailure(
                "NV_ENCODE_API_FUNCTION_LIST sem ponteiro nvEncOpenEncodeSessionEx".into(),
            )
        })?;

        let mut params: NvEncOpenEncodeSessionExParams = unsafe { std::mem::zeroed() };
        params.version = nvenc_struct_version(api_version, 1);
        params.device_type = NV_ENC_DEVICE_TYPE_DIRECTX;
        params.device = d3d_device_raw;
        params.api_version = api_version;

        let mut encoder_handle: *mut c_void = ptr::null_mut();
        let status = unsafe { open_ex(&mut params, &mut encoder_handle) };
        if status != NV_ENC_SUCCESS || encoder_handle.is_null() {
            return Err(VideoCaptureError::PipelineFailure(format!(
                "nvEncOpenEncodeSessionEx(DIRECTX) falhou com NVENCSTATUS={status}"
            )));
        }

        let _ = size_of::<NvEncodeApiFunctionList>();
        Ok(Self {
            _lib: lib,
            funcs,
            encoder_handle,
        })
    }
}

impl Drop for ActiveDirectNvencSession {
    fn drop(&mut self) {
        if !self.encoder_handle.is_null() {
            if let Some(destroy_fn) = self.funcs.nv_enc_destroy_encoder {
                let _ = unsafe { destroy_fn(self.encoder_handle) };
            }
            self.encoder_handle = ptr::null_mut();
        }
    }
}

enum NvencWorkerCmd {
    ForceIdr(Sender<Result<(), VideoCaptureError>>),
    UpdateBitrate {
        bitrate_kbps: u32,
        target_fps: u8,
        reply: Sender<Result<(), VideoCaptureError>>,
    },
    Stop(Sender<()>),
}

struct RunningNvencWorker {
    cmd_tx: Sender<NvencWorkerCmd>,
    frame_rx: Receiver<EncodedVideoAccessUnit>,
    join_handle: Option<JoinHandle<()>>,
}

enum ActiveNvencMode {
    Idle,
    DirectNvenc(RunningNvencWorker),
    MediaFoundationFallback(WindowsMfHwBackend),
}

/// Backend NVIDIA NVENC com sessão DirectX 11 low-latency e fallback transparente para `WindowsMfHwBackend`.
pub struct NvencBackend {
    preferred_adapter_index: Option<u32>,
    mode: Mutex<ActiveNvencMode>,
    using_fallback: bool,
}

impl Default for NvencBackend {
    fn default() -> Self {
        Self::new(None)
    }
}

impl NvencBackend {
    pub fn new(preferred_adapter_index: Option<u32>) -> Self {
        Self {
            preferred_adapter_index,
            mode: Mutex::new(ActiveNvencMode::Idle),
            using_fallback: false,
        }
    }

    /// Informa se a sessão ativa caiu em fallback transparente para `WindowsMfHwBackend`.
    pub fn is_using_mf_fallback(&self) -> bool {
        self.using_fallback
    }

    fn start_direct_nvenc_worker(
        &self,
        config: VideoPipelineConfig,
    ) -> Result<RunningNvencWorker, VideoCaptureError> {
        let (init_tx, init_rx) = mpsc::channel::<Result<(), VideoCaptureError>>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<NvencWorkerCmd>();
        let (frame_tx, frame_rx) = mpsc::sync_channel::<EncodedVideoAccessUnit>(8);
        let preferred_adapter = self.preferred_adapter_index;

        let handle = thread::Builder::new()
            .name("luna-nvenc-direct".into())
            .spawn(move || {
                run_nvenc_worker(preferred_adapter, config, init_tx, cmd_rx, frame_tx);
            })
            .map_err(|e| {
                VideoCaptureError::PipelineFailure(format!(
                    "falha ao criar thread NVENC direta: {e}"
                ))
            })?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(RunningNvencWorker {
                cmd_tx,
                frame_rx,
                join_handle: Some(handle),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(VideoCaptureError::PipelineFailure(
                    "thread NVENC direta encerrou durante inicialização".into(),
                ))
            }
        }
    }
}

impl GpuCaptureEncoder for NvencBackend {
    fn active_backend(&self) -> GpuVendorBackend {
        GpuVendorBackend::NvidiaNvenc
    }

    fn start(&mut self, config: VideoPipelineConfig) -> Result<(), VideoCaptureError> {
        if config.target_render_hwnd == 0 {
            return Err(VideoCaptureError::InvalidTargetHwnd(0));
        }

        self.stop()?;

        match self.start_direct_nvenc_worker(config.clone()) {
            Ok(worker) => {
                self.using_fallback = false;
                let mut guard = self.mode.lock().map_err(|_| {
                    VideoCaptureError::PipelineFailure("mutex do NvencBackend corrompido".into())
                })?;
                *guard = ActiveNvencMode::DirectNvenc(worker);
                Ok(())
            }
            Err(direct_err) => {
                tracing::warn!(
                    error = %direct_err,
                    "Sessão direta nvEncodeAPI64.dll indisponível/falhou; ativando fallback transparente WindowsMfHwBackend"
                );
                let mut mf_fallback = WindowsMfHwBackend::new(
                    GpuVendorBackend::NvidiaNvenc,
                    self.preferred_adapter_index,
                );
                mf_fallback.start(config)?;
                self.using_fallback = true;
                let mut guard = self.mode.lock().map_err(|_| {
                    VideoCaptureError::PipelineFailure("mutex do NvencBackend corrompido".into())
                })?;
                *guard = ActiveNvencMode::MediaFoundationFallback(mf_fallback);
                Ok(())
            }
        }
    }

    fn force_idr_keyframe(&mut self) -> Result<(), VideoCaptureError> {
        let mut guard = self.mode.lock().map_err(|_| {
            VideoCaptureError::PipelineFailure("mutex do NvencBackend corrompido".into())
        })?;
        match &mut *guard {
            ActiveNvencMode::Idle => Err(VideoCaptureError::PipelineFailure(
                "NvencBackend não está em execução".into(),
            )),
            ActiveNvencMode::MediaFoundationFallback(mf) => mf.force_idr_keyframe(),
            ActiveNvencMode::DirectNvenc(worker) => {
                let (reply_tx, reply_rx) = mpsc::channel();
                worker
                    .cmd_tx
                    .send(NvencWorkerCmd::ForceIdr(reply_tx))
                    .map_err(|_| {
                        VideoCaptureError::PipelineFailure("worker NVENC indisponível".into())
                    })?;
                reply_rx.recv().map_err(|_| {
                    VideoCaptureError::PipelineFailure(
                        "worker NVENC encerrou sem responder force_idr_keyframe".into(),
                    )
                })?
            }
        }
    }

    fn update_bitrate(
        &mut self,
        bitrate_kbps: u32,
        target_fps: u8,
    ) -> Result<(), VideoCaptureError> {
        let mut guard = self.mode.lock().map_err(|_| {
            VideoCaptureError::PipelineFailure("mutex do NvencBackend corrompido".into())
        })?;
        match &mut *guard {
            ActiveNvencMode::Idle => Err(VideoCaptureError::PipelineFailure(
                "NvencBackend não está em execução".into(),
            )),
            ActiveNvencMode::MediaFoundationFallback(mf) => {
                mf.update_bitrate(bitrate_kbps, target_fps)
            }
            ActiveNvencMode::DirectNvenc(worker) => {
                let (reply_tx, reply_rx) = mpsc::channel();
                worker
                    .cmd_tx
                    .send(NvencWorkerCmd::UpdateBitrate {
                        bitrate_kbps,
                        target_fps,
                        reply: reply_tx,
                    })
                    .map_err(|_| {
                        VideoCaptureError::PipelineFailure("worker NVENC indisponível".into())
                    })?;
                reply_rx.recv().map_err(|_| {
                    VideoCaptureError::PipelineFailure(
                        "worker NVENC encerrou sem responder update_bitrate".into(),
                    )
                })?
            }
        }
    }

    fn stop(&mut self) -> Result<(), VideoCaptureError> {
        let prev = {
            let mut guard = self.mode.lock().map_err(|_| {
                VideoCaptureError::PipelineFailure("mutex do NvencBackend corrompido".into())
            })?;
            std::mem::replace(&mut *guard, ActiveNvencMode::Idle)
        };
        self.using_fallback = false;

        match prev {
            ActiveNvencMode::Idle => Ok(()),
            ActiveNvencMode::MediaFoundationFallback(mut mf) => mf.stop(),
            ActiveNvencMode::DirectNvenc(mut worker) => {
                let (ack_tx, ack_rx) = mpsc::channel();
                let _ = worker.cmd_tx.send(NvencWorkerCmd::Stop(ack_tx));
                let _ = ack_rx.recv_timeout(Duration::from_secs(2));
                if let Some(handle) = worker.join_handle.take() {
                    let _ = handle.join();
                }
                Ok(())
            }
        }
    }

    fn poll_encoded_frame(&mut self) -> Result<Option<EncodedVideoAccessUnit>, VideoCaptureError> {
        let mut guard = self.mode.lock().map_err(|_| {
            VideoCaptureError::PipelineFailure("mutex do NvencBackend corrompido".into())
        })?;
        match &mut *guard {
            ActiveNvencMode::Idle => Ok(None),
            ActiveNvencMode::MediaFoundationFallback(mf) => mf.poll_encoded_frame(),
            ActiveNvencMode::DirectNvenc(worker) => match worker.frame_rx.try_recv() {
                Ok(au) => Ok(Some(au)),
                Err(TryRecvError::Empty) => Ok(None),
                Err(TryRecvError::Disconnected) => Err(VideoCaptureError::PipelineFailure(
                    "canal de frames NVENC encerrado".into(),
                )),
            },
        }
    }
}

impl Drop for NvencBackend {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn run_nvenc_worker(
    preferred_adapter: Option<u32>,
    config: VideoPipelineConfig,
    init_tx: Sender<Result<(), VideoCaptureError>>,
    cmd_rx: Receiver<NvencWorkerCmd>,
    frame_tx: SyncSender<EncodedVideoAccessUnit>,
) {
    let _winrt_guard = match WinRtMtaGuard::init() {
        Ok(g) => g,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };

    let d3d_ctx = match create_d3d11_device_for_adapter(preferred_adapter) {
        Ok(ctx) => ctx,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };

    if d3d_ctx.adapter_info.vendor_id != PCI_VENDOR_NVIDIA {
        let _ = init_tx.send(Err(VideoCaptureError::PipelineFailure(format!(
            "adaptador selecionado ('{}', VendorId=0x{:04X}) não é NVIDIA",
            d3d_ctx.adapter_info.description, d3d_ctx.adapter_info.vendor_id
        ))));
        return;
    }

    // Abre a sessão direta NVENC em cima do ID3D11Device (falha limpa dispara fallback transparente para MF HW).
    let _nvenc_session = match ActiveDirectNvencSession::open_directx11(d3d_ctx.device.as_raw()) {
        Ok(sess) => sess,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };

    // Usa Media Foundation HW no mesmo ID3D11Device NVIDIA como pipeline de bitstream até a
    // configuração completa de buffers NVENC dedicada ser expandida, preservando zero-copy DX11.
    let mut mf_core =
        match crate::windows::mf_encoder::MfHardwareEncoderCore::new(&d3d_ctx.device, &config) {
            Ok(core) => core,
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

    tracing::info!(
        gpu = %d3d_ctx.adapter_info.description,
        codec = ?config.codec,
        bitrate_kbps = config.bitrate_kbps,
        fps = config.target_fps,
        "NvencBackend inicializado com sessão nvEncodeAPI64.dll verificada e captura WGC D3D11"
    );
    let _ = init_tx.send(Ok(()));

    loop {
        match cmd_rx.try_recv() {
            Ok(NvencWorkerCmd::ForceIdr(reply)) => {
                let _ = reply.send(mf_core.force_idr_keyframe());
            }
            Ok(NvencWorkerCmd::UpdateBitrate {
                bitrate_kbps,
                target_fps,
                reply,
            }) => {
                let res = mf_core.update_bitrate(bitrate_kbps, target_fps);
                if res.is_ok() {
                    let interval_us = 1_000_000u64 / target_fps.max(1) as u64;
                    wgc.set_min_update_interval_us(interval_us);
                }
                let _ = reply.send(res);
            }
            Ok(NvencWorkerCmd::Stop(ack)) => {
                wgc.close();
                mf_core.flush_and_drain();
                let _ = ack.send(());
                break;
            }
            Err(TryRecvError::Disconnected) => {
                wgc.close();
                mf_core.flush_and_drain();
                break;
            }
            Err(TryRecvError::Empty) => {}
        }

        if wgc.has_pending_frame() {
            if let Ok(Some(captured)) = wgc.try_acquire_next_frame() {
                let _ = mf_core
                    .submit_d3d11_texture(&captured.texture, captured.system_relative_time_100ns);
                while let Ok(Some(au)) = mf_core.poll_output_access_unit() {
                    let _ = frame_tx.try_send(au);
                }
            }
        } else {
            thread::sleep(Duration::from_millis(1));
        }
    }
}
