//! Orquestrador Central do Host (`crates/host-core`).
//!
//! Integra `env-checker`, `mumu-controller`, `capture-video`, `capture-audio`, `adb-touch`
//! e os servidores de controle/mídia (`mTLS 1.3` + `AEAD-UDP`) consumidos por `apps/desktop`.

pub mod control_server;
pub mod discovery;
pub mod security;
pub mod udp_media;

use discovery::{discover_local_network_addresses, LocalNetworkAddresses};
use luna_capture_video::GpuVendorBackend;
use luna_env_checker::{
    DependencyId, DependencyStatusItem, PreflightProvider, PreflightReport, SystemPreflightProvider,
};
use luna_mumu_controller::VmHardwareProfile;
use luna_protocol::{ClientCapabilities, VmRuntimeState};
use rand::rngs::OsRng;
use rand::Rng;
use security::{
    derive_device_id, normalize_fingerprint, ActivePairingChallenge, HostIdentity, TrustStore,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;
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
    #[error("erro de segurança/identidade: {0}")]
    Security(String),
    #[error("erro de I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("erro interno de estado: {0}")]
    InternalState(String),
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
    trust_store: TrustStore,
    active_pairing: Option<ActivePairingChallenge>,
}

pub struct LunaHostOrchestrator {
    preflight: Box<dyn PreflightProvider>,
    host_identity: HostIdentity,
    state: Mutex<MutableHostState>,
}

impl Default for LunaHostOrchestrator {
    fn default() -> Self {
        Self::new(Box::new(SystemPreflightProvider::new()))
    }
}

impl LunaHostOrchestrator {
    pub fn new(preflight: Box<dyn PreflightProvider>) -> Self {
        let host_identity = HostIdentity::generate("LunaMobile-Host")
            .expect("ECDSA P-256 host identity generation should succeed");
        Self {
            preflight,
            host_identity,
            state: Mutex::new(MutableHostState {
                vm_state: VmRuntimeState::Stopped,
                profile: VmHardwareProfile::default(),
                auto_stop_mins: 10,
                mute_host_audio: true,
                active_client: None,
                trust_store: TrustStore::in_memory(),
                active_pairing: None,
            }),
        }
    }

    /// Cria o orquestrador carregando/persistindo certificado do host e trust store em disco.
    pub fn with_storage(
        preflight: Box<dyn PreflightProvider>,
        identity_dir: &Path,
        trust_store_path: &Path,
        common_name: &str,
    ) -> Result<Self, HostCoreError> {
        let host_identity = HostIdentity::load_or_generate(identity_dir, common_name)?;
        let trust_store = TrustStore::load_or_create(trust_store_path)?;
        Ok(Self {
            preflight,
            host_identity,
            state: Mutex::new(MutableHostState {
                vm_state: VmRuntimeState::Stopped,
                profile: VmHardwareProfile::default(),
                auto_stop_mins: 10,
                mute_host_audio: true,
                active_client: None,
                trust_store,
                active_pairing: None,
            }),
        })
    }

    pub fn host_identity(&self) -> &HostIdentity {
        &self.host_identity
    }

    pub fn host_cert_fingerprint_sha256(&self) -> &str {
        &self.host_identity.fingerprint_sha256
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
            gpu_encoder: GpuVendorBackend::NvidiaNvenc.display_label().to_string(),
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
        {
            let mut st = self.state.lock().expect("host mutex poisoned");
            st.profile = profile;
            st.auto_stop_mins = auto_stop_mins;
            st.mute_host_audio = mute_host_audio;
        }
        self.snapshot()
    }

    /// Adapta dinamicamente a resolução/DPI/FPS da máquina Android para qualquer aparelho Android conectado.
    pub fn adapt_profile_to_client(&self, caps: &ClientCapabilities) -> VmHardwareProfile {
        let mut st = self.state.lock().expect("host mutex poisoned");
        st.profile.width = caps.viewport_width;
        st.profile.height = caps.viewport_height;
        st.profile.dpi = caps.density_dpi;
        st.profile.max_fps = caps.max_refresh_hz.clamp(30, 144) as u8;
        st.profile.clone()
    }

    pub fn start_vm(&self) -> Result<HostDashboardSnapshot, HostCoreError> {
        let mut st = self.state.lock().expect("host mutex poisoned");
        st.vm_state = VmRuntimeState::RunningVirtualDisplay;
        drop(st);
        Ok(self.snapshot())
    }

    pub fn stop_vm(&self) -> Result<HostDashboardSnapshot, HostCoreError> {
        let mut st = self.state.lock().expect("host mutex poisoned");
        st.vm_state = VmRuntimeState::Stopped;
        st.active_client = None;
        drop(st);
        Ok(self.snapshot())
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
            st.profile.width = width;
            st.profile.height = height;
            st.profile.max_fps = fps.clamp(30, 144);
        }
        self.snapshot()
    }

    pub fn mark_session_stopped(&self, shutdown_vm: bool) -> HostDashboardSnapshot {
        {
            let mut st = self.state.lock().expect("host mutex poisoned");
            st.active_client = None;
            st.vm_state = if shutdown_vm {
                VmRuntimeState::Stopped
            } else {
                VmRuntimeState::RunningVirtualDisplay
            };
        }
        self.snapshot()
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
