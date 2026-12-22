//! Camada de comandos e estado do aplicativo Desktop (`apps/desktop/src-tauri`).
//!
//! Mantém toda a lógica de orquestração, persistência em disco, detecção de rede e validação
//! em funções Rust puras e testáveis em qualquer plataforma (Linux e Windows). Quando compilado
//! com `--features tauri-runtime`, expõe esses mesmos handlers via IPC do Tauri v2 (`WebView2`).

pub mod network;
pub mod persistence;

use luna_env_checker::{
    DependencyId, DependencyStatusItem, PreflightProvider, PreflightReport, SystemPreflightProvider,
};
use luna_host_core::control_server::ControlServerConfig;
use luna_host_core::session_runtime::{
    spawn_host_runtime, HostRuntimeHandle, SessionRuntimeConfig,
};
use luna_host_core::{
    HostDashboardSnapshot, LunaHostOrchestrator, PairedDeviceRecord, PairingChallenge,
};
use luna_mumu_controller::{InstalledAndroidApp, VmHardwareProfile};
use network::{detect_local_network_addresses, NetworkAddresses};
use persistence::{default_state_file_path, load_state, save_state_atomic, PersistedDesktopState};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const MIN_CPU_CORES: u8 = 1;
pub const MAX_CPU_CORES: u8 = 32;
pub const MIN_MEMORY_MB: u32 = 1024;
pub const MAX_MEMORY_MB: u32 = 65536;
pub const MIN_DISPLAY_WIDTH: u16 = 320;
pub const MIN_DISPLAY_HEIGHT: u16 = 240;
pub const MIN_DISPLAY_DPI: u16 = 120;
pub const MIN_TARGET_FPS: u8 = 30;
pub const MAX_TARGET_FPS: u8 = 144;
pub const TRUST_STORE_FILE_NAME: &str = "trusted_devices.json";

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

struct DesktopExtraState {
    paired_devices: Vec<PairedDeviceRecord>,
    installed_apps: Vec<InstalledAndroidApp>,
}

/// Estado compartilhado entre todos os comandos da UI Desktop.
pub struct DesktopAppState {
    orchestrator: Arc<LunaHostOrchestrator>,
    extra: Mutex<DesktopExtraState>,
    state_path: Option<PathBuf>,
    runtime_handle: Mutex<Option<HostRuntimeHandle>>,
}

impl Default for DesktopAppState {
    fn default() -> Self {
        Self {
            orchestrator: Arc::new(LunaHostOrchestrator::default()),
            extra: Mutex::new(DesktopExtraState {
                paired_devices: Vec::new(),
                installed_apps: Vec::new(),
            }),
            state_path: None,
            runtime_handle: Mutex::new(None),
        }
    }
}

impl DesktopAppState {
    pub fn new(orchestrator: LunaHostOrchestrator) -> Self {
        Self {
            orchestrator: Arc::new(orchestrator),
            extra: Mutex::new(DesktopExtraState {
                paired_devices: Vec::new(),
                installed_apps: Vec::new(),
            }),
            state_path: None,
            runtime_handle: Mutex::new(None),
        }
    }

    pub fn with_preflight(preflight: Box<dyn PreflightProvider>) -> Self {
        Self::new(LunaHostOrchestrator::new(preflight))
    }

    /// Abre (ou inicializa) o estado persistido no caminho padrão do sistema operacional.
    pub fn open_default() -> Self {
        let path = default_state_file_path();
        Self::open_at_path(path).unwrap_or_else(|err| {
            eprintln!("Aviso: falha ao carregar estado salvo ({err}); usando padrões.");
            Self::default()
        })
    }

    /// Abre (ou cria na primeira gravação) o estado persistido em `path`,
    /// reutilizando o mesmo diretório para a identidade ECDSA P-256 (`host_cert.pem` / `host_key.pem`)
    /// e o `trusted_devices.json`.
    pub fn open_at_path(path: PathBuf) -> Result<Self, String> {
        let persisted = load_state(&path)?;
        let data_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let trust_path = data_dir.join(TRUST_STORE_FILE_NAME);
        let orchestrator = LunaHostOrchestrator::with_storage(
            Box::new(SystemPreflightProvider::new()),
            data_dir,
            &trust_path,
            "LunaMobile-Host",
        )
        .map_err(|err| format!("falha ao inicializar identidade TLS/trust store: {err}"))?;

        orchestrator.update_vm_profile(
            persisted.profile,
            persisted.auto_stop_after_disconnect_mins,
            persisted.mute_host_audio_on_stream,
        );
        Ok(Self {
            orchestrator: Arc::new(orchestrator),
            extra: Mutex::new(DesktopExtraState {
                paired_devices: persisted.paired_devices,
                installed_apps: persisted.installed_apps,
            }),
            state_path: Some(path),
            runtime_handle: Mutex::new(None),
        })
    }

    pub fn orchestrator(&self) -> &LunaHostOrchestrator {
        &self.orchestrator
    }

    pub fn orchestrator_arc(&self) -> Arc<LunaHostOrchestrator> {
        Arc::clone(&self.orchestrator)
    }

    pub fn state_path(&self) -> Option<&Path> {
        self.state_path.as_deref()
    }

    /// Sobe o `ControlServer` TLS 1.3 e o `StreamingSessionRuntime` em background.
    pub async fn start_host_server(
        &self,
        control_bind_addr: SocketAddr,
        media_bind_addr: SocketAddr,
    ) -> Result<SocketAddr, String> {
        let cfg = SessionRuntimeConfig {
            control_config: ControlServerConfig {
                bind_addr: control_bind_addr,
                media_udp_port: media_bind_addr.port(),
                host_name: "LunaMobile-Host".into(),
                installed_packages: list_android_apps(self)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|a| a.package_name)
                    .collect(),
                require_pairing: true,
            },
            media_bind_addr,
            use_simulated_media: !self.orchestrator.using_real_emulator(),
            ..SessionRuntimeConfig::default()
        };

        let handle = spawn_host_runtime(self.orchestrator.clone(), cfg, None)
            .await
            .map_err(|err| format!("falha ao iniciar ControlServer TLS 1.3: {err}"))?;
        let bound_addr = handle.control_addr();
        *self
            .runtime_handle
            .lock()
            .expect("runtime handle mutex poisoned") = Some(handle);
        Ok(bound_addr)
    }

    /// Encerra de forma limpa o `ControlServer` e qualquer sessão de streaming ativa.
    pub async fn shutdown_host_server(&self) {
        let handle = self
            .runtime_handle
            .lock()
            .expect("runtime handle mutex poisoned")
            .take();
        if let Some(h) = handle {
            h.shutdown().await;
        }
    }

    fn build_snapshot(&self) -> HostDashboardSnapshot {
        let mut snap = self.orchestrator.snapshot();
        let extra = self.extra.lock().expect("desktop extra mutex poisoned");
        if snap.paired_devices.is_empty() && !extra.paired_devices.is_empty() {
            snap.paired_devices = extra.paired_devices.clone();
        }
        snap
    }

    fn persist_current(&self) -> Result<(), String> {
        let Some(path) = self.state_path.as_deref() else {
            return Ok(());
        };
        let snap = self.orchestrator.snapshot();
        let extra = self.extra.lock().expect("desktop extra mutex poisoned");
        let paired_devices = if snap.paired_devices.is_empty() {
            extra.paired_devices.clone()
        } else {
            snap.paired_devices
        };
        let payload = PersistedDesktopState {
            version: persistence::STATE_SCHEMA_VERSION,
            profile: snap.profile,
            auto_stop_after_disconnect_mins: snap.auto_stop_after_disconnect_mins,
            mute_host_audio_on_stream: snap.mute_host_audio_on_stream,
            paired_devices,
            installed_apps: extra.installed_apps.clone(),
        };
        drop(extra);
        save_state_atomic(path, &payload)
    }

    /// Registra ou atualiza um dispositivo pareado e persiste em disco.
    pub fn record_paired_device(&self, record: PairedDeviceRecord) -> Result<(), String> {
        {
            let mut extra = self.extra.lock().expect("desktop extra mutex poisoned");
            if let Some(existing) = extra
                .paired_devices
                .iter_mut()
                .find(|d| d.device_id == record.device_id)
            {
                *existing = record;
            } else {
                extra.paired_devices.push(record);
            }
        }
        self.persist_current()
    }
}

fn derive_app_from_apk_path(apk_path: &Path) -> Result<InstalledAndroidApp, String> {
    let file_name = apk_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "nome de arquivo APK inválido".to_string())?;
    let stem = file_name
        .strip_suffix(".apk")
        .or_else(|| file_name.strip_suffix(".APK"))
        .unwrap_or(file_name)
        .trim();
    let app_name = if stem.is_empty() {
        "App Instalado".to_string()
    } else {
        stem.replace(['_', '-'], " ")
    };
    let mut slug = String::new();
    let mut prev_dot = true;
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dot = false;
        } else if !prev_dot {
            slug.push('.');
            prev_dot = true;
        }
    }
    let slug = slug.trim_matches('.');
    let package_name = format!(
        "com.local.{}",
        if slug.is_empty() { "sideload" } else { slug }
    );
    Ok(InstalledAndroidApp {
        package_name,
        app_name,
        version: "1.0.0".into(),
    })
}

/// Retorna o retrato atual do host (estado da VM, GPU/encoder, portas, perfil e pareamentos).
pub fn get_dashboard_snapshot(state: &DesktopAppState) -> Result<HostDashboardSnapshot, String> {
    Ok(state.build_snapshot())
}

/// Detecta os endereços IPv4 locais (LAN privada e Tailscale `100.64.0.0/10`).
pub fn get_network_addresses() -> Result<NetworkAddresses, String> {
    Ok(detect_local_network_addresses())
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
    state
        .orchestrator
        .start_vm()
        .map_err(|err| err.to_string())?;
    Ok(state.build_snapshot())
}

/// Encerra a máquina Android e libera recursos do host.
pub fn stop_android_vm(state: &DesktopAppState) -> Result<HostDashboardSnapshot, String> {
    state
        .orchestrator
        .stop_vm()
        .map_err(|err| err.to_string())?;
    Ok(state.build_snapshot())
}

/// Reinicia a máquina Android de forma controlada via `LunaHostOrchestrator`.
pub fn restart_android_vm(state: &DesktopAppState) -> Result<HostDashboardSnapshot, String> {
    state
        .orchestrator
        .restart_vm()
        .map_err(|err| err.to_string())?;
    Ok(state.build_snapshot())
}

/// Valida, aplica e persiste as configurações de hardware, áudio e auto-stop da VM.
pub fn update_vm_settings(
    state: &DesktopAppState,
    settings: UpdateVmSettingsInput,
) -> Result<HostDashboardSnapshot, String> {
    settings.validate()?;
    state.orchestrator.update_vm_profile(
        settings.profile,
        settings.auto_stop_after_disconnect_mins,
        settings.mute_host_audio_on_stream,
    );
    state.persist_current()?;
    Ok(state.build_snapshot())
}

/// Gera um novo PIN CSPRNG de 6 dígitos e payload JSON de QR Code com fingerprint SHA-256 real.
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

/// Lista os pacotes Android instalados via `LunaHostOrchestrator` (`MuMuManager.exe` / estado persistido).
pub fn list_android_apps(state: &DesktopAppState) -> Result<Vec<InstalledAndroidApp>, String> {
    let live_apps = state.orchestrator.list_installed_apps().unwrap_or_default();
    if !live_apps.is_empty() {
        return Ok(live_apps);
    }
    let extra = state.extra.lock().expect("desktop extra mutex poisoned");
    Ok(extra.installed_apps.clone())
}

/// Valida um arquivo `.apk` local, instala via `LunaHostOrchestrator` (`MuMuCliController` / fallback)
/// e persiste o catálogo atualizado em disco.
pub fn install_android_apk(
    state: &DesktopAppState,
    apk_path: String,
) -> Result<InstalledAndroidApp, String> {
    let trimmed = apk_path.trim();
    if trimmed.is_empty() {
        return Err("informe o caminho do arquivo .apk".into());
    }
    if trimmed.contains('\0') {
        return Err("caminho de arquivo APK inválido".into());
    }
    let path = Path::new(trimmed);
    let has_apk_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("apk"));
    if !has_apk_ext {
        return Err("o arquivo selecionado deve ter extensão .apk".into());
    }
    if !path.is_file() {
        return Err(format!("arquivo APK não encontrado em '{trimmed}'"));
    }

    state
        .orchestrator
        .install_apk(trimmed)
        .map_err(|err| err.to_string())?;

    let app = derive_app_from_apk_path(path)?;
    {
        let mut extra = state.extra.lock().expect("desktop extra mutex poisoned");
        if let Some(existing) = extra
            .installed_apps
            .iter_mut()
            .find(|item| item.package_name == app.package_name)
        {
            *existing = app.clone();
        } else {
            extra.installed_apps.insert(0, app.clone());
        }
    }
    state.persist_current()?;
    Ok(app)
}

/// Wrappers IPC do Tauri v2 habilitados automaticamente no Windows ou com `--features tauri-runtime`.
#[cfg(any(feature = "tauri-runtime", target_os = "windows"))]
pub mod tauri_commands {
    use super::*;
    use tauri::{Manager, State};

    #[tauri::command(rename_all = "snake_case")]
    pub fn get_dashboard_snapshot(
        state: State<'_, DesktopAppState>,
    ) -> Result<HostDashboardSnapshot, String> {
        super::get_dashboard_snapshot(&state)
    }

    #[tauri::command(rename_all = "snake_case")]
    pub fn get_network_addresses() -> Result<NetworkAddresses, String> {
        super::get_network_addresses()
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

    #[tauri::command(rename_all = "snake_case")]
    pub fn list_android_apps(
        state: State<'_, DesktopAppState>,
    ) -> Result<Vec<InstalledAndroidApp>, String> {
        super::list_android_apps(&state)
    }

    #[tauri::command(rename_all = "snake_case")]
    pub fn install_android_apk(
        state: State<'_, DesktopAppState>,
        apk_path: String,
    ) -> Result<InstalledAndroidApp, String> {
        super::install_android_apk(&state, apk_path)
    }

    pub fn run_tauri_app() {
        let initial_state = DesktopAppState::open_default();
        let control_bind = SocketAddr::from(([0, 0, 0, 0], luna_host_core::DEFAULT_CONTROL_PORT));
        let media_bind = SocketAddr::from(([0, 0, 0, 0], luna_host_core::DEFAULT_MEDIA_UDP_PORT));

        tauri::Builder::default()
            .manage(initial_state)
            .setup(move |app| {
                let app_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let state = app_handle.state::<DesktopAppState>();
                    if let Err(err) = state.start_host_server(control_bind, media_bind).await {
                        eprintln!("Erro ao iniciar ControlServer TLS 1.3 em {control_bind}: {err}");
                    }
                });
                Ok(())
            })
            .invoke_handler(tauri::generate_handler![
                get_dashboard_snapshot,
                get_network_addresses,
                run_preflight_check,
                provision_dependency,
                start_android_vm,
                stop_android_vm,
                restart_android_vm,
                update_vm_settings,
                generate_pairing_pin,
                list_android_apps,
                install_android_apk,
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
    use network::{
        classify_local_ipv4s, is_lan_ipv4, is_tailscale_ipv4, parse_ip_addr_show_output,
        parse_ipconfig_output,
    };
    use std::fs;
    use std::net::Ipv4Addr;
    use std::time::{SystemTime, UNIX_EPOCH};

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

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock valid")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lunamobile-desktop-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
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
    fn disk_persistence_roundtrips_settings_devices_and_apps() {
        let dir = make_temp_dir("persist");
        let state_file = dir.join("desktop-state.json");
        let apk_file = dir.join("Genshin_Impact.apk");
        fs::write(&apk_file, b"fake-apk-bytes").expect("write fake apk");

        let state = DesktopAppState::open_at_path(state_file.clone()).expect("open fresh state");
        let settings = UpdateVmSettingsInput {
            profile: VmHardwareProfile {
                vm_index: 2,
                cpu_cores: 8,
                memory_mb: 6144,
                width: 2560,
                height: 1600,
                dpi: 320,
                max_fps: 120,
                prefer_vulkan: true,
            },
            auto_stop_after_disconnect_mins: 30,
            mute_host_audio_on_stream: false,
        };
        update_vm_settings(&state, settings.clone()).expect("save settings");
        state
            .record_paired_device(PairedDeviceRecord {
                device_id: "phone-1".into(),
                device_name: "Galaxy S24".into(),
                cert_fingerprint_sha256: "AA:BB:CC".into(),
                last_resolution: "2340x1080@120Hz".into(),
            })
            .expect("save paired device");
        let installed = install_android_apk(&state, apk_file.to_string_lossy().into_owned())
            .expect("install apk");
        assert_eq!(installed.app_name, "Genshin Impact");
        assert_eq!(installed.package_name, "com.local.genshin.impact");

        // Garante que não sobrou arquivo temporário `.tmp` após escrita atômica.
        assert!(!dir.join(".desktop-state.json.tmp").exists());

        // Recarrega em nova instância e confirma persistência integral.
        let reloaded = DesktopAppState::open_at_path(state_file.clone()).expect("reload state");
        let snap = get_dashboard_snapshot(&reloaded).expect("snapshot reloaded");
        assert_eq!(snap.profile, settings.profile);
        assert_eq!(snap.auto_stop_after_disconnect_mins, 30);
        assert!(!snap.mute_host_audio_on_stream);
        assert_eq!(snap.paired_devices.len(), 1);
        assert_eq!(snap.paired_devices[0].device_name, "Galaxy S24");

        let apps = list_android_apps(&reloaded).expect("list reloaded apps");
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].package_name, "com.local.genshin.impact");

        // Arquivo corrompido deve retornar erro explícito em vez de panic.
        fs::write(&state_file, "{corrupt-json").expect("corrupt state file");
        assert!(DesktopAppState::open_at_path(state_file).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_android_apk_validates_path_and_extension() {
        let state = DesktopAppState::default();
        assert!(install_android_apk(&state, "   ".into()).is_err());
        assert!(install_android_apk(&state, "/tmp/not-an-app.zip".into()).is_err());
        assert!(install_android_apk(&state, "/tmp/does-not-exist-luna.apk".into()).is_err());
    }

    #[test]
    fn classifies_lan_and_tailscale_ipv4_ranges() {
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(100, 63, 255, 255)));
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(100, 128, 0, 1)));

        assert!(is_lan_ipv4(Ipv4Addr::new(192, 168, 1, 42)));
        assert!(is_lan_ipv4(Ipv4Addr::new(10, 0, 0, 8)));
        assert!(is_lan_ipv4(Ipv4Addr::new(172, 16, 5, 1)));
        assert!(is_lan_ipv4(Ipv4Addr::new(172, 31, 255, 10)));
        assert!(!is_lan_ipv4(Ipv4Addr::new(172, 32, 0, 1)));
        assert!(!is_lan_ipv4(Ipv4Addr::new(8, 8, 8, 8)));
        assert!(!is_lan_ipv4(Ipv4Addr::new(127, 0, 0, 1)));

        let classified = classify_local_ipv4s(&[
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(169, 254, 10, 2),
            Ipv4Addr::new(10, 0, 2, 15),
            Ipv4Addr::new(192, 168, 1, 55),
            Ipv4Addr::new(100, 88, 12, 5),
            Ipv4Addr::new(203, 0, 113, 10),
        ]);
        assert_eq!(classified.lan_ip.as_deref(), Some("192.168.1.55"));
        assert_eq!(classified.tailscale_ip.as_deref(), Some("100.88.12.5"));
        assert_eq!(classified.all_ipv4.len(), 4);
    }

    #[test]
    fn parses_linux_and_windows_ip_command_outputs() {
        let linux = "1: lo    inet 127.0.0.1/8 scope host lo\n2: eth0  inet 192.168.0.21/24 brd 192.168.0.255 scope global eth0\n3: tailscale0 inet 100.77.5.9/32 scope global tailscale0\n";
        let parsed_linux = classify_local_ipv4s(&parse_ip_addr_show_output(linux));
        assert_eq!(parsed_linux.lan_ip.as_deref(), Some("192.168.0.21"));
        assert_eq!(parsed_linux.tailscale_ip.as_deref(), Some("100.77.5.9"));

        let windows = "   IPv4 Address. . . . . . . . . . . : 192.168.1.88(Preferred)\r\n   Endereço IPv4. . . . . . . . . . : 100.101.102.103(Preferencial)\r\n";
        let parsed_windows = classify_local_ipv4s(&parse_ipconfig_output(windows));
        assert_eq!(parsed_windows.lan_ip.as_deref(), Some("192.168.1.88"));
        assert_eq!(
            parsed_windows.tailscale_ip.as_deref(),
            Some("100.101.102.103")
        );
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
        assert_eq!(
            parsed["cert_fingerprint_sha256"],
            state.orchestrator().host_cert_fingerprint_sha256()
        );

        assert!(generate_pairing_pin(&state, "   ".into(), None).is_err());
    }

    #[tokio::test]
    async fn persists_host_identity_and_starts_background_control_server() {
        let dir = make_temp_dir("host-runtime");
        let state_file = dir.join("desktop-state.json");

        let state1 = DesktopAppState::open_at_path(state_file.clone()).expect("open state");
        let fp1 = state1
            .orchestrator()
            .host_cert_fingerprint_sha256()
            .to_string();
        assert_eq!(fp1.len(), 64);
        assert!(dir.join("host_cert.pem").exists());
        assert!(dir.join("host_key.pem").exists());

        let addr = state1
            .start_host_server(
                "127.0.0.1:0".parse().unwrap(),
                "127.0.0.1:0".parse().unwrap(),
            )
            .await
            .expect("start background control server");
        assert!(addr.port() > 0);
        state1.shutdown_host_server().await;

        let state2 = DesktopAppState::open_at_path(state_file).expect("reload state");
        assert_eq!(
            state2.orchestrator().host_cert_fingerprint_sha256(),
            fp1.as_str()
        );

        let _ = fs::remove_dir_all(&dir);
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
