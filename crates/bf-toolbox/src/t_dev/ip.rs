//! Адреса и сети по правилам модуля Python `ipaddress`: какие строки приняты и как печатается результат.

use std::fmt;

#[derive(Clone, PartialEq, Debug)]
pub enum Ip {
    V4(u32),
    /// Адрес и зона после `%`.
    V6(u128, Option<String>),
}

pub struct Network {
    pub address: Ip,
    pub prefix: u32,
}

impl fmt::Display for Ip {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let (v, zone) = match self {
            Ip::V4(v) => return write!(f, "{}", std::net::Ipv4Addr::from(*v)),
            Ip::V6(v, zone) => (*v, zone),
        };
        // самая длинная цепочка нулей сжимается; одиночный ноль остаётся
        let parts: Vec<u16> = (0..8).rev().map(|i| (v >> (16 * i)) as u16).collect();
        let (mut best, mut len, mut i) = (0, 1, 0);
        while i < 8 {
            let run = parts[i..].iter().take_while(|p| **p == 0).count();
            if run > len {
                (best, len) = (i, run);
            }
            i += run.max(1);
        }
        let hex = |p: &[u16]| p.iter().map(|x| format!("{x:x}")).collect::<Vec<_>>().join(":");
        if len > 1 {
            write!(f, "{}::{}", hex(&parts[..best]), hex(&parts[best + len..]))?;
        } else {
            write!(f, "{}", hex(&parts))?;
        }
        zone.as_ref().map_or(Ok(()), |z| write!(f, "%{z}"))
    }
}

fn number(s: &str) -> Option<u32> {
    (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())).then(|| s.parse().ok())?
}

fn v4(s: &str) -> Option<u32> {
    let octets: Vec<&str> = s.split('.').collect();
    if octets.len() != 4 {
        return None;
    }
    octets.iter().try_fold(0, |all, o| {
        let v = number(o).filter(|v| *v < 256 && o.len() <= 3 && (*o == "0" || !o.starts_with('0')))?;
        Some(all << 8 | v)
    })
}

fn v6(s: &str) -> Option<u128> {
    let mut parts: Vec<String> = s.split(':').map(String::from).collect();
    if parts.len() < 3 {
        return None;
    }
    if parts.last()?.contains('.') {
        let v = v4(&parts.pop()?)?;
        parts.extend([format!("{:x}", v >> 16), format!("{:x}", v & 0xffff)]);
    }
    if parts.len() > 9 {
        return None;
    }
    let last = parts.len() - 1;
    let mut gaps = (1..last).filter(|i| parts[*i].is_empty());
    let (hi, lo) = match (gaps.next(), gaps.next()) {
        (Some(_), Some(_)) => return None,
        (Some(gap), None) => {
            // пустой край допустим только рядом с пропуском: `::1`, `1::`
            let (mut hi, mut lo) = (gap, last - gap);
            if parts[0].is_empty() {
                hi -= 1;
                if hi > 0 {
                    return None;
                }
            }
            if parts[last].is_empty() {
                lo -= 1;
                if lo > 0 {
                    return None;
                }
            }
            if hi + lo > 7 {
                return None;
            }
            (hi, lo)
        }
        _ if parts.len() == 8 => (8, 0),
        _ => return None,
    };
    let hextet = |p: &String| {
        let good = (1..=4).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_hexdigit());
        good.then(|| u128::from_str_radix(p, 16).ok())?
    };
    let head = parts[..hi].iter().try_fold(0u128, |all, p| Some(all << 16 | hextet(p)?))?;
    let tail = parts[parts.len() - lo..].iter().try_fold(0u128, |all, p| Some(all << 16 | hextet(p)?))?;
    Some(if hi == 0 { tail } else { head << (16 * (8 - hi)) | tail })
}

/// `ipaddress.ip_address`.
pub fn address(s: &str) -> Option<Ip> {
    if let Some(v) = v4(s) {
        return Some(Ip::V4(v));
    }
    match s.split_once('%') {
        None => Some(Ip::V6(v6(s)?, None)),
        Some((_, zone)) if zone.is_empty() || zone.contains(['%', '/']) => None,
        Some((s, zone)) => Some(Ip::V6(v6(s)?, Some(zone.into()))),
    }
}

/// Длина префикса маски вида 255.255.255.0 или обратной 0.0.0.255.
fn mask_prefix(mask: u32) -> Option<u32> {
    let plain = |m: u32| (m.leading_ones() + m.trailing_zeros() >= 32).then(|| m.leading_ones());
    plain(mask).or_else(|| plain(!mask))
}

/// `ipaddress.ip_network(s, strict=False)`.
pub fn network(s: &str) -> Option<Network> {
    let (addr, mask) = match s.split_once('/') {
        Some((a, m)) => (a, Some(m)),
        None => (s, None),
    };
    let ip = address(addr)?;
    let max = if matches!(ip, Ip::V4(_)) { 32 } else { 128 };
    let prefix = match mask {
        None => max,
        Some(m) => match number(m).filter(|p| *p <= max) {
            Some(p) => p,
            None if max == 32 => mask_prefix(v4(m)?)?,
            None => return None,
        },
    };
    let address = match ip {
        Ip::V4(v) => Ip::V4(v & mask_v4(prefix)),
        // зона остаётся, только если адрес уже был началом сети
        Ip::V6(v, zone) => {
            let start = v & mask_v6(prefix);
            Ip::V6(start, zone.filter(|_| start == v))
        }
    };
    Some(Network { address, prefix })
}

pub fn mask_v4(prefix: u32) -> u32 {
    u32::MAX.checked_shl(32 - prefix).unwrap_or(0)
}

pub fn mask_v6(prefix: u32) -> u128 {
    u128::MAX.checked_shl(128 - prefix).unwrap_or(0)
}
