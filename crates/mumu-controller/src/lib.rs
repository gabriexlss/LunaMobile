//! Controle silencioso da Máquina Android via `MuMuManager.exe` (`crates/mumu-controller`).
//!
//! Responsabilidades:
//! - Iniciar, reiniciar e desligar a instância sem abrir o launcher visual do MuMu.
//! - Aplicar perfil de hardware (vCPUs, RAM, Vulkan, resolução/DPI do celular conectado, `root=0`, `app_keptlive=false`).
//! - Extrair `adb_port`, `pid` e `render_wnd` (superfície gráfica pura do Android) do JSON `MuMuManager.exe info`.
//! - Posicionar a janela no Monitor Virtual `IddCx` na diagonal `(-width, -height)` e ocultá-la da barra de tarefas.

use luna_protocol::VmRuntimeState;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum EmulatorError {
    #[error("MuMuManager.exe não encontrado em '{0}'")]
    BinaryNotFound(String),
    #[error("falha ao executar comando MuMuManager: {0}")]
    CommandFailed(String),
    #[error("JSON inválido retornado pelo MuMuManager: {0}")]
    InvalidJson(String),
}

/// Estrutura JSON retornada por `MuMuManager.exe info -v <index>`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MuMuRawInstanceInfo {
    pub index: String,
    pub name: String,
    #[serde(default)]
    pub is_process_started: bool,
    #[serde(default)]
    pub is_android_started: bool,
    #[serde(default)]
    pub adb_host_ip: Option<String>,
    #[serde(default)]
    pub adb_port: Option<u16>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub headless_pid: Option<u32>,
    #[serde(default)]
    pub main_wnd: Option<String>,
    #[serde(default)]
    pub render_wnd: Option<String>,
}

impl MuMuRawInstanceInfo {
    /// Converte o `render_wnd` hexadecimal (ex.: `"00B30C7A"`) para handle numérico `HWND` (`usize`).
    pub fn render_hwnd(&self) -> Option<usize> {
        self.render_wnd
            .as_deref()
            .and_then(|hex| usize::from_str_radix(hex.trim_start_matches("0x"), 16).ok())
            .filter(|&h| h != 0)
    }

    pub fn parse_json(raw: &str) -> Result<Self, EmulatorError> {
        serde_json::from_str(raw).map_err(|e| EmulatorError::InvalidJson(e.to_string()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VmHardwareProfile {
    pub vm_index: u32,
    pub cpu_cores: u8,
    pub memory_mb: u32,
    pub width: u16,
    pub height: u16,
    pub dpi: u16,
    pub max_fps: u8,
    pub prefer_vulkan: bool,
}

impl Default for VmHardwareProfile {
    fn default() -> Self {
        Self {
            vm_index: 0,
            cpu_cores: 4,
            memory_mb: 4096, // seguro para host de 16 GB DDR5; ajustável para 6144 MB na UI
            width: 2340,
            height: 1080,
            dpi: 420,
            max_fps: 120,
            prefer_vulkan: true,
        }
    }
}

/// Coordenadas diagonais do Monitor Virtual `IddCx` para evitar fuga acidental do mouse físico.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualDisplayPlacement {
    pub pos_x: i32,
    pub pos_y: i32,
    pub width: u16,
    pub height: u16,
}

impl VirtualDisplayPlacement {
    pub fn diagonal_top_left(width: u16, height: u16) -> Self {
        Self {
            pos_x: -(width as i32),
            pos_y: -(height as i32),
            width,
            height,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledAndroidApp {
    pub package_name: String,
    pub app_name: String,
    pub version: String,
}

pub trait EmulatorController: Send + Sync {
    fn query_state(
        &self,
        vm_index: u32,
    ) -> Result<(VmRuntimeState, Option<MuMuRawInstanceInfo>), EmulatorError>;
    fn apply_profile(&self, profile: &VmHardwareProfile) -> Result<(), EmulatorError>;
    fn start_silent(
        &self,
        vm_index: u32,
        launch_package: Option<&str>,
    ) -> Result<MuMuRawInstanceInfo, EmulatorError>;
    fn stop_instance(&self, vm_index: u32) -> Result<(), EmulatorError>;
    fn list_installed_apps(&self, vm_index: u32)
        -> Result<Vec<InstalledAndroidApp>, EmulatorError>;
    fn install_apk(&self, vm_index: u32, apk_path: &str) -> Result<(), EmulatorError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_mumu_manager_info_json() {
        let sample = r#"{
            "adb_host_ip": "127.0.0.1",
            "adb_port": 16384,
            "headless_pid": 20868,
            "index": "0",
            "is_android_started": true,
            "is_process_started": true,
            "main_wnd": "00840F4E",
            "name": "LunaMobile-VM",
            "pid": 15112,
            "render_wnd": "00B30C7A"
        }"#;
        let info = MuMuRawInstanceInfo::parse_json(sample).unwrap();
        assert_eq!(info.adb_port, Some(16384));
        assert_eq!(info.render_hwnd(), Some(0x00B3_0C7A));
        let placement = VirtualDisplayPlacement::diagonal_top_left(2340, 1080);
        assert_eq!((placement.pos_x, placement.pos_y), (-2340, -1080));
    }
}
