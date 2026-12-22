//! Orquestrador Central do Host (`crates/host-core`).
//!
//! Integra `env-checker`, `mumu-controller`, `capture-video`, `capture-audio`, `adb-touch`
//! e os servidores de controle/mídia (`mTLS 1.3` + `AEAD-UDP`) consumidos por `apps/desktop`.

pub mod control_server;
pub mod discovery;
pub mod emulator;
pub mod security;
pub mod session_runtime;
pub mod udp_media;

use discovery::{discover_local_network_addresses, LocalNetworkAddresses};
use emulator::{create_default_emulator_controller, SimulatedEmulatorController};
use luna_capture_video::detect_preferred_backend;
use luna_env_checker::{
    DependencyId, DependencyStatusItem, PreflightProvider, PreflightReport, SystemPreflightProvider,
};
use luna_mumu_controller::{
    isolate_window_on_virtual_display, EmulatorController, InstalledAndroidApp,
    MuMuRawInstanceInfo, VirtualDisplayPlacement, VmHardwareProfile,
};
use luna_protocol::{ClientCapabilities, VmRuntimeState};
use rand::rngs::OsRng;
use rand::Rng;
use security::{
    derive_device_id, normalize_fingerprint, ActivePairingChallenge, HostIdentity, TrustStore,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use thiserror::Error;

pub const DEFAULT_CONTROL_PORT: u16 = 47984;
pub const DEFAULT_MEDIA_UDP_PORT: u16 = 47998;
pub const HOST_RAM_CRITICAL_THRESHOLD_PCT: u8 = 88;

#[derive(Debug, Error)]
pub enum HostCoreError {
    #[error("dependências obrigatórias pendentes (verifique a aba Ambiente & Dependências)")]
    MandatoryDependenciesMissing,
    #[error("erro de verificação de ambiente: {0}")]
    EnvCheck(#[from] luna_env_checker::EnvCheckError),
    #[error("erro no controlador do emulador Android: {0}")]
    Emulator(#[from] luna_mumu_controller::EmulatorError),
    #[error("erro de segurança/identidade: {0}")]
    Security(String),
    #[error("erro de I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("erro interno de estado: {0}")]
    InternalState(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoStopAction {
    StoppedForMemoryPressure { host_ram_pct: u8 },
    StoppedAfterDisconnectTimeout { elapsed_secs: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingChallenge {
    pub pin_code: String,
    pub qr_payload_json: String,
    pub expires_in_secs: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedDeviceRecord {
    pub device_id: String,
    pub device_name: String,
    pub cert_fingerprint_sha256: String,
    pub last_resolution: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostDashboardSnapshot {
    pub vm_state: VmRuntimeState,
    pub gpu_encoder: String,
    pub control_port: u16,
    pub media_udp_port: u16,
    pub active_client: Option<String>,
    pub profile: VmHardwareProfile,
    pub auto_stop_after_disconnect_mins: u16,
    pub mute_host_audio_on_stream: bool,
    pub paired_devices: Vec<PairedDeviceRecord>,
}

struct MutableHostState {
    vm_state: VmRuntimeState,
    profile: VmHardwareProfile,
    auto_stop_mins: u16,
    mute_host_audio: bool,
    active_client: Option<String>,
    active_vm_info: Option<MuMuRawInstanceInfo>,
    disconnected_at: Option<Instant>,
    trust_store: TrustStore,
    active_pairing: Option<ActivePairingChallenge>,
}

pub struct LunaHostOrchestrator {
    preflight: Box<dyn PreflightProvider>,
    emulator: Box<dyn EmulatorController>,
    using_real_emulator: bool,
    gpu_encoder_label: String,
    host_identity: HostIdentity,
    state: Mutex<MutableHostState>,
}

impl Default for LunaHostOrchestrator {
    fn default() -> Self {
        let (emulator, using_real) = create_default_emulator_controller();
        Self::build(
            Box::new(SystemPreflightProvider::new()),
            emulator,
            using_real,
            HostIdentity::generate("LunaMobile-Host")
                .expect("ECDSA P-256 host identity generation should succeed"),
            TrustStore::in_memory(),
        )
    }
}

impl LunaHostOrchestrator {
    pub fn new(preflight: Box<dyn PreflightProvider>) -> Self {
        Self::build(
            preflight,
            Box::new(SimulatedEmulatorController::new()),
            false,
            HostIdentity::generate("LunaMobile-Host")
                .expect("ECDSA P-256 host identity generation should succeed"),
            TrustStore::in_memory(),
        )
    }

    pub fn with_emulator(
        preflight: Box<dyn PreflightProvider>,
        emulator: Box<dyn EmulatorController>,
        using_real_emulator: bool,
    ) -> Self {
        Self::build(
            preflight,
            emulator,
            using_real_emulator,
            HostIdentity::generate("LunaMobile-Host")
                .expect("ECDSA P-256 host identity generation should succeed"),
            TrustStore::in_memory(),
        )
    }

    /// Cria o orquestrador carregando/persistindo certificado do host e trust store em disco,
    /// conectando automaticamente ao `MuMuCliController` quando `MuMuManager.exe` estiver presente.
    pub fn with_storage(
        preflight: Box<dyn PreflightProvider>,
        identity_dir: &Path,
        trust_store_path: &Path,
        common_name: &str,
    ) -> Result<Self, HostCoreError> {
        let (emulator, using_real) = create_default_emulator_controller();
        Self::with_storage_and_emulator(
            preflight,
            emulator,
            using_real,
            identity_dir,
            trust_store_path,
            common_name,
        )
    }

    pub fn with_storage_and_emulator(
        preflight: Box<dyn PreflightProvider>,
        emulator: Box<dyn EmulatorController>,
        using_real_emulator: bool,
        identity_dir: &Path,
        trust_store_path: &Path,
        common_name: &str,
    ) -> Result<Self, HostCoreError> {
        let host_identity = HostIdentity::load_or_generate(identity_dir, common_name)?;
        let trust_store = TrustStore::load_or_create(trust_store_path)?;
        Ok(Self::build(
            preflight,
            emulator,
            using_real_emulator,
            host_identity,
            trust_store,
        ))
    }

    fn build(
        preflight: Box<dyn PreflightProvider>,
        emulator: Box<dyn EmulatorController>,
        using_real_emulator: bool,
        host_identity: HostIdentity,
        trust_store: TrustStore,
    ) -> Self {
        let gpu_encoder_label = detect_preferred_backend().display_label().to_string();
        Self {
            preflight,
            emulator,
            using_real_emulator,
            gpu_encoder_label,
            host_identity,
            state: Mutex::new(MutableHostState {
                vm_state: VmRuntimeState::Stopped,
                profile: VmHardwareProfile::default(),
                auto_stop_mins: 10,
                mute_host_audio: true,
                active_client: None,
                active_vm_info: None,
                disconnected_at: None,
                trust_store,
                active_pairing: None,
            }),
        }
    }

    pub fn host_identity(&self) -> &HostIdentity {
        &self.host_identity
    }

    pub fn host_cert_fingerprint_sha256(&self) -> &str {
        &self.host_identity.fingerprint_sha256
    }

    pub fn using_real_emulator(&self) -> bool {
        self.using_real_emulator
    }

    pub fn active_vm_info(&self) -> Option<MuMuRawInstanceInfo> {
        let st = self.state.lock().expect("host mutex poisoned");
        st.active_vm_info.clone()
    }

    pub fn discover_network_addresses(&self) -> LocalNetworkAddresses {
        discover_local_network_addresses()
    }

    pub fn run_preflight(&self) -> Result<PreflightReport, HostCoreError> {
        Ok(self.preflight.inspect_all()?)
    }

    pub fn provision_dependency(
        &self,
        id: DependencyId,
    ) -> Result<DependencyStatusItem, HostCoreError> {
        Ok(self.preflight.auto_provision(id)?)
    }

    pub fn snapshot(&self) -> HostDashboardSnapshot {
        let st = self.state.lock().expect("host mutex poisoned");
        HostDashboardSnapshot {
            vm_state: st.vm_state,
            gpu_encoder: self.gpu_encoder_label.clone(),
            control_port: DEFAULT_CONTROL_PORT,
            media_udp_port: DEFAULT_MEDIA_UDP_PORT,
            active_client: st.active_client.clone(),
            profile: st.profile.clone(),
            auto_stop_after_disconnect_mins: st.auto_stop_mins,
            mute_host_audio_on_stream: st.mute_host_audio,
            paired_devices: st.trust_store.devices().to_vec(),
        }
    }

    pub fn update_vm_profile(
        &self,
        profile: VmHardwareProfile,
        auto_stop_mins: u16,
        mute_host_audio: bool,
    ) -> HostDashboardSnapshot {
        if let Err(err) = self.emulator.apply_profile(&profile) {
            tracing::warn!(?err, "falha ao aplicar perfil imediatamente no emulador");
        }
        {
            let mut st = self.state.lock().expect("host mutex poisoned");
            st.profile = profile;
            st.auto_stop_mins = auto_stop_mins;
            st.mute_host_audio = mute_host_audio;
        }
        self.snapshot()
    }

    pub fn apply_profile(&self, profile: &VmHardwareProfile) -> Result<(), HostCoreError> {
        self.emulator.apply_profile(profile)?;
        let mut st = self.state.lock().expect("host mutex poisoned");
        st.profile = profile.clone();
        Ok(())
    }

    /// Adapta dinamicamente a resolução/DPI/FPS da máquina Android para qualquer aparelho Android conectado.
    pub fn adapt_profile_to_client(&self, caps: &ClientCapabilities) -> VmHardwareProfile {
        let profile = {
            let mut st = self.state.lock().expect("host mutex poisoned");
            st.profile.width = caps.viewport_width;
            st.profile.height = caps.viewport_height;
            st.profile.dpi = caps.density_dpi;
            st.profile.max_fps = caps.max_refresh_hz.clamp(30, 144) as u8;
            st.profile.clone()
        };
        if let Err(err) = self.emulator.apply_profile(&profile) {
            tracing::debug!(
                ?err,
                "não foi possível reaplicar perfil adaptado em runtime"
            );
        }
        profile
    }

    pub fn start_vm(&self) -> Result<HostDashboardSnapshot, HostCoreError> {
        let profile = {
            let st = self.state.lock().expect("host mutex poisoned");
            st.profile.clone()
        };
        self.emulator.apply_profile(&profile)?;
        let info = self.emulator.start_silent(profile.vm_index, None)?;

        if let Some(main_hwnd) = info.main_hwnd() {
            let placement =
                VirtualDisplayPlacement::diagonal_top_left(profile.width, profile.height);
            if let Err(err) = isolate_window_on_virtual_display(main_hwnd, placement) {
                tracing::debug!(
                    ?err,
                    main_hwnd,
                    "isolamento da janela no monitor virtual IddCx ignorado neste ambiente"
                );
            }
        }

        {
            let mut st = self.state.lock().expect("host mutex poisoned");
            st.vm_state = VmRuntimeState::RunningVirtualDisplay;
            st.active_vm_info = Some(info);
            st.disconnected_at = None;
        }
        Ok(self.snapshot())
    }

    pub fn stop_vm(&self) -> Result<HostDashboardSnapshot, HostCoreError> {
        let vm_index = {
            let st = self.state.lock().expect("host mutex poisoned");
            st.profile.vm_index
        };
        self.emulator.stop_instance(vm_index)?;
        {
            let mut st = self.state.lock().expect("host mutex poisoned");
            st.vm_state = VmRuntimeState::Stopped;
            st.active_client = None;
            st.active_vm_info = None;
            st.disconnected_at = None;
        }
        Ok(self.snapshot())
    }

    pub fn restart_vm(&self) -> Result<HostDashboardSnapshot, HostCoreError> {
        self.stop_vm()?;
        self.start_vm()
    }

    pub fn list_installed_apps(&self) -> Result<Vec<InstalledAndroidApp>, HostCoreError> {
        let vm_index = {
            let st = self.state.lock().expect("host mutex poisoned");
            st.profile.vm_index
        };
        Ok(self.emulator.list_installed_apps(vm_index)?)
    }

    pub fn install_apk(&self, apk_path: &str) -> Result<(), HostCoreError> {
        let vm_index = {
            let st = self.state.lock().expect("host mutex poisoned");
            st.profile.vm_index
        };
        Ok(self.emulator.install_apk(vm_index, apk_path)?)
    }

    /// Gera um PIN CSPRNG de 6 dígitos com expiração real de 120s e payload JSON de QR Code.
    pub fn generate_pairing_challenge(
        &self,
        lan_ip: &str,
        tailscale_ip: Option<&str>,
    ) -> PairingChallenge {
        let active = ActivePairingChallenge::generate(
            lan_ip,
            tailscale_ip,
            DEFAULT_CONTROL_PORT,
            &self.host_identity.fingerprint_sha256,
        );
        let public = active.to_public();
        let mut st = self.state.lock().expect("host mutex poisoned");
        st.active_pairing = Some(active);
        public
    }

    /// Valida o `PairRequest` recebido no canal TLS 1.3 e persiste o dispositivo confiável.
    pub fn verify_and_pair_device(
        &self,
        device_name: &str,
        pin_hmac_hex: &str,
        client_cert_fingerprint: Option<&str>,
        last_resolution: Option<&str>,
    ) -> Result<PairedDeviceRecord, String> {
        let mut st = self.state.lock().expect("host mutex poisoned");
        let Some(active) = st.active_pairing.as_mut() else {
            return Err(security::PairingRejectReason::NoActiveChallenge
                .message()
                .to_string());
        };

        if let Err(reason) = active.verify_pair_request(device_name, pin_hmac_hex, Instant::now()) {
            return Err(reason.message().to_string());
        }

        let resolution = last_resolution
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("{}x{}", st.profile.width, st.profile.height));
        let fingerprint = client_cert_fingerprint
            .map(normalize_fingerprint)
            .unwrap_or_default();
        let record = PairedDeviceRecord {
            device_id: derive_device_id(device_name, client_cert_fingerprint),
            device_name: device_name.to_string(),
            cert_fingerprint_sha256: fingerprint,
            last_resolution: resolution,
        };

        st.trust_store
            .upsert(record.clone())
            .map_err(|e| format!("falha ao persistir dispositivo confiável: {e}"))?;
        st.active_pairing = None;
        Ok(record)
    }

    pub fn is_device_fingerprint_trusted(&self, fingerprint_sha256: &str) -> bool {
        let st = self.state.lock().expect("host mutex poisoned");
        st.trust_store.is_fingerprint_trusted(fingerprint_sha256)
    }

    /// Aloca um `session_id` não-nulo de 24 bits (`1..=0x00FF_FFFF`) usando CSPRNG.
    pub fn allocate_session_id(&self) -> u32 {
        OsRng.gen_range(1..=udp_media::MAX_SESSION_ID_24BIT)
    }

    pub fn mark_session_streaming(
        &self,
        client_name: String,
        width: u16,
        height: u16,
        fps: u8,
    ) -> HostDashboardSnapshot {
        {
            let mut st = self.state.lock().expect("host mutex poisoned");
            st.vm_state = VmRuntimeState::Streaming;
            st.active_client = Some(client_name);
            st.disconnected_at = None;
            st.profile.width = width;
            st.profile.height = height;
            st.profile.max_fps = fps.clamp(30, 144);
        }
        self.snapshot()
    }

    pub fn mark_session_grace_hold(&self) -> HostDashboardSnapshot {
        {
            let mut st = self.state.lock().expect("host mutex poisoned");
            st.active_client = None;
            if st.vm_state != VmRuntimeState::Stopped {
                st.vm_state = VmRuntimeState::GraceHold;
                st.disconnected_at = Some(Instant::now());
            }
        }
        self.snapshot()
    }

    pub fn mark_session_stopped(&self, shutdown_vm: bool) -> HostDashboardSnapshot {
        {
            let mut st = self.state.lock().expect("host mutex poisoned");
            st.active_client = None;
            st.disconnected_at = None;
            st.vm_state = if shutdown_vm {
                st.active_vm_info = None;
                VmRuntimeState::Stopped
            } else {
                VmRuntimeState::RunningVirtualDisplay
            };
        }
        self.snapshot()
    }

    /// Avalia política periódica de proteção de RAM (16 GB) e timer de Auto-Stop em `GraceHold`.
    pub fn evaluate_host_health_tick(
        &self,
        host_ram_pct: u8,
        now: Instant,
    ) -> Option<AutoStopAction> {
        let action = {
            let st = self.state.lock().expect("host mutex poisoned");
            if Self::should_auto_hibernate_for_memory(st.vm_state, host_ram_pct) {
                Some(AutoStopAction::StoppedForMemoryPressure { host_ram_pct })
            } else if st.vm_state == VmRuntimeState::GraceHold && st.auto_stop_mins > 0 {
                st.disconnected_at.and_then(|since| {
                    let threshold = Duration::from_secs(st.auto_stop_mins as u64 * 60);
                    let elapsed = now.saturating_duration_since(since);
                    (elapsed >= threshold).then_some(
                        AutoStopAction::StoppedAfterDisconnectTimeout {
                            elapsed_secs: elapsed.as_secs(),
                        },
                    )
                })
            } else {
                None
            }
        };

        if let Some(act) = action {
            if let Err(err) = self.stop_vm() {
                tracing::warn!(?err, ?act, "falha ao desligar VM no watchdog");
                return None;
            }
            return Some(act);
        }
        None
    }

    /// Avalia política de proteção dos 16 GB de RAM do host Windows.
    pub fn should_auto_hibernate_for_memory(vm_state: VmRuntimeState, host_ram_pct: u8) -> bool {
        matches!(
            vm_state,
            VmRuntimeState::RunningVirtualDisplay | VmRuntimeState::GraceHold
        ) && host_ram_pct >= HOST_RAM_CRITICAL_THRESHOLD_PCT
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luna_protocol::VideoCodecId;

    #[test]
    fn adapts_to_any_android_phone_or_tablet_dynamically() {
        let orch = LunaHostOrchestrator::default();
        let tablet_caps = ClientCapabilities {
            device_model: "Galaxy Tab S9".into(),
            android_sdk_int: 35,
            viewport_width: 2560,
            viewport_height: 1600,
            density_dpi: 320,
            max_refresh_hz: 120,
            supported_codecs: vec![VideoCodecId::H264, VideoCodecId::Hevc],
            supports_low_latency_mediacodec: true,
        };
        let updated = orch.adapt_profile_to_client(&tablet_caps);
        assert_eq!(updated.width, 2560);
        assert_eq!(updated.height, 1600);
        assert_eq!(updated.dpi, 320);
        assert_eq!(updated.max_fps, 120);
    }

    #[test]
    fn protects_16gb_host_ram_in_standby() {
        assert!(LunaHostOrchestrator::should_auto_hibernate_for_memory(
            VmRuntimeState::GraceHold,
            90
        ));
        assert!(!LunaHostOrchestrator::should_auto_hibernate_for_memory(
            VmRuntimeState::Streaming,
            90
        ));
    }

    #[test]
    fn watchdog_stops_vm_on_grace_hold_timeout_and_ram_pressure() {
        let orch = LunaHostOrchestrator::default();
        orch.update_vm_profile(VmHardwareProfile::default(), 1, true);
        orch.start_vm().unwrap();
        orch.mark_session_grace_hold();

        let future = Instant::now() + Duration::from_secs(61);
        assert_eq!(
            orch.evaluate_host_health_tick(45, future),
            Some(AutoStopAction::StoppedAfterDisconnectTimeout { elapsed_secs: 61 })
        );
        assert_eq!(orch.snapshot().vm_state, VmRuntimeState::Stopped);

        orch.start_vm().unwrap();
        orch.mark_session_grace_hold();
        assert_eq!(
            orch.evaluate_host_health_tick(92, Instant::now()),
            Some(AutoStopAction::StoppedForMemoryPressure { host_ram_pct: 92 })
        );
        assert_eq!(orch.snapshot().vm_state, VmRuntimeState::Stopped);
    }

    #[test]
    fn pairing_challenge_uses_csprng_and_includes_host_fingerprint() {
        let orch = LunaHostOrchestrator::default();
        let challenge = orch.generate_pairing_challenge("192.168.1.20", Some("100.80.1.2"));
        assert_eq!(challenge.pin_code.len(), 6);
        assert!(challenge.pin_code.chars().all(|c| c.is_ascii_digit()));
        assert_eq!(challenge.expires_in_secs, 120);

        let qr: serde_json::Value =
            serde_json::from_str(&challenge.qr_payload_json).expect("valid qr json");
        assert_eq!(qr["app"], "LunaMobile");
        assert_eq!(qr["version"], 1);
        assert_eq!(qr["lan_ip"], "192.168.1.20");
        assert_eq!(qr["tailscale_ip"], "100.80.1.2");
        assert_eq!(qr["port"], DEFAULT_CONTROL_PORT);
        assert_eq!(qr["pin"], challenge.pin_code);
        assert_eq!(
            qr["cert_fingerprint_sha256"],
            orch.host_cert_fingerprint_sha256()
        );
    }
}
