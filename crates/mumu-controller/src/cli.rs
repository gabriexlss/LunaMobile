//! Implementação real do `EmulatorController` invocando `MuMuManager.exe`.

use crate::window::{isolate_window_on_virtual_display, parse_hwnd_hex};
use crate::{
    EmulatorController, EmulatorError, InstalledAndroidApp, MuMuRawInstanceInfo,
    VirtualDisplayPlacement, VmHardwareProfile,
};
use luna_protocol::VmRuntimeState;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// Saída bruta da execução de um comando `MuMuManager`.
#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Abstração para execução de CLI, permitindo testes unitários determinísticos sem `MuMuManager.exe`.
pub trait CliRunner: Send + Sync {
    fn run(&self, executable: &Path, args: &[String]) -> Result<CommandOutput, EmulatorError>;
}

/// Executor padrão baseado em `std::process::Command`.
#[derive(Debug, Default)]
pub struct SystemCliRunner;

impl CliRunner for SystemCliRunner {
    fn run(&self, executable: &Path, args: &[String]) -> Result<CommandOutput, EmulatorError> {
        if !executable.exists() {
            return Err(EmulatorError::BinaryNotFound(
                executable.display().to_string(),
            ));
        }
        let output = Command::new(executable)
            .args(args)
            .output()
            .map_err(|e| EmulatorError::CommandFailed(format!("erro ao invocar CLI: {e}")))?;
        Ok(CommandOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// Monta os argumentos para `MuMuManager.exe info -v <vm_index>`.
pub fn build_info_args(vm_index: u32) -> Vec<String> {
    vec!["info".into(), "-v".into(), vm_index.to_string()]
}

/// Gera os pares `(chave, valor)` aplicados pelo `apply_profile` no `MuMuManager`.
///
/// Inclui `renderer_mode=vk` (quando `prefer_vulkan`), `root_permission=false` e
/// `app_keptlive=false` (para evitar travamento do `InputManager` com `scrcpy-server`).
pub fn build_profile_setting_pairs(profile: &VmHardwareProfile) -> Vec<(&'static str, String)> {
    let mem_gb = (profile.memory_mb as f64 / 1024.0).max(0.5);
    vec![
        ("performance_mode", "custom".into()),
        ("performance_cpu.custom", profile.cpu_cores.to_string()),
        ("performance_mem.custom", format!("{mem_gb:.6}")),
        ("resolution_mode", "custom".into()),
        ("resolution_width.custom", profile.width.to_string()),
        ("resolution_height.custom", profile.height.to_string()),
        ("resolution_dpi.custom", profile.dpi.to_string()),
        ("max_frame_rate", profile.max_fps.to_string()),
        (
            "renderer_mode",
            if profile.prefer_vulkan { "vk" } else { "dx" }.into(),
        ),
        ("root_permission", "false".into()),
        ("app_keptlive", "false".into()),
    ]
}

/// Monta o comando `MuMuManager.exe setting -v <idx> -k <k> -val <v> ...`.
pub fn build_setting_args(profile: &VmHardwareProfile) -> Vec<String> {
    let pairs = build_profile_setting_pairs(profile);
    let mut args = Vec::with_capacity(3 + pairs.len() * 4);
    args.push("setting".into());
    args.push("-v".into());
    args.push(profile.vm_index.to_string());
    for (key, value) in pairs {
        args.push("-k".into());
        args.push(key.into());
        args.push("-val".into());
        args.push(value);
    }
    args
}

/// Monta os argumentos para `control -v <idx> launch [-pkg <package>]`.
pub fn build_launch_args(vm_index: u32, launch_package: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "control".into(),
        "-v".into(),
        vm_index.to_string(),
        "launch".into(),
    ];
    if let Some(pkg) = launch_package.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("-pkg".into());
        args.push(pkg.into());
    }
    args
}

/// Monta os argumentos para `control -v <idx> shutdown`.
pub fn build_shutdown_args(vm_index: u32) -> Vec<String> {
    vec![
        "control".into(),
        "-v".into(),
        vm_index.to_string(),
        "shutdown".into(),
    ]
}

/// Monta os argumentos para `control -v <idx> app info -i`.
pub fn build_list_apps_args(vm_index: u32) -> Vec<String> {
    vec![
        "control".into(),
        "-v".into(),
        vm_index.to_string(),
        "app".into(),
        "info".into(),
        "-i".into(),
    ]
}

/// Monta os argumentos para `control -v <idx> app install -apk <path>`.
pub fn build_install_apk_args(vm_index: u32, apk_path: &str) -> Vec<String> {
    vec![
        "control".into(),
        "-v".into(),
        vm_index.to_string(),
        "app".into(),
        "install".into(),
        "-apk".into(),
        apk_path.into(),
    ]
}

/// Parse resiliente da saída JSON de `MuMuManager.exe info -v <idx>`.
///
/// Trata objeto único, mapa indexado (`{"0": {...}}`) e respostas de erro quando a VM está desligada.
pub fn parse_instance_state(
    raw: &str,
    vm_index: u32,
) -> Result<(VmRuntimeState, Option<MuMuRawInstanceInfo>), EmulatorError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((VmRuntimeState::Stopped, None));
    }

    let value: Value =
        serde_json::from_str(trimmed).map_err(|e| EmulatorError::InvalidJson(e.to_string()))?;

    let target = if let Some(obj) = value.as_object() {
        if let Some(errcode) = obj.get("errcode").and_then(Value::as_i64) {
            if errcode != 0 {
                return Ok((VmRuntimeState::Stopped, None));
            }
        }
        if obj.contains_key("index") || obj.contains_key("is_process_started") {
            value.clone()
        } else if let Some(nested) = obj.get(&vm_index.to_string()) {
            nested.clone()
        } else {
            return Ok((VmRuntimeState::Stopped, None));
        }
    } else {
        return Err(EmulatorError::InvalidJson(
            "esperado objeto JSON do MuMuManager info".into(),
        ));
    };

    if let Some(errcode) = target.get("errcode").and_then(Value::as_i64) {
        if errcode != 0 {
            return Ok((VmRuntimeState::Stopped, None));
        }
    }

    let info: MuMuRawInstanceInfo =
        serde_json::from_value(target).map_err(|e| EmulatorError::InvalidJson(e.to_string()))?;

    let state = if info.is_android_started {
        VmRuntimeState::RunningVirtualDisplay
    } else if info.is_process_started {
        VmRuntimeState::Starting
    } else {
        VmRuntimeState::Stopped
    };

    Ok((state, Some(info)))
}

/// Parse resiliente da saída JSON de `MuMuManager.exe control -v <idx> app info -i`.
///
/// Suporta tanto o formato mapa oficial (`{"active": "...", "com.foo": {"app_name": "...", "version": "..."}}`)
/// quanto lista JSON (`[{"package_name": "...", "app_name": "...", "version": "..."}]`).
pub fn parse_installed_apps_json(raw: &str) -> Result<Vec<InstalledAndroidApp>, EmulatorError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let value: Value =
        serde_json::from_str(trimmed).map_err(|e| EmulatorError::InvalidJson(e.to_string()))?;

    let mut apps = Vec::new();
    match value {
        Value::Object(map) => {
            for (key, entry) in map {
                if matches!(key.as_str(), "active" | "errcode" | "errmsg" | "error_code") {
                    continue;
                }
                let Some(obj) = entry.as_object() else {
                    continue;
                };
                let app_name = obj
                    .get("app_name")
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(&key)
                    .to_string();
                let version = obj
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                apps.push(InstalledAndroidApp {
                    package_name: key,
                    app_name,
                    version,
                });
            }
        }
        Value::Array(items) => {
            for entry in items {
                let Some(obj) = entry.as_object() else {
                    continue;
                };
                let Some(pkg) = obj
                    .get("package_name")
                    .or_else(|| obj.get("package"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let app_name = obj
                    .get("app_name")
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(pkg)
                    .to_string();
                let version = obj
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                apps.push(InstalledAndroidApp {
                    package_name: pkg.to_string(),
                    app_name,
                    version,
                });
            }
        }
        _ => {
            return Err(EmulatorError::InvalidJson(
                "formato inesperado para app info -i".into(),
            ));
        }
    }

    apps.sort_by(|a, b| a.package_name.cmp(&b.package_name));
    Ok(apps)
}

/// Controlador real baseado na CLI `MuMuManager.exe`.
#[derive(Clone)]
pub struct MuMuCliController {
    executable_path: PathBuf,
    runner: Arc<dyn CliRunner>,
}

impl std::fmt::Debug for MuMuCliController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuMuCliController")
            .field("executable_path", &self.executable_path)
            .finish()
    }
}

impl MuMuCliController {
    pub fn new(executable_path: impl Into<PathBuf>) -> Self {
        Self {
            executable_path: executable_path.into(),
            runner: Arc::new(SystemCliRunner),
        }
    }

    pub fn with_runner(executable_path: impl Into<PathBuf>, runner: Arc<dyn CliRunner>) -> Self {
        Self {
            executable_path: executable_path.into(),
            runner,
        }
    }

    pub fn executable_path(&self) -> &Path {
        &self.executable_path
    }

    fn exec(&self, args: &[String]) -> Result<CommandOutput, EmulatorError> {
        self.runner.run(&self.executable_path, args)
    }

    fn ensure_success(&self, args: &[String]) -> Result<String, EmulatorError> {
        let output = self.exec(args)?;
        if !output.success {
            let detail = if !output.stderr.trim().is_empty() {
                output.stderr.trim()
            } else {
                output.stdout.trim()
            };
            return Err(EmulatorError::CommandFailed(format!(
                "MuMuManager {:?} falhou: {detail}",
                args
            )));
        }
        Ok(output.stdout)
    }
}

impl EmulatorController for MuMuCliController {
    fn query_state(
        &self,
        vm_index: u32,
    ) -> Result<(VmRuntimeState, Option<MuMuRawInstanceInfo>), EmulatorError> {
        let args = build_info_args(vm_index);
        let output = self.exec(&args)?;
        if !output.success && output.stdout.trim().is_empty() {
            // Quando a instância está desligada ou não existe ainda, MuMuManager pode sair com código != 0.
            return Ok((VmRuntimeState::Stopped, None));
        }
        parse_instance_state(&output.stdout, vm_index)
    }

    fn apply_profile(&self, profile: &VmHardwareProfile) -> Result<(), EmulatorError> {
        let args = build_setting_args(profile);
        self.ensure_success(&args)?;
        Ok(())
    }

    fn start_silent(
        &self,
        vm_index: u32,
        launch_package: Option<&str>,
    ) -> Result<MuMuRawInstanceInfo, EmulatorError> {
        let launch_args = build_launch_args(vm_index, launch_package);
        self.ensure_success(&launch_args)?;

        let (_, maybe_info) = self.query_state(vm_index)?;
        let info = maybe_info.ok_or_else(|| {
            EmulatorError::CommandFailed(format!(
                "instância {vm_index} iniciada, mas `info` não retornou metadados"
            ))
        })?;

        #[cfg(target_os = "windows")]
        if let Some(main_wnd) = info.main_wnd.as_deref().and_then(parse_hwnd_hex) {
            let placement = VirtualDisplayPlacement::diagonal_top_left(2340, 1080);
            if let Err(err) = isolate_window_on_virtual_display(main_wnd, placement) {
                tracing::warn!("falha ao isolar janela principal no monitor virtual: {err}");
            }
        }

        // Mantém os helpers referenciados em builds não-Windows sem warning de unused_imports.
        #[cfg(not(target_os = "windows"))]
        let _ = (
            parse_hwnd_hex,
            isolate_window_on_virtual_display,
            VirtualDisplayPlacement::diagonal_top_left,
        );

        Ok(info)
    }

    fn stop_instance(&self, vm_index: u32) -> Result<(), EmulatorError> {
        let args = build_shutdown_args(vm_index);
        self.ensure_success(&args)?;
        Ok(())
    }

    fn list_installed_apps(
        &self,
        vm_index: u32,
    ) -> Result<Vec<InstalledAndroidApp>, EmulatorError> {
        let args = build_list_apps_args(vm_index);
        let stdout = self.ensure_success(&args)?;
        parse_installed_apps_json(&stdout)
    }

    fn install_apk(&self, vm_index: u32, apk_path: &str) -> Result<(), EmulatorError> {
        if apk_path.trim().is_empty() {
            return Err(EmulatorError::CommandFailed(
                "caminho do arquivo APK não pode ser vazio".into(),
            ));
        }
        let args = build_install_apk_args(vm_index, apk_path);
        self.ensure_success(&args)?;
        Ok(())
    }
}
