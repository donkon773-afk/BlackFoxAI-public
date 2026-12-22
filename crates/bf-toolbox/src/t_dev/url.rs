//! Разбор адресов по правилам `urllib.parse` из Python 3.12.

use unicode_normalization::UnicodeNormalization;

use super::ip::{self, Ip};
use super::py_expr::repr;

#[derive(Default, Clone)]
pub struct Split {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

const NO_V6: &str = "Invalid IPv6 URL";

/// `urlsplit`; ошибка — текст ValueError.
pub fn split(url: &str, scheme: &str) -> Result<Split, String> {
    let url = url.trim_start_matches(|c| c <= ' ').replace(['\t', '\r', '\n'], "");
    let mut out = Split { scheme: scheme.into(), ..Default::default() };
    let mut rest = url.as_str();
    if let Some((s, tail)) = url.split_once(':') {
        let good = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.');
        if s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.bytes().all(good) {
            out.scheme = s.to_ascii_lowercase();
            rest = tail;
        }
    }
    if let Some(tail) = rest.strip_prefix("//") {
        let end = tail.find(['/', '?', '#']).unwrap_or(tail.len());
        out.netloc = tail[..end].into();
        rest = &tail[end..];
        let (open, close) = (out.netloc.contains('['), out.netloc.contains(']'));
        if open != close {
            return Err(NO_V6.into());
        }
        if open {
            check_bracketed(&out.netloc)?;
        }
    }
    if let Some((head, fragment)) = rest.split_once('#') {
        (rest, out.fragment) = (head, fragment.into());
    }
    if let Some((head, query)) = rest.split_once('?') {
        (rest, out.query) = (head, query.into());
    }
    out.path = rest.into();
    check_netloc(&out.netloc)?;
    Ok(out)
}

fn after_login(netloc: &str) -> &str {
    netloc.rsplit_once('@').map_or(netloc, |(_, host)| host)
}

fn check_bracketed(netloc: &str) -> Result<(), String> {
    let host = match after_login(netloc).split_once('[') {
        Some((before, tail)) => {
            let (host, port) = tail.split_once(']').unwrap_or((tail, ""));
            if !before.is_empty() || !port.is_empty() && !port.starts_with(':') {
                return Err(NO_V6.into());
            }
            host
        }
        None => after_login(netloc).split(':').next().unwrap_or(""),
    };
    if let Some(future) = host.strip_prefix('v') {
        let good = future.split_once('.').is_some_and(|(v, tail)| {
            !v.is_empty() && v.bytes().all(|c| c.is_ascii_hexdigit()) && !tail.is_empty() && !tail.contains('\n')
        });
        return if good { Ok(()) } else { Err("IPvFuture address is invalid".into()) };
    }
    match ip::address(host) {
        Some(Ip::V6(..)) => Ok(()),
        Some(Ip::V4(_)) => Err("An IPv4 address cannot be in brackets".into()),
        None => Err(format!("{} does not appear to be an IPv4 or IPv6 address", repr(host))),
    }
}

/// Знаки вроде `℀` при нормализации превращаются в `a/c` и подменяют узел.
fn check_netloc(netloc: &str) -> Result<(), String> {
    if netloc.is_ascii() {
        return Ok(());
    }
    let plain = netloc.replace(['@', ':', '#', '?'], "");
    let normal: String = plain.nfkc().collect();
    if plain != normal && normal.contains(['/', '?', '#', '@', ':']) {
        return Err(format!("netloc '{netloc}' contains invalid characters under NFKC normalization"));
    }
    Ok(())
}

impl Split {
    /// Имя и, если есть, пароль до `@`.
    pub fn login(&self) -> Option<(&str, Option<&str>)> {
        let (login, _) = self.netloc.rsplit_once('@')?;
        Some(login.split_once(':').map_or((login, None), |(name, password)| (name, Some(password))))
    }

    fn host_port(&self) -> (&str, &str) {
        let host = after_login(&self.netloc);
        match host.split_once('[') {
            Some((_, tail)) => {
                let (host, tail) = tail.split_once(']').unwrap_or((tail, ""));
                (host, tail.split_once(':').map_or("", |(_, port)| port))
            }
            None => host.split_once(':').unwrap_or((host, "")),
        }
    }

    /// Узел строчными буквами; зона IPv6 — как в адресе.
    pub fn host(&self) -> Option<String> {
        let (host, _) = self.host_port();
        let zone = host.find('%').unwrap_or(host.len());
        (!host.is_empty()).then(|| host[..zone].to_lowercase() + &host[zone..])
    }

    pub fn port(&self) -> Result<Option<u16>, String> {
        let (_, port) = self.host_port();
        if port.is_empty() {
            return Ok(None);
        }
        if !port.bytes().all(|c| c.is_ascii_digit()) {
            return Err(format!("Port could not be cast to integer value as {}", repr(port)));
        }
        let digits = port.trim_start_matches('0');
        let port = if digits.is_empty() { Ok(0) } else { digits.parse() };
        port.map(Some).map_err(|_| "Port out of range 0-65535".into())
    }

    fn unsplit(&self, params: &str) -> String {
        let mut url = self.path.clone();
        if !params.is_empty() {
            url = format!("{url};{params}");
        }
        if !self.netloc.is_empty() {
            let slash = if url.is_empty() || url.starts_with('/') { "" } else { "/" };
            url = format!("//{}{slash}{url}", self.netloc);
        } else if url.starts_with("//") || matches!(&*self.scheme, "http" | "https") && (url.is_empty() || url.starts_with('/')) {
            url = format!("//{url}");
        }
        for (mark, part) in [('?', &self.query), ('#', &self.fragment)] {
            if !part.is_empty() {
                url.push(mark);
                url += part;
            }
        }
        if self.scheme.is_empty() { url } else { format!("{}:{url}", self.scheme) }
    }
}

/// Параметры последней части пути после `;`.
fn split_params(path: &str) -> (&str, &str) {
    let from = path.rfind('/').unwrap_or(0);
    path[from..].find(';').map_or((path, ""), |i| (&path[..from + i], &path[from + i + 1..]))
}

/// `urljoin` для адресов http и https: только такие и бывают основой.
pub fn join(base: &str, url: &str) -> Result<String, String> {
    if url.is_empty() {
        return Ok(base.into());
    }
    let b = split(base, "")?;
    let mut u = split(url, &b.scheme)?;
    if u.scheme != b.scheme {
        return Ok(url.into());
    }
    let path = u.path.clone();
    let (path, params) = split_params(&path);
    if !u.netloc.is_empty() {
        u.path = path.into();
        return Ok(u.unsplit(params));
    }
    u.netloc = b.netloc;
    let (base_path, base_params) = split_params(&b.path);
    if path.is_empty() && params.is_empty() {
        u.path = base_path.into();
        if u.query.is_empty() {
            u.query = b.query;
        }
        return Ok(u.unsplit(base_params));
    }
    let mut parts: Vec<&str> = if path.starts_with('/') {
        path.split('/').collect()
    } else {
        let mut v: Vec<&str> = base_path.split('/').collect();
        if v.last().is_some_and(|s| !s.is_empty()) {
            v.pop();
        }
        v.extend(path.split('/'));
        let last = v.len() - 1;
        let keep = |i: usize, s: &str| i == 0 || i == last || !s.is_empty();
        v.into_iter().enumerate().filter(|(i, s)| keep(*i, s)).map(|(_, s)| s).collect()
    };
    if matches!(parts.last(), Some(&("." | ".."))) {
        parts.push("");
    }
    let mut out: Vec<&str> = vec![];
    for s in parts {
        match s {
            ".." => drop(out.pop()),
            "." => {}
            s => out.push(s),
        }
    }
    u.path = out.join("/");
    if u.path.is_empty() {
        u.path = "/".into();
    }
    Ok(u.unsplit(params))
}

/// `unquote_plus`: отрезки ASCII раскодируются по отдельности.
fn unquote(s: &str) -> String {
    let s = s.replace('+', " ");
    if !s.contains('%') {
        return s;
    }
    let mut out = String::new();
    for part in s.split_inclusive(|c: char| !c.is_ascii()) {
        let ascii = part.trim_end_matches(|c: char| !c.is_ascii());
        out += &percent_encoding::percent_decode_str(ascii).decode_utf8_lossy();
        out += &part[ascii.len()..];
    }
    out
}

/// `parse_qsl(query, keep_blank_values=True)`; пустые части пропускаются.
pub fn query_pairs(query: &str) -> Vec<(String, String)> {
    let parts = query.split('&').filter(|p| !p.is_empty());
    parts.map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (unquote(k), unquote(v))).collect()
}
