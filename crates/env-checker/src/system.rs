//! Inspeção de GPU/encoders, virtualização CPU, firewall Windows (`netsh advfirewall`) e Tailscale.

use crate::{CheckStatus, DependencyId, DependencyStatusItem, EnvCheckError};
use std::net::Ipv4Addr;

pub const CONTROL_TCP_PORT: u16 = 47984;
pub const MEDIA_UDP_PORT: u16 = 47998;
pub const BLOCKED_ADB_PORTS: &str = "5555,16384";
pub const ALLOWED_REMOTE_SUBNETS: &str = "LocalSubnet,100.64.0.0/10";
pub const FIREWALL_RULE_CONTROL_NAME: &str = "LunaMobile Control (mTLS TCP)";
pub const FIREWALL_RULE_MEDIA_NAME: &str = "LunaMobile Media (AEAD UDP)";
pub const FIREWALL_RULE_BLOCK_ADB_NAME: &str = "LunaMobile Block External ADB";

/// Retorna `true` se o endereço IPv4 pertence à faixa CGNAT do Tailscale (`100.64.0.0/10`).
pub fn is_tailscale_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

/// Extrai o primeiro IPv4 Tailscale válido (`100.64.0.0/10`) da saída de `tailscale ip -4`.
pub fn parse_tailscale_ipv4(output: &str) -> Option<Ipv4Addr> {
    output
        .lines()
        .filter_map(|line| line.trim().parse::<Ipv4Addr>().ok())
        .find(|&ip| is_tailscale_ipv4(ip))
}

/// Analisa a saída de `systeminfo` (EN/PT) procurando suporte a virtualização no firmware.
pub fn parse_systeminfo_virtualization(output: &str) -> Option<bool> {
    for line in output.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("virtualization enabled in firmware")
            || (lower.contains("virtualiza") && lower.contains("firmware"))
        {
            let value = lower.rsplit(':').next().unwrap_or(&lower).trim();
            if value.contains("yes") || value.contains("sim") || value == "true" {
                return Some(true);
            }
            if value.contains("no")
                || value.contains("não")
                || value.contains("nao")
                || value == "false"
            {
                return Some(false);
            }
        }
    }
    None
}

/// Analisa `/proc/cpuinfo` no Linux em busca de extensões de virtualização `vmx` ou `svm`.
pub fn parse_proc_cpuinfo_virtualization(cpuinfo: &str) -> bool {
    cpuinfo.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("flags") {
            return lower
                .split_whitespace()
                .any(|tok| tok == "vmx" || tok == "svm");
        }
        false
    })
}

/// Monta os argumentos `netsh advfirewall` para criar as regras de segurança do LunaMobile.
pub fn build_firewall_rule_commands() -> Vec<Vec<String>> {
    vec![
        vec![
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &format!("name={FIREWALL_RULE_CONTROL_NAME}"),
            "dir=in",
            "action=allow",
            "protocol=TCP",
            &format!("localport={CONTROL_TCP_PORT}"),
            &format!("remoteip={ALLOWED_REMOTE_SUBNETS}"),
        ]
        .into_iter()
        .map(String::from)
        .collect(),
        vec![
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &format!("name={FIREWALL_RULE_MEDIA_NAME}"),
            "dir=in",
            "action=allow",
            "protocol=UDP",
            &format!("localport={MEDIA_UDP_PORT}"),
            &format!("remoteip={ALLOWED_REMOTE_SUBNETS}"),
        ]
        .into_iter()
        .map(String::from)
        .collect(),
        vec![
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &format!("name={FIREWALL_RULE_BLOCK_ADB_NAME}"),
            "dir=in",
            "action=block",
            "protocol=TCP",
            &format!("localport={BLOCKED_ADB_PORTS}"),
            "remoteip=any",
        ]
        .into_iter()
        .map(String::from)
        .collect(),
    ]
}

/// Detecta encoders de hardware disponíveis (NVENC, AMD AMF, Intel QuickSync/VPL).
pub fn inspect_gpu_encoder() -> DependencyStatusItem {
    #[cfg(target_os = "windows")]
    let (encoders, ready) = detect_windows_hw_encoders();

    #[cfg(not(target_os = "windows"))]
    let (encoders, ready) = (
        vec!["Auto-Detect (NVENC / AMD MF / Intel QSV)".to_string()],
        true,
    );

    DependencyStatusItem {
        id: DependencyId::GpuHardwareEncoder,
        display_name: "GPU Direct3D 11 & Hardware Video Encoder".into(),
        mandatory: true,
        status: if ready {
            CheckStatus::Ready
        } else {
            CheckStatus::ActionRequired
        },
        detected_version: Some(encoders.join(" + ")),
        detail_message: if ready {
            "Compatível com NVIDIA NVENC, AMD Radeon VCN (Media Foundation HW) e Intel QuickSync."
                .into()
        } else {
            "Nenhuma DLL de encoder HW detectada (nvEncodeAPI64.dll / AMF / QuickSync). Atualize os drivers de vídeo."
                .into()
        },
        can_auto_install: false,
        download_url: None,
        expected_sha256: None,
    }
}

#[cfg(target_os = "windows")]
fn detect_windows_hw_encoders() -> (Vec<String>, bool) {
    let sys32 = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("System32");

    let mut found = Vec::new();
    if sys32.join("nvEncodeAPI64.dll").exists() {
        found.push("NVIDIA NVENC".to_string());
    }
    if sys32.join("amfrt64.dll").exists()
        || sys32.join("amf-component-vce-windesktop64.dll").exists()
    {
        found.push("AMD AMF/VCN".to_string());
    }
    if sys32.join("libvpl.dll").exists()
        || sys32.join("libmfx64-gen.dll").exists()
        || sys32.join("mfxplugin64_hw.dll").exists()
    {
        found.push("Intel QuickSync/VPL".to_string());
    }
    if found.is_empty() && sys32.join("d3d11.dll").exists() {
        found.push("Direct3D 11 (Media Foundation HW fallback)".to_string());
    }
    let ready = !found.is_empty();
    (found, ready)
}

/// Detecta se a virtualização de hardware (VT-x / AMD-V) está habilitada no firmware/BIOS.
pub fn inspect_cpu_virtualization() -> DependencyStatusItem {
    #[cfg(target_os = "windows")]
    let (enabled, source) = detect_windows_virtualization();

    #[cfg(not(target_os = "windows"))]
    let (enabled, source) = {
        let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let has_virt = parse_proc_cpuinfo_virtualization(&info);
        (
            has_virt,
            if has_virt {
                "VT-x/AMD-V (/proc/cpuinfo)"
            } else {
                "Não detectado (/proc/cpuinfo)"
            },
        )
    };

    DependencyStatusItem {
        id: DependencyId::CpuVirtualization,
        display_name: "Virtualização de CPU (VT-x / AMD-V)".into(),
        mandatory: true,
        status: if enabled {
            CheckStatus::Ready
        } else {
            CheckStatus::ActionRequired
        },
        detected_version: Some(source.into()),
        detail_message: if enabled {
            "Virtualização de hardware habilitada para desempenho nativo no MuMu 12.".into()
        } else {
            "Habilite Intel VT-x ou AMD-V (SVM Mode) na BIOS para iniciar o container Android."
                .into()
        },
        can_auto_install: false,
        download_url: None,
        expected_sha256: None,
    }
}

#[cfg(target_os = "windows")]
fn detect_windows_virtualization() -> (bool, &'static str) {
    use windows_sys::Win32::System::Threading::{
        IsProcessorFeaturePresent, PF_VIRT_FIRMWARE_ENABLED,
    };

    // SAFETY: IsProcessorFeaturePresent é uma chamada Win32 pura sem ponteiros.
    let firmware_virt = unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED) != 0 };
    if firmware_virt {
        return (true, "Win32 PF_VIRT_FIRMWARE_ENABLED");
    }

    if let Ok(output) = std::process::Command::new("systeminfo").output() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(enabled) = parse_systeminfo_virtualization(&stdout) {
            return (
                enabled,
                if enabled {
                    "systeminfo (Firmware)"
                } else {
                    "Desabilitado na BIOS (systeminfo)"
                },
            );
        }
    }

    (false, "Win32 PF_VIRT_FIRMWARE_ENABLED = 0")
}

/// Verifica se as regras de firewall do LunaMobile estão configuradas.
pub fn inspect_firewall() -> DependencyStatusItem {
    #[cfg(target_os = "windows")]
    let ready = check_windows_firewall_rules();

    #[cfg(not(target_os = "windows"))]
    let ready = true;

    DependencyStatusItem {
        id: DependencyId::WindowsFirewall,
        display_name: "Regra de Firewall Local (LAN + Tailscale)".into(),
        mandatory: true,
        status: if ready {
            CheckStatus::Ready
        } else {
            CheckStatus::ActionRequired
        },
        detected_version: ready.then(|| "47984/TCP + 47998/UDP (ADB bloqueado)".into()),
        detail_message: if ready {
            "Portas mTLS/UDP liberadas apenas na LAN e 100.64.0.0/10; ADB bloqueado externamente."
                .into()
        } else {
            "Clique em Configurar para criar regras netsh liberando LAN/Tailscale e bloqueando ADB externo."
                .into()
        },
        can_auto_install: true,
        download_url: None,
        expected_sha256: None,
    }
}

#[cfg(target_os = "windows")]
fn check_windows_firewall_rules() -> bool {
    let check_rule = |name: &str| {
        std::process::Command::new("netsh")
            .args([
                "advfirewall",
                "firewall",
                "show",
                "rule",
                &format!("name={name}"),
            ])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    check_rule(FIREWALL_RULE_CONTROL_NAME)
        && check_rule(FIREWALL_RULE_MEDIA_NAME)
        && check_rule(FIREWALL_RULE_BLOCK_ADB_NAME)
}

#[cfg(target_os = "windows")]
pub fn provision_firewall() -> Result<DependencyStatusItem, EnvCheckError> {
    for args in build_firewall_rule_commands() {
        let output = std::process::Command::new("netsh")
            .args(&args)
            .output()
            .map_err(|e| EnvCheckError::ProvisionFailed {
                component: "WindowsFirewall".into(),
                reason: format!("falha ao executar netsh: {e}"),
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(EnvCheckError::ProvisionFailed {
                component: "WindowsFirewall".into(),
                reason: format!(
                    "netsh falhou (execute como Administrador): {}",
                    stderr.trim()
                ),
            });
        }
    }
    Ok(inspect_firewall())
}

#[cfg(not(target_os = "windows"))]
pub fn provision_firewall() -> Result<DependencyStatusItem, EnvCheckError> {
    Ok(inspect_firewall())
}

/// Detecta IP Tailscale `100.x.y.z` (CGNAT `100.64.0.0/10`) via `tailscale ip -4`.
pub fn inspect_tailscale() -> DependencyStatusItem {
    let detected_ip = std::process::Command::new("tailscale")
        .args(["ip", "-4"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_tailscale_ipv4(&String::from_utf8_lossy(&o.stdout)));

    match detected_ip {
        Some(ip) => DependencyStatusItem {
            id: DependencyId::TailscaleVpn,
            display_name: "Tailscale VPN (Acesso Remoto 4G/5G)".into(),
            mandatory: false,
            status: CheckStatus::Ready,
            detected_version: Some(ip.to_string()),
            detail_message: format!(
                "Tailscale ativo em {ip}; pronto para acesso remoto criptografado fora do Wi-Fi."
            ),
            can_auto_install: true,
            download_url: Some("https://tailscale.com/download/windows".into()),
            expected_sha256: None,
        },
        None => DependencyStatusItem {
            id: DependencyId::TailscaleVpn,
            display_name: "Tailscale VPN (Acesso Remoto 4G/5G)".into(),
            mandatory: false,
            status: CheckStatus::OptionalMissing,
            detected_version: None,
            detail_message: "Opcional: necessário apenas para jogar fora da rede Wi-Fi de casa."
                .into(),
            can_auto_install: true,
            download_url: Some("https://tailscale.com/download/windows".into()),
            expected_sha256: None,
        },
    }
}

#[cfg(target_os = "windows")]
pub fn provision_tailscale() -> Result<DependencyStatusItem, EnvCheckError> {
    let output = std::process::Command::new("winget")
        .args([
            "install",
            "--id",
            "Tailscale.Tailscale",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ])
        .output()
        .map_err(|e| EnvCheckError::ProvisionFailed {
            component: "TailscaleVpn".into(),
            reason: format!("falha ao invocar winget: {e}"),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(EnvCheckError::ProvisionFailed {
            component: "TailscaleVpn".into(),
            reason: format!("instalação do Tailscale falhou: {}", stderr.trim()),
        });
    }
    Ok(inspect_tailscale())
}

#[cfg(not(target_os = "windows"))]
pub fn provision_tailscale() -> Result<DependencyStatusItem, EnvCheckError> {
    Err(EnvCheckError::ProvisionFailed {
        component: "TailscaleVpn".into(),
        reason: "instalação automática do Tailscale disponível apenas no Windows".into(),
    })
}
