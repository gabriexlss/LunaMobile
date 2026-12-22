//! Windows 11 WASAPI Process Loopback capture and per-PID local session mute control.

use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::{size_of, ManuallyDrop};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};

use tokio::sync::mpsc;
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WAIT_OBJECT_0,
};
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE_ACTIVE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, BLOB, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

use crate::codec::{AudioCodecEncoder, PcmFrameChunker, PcmOpusTocEncoder};
use crate::{
    validate_audio_config, AudioCaptureError, EncodedOpusFrame, ProcessAudioCapturer,
    ProcessAudioConfig,
};

const DEFAULT_CHANNEL_CAPACITY: usize = 64;
const ACTIVATE_TIMEOUT_MS: u32 = 10_000;
const CAPTURE_WAIT_MS: u32 = 20;
/// 40 ms shared-mode ring buffer in 100 ns units (low latency with glitch headroom).
const WASAPI_BUFFER_DURATION_HNS: i64 = 400_000;

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_mta() -> Result<Self, AudioCaptureError> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(AudioCaptureError::StreamFailure(format!(
                "CoInitializeEx falhou: HRESULT 0x{:08X}",
                hr.0 as u32
            )))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[derive(Clone, Copy)]
struct SharedEventHandle(HANDLE);

unsafe impl Send for SharedEventHandle {}
unsafe impl Sync for SharedEventHandle {}

struct OwnedEventHandle(HANDLE);

unsafe impl Send for OwnedEventHandle {}
unsafe impl Sync for OwnedEventHandle {}

impl OwnedEventHandle {
    fn create_auto_reset() -> Result<Self, AudioCaptureError> {
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| AudioCaptureError::StreamFailure(format!("CreateEventW falhou: {e}")))?;
        Ok(Self(handle))
    }

    fn as_shared(&self) -> SharedEventHandle {
        SharedEventHandle(self.0)
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedEventHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct OwnedProcessSnapshot(HANDLE);

impl Drop for OwnedProcessSnapshot {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Safety: both the awaiting capture thread and the WASAPI activation callback operate in the
/// process MTA (`COINIT_MULTITHREADED`), and ownership of `IAudioClient` is transferred once
/// across the completion event before any capture methods are called.
struct SendAudioClient(IAudioClient);

unsafe impl Send for SendAudioClient {}

#[windows_core::implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationCompletionHandler {
    event: SharedEventHandle,
    result: Arc<Mutex<Option<windows_core::Result<SendAudioClient>>>>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationCompletionHandler_Impl {
    fn ActivateCompleted(
        &self,
        activateoperation: windows_core::Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows_core::Result<()> {
        let client_res = (|| -> windows_core::Result<SendAudioClient> {
            let op = activateoperation.ok()?;
            let mut hr = S_OK;
            let mut activated = None;
            unsafe { op.GetActivateResult(&mut hr, &mut activated)? };
            hr.ok()?;
            let unknown = activated.ok_or_else(|| {
                windows_core::Error::from_hresult(windows::Win32::Foundation::E_POINTER)
            })?;
            unknown.cast::<IAudioClient>().map(SendAudioClient)
        })();

        if let Ok(mut slot) = self.result.lock() {
            *slot = Some(client_res);
        }
        unsafe {
            let _ = SetEvent(self.event.0);
        }
        Ok(())
    }
}

fn activate_process_loopback_client(target_pid: u32) -> Result<IAudioClient, AudioCaptureError> {
    let mut activation_params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: target_pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };

    // Wrap in ManuallyDrop so PROPVARIANT::drop never calls PropVariantClear/CoTaskMemFree on stack memory.
    let propvar = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&raw mut activation_params).cast::<u8>(),
                    },
                },
            }),
        },
    });

    let event = OwnedEventHandle::create_auto_reset()?;
    let result_slot: Arc<Mutex<Option<windows_core::Result<SendAudioClient>>>> =
        Arc::new(Mutex::new(None));
    let handler: IActivateAudioInterfaceCompletionHandler = ActivationCompletionHandler {
        event: event.as_shared(),
        result: Arc::clone(&result_slot),
    }
    .into();

    let _async_op = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*propvar),
            &handler,
        )
    }
    .map_err(|e| {
        AudioCaptureError::StreamFailure(format!("ActivateAudioInterfaceAsync falhou: {e}"))
    })?;

    let wait = unsafe { WaitForSingleObject(event.raw(), ACTIVATE_TIMEOUT_MS) };
    if wait != WAIT_OBJECT_0 {
        return Err(AudioCaptureError::StreamFailure(format!(
            "timeout aguardando ativação WASAPI Process Loopback (WAIT_EVENT={})",
            wait.0
        )));
    }

    let client = result_slot
        .lock()
        .map_err(|_| AudioCaptureError::StreamFailure("mutex de ativação envenenado".into()))?
        .take()
        .ok_or_else(|| {
            AudioCaptureError::StreamFailure(
                "ActivateCompleted não retornou resultado WASAPI".into(),
            )
        })?
        .map_err(|e| {
            AudioCaptureError::StreamFailure(format!(
                "ativação do loopback por processo falhou para PID {target_pid}: {e}"
            ))
        })?;

    Ok(client.0)
}

/// Collects `root_pid` and all descendant PIDs so subprocess audio inside MuMu 12 is muted too.
fn collect_process_tree_pids(root_pid: u32) -> HashSet<u32> {
    let mut tree = HashSet::new();
    if root_pid == 0 {
        return tree;
    }
    tree.insert(root_pid);

    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(h) => OwnedProcessSnapshot(h),
        Err(_) => return tree,
    };

    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    if unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_ok() {
        loop {
            if entry.th32ProcessID != 0 {
                children
                    .entry(entry.th32ParentProcessID)
                    .or_default()
                    .push(entry.th32ProcessID);
            }
            if unsafe { Process32NextW(snapshot.0, &mut entry) }.is_err() {
                break;
            }
        }
    }

    let mut queue = VecDeque::new();
    queue.push_back(root_pid);
    while let Some(pid) = queue.pop_front() {
        if let Some(kids) = children.get(&pid) {
            for &kid in kids {
                if tree.insert(kid) {
                    queue.push_back(kid);
                }
            }
        }
    }

    tree
}

/// Enumerates active render endpoints via `IAudioSessionManager2` and mutes/unmutes only
/// audio sessions belonging to `root_pid` (or its child processes).
pub fn set_process_tree_mute(root_pid: u32, muted: bool) -> Result<usize, AudioCaptureError> {
    if root_pid == 0 {
        return Err(AudioCaptureError::InvalidProcessId(root_pid));
    }
    let _com = ComGuard::init_mta()?;
    let target_pids = collect_process_tree_pids(root_pid);

    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(|e| {
            AudioCaptureError::StreamFailure(format!("CoCreateInstance(MMDeviceEnumerator): {e}"))
        })?;

    let mut affected = 0usize;
    let devices = match unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) } {
        Ok(col) => {
            let count = unsafe { col.GetCount() }.unwrap_or(0);
            let mut list = Vec::with_capacity(count as usize);
            for i in 0..count {
                if let Ok(dev) = unsafe { col.Item(i) } {
                    list.push(dev);
                }
            }
            list
        }
        Err(_) => match unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) } {
            Ok(dev) => vec![dev],
            Err(e) => {
                return Err(AudioCaptureError::StreamFailure(format!(
                    "nenhum endpoint de renderização de áudio disponível: {e}"
                )));
            }
        },
    };

    for device in devices {
        let manager: IAudioSessionManager2 = match unsafe { device.Activate(CLSCTX_ALL, None) } {
            Ok(m) => m,
            Err(_) => continue,
        };
        let sessions = match unsafe { manager.GetSessionEnumerator() } {
            Ok(s) => s,
            Err(_) => continue,
        };
        let count = unsafe { sessions.GetCount() }.unwrap_or(0);
        for i in 0..count {
            let Ok(ctrl) = (unsafe { sessions.GetSession(i) }) else {
                continue;
            };
            let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let Ok(pid) = (unsafe { ctrl2.GetProcessId() }) else {
                continue;
            };
            if pid == 0 || !target_pids.contains(&pid) {
                continue;
            }
            let Ok(volume) = ctrl.cast::<ISimpleAudioVolume>() else {
                continue;
            };
            unsafe { volume.SetMute(muted, ptr::null()) }.map_err(|e| {
                AudioCaptureError::StreamFailure(format!(
                    "ISimpleAudioVolume::SetMute falhou para PID {pid}: {e}"
                ))
            })?;
            affected += 1;
        }
    }

    Ok(affected)
}

/// Real Windows 11 WASAPI Process Loopback capturer filtering strictly `config.target_pid`.
pub struct WindowsWasapiCapturer {
    active_pid: Option<u32>,
    host_muted: bool,
    running: Arc<AtomicBool>,
    encoder: Arc<Mutex<Box<dyn AudioCodecEncoder>>>,
    tx: mpsc::Sender<EncodedOpusFrame>,
    rx: Option<mpsc::Receiver<EncodedOpusFrame>>,
    capture_thread: Option<JoinHandle<()>>,
}

impl Default for WindowsWasapiCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsWasapiCapturer {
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
            active_pid: None,
            host_muted: false,
            running: Arc::new(AtomicBool::new(false)),
            encoder: Arc::new(Mutex::new(encoder)),
            tx,
            rx: Some(rx),
            capture_thread: None,
        }
    }

    pub fn take_frame_receiver(&mut self) -> Option<mpsc::Receiver<EncodedOpusFrame>> {
        self.rx.take()
    }
}

impl ProcessAudioCapturer for WindowsWasapiCapturer {
    fn start(&mut self, config: ProcessAudioConfig) -> Result<(), AudioCaptureError> {
        validate_audio_config(&config)?;
        if self.running.load(Ordering::Acquire) {
            self.stop()?;
        }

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

        self.active_pid = Some(config.target_pid);
        if config.mute_host_local_playback {
            if let Err(err) = self.set_host_mute(true) {
                tracing::warn!(
                    pid = config.target_pid,
                    "não foi possível silenciar sessão de áudio local no início: {err}"
                );
            }
        }

        self.running.store(true, Ordering::Release);
        let running = Arc::clone(&self.running);
        let encoder = Arc::clone(&self.encoder);
        let tx = self.tx.clone();
        let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<(), AudioCaptureError>>(1);

        let handle = thread::Builder::new()
            .name("luna-wasapi-capture".into())
            .spawn(move || {
                let run_res =
                    run_wasapi_loopback_thread(config, running.clone(), encoder, tx, ready_tx);
                if let Err(err) = run_res {
                    tracing::warn!("thread WASAPI encerrada com erro: {err}");
                }
                running.store(false, Ordering::Release);
            })
            .map_err(|e| {
                self.running.store(false, Ordering::Release);
                if self.host_muted {
                    let _ = self.set_host_mute(false);
                }
                self.active_pid = None;
                AudioCaptureError::StreamFailure(format!(
                    "falha ao criar thread de captura WASAPI: {e}"
                ))
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => {
                self.capture_thread = Some(handle);
                Ok(())
            }
            Ok(Err(err)) => {
                self.running.store(false, Ordering::Release);
                let _ = handle.join();
                if self.host_muted {
                    let _ = self.set_host_mute(false);
                }
                self.active_pid = None;
                Err(err)
            }
            Err(_) => {
                self.running.store(false, Ordering::Release);
                let _ = handle.join();
                if self.host_muted {
                    let _ = self.set_host_mute(false);
                }
                self.active_pid = None;
                Err(AudioCaptureError::StreamFailure(
                    "thread de captura WASAPI encerrou antes de confirmar inicialização".into(),
                ))
            }
        }
    }

    fn set_host_mute(&mut self, muted: bool) -> Result<(), AudioCaptureError> {
        let pid = self.active_pid.ok_or_else(|| {
            AudioCaptureError::StreamFailure(
                "nenhum PID de emulador ativo para aplicar mudo local".into(),
            )
        })?;
        set_process_tree_mute(pid, muted)?;
        self.host_muted = muted;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), AudioCaptureError> {
        self.running.store(false, Ordering::Release);
        if let Some(handle) = self.capture_thread.take() {
            let _ = handle.join();
        }
        if self.host_muted {
            if let Some(pid) = self.active_pid {
                if let Err(err) = set_process_tree_mute(pid, false) {
                    tracing::warn!(pid, "falha ao restaurar áudio local do emulador: {err}");
                }
            }
            self.host_muted = false;
        }
        self.active_pid = None;
        Ok(())
    }
}

impl Drop for WindowsWasapiCapturer {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn run_wasapi_loopback_thread(
    config: ProcessAudioConfig,
    running: Arc<AtomicBool>,
    encoder: Arc<Mutex<Box<dyn AudioCodecEncoder>>>,
    tx: mpsc::Sender<EncodedOpusFrame>,
    ready_tx: std_mpsc::SyncSender<Result<(), AudioCaptureError>>,
) -> Result<(), AudioCaptureError> {
    let init = (|| -> Result<(ComGuard, IAudioClient, IAudioCaptureClient, OwnedEventHandle), AudioCaptureError> {
        let com = ComGuard::init_mta()?;
        let audio_client = activate_process_loopback_client(config.target_pid)?;

        let block_align = (config.channels as u16) * 2;
        let wave_fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: config.channels as u16,
            nSamplesPerSec: config.sample_rate_hz,
            nAvgBytesPerSec: config.sample_rate_hz * block_align as u32,
            nBlockAlign: block_align,
            wBitsPerSample: 16,
            cbSize: 0,
        };

        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

        unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                WASAPI_BUFFER_DURATION_HNS,
                0,
                &wave_fmt,
                None,
            )
        }
        .map_err(|e| {
            AudioCaptureError::StreamFailure(format!("IAudioClient::Initialize falhou: {e}"))
        })?;

        let sample_event = OwnedEventHandle::create_auto_reset()?;
        unsafe { audio_client.SetEventHandle(sample_event.raw()) }.map_err(|e| {
            AudioCaptureError::StreamFailure(format!("IAudioClient::SetEventHandle falhou: {e}"))
        })?;

        let capture_client: IAudioCaptureClient =
            unsafe { audio_client.GetService() }.map_err(|e| {
                AudioCaptureError::StreamFailure(format!(
                    "IAudioClient::GetService(IAudioCaptureClient) falhou: {e}"
                ))
            })?;

        unsafe { audio_client.Start() }.map_err(|e| {
            AudioCaptureError::StreamFailure(format!("IAudioClient::Start falhou: {e}"))
        })?;

        Ok((com, audio_client, capture_client, sample_event))
    })();

    let (_com, audio_client, capture_client, sample_event) = match init {
        Ok(tuple) => {
            let _ = ready_tx.send(Ok(()));
            tuple
        }
        Err(err) => {
            let _ = ready_tx.send(Err(AudioCaptureError::StreamFailure(err.to_string())));
            return Err(err);
        }
    };

    let frames_per_block =
        (config.sample_rate_hz / 1000) as usize * config.frame_duration_ms as usize;
    let channels = config.channels as usize;
    let block_duration_us = config.frame_duration_ms as u64 * 1_000;
    let mut chunker = PcmFrameChunker::new(frames_per_block, config.channels);
    let mut seq = 0u16;
    let mut pts_us = 0u64;
    let mut scratch_pcm = Vec::<i16>::with_capacity(frames_per_block * channels * 2);

    while running.load(Ordering::Acquire) {
        let _ = unsafe { WaitForSingleObject(sample_event.raw(), CAPTURE_WAIT_MS) };
        if !running.load(Ordering::Acquire) {
            break;
        }

        loop {
            let packet_frames = match unsafe { capture_client.GetNextPacketSize() } {
                Ok(n) => n,
                Err(e) => {
                    unsafe {
                        let _ = audio_client.Stop();
                    }
                    return Err(AudioCaptureError::StreamFailure(format!(
                        "GetNextPacketSize falhou: {e}"
                    )));
                }
            };
            if packet_frames == 0 {
                break;
            }

            let mut data_ptr = ptr::null_mut::<u8>();
            let mut frames_to_read = 0u32;
            let mut buffer_flags = 0u32;
            if let Err(e) = unsafe {
                capture_client.GetBuffer(
                    &mut data_ptr,
                    &mut frames_to_read,
                    &mut buffer_flags,
                    None,
                    None,
                )
            } {
                unsafe {
                    let _ = audio_client.Stop();
                }
                return Err(AudioCaptureError::StreamFailure(format!(
                    "GetBuffer falhou: {e}"
                )));
            }

            let sample_count = frames_to_read as usize * channels;
            let ready_blocks = if (buffer_flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0
                || data_ptr.is_null()
            {
                chunker.push_silence(sample_count)
            } else {
                // WASAPI buffer pointer may be unaligned; copy bytes safely into aligned i16 samples.
                let byte_slice = unsafe { std::slice::from_raw_parts(data_ptr, sample_count * 2) };
                scratch_pcm.clear();
                scratch_pcm.extend(
                    byte_slice
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&pair| i16::from_le_bytes(pair)),
                );
                chunker.push_samples(&scratch_pcm)
            };

            let _ = unsafe { capture_client.ReleaseBuffer(frames_to_read) };

            for block in ready_blocks {
                let encoded = match encoder.lock() {
                    Ok(mut enc) => match enc.encode_pcm_i16(&block) {
                        Ok(bytes) => bytes,
                        Err(err) => {
                            unsafe {
                                let _ = audio_client.Stop();
                            }
                            return Err(err);
                        }
                    },
                    Err(_) => {
                        unsafe {
                            let _ = audio_client.Stop();
                        }
                        return Err(AudioCaptureError::StreamFailure(
                            "mutex do encoder envenenado".into(),
                        ));
                    }
                };

                let frame = EncodedOpusFrame {
                    seq,
                    pts_us,
                    opus_payload: encoded,
                };
                seq = seq.wrapping_add(1);
                pts_us = pts_us.saturating_add(block_duration_us);

                if tx.try_send(frame).is_err() && tx.is_closed() {
                    unsafe {
                        let _ = audio_client.Stop();
                    }
                    return Ok(());
                }
            }
        }
    }

    unsafe {
        let _ = audio_client.Stop();
    }
    Ok(())
}
