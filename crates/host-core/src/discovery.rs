//! Descoberta de endereços IP locais (LAN privada + Tailscale CGNAT) e metadados mDNS.

use std::net::{IpAddr, Ipv4Addr};

pub const MDNS_SERVICE_TYPE: &str = "_lunamobile._tcp.local.";

/// Endereços IPv4 detectados automaticamente na máquina host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalNetworkAddresses {
    pub lan_ipv4: Option<Ipv4Addr>,
    pub tailscale_ipv4: Option<Ipv4Addr>,
    pub all_lan_ipv4: Vec<Ipv4Addr>,
    pub all_tailscale_ipv4: Vec<Ipv4Addr>,
}

/// Verifica se um IPv4 pertence à faixa CGNAT `100.64.0.0/10` usada pelo Tailscale.
pub fn is_tailscale_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

/// Verifica se um IPv4 pertence às faixas privadas RFC 1918 (`10/8`, `172.16/12`, `192.168/16`).
pub fn is_private_lan_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 10
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 168)
}

/// Classifica uma lista de endereços IP separando LAN privada e Tailscale CGNAT.
///
/// Prioriza `192.168.x.x` e `10.x.x.x` sobre `172.16.0.0/12` ao escolher `lan_ipv4`,
/// evitando selecionar pontes virtuais (Docker/WSL) como endereço principal de pareamento.
pub fn classify_local_ips(addrs: impl IntoIterator<Item = IpAddr>) -> LocalNetworkAddresses {
    let mut all_lan_ipv4 = Vec::new();
    let mut all_tailscale_ipv4 = Vec::new();

    for addr in addrs {
        let IpAddr::V4(ip) = addr else {
            continue;
        };
        if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast() {
            continue;
        }
        if is_tailscale_ipv4(ip) {
            if !all_tailscale_ipv4.contains(&ip) {
                all_tailscale_ipv4.push(ip);
            }
        } else if is_private_lan_ipv4(ip) && !all_lan_ipv4.contains(&ip) {
            all_lan_ipv4.push(ip);
        }
    }

    let lan_ipv4 = all_lan_ipv4
        .iter()
        .copied()
        .find(|ip| ip.octets()[0] == 192 && ip.octets()[1] == 168)
        .or_else(|| all_lan_ipv4.iter().copied().find(|ip| ip.octets()[0] == 10))
        .or_else(|| all_lan_ipv4.first().copied());

    let tailscale_ipv4 = all_tailscale_ipv4.first().copied();

    LocalNetworkAddresses {
        lan_ipv4,
        tailscale_ipv4,
        all_lan_ipv4,
        all_tailscale_ipv4,
    }
}

/// Enumera as interfaces de rede do sistema operacional e classifica LAN vs. Tailscale.
pub fn discover_local_network_addresses() -> LocalNetworkAddresses {
    match if_addrs::get_if_addrs() {
        Ok(interfaces) => classify_local_ips(interfaces.into_iter().map(|iface| iface.addr.ip())),
        Err(err) => {
            tracing::warn!(?err, "falha ao enumerar interfaces de rede locais");
            LocalNetworkAddresses::default()
        }
    }
}

/// Metadados de anúncio mDNS (`_lunamobile._tcp.local.`) compatíveis com `LanMdnsDiscovery.kt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdnsServiceAdvertisement {
    pub instance_name: String,
    pub service_type: String,
    pub control_port: u16,
    pub txt_records: Vec<(String, String)>,
}

impl MdnsServiceAdvertisement {
    pub fn build(
        host_name: &str,
        control_port: u16,
        media_udp_port: u16,
        gpu_label: &str,
        cert_fingerprint_sha256: &str,
        tailscale_ip: Option<Ipv4Addr>,
    ) -> Self {
        let short_fp = &cert_fingerprint_sha256[..cert_fingerprint_sha256.len().min(16)];
        let mut txt_records = vec![
            (
                "ver".to_string(),
                luna_protocol::PROTOCOL_VERSION.to_string(),
            ),
            ("udp".to_string(), media_udp_port.to_string()),
            ("gpu".to_string(), gpu_label.to_string()),
            ("fp".to_string(), short_fp.to_string()),
        ];
        if let Some(ts) = tailscale_ip {
            txt_records.push(("ts".to_string(), ts.to_string()));
        }
        Self {
            instance_name: format!("LunaMobile-{host_name}"),
            service_type: MDNS_SERVICE_TYPE.to_string(),
            control_port,
            txt_records,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    #[test]
    fn detects_tailscale_cgnat_boundaries() {
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(100, 63, 255, 255)));
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 64, 0, 0)));
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 100, 100, 100)));
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 127, 255, 255)));
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(100, 128, 0, 0)));
    }

    #[test]
    fn classifies_private_lan_and_tailscale_prioritizing_lan_subnets() {
        let addrs = [
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::new(169, 254, 12, 34)),
            IpAddr::V4(Ipv4Addr::new(172, 17, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 25)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 15, 42)),
            IpAddr::V4(Ipv4Addr::new(100, 88, 12, 5)),
            IpAddr::V4(Ipv4Addr::new(100, 88, 12, 5)), // duplicado
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ];

        let classified = classify_local_ips(addrs);
        assert_eq!(classified.lan_ipv4, Some(Ipv4Addr::new(192, 168, 15, 42)));
        assert_eq!(
            classified.tailscale_ipv4,
            Some(Ipv4Addr::new(100, 88, 12, 5))
        );
        assert_eq!(classified.all_lan_ipv4.len(), 3);
        assert_eq!(classified.all_tailscale_ipv4.len(), 1);
    }

    #[test]
    fn builds_mdns_txt_records_for_android_discovery() {
        let adv = MdnsServiceAdvertisement::build(
            "GamingPC",
            47984,
            47998,
            "NVIDIA NVENC",
            "0123456789abcdef0123456789abcdef",
            Some(Ipv4Addr::new(100, 77, 1, 2)),
        );
        assert_eq!(adv.service_type, MDNS_SERVICE_TYPE);
        assert_eq!(adv.control_port, 47984);
        assert!(adv
            .txt_records
            .iter()
            .any(|(k, v)| k == "udp" && v == "47998"));
        assert!(adv
            .txt_records
            .iter()
            .any(|(k, v)| k == "ts" && v == "100.77.1.2"));
    }
}
