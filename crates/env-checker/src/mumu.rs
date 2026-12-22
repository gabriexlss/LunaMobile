//! Detecção e auto-provisionamento do MuMu Player 12 (`MuMuManager.exe`).

use crate::{CheckStatus, DependencyId, DependencyStatusItem, EnvCheckError};
use std::path::{Path, PathBuf};

pub const MUMU_DOWNLOAD_URL: &str = "https://www.mumuplayer.com/";
pub const MUMU_WINGET_ID: &str = "NetEase.MuMuPlayer";

/// Caminhos padrão conhecidos onde `MuMuManager.exe` pode estar instalado no Windows.
pub const KNOWN_MUMU_MANAGER_PATHS: &[&str] = &[
    r"C:\Program Files\Netease\MuMuPlayerGlobal-12.0\shell\MuMuManager.exe",
    r"C:\Program Files\Netease\MuMuPlayer-12.0\shell\MuMuManager.exe",
    r"C:\Program Files\Netease\MuMuPlayerGlobal-12.0\nx_main\MuMuManager.exe",
    r"C:\Program Files\Netease\MuMu\nx_main\MuMuManager.exe",
    r"D:\Program Files\Netease\MuMuPlayerGlobal-12.0\shell\MuMuManager.exe",
    r"D:\Program Files\Netease\MuMuPlayer-12.0\shell\MuMuManager.exe",
];

/// Chaves do Registro do Windows consultadas para descobrir a pasta de instalação do MuMu 12.
pub const MUMU_REGISTRY_KEYS: &[&str] = &[
    r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\MuMuPlayerGlobal-12.0",
    r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\MuMuPlayer-12.0",
    r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\MuMuPlayerGlobal-12.0",
    r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\MuMuPlayer-12.0",
];

/// Extrai possíveis caminhos de `MuMuManager.exe` a partir da saída de `reg query`.
pub fn parse_reg_query_install_paths(reg_output: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for line in reg_output.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !(lower.starts_with("installlocation") || lower.starts_with("displayicon")) {
            continue;
        }
        // Formato: `InstallLocation    REG_SZ    C:\Program Files\Netease\MuMuPlayer-12.0`
        let Some(idx) = trimmed.find("REG_") else {
            continue;
        };
        let after_type = &trimmed[idx..];
        let Some((_, raw_val)) = after_type.split_once(char::is_whitespace) else {
            continue;
        };
        let cleaned = raw_val
            .trim()
            .trim_matches('"')
            .split(',')
            .next()
            .unwrap_or_default()
            .trim();
        if cleaned.is_empty() {
            continue;
        }
        let base = if cleaned.to_ascii_lowercase().ends_with(".exe") {
            Path::new(cleaned)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(cleaned))
        } else {
            PathBuf::from(cleaned)
        };
        candidates.push(base.join("shell").join("MuMuManager.exe"));
        candidates.push(base.join("nx_main").join("MuMuManager.exe"));
        candidates.push(base.join("MuMuManager.exe"));
    }
    candidates
}

/// Argumentos CLI para instalar MuMu Player 12 via `winget`.
pub fn build_winget_mumu_install_args() -> Vec<String> {
    [
        "install",
        "--id",
        MUMU_WINGET_ID,
        "-e",
        "--accept-package-agreements",
        "--accept-source-agreements",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

/// Localiza `MuMuManager.exe` nos caminhos conhecidos e (no Windows) no Registro.
pub fn discover_mumu_manager() -> Option<PathBuf> {
    for candidate in KNOWN_MUMU_MANAGER_PATHS {
        let path = Path::new(candidate);
        if path.exists() {
            return Some(path.to_path_buf());
        }
    }

    #[cfg(target_os = "windows")]
    {
        for key in MUMU_REGISTRY_KEYS {
            if let Ok(output) = std::process::Command::new("reg")
                .args(["query", key])
                .output()
            {
                if output.status.success() {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    for path in parse_reg_query_install_paths(&stdout) {
                        if path.exists() {
                            return Some(path);
                        }
                    }
                }
            }
        }
    }

    None
}

pub fn inspect_mumu() -> DependencyStatusItem {
    let found = discover_mumu_manager();
    let ready = found.is_some();

    DependencyStatusItem {
        id: DependencyId::MuMuPlayer12,
        display_name: "Motor Android (MuMu Player 12 + MuMuManager)".into(),
        mandatory: true,
        status: if ready {
            CheckStatus::Ready
        } else {
            CheckStatus::ActionRequired
        },
        detected_version: found.as_ref().map(|_| "MuMu 12 (CLI pronta)".into()),
        detail_message: match found {
            Some(path) => format!(
                "MuMuManager.exe localizado em '{}'; pronto para controle silencioso.",
                path.display()
            ),
            None => {
                "MuMu Player 12 não encontrado nos caminhos padrão nem no Registro; instale pela UI."
                    .into()
            }
        },
        can_auto_install: true,
        download_url: Some(MUMU_DOWNLOAD_URL.into()),
        expected_sha256: None,
    }
}

#[cfg(target_os = "windows")]
pub fn provision_mumu() -> Result<DependencyStatusItem, EnvCheckError> {
    if discover_mumu_manager().is_some() {
        return Ok(inspect_mumu());
    }

    let args = build_winget_mumu_install_args();
    let output = std::process::Command::new("winget")
        .args(&args)
        .output()
        .map_err(|e| EnvCheckError::ProvisionFailed {
            component: "MuMuPlayer12".into(),
            reason: format!(
                "falha ao executar winget ({e}); baixe manualmente em {MUMU_DOWNLOAD_URL}"
            ),
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(EnvCheckError::ProvisionFailed {
            component: "MuMuPlayer12".into(),
            reason: format!(
                "winget retornou erro ao instalar MuMu 12: {}. Download oficial: {MUMU_DOWNLOAD_URL}",
                stderr.trim()
            ),
        });
    }

    Ok(inspect_mumu())
}

#[cfg(not(target_os = "windows"))]
pub fn provision_mumu() -> Result<DependencyStatusItem, EnvCheckError> {
    Err(EnvCheckError::ProvisionFailed {
        component: "MuMuPlayer12".into(),
        reason: "provisionamento automático do MuMu Player 12 disponível apenas no Windows".into(),
    })
}
