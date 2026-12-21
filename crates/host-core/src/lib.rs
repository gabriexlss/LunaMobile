//! Orquestrador Central do Host (`crates/host-core`).
//!
//! Integra `env-checker`, `mumu-controller`, `capture-video`, `capture-audio`, `adb-touch`
//! e os servidores de controle/mídia (`mTLS 1.3` + `AEAD-UDP`) consumidos por `apps/desktop`.

use luna_capture_video::GpuVendorBackend;
use luna_env_checker::{
    DependencyId, DependencyStatusItem, PreflightProvider, PreflightReport, SystemPreflightProvider,
};
use luna_mumu_controller::VmHardwareProfile;
use luna_protocol::{ClientCapabilities, VmRuntimeState};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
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
    paired_devices: Vec<PairedDeviceRecord>,
}

pub struct LunaHostOrchestrator {
    preflight: Box<dyn PreflightProvider>,
    state: Mutex<MutableHostState>,
}

impl Default for LunaHostOrchestrator {
    fn default() -> Self {
        Self::new(Box::new(SystemPreflightProvider::new()))
    }
}

impl LunaHostOrchestrator {
    pub fn new(preflight: Box<dyn PreflightProvider>) -> Self {
        Self {
            preflight,
            state: Mutex::new(MutableHostState {
                vm_state: VmRuntimeState::Stopped,
                profile: VmHardwareProfile::default(),
                auto_stop_mins: 10,
                mute_host_audio: true,
                active_client: None,
                paired_devices: Vec::new(),
            }),
        }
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
            paired_devices: st.paired_devices.clone(),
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

    pub fn generate_pairing_challenge(
        &self,
        lan_ip: &str,
        tailscale_ip: Option<&str>,
    ) -> PairingChallenge {
        let pin = "482915".to_string(); // será substituído por CSPRNG por @worker-host-net na Onda 1
        let qr_payload = serde_json::json!({
            "app": "LunaMobile",
            "version": 1,
            "lan_ip": lan_ip,
            "tailscale_ip": tailscale_ip,
            "port": DEFAULT_CONTROL_PORT,
            "pin": pin,
        });
        PairingChallenge {
            pin_code: pin,
            qr_payload_json: qr_payload.to_string(),
            expires_in_secs: 120,
        }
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
}
