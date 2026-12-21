//! Descoberta de endereços IPv4 locais (LAN privada vs. Tailscale `100.64.0.0/10`).

use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, UdpSocket};
use std::process::Command;

/// Endereços IPv4 detectados no host para preenchimento automático da aba Pareamento & Rede.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct NetworkAddresses {
    pub lan_ip: Option<String>,
    pub tailscale_ip: Option<String>,
    pub all_ipv4: Vec<String>,
}

/// Retorna `true` se o endereço pertence à faixa CGNAT do Tailscale (`100.64.0.0/10`).
pub fn is_tailscale_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

/// Retorna `true` se o endereço pertence a redes privadas LAN (RFC 1918).
pub fn is_lan_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

fn lan_priority(ip: Ipv4Addr) -> u8 {
    match ip.octets() {
        [192, 168, _, _] => 0,
        [10, _, _, _] => 1,
        [172, b, _, _] if (16..=31).contains(&b) => 2,
        _ => 3,
    }
}

/// Classifica uma lista de IPv4s filtrando loopback/link-local e separando LAN vs. Tailscale.
pub fn classify_local_ipv4s(addrs: &[Ipv4Addr]) -> NetworkAddresses {
    let mut unique: Vec<Ipv4Addr> = Vec::new();
    for &ip in addrs {
        if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() || ip.is_multicast() {
            continue;
        }
        if !unique.contains(&ip) {
            unique.push(ip);
        }
    }

    let tailscale_ip = unique
        .iter()
        .copied()
        .find(|&ip| is_tailscale_ipv4(ip))
        .map(|ip| ip.to_string());

    let mut lan_candidates: Vec<Ipv4Addr> = unique
        .iter()
        .copied()
        .filter(|&ip| is_lan_ipv4(ip))
        .collect();
    lan_candidates.sort_by_key(|&ip| lan_priority(ip));
    let lan_ip = lan_candidates.first().map(|ip| ip.to_string());

    let all_ipv4 = unique.into_iter().map(|ip| ip.to_string()).collect();

    NetworkAddresses {
        lan_ip,
        tailscale_ip,
        all_ipv4,
    }
}

/// Extrai endereços IPv4 da saída de `ip -4 -o addr show`.
pub fn parse_ip_addr_show_output(output: &str) -> Vec<Ipv4Addr> {
    let mut found = Vec::new();
    for line in output.lines() {
        let mut tokens = line.split_whitespace();
        while let Some(tok) = tokens.next() {
            if tok == "inet" {
                if let Some(cidr) = tokens.next() {
                    let ip_str = cidr.split('/').next().unwrap_or(cidr);
                    if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                        found.push(ip);
                    }
                }
            }
        }
    }
    found
}

/// Extrai endereços IPv4 da saída de `ipconfig` (Windows em inglês ou português).
pub fn parse_ipconfig_output(output: &str) -> Vec<Ipv4Addr> {
    let mut found = Vec::new();
    for line in output.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.contains("ipv4") {
            continue;
        }
        if let Some((_, rhs)) = line.split_once(':') {
            let cleaned = rhs.split('(').next().unwrap_or(rhs).trim();
            if let Ok(ip) = cleaned.parse::<Ipv4Addr>() {
                found.push(ip);
            }
        }
    }
    found
}

fn parse_tailscale_cli_output(output: &str) -> Vec<Ipv4Addr> {
    output
        .lines()
        .filter_map(|line| line.trim().parse::<Ipv4Addr>().ok())
        .filter(|&ip| is_tailscale_ipv4(ip))
        .collect()
}

fn probe_primary_outbound_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    // Nenhum pacote é enviado em UDP `connect`; o kernel apenas seleciona a rota padrão.
    socket.connect("1.1.1.1:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) => Some(v4),
        std::net::IpAddr::V6(_) => None,
    }
}

/// Detecta os endereços IPv4 locais e Tailscale ativos no sistema operacional atual.
pub fn detect_local_network_addresses() -> NetworkAddresses {
    let mut collected: Vec<Ipv4Addr> = Vec::new();

    if let Some(primary) = probe_primary_outbound_ipv4() {
        collected.push(primary);
    }

    if let Ok(out) = Command::new("tailscale").args(["ip", "-4"]).output() {
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            collected.extend(parse_tailscale_cli_output(&stdout));
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = Command::new("ipconfig").output() {
            if out.status.success() {
                let stdout = String::from_utf8_lossy(&out.stdout);
                collected.extend(parse_ipconfig_output(&stdout));
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(out) = Command::new("ip")
            .args(["-4", "-o", "addr", "show"])
            .output()
        {
            if out.status.success() {
                let stdout = String::from_utf8_lossy(&out.stdout);
                collected.extend(parse_ip_addr_show_output(&stdout));
            }
        }
    }

    classify_local_ipv4s(&collected)
}
