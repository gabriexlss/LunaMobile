//! Controle silencioso da Máquina Android via `MuMuManager.exe` (`crates/mumu-controller`).
//!
//! Responsabilidades:
//! - Iniciar, reiniciar e desligar a instância sem abrir o launcher visual do MuMu.
//! - Aplicar perfil de hardware (vCPUs, RAM, Vulkan, resolução/DPI do celular conectado, `root=false`, `app_keptlive=false`).
//! - Extrair `adb_port`, `pid` e `render_wnd` (superfície gráfica pura do Android) do JSON `MuMuManager.exe info`.
//! - Posicionar a janela no Monitor Virtual `IddCx` na diagonal `(-width, -height)` e ocultá-la da barra de tarefas.

pub mod cli;
pub mod window;

pub use cli::{
    build_info_args, build_install_apk_args, build_launch_args, build_list_apps_args,
    build_profile_setting_pairs, build_setting_args, build_shutdown_args,
    parse_installed_apps_json, parse_instance_state, CliRunner, CommandOutput, MuMuCliController,
    SystemCliRunner,
};
pub use window::{
    compute_toolwindow_exstyle, isolate_window_on_virtual_display, parse_hwnd_hex,
    EXSTYLE_APPWINDOW, EXSTYLE_TOOLWINDOW,
};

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
        self.render_wnd.as_deref().and_then(parse_hwnd_hex)
    }

    /// Converte o `main_wnd` hexadecimal (ex.: `"00840F4E"`) para handle numérico `HWND` (`usize`).
    pub fn main_hwnd(&self) -> Option<usize> {
        self.main_wnd.as_deref().and_then(parse_hwnd_hex)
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    struct MockRunner {
        calls: Mutex<Vec<Vec<String>>>,
        responses: Mutex<Vec<CommandOutput>>,
    }

    impl MockRunner {
        fn new(responses: Vec<CommandOutput>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(responses),
            }
        }

        fn recorded_calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl CliRunner for MockRunner {
        fn run(&self, _executable: &Path, args: &[String]) -> Result<CommandOutput, EmulatorError> {
            self.calls.lock().unwrap().push(args.to_vec());
            let mut list = self.responses.lock().unwrap();
            if list.is_empty() {
                return Ok(CommandOutput {
                    success: true,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
            Ok(list.remove(0))
        }
    }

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
        assert_eq!(info.main_hwnd(), Some(0x0084_0F4E));
        let placement = VirtualDisplayPlacement::diagonal_top_left(2340, 1080);
        assert_eq!((placement.pos_x, placement.pos_y), (-2340, -1080));
    }

    #[test]
    fn parses_instance_state_for_running_starting_stopped_and_error() {
        let running = r#"{"index":"0","name":"VM","is_process_started":true,"is_android_started":true,"adb_port":16384}"#;
        let (st, info) = parse_instance_state(running, 0).unwrap();
        assert_eq!(st, VmRuntimeState::RunningVirtualDisplay);
        assert_eq!(info.unwrap().adb_port, Some(16384));

        let starting = r#"{"0":{"index":"0","name":"VM","is_process_started":true,"is_android_started":false}}"#;
        let (st, _) = parse_instance_state(starting, 0).unwrap();
        assert_eq!(st, VmRuntimeState::Starting);

        let stopped_err = r#"{"errcode":-1,"errmsg":"player not running"}"#;
        let (st, info) = parse_instance_state(stopped_err, 0).unwrap();
        assert_eq!(st, VmRuntimeState::Stopped);
        assert!(info.is_none());

        let empty = "";
        let (st, info) = parse_instance_state(empty, 0).unwrap();
        assert_eq!(st, VmRuntimeState::Stopped);
        assert!(info.is_none());
    }

    #[test]
    fn builds_expected_mumu_cli_arguments_for_profile_and_controls() {
        let profile = VmHardwareProfile {
            vm_index: 2,
            cpu_cores: 6,
            memory_mb: 6144,
            width: 2400,
            height: 1080,
            dpi: 420,
            max_fps: 144,
            prefer_vulkan: true,
        };
        let setting_args = build_setting_args(&profile);
        assert_eq!(&setting_args[..3], &["setting", "-v", "2"]);
        let joined = setting_args.join(" ");
        assert!(joined.contains("-k performance_cpu.custom -val 6"));
        assert!(joined.contains("-k performance_mem.custom -val 6.000000"));
        assert!(joined.contains("-k resolution_width.custom -val 2400"));
        assert!(joined.contains("-k resolution_height.custom -val 1080"));
        assert!(joined.contains("-k resolution_dpi.custom -val 420"));
        assert!(joined.contains("-k max_frame_rate -val 144"));
        assert!(joined.contains("-k renderer_mode -val vk"));
        assert!(joined.contains("-k root_permission -val false"));
        assert!(joined.contains("-k app_keptlive -val false"));

        assert_eq!(
            build_launch_args(2, Some("com.example.game")),
            vec!["control", "-v", "2", "launch", "-pkg", "com.example.game"]
        );
        assert_eq!(
            build_launch_args(0, None),
            vec!["control", "-v", "0", "launch"]
        );
        assert_eq!(
            build_shutdown_args(1),
            vec!["control", "-v", "1", "shutdown"]
        );
        assert_eq!(
            build_list_apps_args(0),
            vec!["control", "-v", "0", "app", "info", "-i"]
        );
        assert_eq!(
            build_install_apk_args(0, r"C:\Games\sample.apk"),
            vec![
                "control",
                "-v",
                "0",
                "app",
                "install",
                "-apk",
                r"C:\Games\sample.apk"
            ]
        );
    }

    #[test]
    fn parses_mumu_installed_apps_map_and_array_formats() {
        let map_json = r#"{
            "active": "com.mumu.launcher",
            "com.netease.onmyoji": {
                "app_name": "Onmyoji",
                "version": "1.7.69"
            },
            "com.miHoYo.GenshinImpact": {
                "app_name": "Genshin Impact",
                "version": "5.2.0"
            }
        }"#;
        let apps = parse_installed_apps_json(map_json).unwrap();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].package_name, "com.miHoYo.GenshinImpact");
        assert_eq!(apps[0].app_name, "Genshin Impact");
        assert_eq!(apps[0].version, "5.2.0");
        assert_eq!(apps[1].package_name, "com.netease.onmyoji");

        let array_json = r#"[
            {"package_name": "com.example.a", "app_name": "App A", "version": "1.0"}
        ]"#;
        let apps_arr = parse_installed_apps_json(array_json).unwrap();
        assert_eq!(
            apps_arr,
            vec![InstalledAndroidApp {
                package_name: "com.example.a".into(),
                app_name: "App A".into(),
                version: "1.0".into(),
            }]
        );
    }

    #[test]
    fn cli_controller_dispatches_commands_via_runner() {
        let runner = Arc::new(MockRunner::new(vec![
            CommandOutput {
                success: true,
                stdout: "{}".into(),
                stderr: String::new(),
            },
            CommandOutput {
                success: true,
                stdout: r#"{"active":"launcher","com.test.game":{"app_name":"Test Game","version":"2.0"}}"#.into(),
                stderr: String::new(),
            },
            CommandOutput {
                success: true,
                stdout: "ok".into(),
                stderr: String::new(),
            },
        ]));
        let controller = MuMuCliController::with_runner(r"C:\MuMu\MuMuManager.exe", runner.clone());

        controller
            .apply_profile(&VmHardwareProfile::default())
            .unwrap();
        let apps = controller.list_installed_apps(0).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].package_name, "com.test.game");
        controller.install_apk(0, "/tmp/demo.apk").unwrap();

        let calls = runner.recorded_calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0][0], "setting");
        assert_eq!(calls[1], vec!["control", "-v", "0", "app", "info", "-i"]);
        assert_eq!(
            calls[2],
            vec![
                "control",
                "-v",
                "0",
                "app",
                "install",
                "-apk",
                "/tmp/demo.apk"
            ]
        );
    }

    #[test]
    fn computes_toolwindow_exstyle_and_parses_hwnd_hex() {
        let initial = EXSTYLE_APPWINDOW | 0x0000_0100;
        let updated = compute_toolwindow_exstyle(initial);
        assert_ne!(updated & EXSTYLE_TOOLWINDOW, 0);
        assert_eq!(updated & EXSTYLE_APPWINDOW, 0);
        assert_ne!(updated & 0x0000_0100, 0);

        assert_eq!(parse_hwnd_hex("00B30C7A"), Some(0x00B3_0C7A));
        assert_eq!(parse_hwnd_hex("0x00840F4E"), Some(0x0084_0F4E));
        assert_eq!(parse_hwnd_hex("00000000"), None);
        assert_eq!(parse_hwnd_hex("invalid"), None);
    }
}
