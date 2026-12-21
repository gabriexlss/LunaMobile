//! Camada de comandos e estado do aplicativo Desktop (`apps/desktop/src-tauri`).
//!
//! Mantém toda a lógica de orquestração e validação em funções Rust puras e testáveis
//! em qualquer plataforma (Linux e Windows). Quando compilado com `--features tauri-runtime`,
//! expõe esses mesmos handlers via IPC do Tauri v2 (`WebView2` no Windows 11).

use luna_env_checker::{DependencyId, DependencyStatusItem, PreflightProvider, PreflightReport};
use luna_host_core::{HostDashboardSnapshot, LunaHostOrchestrator, PairingChallenge};
use luna_mumu_controller::VmHardwareProfile;
use serde::{Deserialize, Serialize};

pub const MIN_CPU_CORES: u8 = 1;
pub const MAX_CPU_CORES: u8 = 32;
pub const MIN_MEMORY_MB: u32 = 1024;
pub const MAX_MEMORY_MB: u32 = 65536;
pub const MIN_DISPLAY_WIDTH: u16 = 320;
pub const MIN_DISPLAY_HEIGHT: u16 = 240;
pub const MIN_DISPLAY_DPI: u16 = 120;
pub const MIN_TARGET_FPS: u8 = 30;
pub const MAX_TARGET_FPS: u8 = 144;

/// Payload tipado enviado pela aba "Configurações da Máquina" para atualizar o perfil da VM.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateVmSettingsInput {
    pub profile: VmHardwareProfile,
    pub auto_stop_after_disconnect_mins: u16,
    pub mute_host_audio_on_stream: bool,
}

impl UpdateVmSettingsInput {
    pub fn validate(&self) -> Result<(), String> {
        let p = &self.profile;
        if !(MIN_CPU_CORES..=MAX_CPU_CORES).contains(&p.cpu_cores) {
            return Err(format!(
                "vCPUs fora do intervalo permitido ({MIN_CPU_CORES}..={MAX_CPU_CORES}): {}",
                p.cpu_cores
            ));
        }
        if !(MIN_MEMORY_MB..=MAX_MEMORY_MB).contains(&p.memory_mb) {
            return Err(format!(
                "RAM (MB) fora do intervalo permitido ({MIN_MEMORY_MB}..={MAX_MEMORY_MB}): {}",
                p.memory_mb
            ));
        }
        if p.width < MIN_DISPLAY_WIDTH || p.height < MIN_DISPLAY_HEIGHT {
            return Err(format!(
                "Resolução inválida ({}x{}): mínimo {MIN_DISPLAY_WIDTH}x{MIN_DISPLAY_HEIGHT}",
                p.width, p.height
            ));
        }
        if p.dpi < MIN_DISPLAY_DPI {
            return Err(format!(
                "DPI inválido ({}): mínimo {MIN_DISPLAY_DPI}",
                p.dpi
            ));
        }
        if !(MIN_TARGET_FPS..=MAX_TARGET_FPS).contains(&p.max_fps) {
            return Err(format!(
                "Taxa de FPS fora do intervalo permitido ({MIN_TARGET_FPS}..={MAX_TARGET_FPS}): {}",
                p.max_fps
            ));
        }
        Ok(())
    }
}

/// Estado compartilhado entre todos os comandos da UI Desktop.
#[derive(Default)]
pub struct DesktopAppState {
    orchestrator: LunaHostOrchestrator,
}

impl DesktopAppState {
    pub fn new(orchestrator: LunaHostOrchestrator) -> Self {
        Self { orchestrator }
    }

    pub fn with_preflight(preflight: Box<dyn PreflightProvider>) -> Self {
        Self {
            orchestrator: LunaHostOrchestrator::new(preflight),
        }
    }

    pub fn orchestrator(&self) -> &LunaHostOrchestrator {
        &self.orchestrator
    }
}

/// Retorna o retrato atual do host (estado da VM, GPU/encoder, portas e perfil ativo).
pub fn get_dashboard_snapshot(state: &DesktopAppState) -> Result<HostDashboardSnapshot, String> {
    Ok(state.orchestrator.snapshot())
}

/// Executa a verificação completa de dependências obrigatórias e opcionais do ambiente.
pub fn run_preflight_check(state: &DesktopAppState) -> Result<PreflightReport, String> {
    state
        .orchestrator
        .run_preflight()
        .map_err(|err| err.to_string())
}

/// Dispara o download/configuração automática de uma dependência específica.
pub fn provision_dependency(
    state: &DesktopAppState,
    id: DependencyId,
) -> Result<DependencyStatusItem, String> {
    state
        .orchestrator
        .provision_dependency(id)
        .map_err(|err| err.to_string())
}

/// Inicia a máquina Android isolada no monitor virtual `IddCx`.
pub fn start_android_vm(state: &DesktopAppState) -> Result<HostDashboardSnapshot, String> {
    state.orchestrator.start_vm().map_err(|err| err.to_string())
}

/// Encerra a máquina Android e libera recursos do host.
pub fn stop_android_vm(state: &DesktopAppState) -> Result<HostDashboardSnapshot, String> {
    state.orchestrator.stop_vm().map_err(|err| err.to_string())
}

/// Reinicia a máquina Android de forma controlada (stop -> start).
pub fn restart_android_vm(state: &DesktopAppState) -> Result<HostDashboardSnapshot, String> {
    state
        .orchestrator
        .stop_vm()
        .map_err(|err| err.to_string())?;
    state.orchestrator.start_vm().map_err(|err| err.to_string())
}

/// Valida e aplica as configurações de hardware, áudio e auto-stop da máquina Android.
pub fn update_vm_settings(
    state: &DesktopAppState,
    settings: UpdateVmSettingsInput,
) -> Result<HostDashboardSnapshot, String> {
    settings.validate()?;
    Ok(state.orchestrator.update_vm_profile(
        settings.profile,
        settings.auto_stop_after_disconnect_mins,
        settings.mute_host_audio_on_stream,
    ))
}

/// Gera um novo PIN de 6 dígitos e payload JSON de QR Code para pareamento TOFU.
pub fn generate_pairing_pin(
    state: &DesktopAppState,
    lan_ip: String,
    tailscale_ip: Option<String>,
) -> Result<PairingChallenge, String> {
    let trimmed_lan = lan_ip.trim();
    if trimmed_lan.is_empty() {
        return Err("informe um endereço IP LAN válido para gerar o pareamento".into());
    }
    let normalized_ts = tailscale_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    Ok(state
        .orchestrator
        .generate_pairing_challenge(trimmed_lan, normalized_ts))
}

/// Wrappers IPC do Tauri v2 habilitados quando a feature `tauri-runtime` está ativa.
#[cfg(feature = "tauri-runtime")]
pub mod tauri_commands {
    use super::*;
    use tauri::State;

    #[tauri::command(rename_all = "snake_case")]
    pub fn get_dashboard_snapshot(
        state: State<'_, DesktopAppState>,
    ) -> Result<HostDashboardSnapshot, String> {
        super::get_dashboard_snapshot(&state)
    }

    #[tauri::command(rename_all = "snake_case")]
    pub fn run_preflight_check(
        state: State<'_, DesktopAppState>,
    ) -> Result<PreflightReport, String> {
        super::run_preflight_check(&state)
    }

    #[tauri::command(rename_all = "snake_case")]
    pub fn provision_dependency(
        state: State<'_, DesktopAppState>,
        id: DependencyId,
    ) -> Result<DependencyStatusItem, String> {
        super::provision_dependency(&state, id)
    }

    #[tauri::command(rename_all = "snake_case")]
    pub fn start_android_vm(
        state: State<'_, DesktopAppState>,
    ) -> Result<HostDashboardSnapshot, String> {
        super::start_android_vm(&state)
    }

    #[tauri::command(rename_all = "snake_case")]
    pub fn stop_android_vm(
        state: State<'_, DesktopAppState>,
    ) -> Result<HostDashboardSnapshot, String> {
        super::stop_android_vm(&state)
    }

    #[tauri::command(rename_all = "snake_case")]
    pub fn restart_android_vm(
        state: State<'_, DesktopAppState>,
    ) -> Result<HostDashboardSnapshot, String> {
        super::restart_android_vm(&state)
    }

    #[tauri::command(rename_all = "snake_case")]
    pub fn update_vm_settings(
        state: State<'_, DesktopAppState>,
        settings: UpdateVmSettingsInput,
    ) -> Result<HostDashboardSnapshot, String> {
        super::update_vm_settings(&state, settings)
    }

    #[tauri::command(rename_all = "snake_case")]
    pub fn generate_pairing_pin(
        state: State<'_, DesktopAppState>,
        lan_ip: String,
        tailscale_ip: Option<String>,
    ) -> Result<PairingChallenge, String> {
        super::generate_pairing_pin(&state, lan_ip, tailscale_ip)
    }

    pub fn run_tauri_app() {
        tauri::Builder::default()
            .manage(DesktopAppState::default())
            .invoke_handler(tauri::generate_handler![
                get_dashboard_snapshot,
                run_preflight_check,
                provision_dependency,
                start_android_vm,
                stop_android_vm,
                restart_android_vm,
                update_vm_settings,
                generate_pairing_pin,
            ])
            .run(tauri::generate_context!())
            .expect("erro ao iniciar aplicativo LunaMobile Desktop");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luna_env_checker::{CheckStatus, EnvCheckError};
    use luna_host_core::{DEFAULT_CONTROL_PORT, DEFAULT_MEDIA_UDP_PORT};
    use luna_protocol::VmRuntimeState;

    struct StubPreflightProvider;

    impl PreflightProvider for StubPreflightProvider {
        fn inspect_all(&self) -> Result<PreflightReport, EnvCheckError> {
            Ok(PreflightReport::from_items(vec![
                DependencyStatusItem {
                    id: DependencyId::IddCxVirtualDisplay,
                    display_name: "Driver de Monitor Virtual (IddCx)".into(),
                    mandatory: true,
                    status: CheckStatus::ActionRequired,
                    detected_version: None,
                    detail_message: "Pendente".into(),
                    can_auto_install: true,
                    download_url: Some("https://example.invalid/vdd".into()),
                    expected_sha256: None,
                },
                DependencyStatusItem {
                    id: DependencyId::TailscaleVpn,
                    display_name: "Tailscale VPN".into(),
                    mandatory: false,
                    status: CheckStatus::OptionalMissing,
                    detected_version: None,
                    detail_message: "Opcional".into(),
                    can_auto_install: true,
                    download_url: None,
                    expected_sha256: None,
                },
            ]))
        }

        fn auto_provision(&self, id: DependencyId) -> Result<DependencyStatusItem, EnvCheckError> {
            Ok(DependencyStatusItem {
                id,
                display_name: "Driver de Monitor Virtual (IddCx)".into(),
                mandatory: true,
                status: CheckStatus::Ready,
                detected_version: Some("v25.7".into()),
                detail_message: "Instalado com sucesso".into(),
                can_auto_install: true,
                download_url: None,
                expected_sha256: None,
            })
        }
    }

    #[test]
    fn dashboard_snapshot_returns_defaults() {
        let state = DesktopAppState::default();
        let snap = get_dashboard_snapshot(&state).expect("snapshot should succeed");
        assert_eq!(snap.vm_state, VmRuntimeState::Stopped);
        assert_eq!(snap.control_port, DEFAULT_CONTROL_PORT);
        assert_eq!(snap.media_udp_port, DEFAULT_MEDIA_UDP_PORT);
        assert_eq!(snap.profile.width, 2340);
        assert_eq!(snap.profile.height, 1080);
        assert_eq!(snap.profile.max_fps, 120);
        assert!(snap.mute_host_audio_on_stream);
    }

    #[test]
    fn preflight_and_provision_handlers_delegate_to_provider() {
        let state = DesktopAppState::with_preflight(Box::new(StubPreflightProvider));
        let report = run_preflight_check(&state).expect("preflight should succeed");
        assert!(!report.all_mandatory_ready);
        assert_eq!(report.items.len(), 2);

        let provisioned = provision_dependency(&state, DependencyId::IddCxVirtualDisplay)
            .expect("provision should succeed");
        assert_eq!(provisioned.status, CheckStatus::Ready);
        assert_eq!(provisioned.detected_version.as_deref(), Some("v25.7"));
    }

    #[test]
    fn vm_lifecycle_start_restart_stop() {
        let state = DesktopAppState::default();

        let started = start_android_vm(&state).expect("start should succeed");
        assert_eq!(started.vm_state, VmRuntimeState::RunningVirtualDisplay);

        let restarted = restart_android_vm(&state).expect("restart should succeed");
        assert_eq!(restarted.vm_state, VmRuntimeState::RunningVirtualDisplay);

        let stopped = stop_android_vm(&state).expect("stop should succeed");
        assert_eq!(stopped.vm_state, VmRuntimeState::Stopped);
        assert!(stopped.active_client.is_none());
    }

    #[test]
    fn update_vm_settings_validates_and_persists() {
        let state = DesktopAppState::default();
        let valid = UpdateVmSettingsInput {
            profile: VmHardwareProfile {
                vm_index: 1,
                cpu_cores: 6,
                memory_mb: 6144,
                width: 2400,
                height: 1080,
                dpi: 440,
                max_fps: 144,
                prefer_vulkan: true,
            },
            auto_stop_after_disconnect_mins: 15,
            mute_host_audio_on_stream: false,
        };

        let updated = update_vm_settings(&state, valid.clone()).expect("valid settings accepted");
        assert_eq!(updated.profile, valid.profile);
        assert_eq!(updated.auto_stop_after_disconnect_mins, 15);
        assert!(!updated.mute_host_audio_on_stream);

        let mut bad_cpu = valid.clone();
        bad_cpu.profile.cpu_cores = 0;
        assert!(update_vm_settings(&state, bad_cpu).is_err());

        let mut bad_ram = valid.clone();
        bad_ram.profile.memory_mb = 512;
        assert!(update_vm_settings(&state, bad_ram).is_err());

        let mut bad_fps = valid;
        bad_fps.profile.max_fps = 240;
        assert!(update_vm_settings(&state, bad_fps).is_err());
    }

    #[test]
    fn generate_pairing_pin_returns_valid_qr_payload() {
        let state = DesktopAppState::default();
        let challenge =
            generate_pairing_pin(&state, "192.168.1.42".into(), Some("100.88.12.5".into()))
                .expect("pairing challenge should succeed");
        assert_eq!(challenge.pin_code.len(), 6);
        assert!(challenge.pin_code.chars().all(|c| c.is_ascii_digit()));
        assert_eq!(challenge.expires_in_secs, 120);

        let parsed: serde_json::Value =
            serde_json::from_str(&challenge.qr_payload_json).expect("valid JSON payload");
        assert_eq!(parsed["app"], "LunaMobile");
        assert_eq!(parsed["lan_ip"], "192.168.1.42");
        assert_eq!(parsed["tailscale_ip"], "100.88.12.5");
        assert_eq!(parsed["port"], DEFAULT_CONTROL_PORT);
        assert_eq!(parsed["pin"], challenge.pin_code);

        assert!(generate_pairing_pin(&state, "   ".into(), None).is_err());
    }

    #[test]
    fn dependency_id_serde_names_match_frontend_contract() {
        let cases = [
            (
                DependencyId::IddCxVirtualDisplay,
                "\"idd_cx_virtual_display\"",
            ),
            (DependencyId::MuMuPlayer12, "\"mu_mu_player12\""),
            (DependencyId::ScrcpyServer, "\"scrcpy_server\""),
            (DependencyId::GpuHardwareEncoder, "\"gpu_hardware_encoder\""),
            (DependencyId::CpuVirtualization, "\"cpu_virtualization\""),
            (DependencyId::WindowsFirewall, "\"windows_firewall\""),
            (DependencyId::TailscaleVpn, "\"tailscale_vpn\""),
        ];
        for (id, expected) in cases {
            assert_eq!(serde_json::to_string(&id).unwrap(), expected);
        }
    }
}
