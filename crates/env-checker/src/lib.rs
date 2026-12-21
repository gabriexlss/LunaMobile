//! Central de Verificação e Auto-Download de Dependências do LunaMobile (`crates/env-checker`).
//!
//! Valida e provisiona na própria UI Desktop todos os requisitos obrigatórios:
//! 1. Monitor Virtual `IddCx` (`VirtualDrivers/Virtual-Display-Driver`, obrigatório)
//! 2. Motor Android `MuMu Player 12` (`MuMuManager.exe`, obrigatório)
//! 3. Ponte Multi-Touch `scrcpy-server` v5.1 (SHA-256 verificado, obrigatório)
//! 4. GPU Direct3D 11 + Hardware Encoder (`NVIDIA NVENC`, `AMD VCN/MF`, `Intel QuickSync/MF`) + BIOS Virtualização
//! 5. Regra de Firewall Windows (LAN + sub-rede Tailscale `100.64.0.0/10`)
//! 6. Tailscale VPN (opcional, para acesso externo 4G/5G)

pub mod mumu;
pub mod scrcpy;
pub mod system;
pub mod vdd;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum EnvCheckError {
    #[error("falha ao consultar dependência {component}: {reason}")]
    InspectionFailed { component: String, reason: String },
    #[error("hash SHA-256 divergente para {component}: esperado {expected}, obtido {actual}")]
    ChecksumMismatch {
        component: String,
        expected: String,
        actual: String,
    },
    #[error("operação de instalação falhou para {component}: {reason}")]
    ProvisionFailed { component: String, reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyId {
    IddCxVirtualDisplay,
    MuMuPlayer12,
    ScrcpyServer,
    GpuHardwareEncoder,
    CpuVirtualization,
    WindowsFirewall,
    TailscaleVpn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ready,
    ActionRequired,
    Installing,
    OptionalMissing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DependencyStatusItem {
    pub id: DependencyId,
    pub display_name: String,
    pub mandatory: bool,
    pub status: CheckStatus,
    pub detected_version: Option<String>,
    pub detail_message: String,
    pub can_auto_install: bool,
    pub download_url: Option<String>,
    pub expected_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightReport {
    pub all_mandatory_ready: bool,
    pub items: Vec<DependencyStatusItem>,
}

impl PreflightReport {
    pub fn from_items(items: Vec<DependencyStatusItem>) -> Self {
        let all_mandatory_ready = items
            .iter()
            .filter(|i| i.mandatory)
            .all(|i| i.status == CheckStatus::Ready);
        Self {
            all_mandatory_ready,
            items,
        }
    }
}

/// Trait multiplataforma para inspeção e instalação automatizada de dependências.
/// No Windows 11 usa SetupAPI/`pnputil`, Registro, Win32/DXGI, `netsh` e `winget`/instaladores silenciosos com UAC.
pub trait PreflightProvider: Send + Sync {
    fn inspect_all(&self) -> Result<PreflightReport, EnvCheckError>;
    fn auto_provision(&self, id: DependencyId) -> Result<DependencyStatusItem, EnvCheckError>;
}

/// Implementação padrão que inspeciona dependências reais no Windows e usa fallback determinístico no Linux.
#[derive(Debug, Default)]
pub struct SystemPreflightProvider;

impl SystemPreflightProvider {
    pub fn new() -> Self {
        Self
    }

    fn default_catalog_items() -> Vec<DependencyStatusItem> {
        vec![
            vdd::inspect_vdd(),
            mumu::inspect_mumu(),
            scrcpy::inspect_scrcpy(),
            system::inspect_gpu_encoder(),
            system::inspect_cpu_virtualization(),
            system::inspect_firewall(),
            system::inspect_tailscale(),
        ]
    }
}

impl PreflightProvider for SystemPreflightProvider {
    fn inspect_all(&self) -> Result<PreflightReport, EnvCheckError> {
        Ok(PreflightReport::from_items(Self::default_catalog_items()))
    }

    fn auto_provision(&self, id: DependencyId) -> Result<DependencyStatusItem, EnvCheckError> {
        match id {
            DependencyId::IddCxVirtualDisplay => vdd::provision_vdd(),
            DependencyId::MuMuPlayer12 => mumu::provision_mumu(),
            DependencyId::ScrcpyServer => scrcpy::provision_scrcpy(),
            DependencyId::WindowsFirewall => system::provision_firewall(),
            DependencyId::TailscaleVpn => system::provision_tailscale(),
            DependencyId::GpuHardwareEncoder | DependencyId::CpuVirtualization => {
                Err(EnvCheckError::ProvisionFailed {
                    component: format!("{id:?}"),
                    reason: "este item depende de hardware/BIOS/driver e não pode ser instalado automaticamente".into(),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::path::Path;

    #[test]
    fn virtual_display_is_strictly_mandatory() {
        let provider = SystemPreflightProvider::new();
        let report = provider.inspect_all().unwrap();
        let vdd = report
            .items
            .iter()
            .find(|i| i.id == DependencyId::IddCxVirtualDisplay)
            .expect("VDD deve existir no relatório");
        assert!(vdd.mandatory, "O Driver Virtual IddCx deve ser obrigatório");
        assert!(vdd.can_auto_install);
    }

    #[test]
    fn report_includes_cpu_virtualization_and_scrcpy_sha256() {
        let report = SystemPreflightProvider::new().inspect_all().unwrap();
        assert!(report
            .items
            .iter()
            .any(|i| i.id == DependencyId::CpuVirtualization && i.mandatory));
        let scrcpy = report
            .items
            .iter()
            .find(|i| i.id == DependencyId::ScrcpyServer)
            .unwrap();
        assert_eq!(
            scrcpy.expected_sha256.as_deref(),
            Some(scrcpy::SCRCPY_SERVER_SHA256)
        );
    }

    #[test]
    fn generates_vdd_settings_xml_with_all_mobile_resolutions_and_refresh_rates() {
        let xml = vdd::default_mobile_vdd_settings_xml();
        assert!(xml.starts_with("<?xml version='1.0' encoding='utf-8'?>"));
        assert!(xml.contains("<vdd_settings>"));
        assert!(xml.contains("</vdd_settings>"));
        assert!(xml.contains("<count>1</count>"));
        for &(w, h) in vdd::DEFAULT_MOBILE_RESOLUTIONS {
            assert!(xml.contains(&format!("<width>{w}</width>")));
            assert!(xml.contains(&format!("<height>{h}</height>")));
        }
        for &hz in vdd::DEFAULT_REFRESH_RATES {
            assert!(xml.contains(&format!("<g_refresh_rate>{hz}</g_refresh_rate>")));
            assert!(xml.contains(&format!("<refresh_rate>{hz}</refresh_rate>")));
        }
        // 4 resolutions * 4 refresh rates = 16 modes
        assert_eq!(xml.matches("<resolution>").count(), 16);
    }

    #[test]
    fn parses_pnputil_output_for_iddcx_driver() {
        let sample = r#"
Microsoft PnP Utility

Instance ID:                ROOT\DISPLAY\0000
Device Description:         Virtual Display Driver (IddCx)
Class Name:                 Display
Driver Version:             25.7.23.1

Instance ID:                PCI\VEN_10DE&DEV_2684
Device Description:         NVIDIA GeForce RTX 4090
Class Name:                 Display
Driver Version:             32.0.15.6094
"#;
        let found = vdd::parse_pnputil_has_iddcx(sample).expect("deve detectar IddCx");
        assert!(found.contains("Virtual Display Driver"));
        assert!(found.contains("25.7.23.1"));

        let no_vdd = r#"
Instance ID:                PCI\VEN_10DE&DEV_2684
Device Description:         NVIDIA GeForce RTX 4090
Class Name:                 Display
"#;
        assert!(vdd::parse_pnputil_has_iddcx(no_vdd).is_none());
    }

    #[test]
    fn builds_winget_and_elevated_powershell_commands() {
        let args = vdd::build_winget_vdd_install_args();
        assert_eq!(
            args,
            vec![
                "install",
                "--id",
                "VirtualDrivers.Virtual-Display-Driver",
                "-e",
                "--accept-package-agreements",
                "--accept-source-agreements",
            ]
        );
        let script = vdd::build_powershell_elevated_install_script(Path::new(
            r"C:\Users\O'Neil\AppData\Local\LunaMobile\vendor\VirtualDisplayDriverSetup.exe",
        ));
        assert!(script.contains("O''Neil"));
        assert!(script.contains("-Verb RunAs"));
    }

    #[test]
    fn parses_mumu_registry_install_paths() {
        let sample = r#"
HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\MuMuPlayerGlobal-12.0
    DisplayName    REG_SZ    MuMu Player 12
    InstallLocation    REG_SZ    "D:\Apps\MuMuPlayerGlobal-12.0"
    DisplayIcon    REG_SZ    D:\Apps\MuMuPlayerGlobal-12.0\shell\MuMuPlayer.exe,0
"#;
        let paths = mumu::parse_reg_query_install_paths(sample);
        assert!(paths
            .iter()
            .any(|p| p.to_string_lossy().contains("MuMuManager.exe")));
        assert!(paths.iter().any(|p| p.to_string_lossy().contains("shell")
            && p.to_string_lossy().contains("MuMuPlayerGlobal-12.0")));
    }

    #[test]
    fn validates_sha256_bytes_and_file() {
        let data = b"lunamobile-sha256-test";
        let expected = scrcpy::compute_sha256_hex(data);
        assert_eq!(expected.len(), 64);
        assert_eq!(
            scrcpy::verify_sha256_bytes(data, &expected.to_ascii_uppercase()).unwrap(),
            expected
        );

        let wrong = "0".repeat(64);
        let err = scrcpy::verify_sha256_bytes(data, &wrong).unwrap_err();
        assert!(matches!(err, EnvCheckError::ChecksumMismatch { .. }));

        let tmp =
            std::env::temp_dir().join(format!("lunamobile_sha256_test_{}.bin", std::process::id()));
        std::fs::write(&tmp, data).unwrap();
        assert_eq!(
            scrcpy::verify_sha256_file(&tmp, &expected).unwrap(),
            expected
        );
        assert!(matches!(
            scrcpy::verify_sha256_file(&tmp, &wrong),
            Err(EnvCheckError::ChecksumMismatch { .. })
        ));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn builds_scoped_windows_firewall_rules_and_blocks_adb() {
        let cmds = system::build_firewall_rule_commands();
        assert_eq!(cmds.len(), 3);
        let tcp_allow = cmds[0].join(" ");
        assert!(tcp_allow.contains("localport=47984"));
        assert!(tcp_allow.contains("protocol=TCP"));
        assert!(tcp_allow.contains("remoteip=LocalSubnet,100.64.0.0/10"));

        let udp_allow = cmds[1].join(" ");
        assert!(udp_allow.contains("localport=47998"));
        assert!(udp_allow.contains("protocol=UDP"));
        assert!(udp_allow.contains("remoteip=LocalSubnet,100.64.0.0/10"));

        let adb_block = cmds[2].join(" ");
        assert!(adb_block.contains("action=block"));
        assert!(adb_block.contains("localport=5555,16384"));
    }

    #[test]
    fn parses_tailscale_ipv4_and_virtualization_outputs() {
        assert!(system::is_tailscale_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(system::is_tailscale_ipv4(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!system::is_tailscale_ipv4(Ipv4Addr::new(100, 63, 255, 255)));
        assert!(!system::is_tailscale_ipv4(Ipv4Addr::new(192, 168, 1, 10)));

        let ts_out = "192.168.1.5\n100.101.42.9\n";
        assert_eq!(
            system::parse_tailscale_ipv4(ts_out),
            Some(Ipv4Addr::new(100, 101, 42, 9))
        );

        let sys_en = "Hyper-V Requirements: Virtualization Enabled In Firmware: Yes\n";
        assert_eq!(system::parse_systeminfo_virtualization(sys_en), Some(true));
        let sys_pt = "Virtualização Habilitada no Firmware: Não\n";
        assert_eq!(system::parse_systeminfo_virtualization(sys_pt), Some(false));

        assert!(system::parse_proc_cpuinfo_virtualization(
            "flags\t\t: fpu vme de vmx sse4_2\n"
        ));
        assert!(system::parse_proc_cpuinfo_virtualization(
            "flags\t\t: fpu svm sse4a\n"
        ));
        assert!(!system::parse_proc_cpuinfo_virtualization(
            "flags\t\t: fpu sse4_2 avx2\n"
        ));
    }
}
