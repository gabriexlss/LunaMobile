//! Persistência local em disco do estado do LunaMobile Desktop (`desktop-state.json`).
//!
//! Caminhos padrão:
//! - Windows: `%LOCALAPPDATA%\LunaMobile\desktop-state.json`
//! - Linux/macOS: `$XDG_CONFIG_HOME/lunamobile/desktop-state.json` ou `~/.config/lunamobile/desktop-state.json`

use luna_host_core::PairedDeviceRecord;
use luna_mumu_controller::{InstalledAndroidApp, VmHardwareProfile};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const STATE_SCHEMA_VERSION: u32 = 1;
pub const STATE_FILE_NAME: &str = "desktop-state.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedDesktopState {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default)]
    pub profile: VmHardwareProfile,
    #[serde(default = "default_auto_stop_mins")]
    pub auto_stop_after_disconnect_mins: u16,
    #[serde(default = "default_mute_host_audio")]
    pub mute_host_audio_on_stream: bool,
    #[serde(default)]
    pub paired_devices: Vec<PairedDeviceRecord>,
    #[serde(default)]
    pub installed_apps: Vec<InstalledAndroidApp>,
}

fn default_schema_version() -> u32 {
    STATE_SCHEMA_VERSION
}

fn default_auto_stop_mins() -> u16 {
    10
}

fn default_mute_host_audio() -> bool {
    true
}

impl Default for PersistedDesktopState {
    fn default() -> Self {
        Self {
            version: STATE_SCHEMA_VERSION,
            profile: VmHardwareProfile::default(),
            auto_stop_after_disconnect_mins: default_auto_stop_mins(),
            mute_host_audio_on_stream: default_mute_host_audio(),
            paired_devices: Vec::new(),
            installed_apps: Vec::new(),
        }
    }
}

/// Resolve o caminho padrão de persistência respeitando as convenções de cada SO.
pub fn default_state_file_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local_app_data)
                .join("LunaMobile")
                .join(STATE_FILE_NAME);
        }
        if let Some(user_profile) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(user_profile)
                .join("AppData")
                .join("Local")
                .join("LunaMobile")
                .join(STATE_FILE_NAME);
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("lunamobile").join(STATE_FILE_NAME);
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home)
                    .join(".config")
                    .join("lunamobile")
                    .join(STATE_FILE_NAME);
            }
        }
    }

    std::env::temp_dir()
        .join("lunamobile")
        .join(STATE_FILE_NAME)
}

/// Carrega o estado salvo em disco; retorna `Default` quando o arquivo ainda não existe.
pub fn load_state(path: &Path) -> Result<PersistedDesktopState, String> {
    if !path.exists() {
        return Ok(PersistedDesktopState::default());
    }
    let raw = fs::read_to_string(path).map_err(|err| {
        format!(
            "falha ao ler estado persistido em '{}': {err}",
            path.display()
        )
    })?;
    serde_json::from_str::<PersistedDesktopState>(&raw)
        .map_err(|err| format!("JSON inválido em '{}': {err}", path.display()))
}

/// Grava o estado em disco de forma atômica (arquivo temporário no mesmo diretório + rename).
pub fn save_state_atomic(path: &Path, state: &PersistedDesktopState) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|err| {
        format!(
            "falha ao criar diretório de configuração '{}': {err}",
            parent.display()
        )
    })?;

    let json = serde_json::to_string_pretty(state)
        .map_err(|err| format!("falha ao serializar estado persistido: {err}"))?;

    let tmp_name = format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(STATE_FILE_NAME)
    );
    let tmp_path = parent.join(tmp_name);

    fs::write(&tmp_path, json.as_bytes()).map_err(|err| {
        format!(
            "falha ao gravar arquivo temporário '{}': {err}",
            tmp_path.display()
        )
    })?;

    // No Windows, `rename` pode falhar se o destino existir; removemos após o `.tmp` estar íntegro.
    #[cfg(target_os = "windows")]
    if path.exists() {
        let _ = fs::remove_file(path);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "falha ao finalizar escrita atômica em '{}': {err}",
            path.display()
        ));
    }

    Ok(())
}
