//! Inspeção, geração de `vdd_settings.xml` e auto-provisionamento do Monitor Virtual `IddCx`.

use crate::{CheckStatus, DependencyId, DependencyStatusItem, EnvCheckError};
use std::path::Path;

pub const VDD_DIR: &str = r"C:\VirtualDisplayDriver";
pub const VDD_SETTINGS_PATH: &str = r"C:\VirtualDisplayDriver\vdd_settings.xml";
pub const VDD_WINGET_ID: &str = "VirtualDrivers.Virtual-Display-Driver";
pub const VDD_RELEASE_URL: &str =
    "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest";

/// Resoluções mobile/tablet customizadas suportadas pelo perfil padrão do LunaMobile.
pub const DEFAULT_MOBILE_RESOLUTIONS: &[(u16, u16)] =
    &[(2340, 1080), (2400, 1080), (1920, 1080), (2560, 1600)];

/// Taxas de atualização geradas por padrão no `vdd_settings.xml`.
pub const DEFAULT_REFRESH_RATES: &[u16] = &[60, 90, 120, 144];

/// Gera o conteúdo XML de `vdd_settings.xml` compatível com `VirtualDrivers/Virtual-Display-Driver`.
pub fn generate_vdd_settings_xml(
    monitor_count: u8,
    resolutions: &[(u16, u16)],
    refresh_rates: &[u16],
) -> String {
    let count = monitor_count.max(1);
    let mut xml = String::with_capacity(1024);
    xml.push_str("<?xml version='1.0' encoding='utf-8'?>\n");
    xml.push_str("<vdd_settings>\n");
    xml.push_str("  <monitors>\n");
    xml.push_str(&format!("    <count>{count}</count>\n"));
    xml.push_str("  </monitors>\n");

    xml.push_str("  <global>\n");
    for &hz in refresh_rates {
        xml.push_str(&format!("    <g_refresh_rate>{hz}</g_refresh_rate>\n"));
    }
    xml.push_str("  </global>\n");

    xml.push_str("  <resolutions>\n");
    for &(width, height) in resolutions {
        for &hz in refresh_rates {
            xml.push_str("    <resolution>\n");
            xml.push_str(&format!("      <width>{width}</width>\n"));
            xml.push_str(&format!("      <height>{height}</height>\n"));
            xml.push_str(&format!("      <refresh_rate>{hz}</refresh_rate>\n"));
            xml.push_str("    </resolution>\n");
        }
    }
    xml.push_str("  </resolutions>\n");

    xml.push_str("  <colour>\n");
    xml.push_str("    <ColourFormat>RGB</ColourFormat>\n");
    xml.push_str("    <SDR10bit>false</SDR10bit>\n");
    xml.push_str("    <HDRPlus>false</HDRPlus>\n");
    xml.push_str("  </colour>\n");
    xml.push_str("</vdd_settings>\n");
    xml
}

/// Gera o `vdd_settings.xml` padrão do LunaMobile com resoluções mobile a 60/90/120/144 Hz.
pub fn default_mobile_vdd_settings_xml() -> String {
    generate_vdd_settings_xml(1, DEFAULT_MOBILE_RESOLUTIONS, DEFAULT_REFRESH_RATES)
}

/// Grava `vdd_settings.xml` de forma segura, criando o diretório pai se necessário.
pub fn write_vdd_settings(path: &Path, xml: &str) -> Result<(), EnvCheckError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| EnvCheckError::ProvisionFailed {
            component: "IddCxVirtualDisplay".into(),
            reason: format!("não foi possível criar '{}': {e}", parent.display()),
        })?;
    }
    std::fs::write(path, xml).map_err(|e| EnvCheckError::ProvisionFailed {
        component: "IddCxVirtualDisplay".into(),
        reason: format!("falha ao gravar '{}': {e}", path.display()),
    })
}

/// Argumentos CLI para instalar o driver `IddCx` via `winget`.
pub fn build_winget_vdd_install_args() -> Vec<String> {
    [
        "install",
        "--id",
        VDD_WINGET_ID,
        "-e",
        "--accept-package-agreements",
        "--accept-source-agreements",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

/// Monta o comando PowerShell elevado (`Start-Process -Verb RunAs`) para executar um instalador local.
pub fn build_powershell_elevated_install_script(installer_path: &Path) -> String {
    let escaped = installer_path.to_string_lossy().replace('\'', "''");
    format!("Start-Process -FilePath '{escaped}' -Verb RunAs -Wait")
}

/// Analisa a saída de `pnputil /enum-devices /class Display` buscando adaptador `IddCx` / Virtual Display Driver.
pub fn parse_pnputil_has_iddcx(output: &str) -> Option<String> {
    let mut current_desc: Option<String> = None;
    let mut current_version: Option<String> = None;

    let matches_vdd = |text: &str| {
        let lower = text.to_ascii_lowercase();
        lower.contains("virtual display driver")
            || lower.contains("iddcx")
            || lower.contains("mttvdd")
            || lower.contains("indirect display")
    };

    let flush = |desc: &Option<String>, ver: &Option<String>| -> Option<String> {
        let d = desc.as_deref()?;
        if matches_vdd(d) {
            return Some(match ver {
                Some(v) if !v.is_empty() => format!("{d} ({v})"),
                _ => d.to_string(),
            });
        }
        None
    };

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            if let Some(found) = flush(&current_desc, &current_version) {
                return Some(found);
            }
            current_desc = None;
            current_version = None;
            continue;
        }
        if let Some((raw_key, val)) = line.split_once(':') {
            let key = raw_key.trim().to_ascii_lowercase();
            let value = val.trim().to_string();
            if key.contains("device description") || key.contains("descri") {
                current_desc = Some(value);
            } else if key.contains("driver version") || key.contains("vers") {
                current_version = Some(value);
            } else if matches_vdd(&value) && current_desc.is_none() {
                current_desc = Some(value);
            }
        }
    }

    flush(&current_desc, &current_version)
}

pub fn inspect_vdd() -> DependencyStatusItem {
    let settings_exists = Path::new(VDD_SETTINGS_PATH).exists();

    #[cfg(target_os = "windows")]
    let driver_info = query_pnputil_display_driver();

    #[cfg(not(target_os = "windows"))]
    let driver_info: Option<String> = None;

    let ready = settings_exists && driver_info.is_some();
    let detail_message = if ready {
        "Monitor virtual IddCx instalado e vdd_settings.xml configurado com perfis mobile (60–144 Hz)."
            .into()
    } else if driver_info.is_some() && !settings_exists {
        "Driver IddCx detectado, mas vdd_settings.xml ainda não foi gerado em C:\\VirtualDisplayDriver."
            .into()
    } else if settings_exists {
        "vdd_settings.xml encontrado, mas o driver IddCx não apareceu em pnputil Display.".into()
    } else {
        "Obrigatório para rodar o Android 100% invisível em 2º plano sem queda de FPS.".into()
    };

    DependencyStatusItem {
        id: DependencyId::IddCxVirtualDisplay,
        display_name: "Driver de Monitor Virtual (IddCx)".into(),
        mandatory: true,
        status: if ready {
            CheckStatus::Ready
        } else {
            CheckStatus::ActionRequired
        },
        detected_version: driver_info.or_else(|| settings_exists.then(|| "XML presente".into())),
        detail_message,
        can_auto_install: true,
        download_url: Some(VDD_RELEASE_URL.into()),
        expected_sha256: None,
    }
}

#[cfg(target_os = "windows")]
fn query_pnputil_display_driver() -> Option<String> {
    let output = std::process::Command::new("pnputil")
        .args(["/enum-devices", "/class", "Display"])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_pnputil_has_iddcx(&stdout)
}

#[cfg(target_os = "windows")]
pub fn provision_vdd() -> Result<DependencyStatusItem, EnvCheckError> {
    let xml = default_mobile_vdd_settings_xml();
    write_vdd_settings(Path::new(VDD_SETTINGS_PATH), &xml)?;

    let winget_args = build_winget_vdd_install_args();
    let winget_status = std::process::Command::new("winget")
        .args(&winget_args)
        .output();

    let winget_ok = winget_status
        .as_ref()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !winget_ok {
        // Fallback: se o usuário já baixou um instalador em %LOCALAPPDATA%\LunaMobile\vendor, eleva via PowerShell.
        let fallback_installer = crate::scrcpy::vendor_dir().join("VirtualDisplayDriverSetup.exe");
        if fallback_installer.exists() {
            let ps_script = build_powershell_elevated_install_script(&fallback_installer);
            let ps_out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", &ps_script])
                .output()
                .map_err(|e| EnvCheckError::ProvisionFailed {
                    component: "IddCxVirtualDisplay".into(),
                    reason: format!("falha ao invocar PowerShell elevado: {e}"),
                })?;
            if !ps_out.status.success() {
                let stderr = String::from_utf8_lossy(&ps_out.stderr);
                return Err(EnvCheckError::ProvisionFailed {
                    component: "IddCxVirtualDisplay".into(),
                    reason: format!("instalador elevado falhou: {}", stderr.trim()),
                });
            }
        } else {
            let detail = match winget_status {
                Ok(out) => format!(
                    "winget retornou {:?}: {}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
                Err(err) => format!("winget indisponível: {err}"),
            };
            return Err(EnvCheckError::ProvisionFailed {
                component: "IddCxVirtualDisplay".into(),
                reason: format!(
                    "{detail}. Baixe o instalador em {VDD_RELEASE_URL} ou coloque em {}",
                    fallback_installer.display()
                ),
            });
        }
    }

    // Regrava o XML mobile após a instalação caso o instalador tenha criado um arquivo default.
    let _ = write_vdd_settings(Path::new(VDD_SETTINGS_PATH), &xml);
    let mut item = inspect_vdd();
    if item.status != CheckStatus::Ready {
        item.status = CheckStatus::ActionRequired;
        item.detail_message =
            "Instalador executado; reinicie o Windows ou verifique o adaptador em Gerenciador de Dispositivos."
                .into();
    }
    Ok(item)
}

#[cfg(not(target_os = "windows"))]
pub fn provision_vdd() -> Result<DependencyStatusItem, EnvCheckError> {
    Err(EnvCheckError::ProvisionFailed {
        component: "IddCxVirtualDisplay".into(),
        reason: "instalação do driver IddCx disponível apenas no Windows 10/11".into(),
    })
}
