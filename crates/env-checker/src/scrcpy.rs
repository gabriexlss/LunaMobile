//! Downloader e verificador SHA-256 do `scrcpy-server` v5.1.

use crate::{CheckStatus, DependencyId, DependencyStatusItem, EnvCheckError};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const SCRCPY_VERSION: &str = "v5.1";
pub const SCRCPY_SERVER_FILENAME: &str = "scrcpy-server-v5.1.jar";
pub const SCRCPY_SERVER_URL: &str =
    "https://github.com/Genymobile/scrcpy/releases/download/v5.1/scrcpy-server-v5.1";
pub const SCRCPY_SERVER_SHA256: &str =
    "7adb82c9634e015df3b34d7eef44a2a0fde4cd2a5d302a886e438e47f15c1739";

/// Retorna o diretório `vendor` local do LunaMobile:
/// - Windows: `%LOCALAPPDATA%\LunaMobile\vendor`
/// - Linux/outros: `$XDG_DATA_HOME/lunamobile/vendor` (ou `$HOME/.local/share/lunamobile/vendor`)
pub fn vendor_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local_app_data)
                .join("LunaMobile")
                .join("vendor");
        }
        PathBuf::from(r"C:\ProgramData\LunaMobile\vendor")
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            let p = PathBuf::from(xdg);
            if !p.as_os_str().is_empty() {
                return p.join("lunamobile").join("vendor");
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("lunamobile")
                .join("vendor");
        }
        PathBuf::from("vendor")
    }
}

/// Caminho completo esperado para o `scrcpy-server-v5.1.jar`.
pub fn scrcpy_server_path() -> PathBuf {
    vendor_dir().join(SCRCPY_SERVER_FILENAME)
}

/// Calcula o digest SHA-256 em hexadecimal minúsculo para um slice de bytes.
pub fn compute_sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// Calcula o digest SHA-256 em streaming para um arquivo em disco.
pub fn compute_file_sha256_hex(path: &Path) -> Result<String, EnvCheckError> {
    let mut file = std::fs::File::open(path).map_err(|e| EnvCheckError::InspectionFailed {
        component: "ScrcpyServer".into(),
        reason: format!("falha ao abrir '{}': {e}", path.display()),
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| EnvCheckError::InspectionFailed {
                component: "ScrcpyServer".into(),
                reason: format!("falha ao ler '{}': {e}", path.display()),
            })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok(hex)
}

/// Valida o hash SHA-256 de um buffer em memória (case-insensitive).
pub fn verify_sha256_bytes(data: &[u8], expected_hex: &str) -> Result<String, EnvCheckError> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    let actual = compute_sha256_hex(data);
    if actual != expected {
        return Err(EnvCheckError::ChecksumMismatch {
            component: SCRCPY_SERVER_FILENAME.into(),
            expected,
            actual,
        });
    }
    Ok(actual)
}

/// Valida o hash SHA-256 de um arquivo em disco.
pub fn verify_sha256_file(path: &Path, expected_hex: &str) -> Result<String, EnvCheckError> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    let actual = compute_file_sha256_hex(path)?;
    if actual != expected {
        return Err(EnvCheckError::ChecksumMismatch {
            component: path.display().to_string(),
            expected,
            actual,
        });
    }
    Ok(actual)
}

/// Faz download HTTPS via `ureq` (`rustls`, sem OpenSSL), valida SHA-256 e move atomicamente para `dest`.
pub fn download_and_verify_to_path(
    url: &str,
    dest: &Path,
    expected_sha256: &str,
) -> Result<String, EnvCheckError> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| EnvCheckError::ProvisionFailed {
            component: "ScrcpyServer".into(),
            reason: format!("falha ao criar diretório '{}': {e}", parent.display()),
        })?;
    }

    let response = ureq::get(url)
        .call()
        .map_err(|e| EnvCheckError::ProvisionFailed {
            component: "ScrcpyServer".into(),
            reason: format!("falha no download HTTPS de '{url}': {e}"),
        })?;

    let tmp_path = dest.with_extension("jar.part");
    let mut reader = response.into_reader();
    let mut out = std::fs::File::create(&tmp_path).map_err(|e| EnvCheckError::ProvisionFailed {
        component: "ScrcpyServer".into(),
        reason: format!("falha ao criar arquivo temporário: {e}"),
    })?;

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let copy_res: Result<(), std::io::Error> = (|| {
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
        }
        out.flush()?;
        Ok(())
    })();

    drop(out);
    if let Err(e) = copy_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(EnvCheckError::ProvisionFailed {
            component: "ScrcpyServer".into(),
            reason: format!("erro ao gravar download: {e}"),
        });
    }

    let digest = hasher.finalize();
    let mut actual = String::with_capacity(64);
    for byte in digest {
        actual.push_str(&format!("{byte:02x}"));
    }
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if actual != expected {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(EnvCheckError::ChecksumMismatch {
            component: SCRCPY_SERVER_FILENAME.into(),
            expected,
            actual,
        });
    }

    std::fs::rename(&tmp_path, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        EnvCheckError::ProvisionFailed {
            component: "ScrcpyServer".into(),
            reason: format!("falha ao finalizar arquivo '{}': {e}", dest.display()),
        }
    })?;

    Ok(actual)
}

pub fn inspect_scrcpy() -> DependencyStatusItem {
    let path = scrcpy_server_path();
    if path.exists() {
        match verify_sha256_file(&path, SCRCPY_SERVER_SHA256) {
            Ok(_) => {
                return DependencyStatusItem {
                    id: DependencyId::ScrcpyServer,
                    display_name: "Ponte Multi-Touch (scrcpy-server v5.1)".into(),
                    mandatory: true,
                    status: CheckStatus::Ready,
                    detected_version: Some(SCRCPY_VERSION.into()),
                    detail_message: format!("Validado com SHA-256 em '{}'.", path.display()),
                    can_auto_install: true,
                    download_url: Some(SCRCPY_SERVER_URL.into()),
                    expected_sha256: Some(SCRCPY_SERVER_SHA256.into()),
                };
            }
            Err(err) => {
                return DependencyStatusItem {
                    id: DependencyId::ScrcpyServer,
                    display_name: "Ponte Multi-Touch (scrcpy-server v5.1)".into(),
                    mandatory: true,
                    status: CheckStatus::ActionRequired,
                    detected_version: None,
                    detail_message: format!(
                        "Arquivo existente falhou na verificação SHA-256 ({err}); baixe novamente."
                    ),
                    can_auto_install: true,
                    download_url: Some(SCRCPY_SERVER_URL.into()),
                    expected_sha256: Some(SCRCPY_SERVER_SHA256.into()),
                };
            }
        }
    }

    DependencyStatusItem {
        id: DependencyId::ScrcpyServer,
        display_name: "Ponte Multi-Touch (scrcpy-server v5.1)".into(),
        mandatory: true,
        status: CheckStatus::ActionRequired,
        detected_version: None,
        detail_message: format!(
            "Será baixado automaticamente para '{}' com validação SHA-256.",
            path.display()
        ),
        can_auto_install: true,
        download_url: Some(SCRCPY_SERVER_URL.into()),
        expected_sha256: Some(SCRCPY_SERVER_SHA256.into()),
    }
}

pub fn provision_scrcpy() -> Result<DependencyStatusItem, EnvCheckError> {
    let dest = scrcpy_server_path();
    download_and_verify_to_path(SCRCPY_SERVER_URL, &dest, SCRCPY_SERVER_SHA256)?;
    Ok(inspect_scrcpy())
}
