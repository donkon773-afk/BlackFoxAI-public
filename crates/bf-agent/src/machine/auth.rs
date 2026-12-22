//! Кого пускать к действиям машины: адрес клиента. Канал Noise уже пускает только частные
//! адреса своей подсети и сопряжённые ключи; здесь — те же правила, что у агента
//! BlackFox Link, и явный список `allowed_clients` из `agent.json`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Как `client_allowed` в Python: со списком — только он и loopback; без списка — loopback,
/// частные сети (как `ipaddress.is_private`) и Tailscale 100.64.0.0/10.
pub fn client_allowed(ip: IpAddr, allowed: &[String]) -> bool {
    let ip = canonical(ip);
    if !allowed.is_empty() {
        return ip.is_loopback() || allowed.iter().any(|a| a.trim() == ip.to_string());
    }
    match ip {
        IpAddr::V4(v4) => ip.is_loopback() || private_v4(v4) || tailscale(v4),
        IpAddr::V6(v6) => private_v6(v6),
    }
}

/// `::ffff:192.168.1.5` → `192.168.1.5`: так адрес приходит, если сокет слушает IPv6.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

fn in_net(ip: Ipv4Addr, net: [u8; 4], bits: u32) -> bool {
    let mask = if bits == 0 {
        0
    } else {
        u32::MAX << (32 - bits)
    };
    (u32::from(ip) & mask) == (u32::from(Ipv4Addr::from(net)) & mask)
}

/// Список `ipaddress.IPv4Address.is_private` (Python 3.12).
fn private_v4(ip: Ipv4Addr) -> bool {
    const NETS: [([u8; 4], u32); 14] = [
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([127, 0, 0, 0], 8),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 0, 0, 0], 29),
        ([192, 0, 0, 170], 31),
        ([192, 0, 2, 0], 24),
        ([192, 168, 0, 0], 16),
        ([198, 18, 0, 0], 15),
        ([198, 51, 100, 0], 24),
        ([203, 0, 113, 0], 24),
        ([240, 0, 0, 0], 4),
        ([255, 255, 255, 255], 32),
    ];
    NETS.iter().any(|&(net, bits)| in_net(ip, net, bits))
}

fn tailscale(ip: Ipv4Addr) -> bool {
    in_net(ip, [100, 64, 0, 0], 10)
}

fn private_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || (s[0] & 0xfe00) == 0xfc00 // fc00::/7
        || (s[0] & 0xffc0) == 0xfe80 // fe80::/10
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn lan_and_tailscale_allowed_internet_not() {
        let none: Vec<String> = vec![];
        for ok in [
            "127.0.0.1",
            "192.168.1.64",
            "10.1.2.3",
            "172.20.0.1",
            "100.101.102.103",
            "::1",
            "fe80::1",
        ] {
            assert!(client_allowed(ip(ok), &none), "{ok}");
        }
        for bad in ["8.8.8.8", "100.128.0.1", "172.32.0.1", "2001:4860::1"] {
            assert!(!client_allowed(ip(bad), &none), "{bad}");
        }
    }

    #[test]
    fn mapped_v6_is_judged_as_v4() {
        assert!(client_allowed(ip("::ffff:192.168.1.5"), &[]));
        assert!(!client_allowed(ip("::ffff:8.8.8.8"), &[]));
    }

    #[test]
    fn explicit_list_wins_but_loopback_stays() {
        let list = vec!["192.168.1.64".to_string()];
        assert!(client_allowed(ip("192.168.1.64"), &list));
        assert!(client_allowed(ip("127.0.0.1"), &list));
        assert!(!client_allowed(ip("192.168.1.50"), &list));
    }
}
