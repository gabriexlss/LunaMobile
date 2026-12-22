//! Integração do `EmulatorController` (`MuMuCliController` real no Windows + fallback simulado).

use luna_env_checker::mumu::discover_mumu_manager;
use luna_mumu_controller::{
    EmulatorController, EmulatorError, InstalledAndroidApp, MuMuCliController, MuMuRawInstanceInfo,
    VmHardwareProfile,
};
use luna_protocol::VmRuntimeState;
use std::path::Path;
use std::sync::Mutex;

/// Implementação simulada multiplataforma para Linux, CI e hosts sem MuMu Player 12 instalado.
#[derive(Debug, Default)]
pub struct SimulatedEmulatorController {
    inner: Mutex<SimulatedVmState>,
}

#[derive(Debug, Default)]
struct SimulatedVmState {
    running: bool,
    profile: VmHardwareProfile,
    installed_apps: Vec<InstalledAndroidApp>,
}

impl SimulatedEmulatorController {
    pub fn new() -> Self {
        Self::default()
    }

    fn build_info(&self, vm_index: u32, running: bool) -> MuMuRawInstanceInfo {
        MuMuRawInstanceInfo {
            index: vm_index.to_string(),
            name: format!("LunaMobile-Sim-{vm_index}"),
            is_process_started: running,
            is_android_started: running,
            adb_host_ip: running.then(|| "127.0.0.1".to_string()),
            adb_port: running.then_some(16384),
            pid: running.then(std::process::id),
            headless_pid: None,
            main_wnd: running.then(|| "00840F4E".to_string()),
            render_wnd: running.then(|| "00B30C7A".to_string()),
        }
    }
}

impl EmulatorController for SimulatedEmulatorController {
    fn query_state(
        &self,
        vm_index: u32,
    ) -> Result<(VmRuntimeState, Option<MuMuRawInstanceInfo>), EmulatorError> {
        let st = self
            .inner
            .lock()
            .expect("simulated emulator mutex poisoned");
        if st.running {
            Ok((
                VmRuntimeState::RunningVirtualDisplay,
                Some(self.build_info(vm_index, true)),
            ))
        } else {
            Ok((VmRuntimeState::Stopped, None))
        }
    }

    fn apply_profile(&self, profile: &VmHardwareProfile) -> Result<(), EmulatorError> {
        let mut st = self
            .inner
            .lock()
            .expect("simulated emulator mutex poisoned");
        st.profile = profile.clone();
        Ok(())
    }

    fn start_silent(
        &self,
        vm_index: u32,
        _launch_package: Option<&str>,
    ) -> Result<MuMuRawInstanceInfo, EmulatorError> {
        let mut st = self
            .inner
            .lock()
            .expect("simulated emulator mutex poisoned");
        st.running = true;
        Ok(self.build_info(vm_index, true))
    }

    fn stop_instance(&self, _vm_index: u32) -> Result<(), EmulatorError> {
        let mut st = self
            .inner
            .lock()
            .expect("simulated emulator mutex poisoned");
        st.running = false;
        Ok(())
    }

    fn list_installed_apps(
        &self,
        _vm_index: u32,
    ) -> Result<Vec<InstalledAndroidApp>, EmulatorError> {
        let st = self
            .inner
            .lock()
            .expect("simulated emulator mutex poisoned");
        Ok(st.installed_apps.clone())
    }

    fn install_apk(&self, _vm_index: u32, apk_path: &str) -> Result<(), EmulatorError> {
        let path = Path::new(apk_path);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| EmulatorError::CommandFailed("caminho APK inválido".into()))?;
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
        let app = InstalledAndroidApp {
            package_name,
            app_name,
            version: "1.0.0".into(),
        };

        let mut st = self
            .inner
            .lock()
            .expect("simulated emulator mutex poisoned");
        if let Some(existing) = st
            .installed_apps
            .iter_mut()
            .find(|item| item.package_name == app.package_name)
        {
            *existing = app;
        } else {
            st.installed_apps.insert(0, app);
        }
        Ok(())
    }
}

/// Detecta `MuMuManager.exe` via `env-checker`; usa `MuMuCliController` real quando presente
/// ou retorna `(SimulatedEmulatorController, false)` em ambientes sem MuMu 12.
pub fn create_default_emulator_controller() -> (Box<dyn EmulatorController>, bool) {
    if let Some(mumu_path) = discover_mumu_manager() {
        tracing::info!(
            path = %mumu_path.display(),
            "MuMuManager.exe detectado; usando controle real da VM Android"
        );
        (Box::new(MuMuCliController::new(mumu_path)), true)
    } else {
        tracing::debug!("MuMuManager.exe não encontrado; usando SimulatedEmulatorController");
        (Box::new(SimulatedEmulatorController::new()), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_emulator_handles_lifecycle_and_apk_install() {
        let emu = SimulatedEmulatorController::new();
        let (st0, info0) = emu.query_state(0).unwrap();
        assert_eq!(st0, VmRuntimeState::Stopped);
        assert!(info0.is_none());

        emu.apply_profile(&VmHardwareProfile::default()).unwrap();
        let info = emu.start_silent(0, None).unwrap();
        assert!(info.is_android_started);
        assert_eq!(info.adb_port, Some(16384));

        emu.install_apk(0, "/tmp/Genshin_Impact.apk").unwrap();
        let apps = emu.list_installed_apps(0).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].package_name, "com.local.genshin.impact");
        assert_eq!(apps[0].app_name, "Genshin Impact");

        emu.stop_instance(0).unwrap();
        let (st1, _) = emu.query_state(0).unwrap();
        assert_eq!(st1, VmRuntimeState::Stopped);
    }
}
