//! Поиск в интернете и чтение страниц для навыков с `web` (hub_parts/11_websearch.py).
//!
//! Адреса из выдачи — чужие данные: только http(s) и только внешний хост (каждое перенаправление проверяется
//! заново), чтобы страница из выдачи не заставила хаб читать свои службы на 127.0.0.1 или в сети Tailscale.

use std::io::Read;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{json, Value};

use crate::app::App;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        crate::tls_out::agent_config()
            .http_status_as_error(false)
            .max_redirects(0)
            .user_agent(UA)
            .build()
            .new_agent()
    })
}

/// `ipaddress.ip_address(..).is_global`.
pub fn ip_is_global(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            let n = u32::from(v);
            let within = |base: [u8; 4], bits: u32| {
                let b = u32::from_be_bytes(base);
                let mask = if bits == 0 {
                    0
                } else {
                    u32::MAX << (32 - bits)
                };
                n & mask == b & mask
            };
            !(within([0, 0, 0, 0], 8)
                || within([10, 0, 0, 0], 8)
                || within([127, 0, 0, 0], 8)
                || within([169, 254, 0, 0], 16)
                || within([172, 16, 0, 0], 12)
                || within([192, 0, 0, 0], 29)
                || within([192, 0, 0, 170], 31)
                || within([192, 0, 2, 0], 24)
                || within([192, 168, 0, 0], 16)
                || within([198, 18, 0, 0], 15)
                || within([198, 51, 100, 0], 24)
                || within([203, 0, 113, 0], 24)
                || within([240, 0, 0, 0], 4)
                || o == [255, 255, 255, 255]
                || within([100, 64, 0, 0], 10))
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return ip_is_global(IpAddr::V4(v4));
            }
            let s = v.segments();
            let n = u128::from(v);
            let within = |base: u128, bits: u32| {
                let mask = if bits == 0 {
                    0
                } else {
                    u128::MAX << (128 - bits)
                };
                n & mask == base & mask
            };
            !(v.is_loopback()
                || v.is_unspecified()
                || within(0x0100_0000_0000_0000_0000_0000_0000_0000, 64)
                || within(0x2001_0000_0000_0000_0000_0000_0000_0000, 23)
                || within(0x2001_0db8_0000_0000_0000_0000_0000_0000, 32)
                || within(0x2001_0010_0000_0000_0000_0000_0000_0000, 28)
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80)
        }
    }
}

/// `_public_web_url`: только http(s), внешний хост, все адреса хоста — глобальные.
pub fn public_web_url(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    let scheme = uri.scheme_str().unwrap_or("").to_ascii_lowercase();
    let host = uri
        .host()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let auth = uri.authority().map(|a| a.as_str()).unwrap_or("");
    if !matches!(scheme.as_str(), "http" | "https")
        || host.is_empty()
        || auth.contains('@')
        || host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".ts.net")
    {
        return false;
    }
    let port = uri
        .port_u16()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    match (host.as_str(), port).to_socket_addrs() {
        Ok(addrs) => {
            let a: Vec<_> = addrs.collect();
            !a.is_empty() && a.iter().all(|x| ip_is_global(x.ip()))
        }
        Err(_) => false,
    }
}

/// `_fetch`: страница до max_bytes, перенаправления — только на внешние адреса. -> (текст, Content-Type).
pub fn fetch(url: &str, timeout: f64, max_bytes: u64) -> Result<(String, String), String> {
    let mut url = url.to_string();
    for _ in 0..10 {
        if !public_web_url(&url) {
            return Err("адрес не является внешней веб-страницей".into());
        }
        let req = ureq::http::Request::builder()
            .method("GET")
            .uri(&url)
            .header("Accept-Language", "ru,en;q=0.8")
            .body(Vec::<u8>::new())
            .map_err(|e| e.to_string())?;
        let a = agent();
        let req = a
            .configure_request(req)
            .timeout_global(Some(Duration::from_secs_f64(timeout)))
            .build();
        let resp = a.run(req).map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let header = |k: &str| {
            resp.headers()
                .get(k)
                .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
                .unwrap_or_default()
        };
        if (300..400).contains(&status) {
            let loc = header("location");
            if loc.is_empty() {
                return Err(format!("HTTP Error {status}"));
            }
            url = join_url(&url, &loc);
            if !public_web_url(&url) {
                return Err("перенаправление на внутренний адрес отклонено".into());
            }
            continue;
        }
        if status >= 400 {
            return Err(format!("HTTP Error {status}"));
        }
        let ctype = header("content-type");
        let mut raw = vec![];
        resp.into_body()
            .into_reader()
            .take(max_bytes)
            .read_to_end(&mut raw)
            .map_err(|e| e.to_string())?;
        let enc = ctype
            .to_ascii_lowercase()
            .split("charset=")
            .nth(1)
            .map(|x| {
                x.chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                    .collect::<String>()
            })
            .unwrap_or_else(|| "utf-8".into());
        let text = if matches!(enc.as_str(), "windows-1251" | "cp1251") {
            raw.iter().map(|&b| cp1251(b)).collect()
        } else if matches!(enc.as_str(), "iso-8859-1" | "latin-1" | "latin1") {
            raw.iter().map(|&b| b as char).collect()
        } else {
            String::from_utf8_lossy(&raw).into_owned()
        };
        return Ok((text, ctype));
    }
    Err("слишком много перенаправлений".into())
}

fn cp1251(b: u8) -> char {
    match b {
        0..=0x7f => b as char,
        0xc0..=0xff => char::from_u32(0x410 + (b as u32 - 0xc0)).unwrap_or('\u{FFFD}'),
        0xa8 => 'Ё',
        0xb8 => 'ё',
        0xa0 => '\u{a0}',
        _ => '\u{FFFD}',
    }
}

fn join_url(base: &str, loc: &str) -> String {
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return loc.to_string();
    }
    let scheme_end = base.find("://").map_or(0, |i| i + 3);
    if let Some(rest) = loc.strip_prefix("//") {
        return format!("{}{rest}", &base[..scheme_end]);
    }
    let host_end = base[scheme_end..]
        .find('/')
        .map_or(base.len(), |i| scheme_end + i);
    if loc.starts_with('/') {
        return format!("{}{loc}", &base[..host_end]);
    }
    let dir_end = base
        .rfind('/')
        .filter(|&i| i >= host_end)
        .unwrap_or(host_end);
    format!("{}/{loc}", &base[..dir_end])
}

// ---- разбор HTML без регулярных выражений (линейно по длине страницы) -------------------------------------------

fn find_ci(hay: &str, needle: &str, from: usize) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    (from..=h.len() - n.len()).find(|&i| h[i..i + n.len()].eq_ignore_ascii_case(n))
}

/// `drop_hidden_blocks`: script, style и прочие блоки без видимого текста → пробел.
fn drop_hidden_blocks(s: &str) -> String {
    const NAMES: [&str; 7] = [
        "script", "style", "noscript", "svg", "header", "footer", "nav",
    ];
    let mut out = String::with_capacity(s.len());
    let (mut pos, mut start) = (0, 0);
    let mut unclosed: Vec<&str> = vec![];
    loop {
        // ближайшая открывающая метка любого вида
        let mut best: Option<(usize, &str)> = None;
        let mut i = start;
        while let Some(lt) = s[i..].find('<').map(|x| i + x) {
            if let Some(name) = NAMES.iter().find(|n| {
                s.as_bytes()
                    .get(lt + 1..lt + 1 + n.len())
                    .is_some_and(|b| b.eq_ignore_ascii_case(n.as_bytes()))
            }) {
                best = Some((lt, name));
                break;
            }
            i = lt + 1;
        }
        let Some((at, name)) = best else {
            out.push_str(&s[pos..]);
            return out;
        };
        let open_end = at + 1 + name.len();
        let closed = if unclosed.contains(&name) {
            None
        } else {
            find_ci(s, &format!("</{name}>"), open_end)
        };
        match closed {
            Some(c) => {
                out.push_str(&s[pos..at]);
                out.push(' ');
                pos = c + name.len() + 3;
                start = pos;
            }
            None => {
                unclosed.push(name);
                start = open_end;
            }
        }
    }
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[1..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '#'))
            .map(|e| e + 1)
            .unwrap_or(rest.len());
        let name = &rest[1..end];
        let semi = rest[end..].starts_with(';');
        let ch: Option<String> = if let Some(num) = name.strip_prefix('#') {
            let v = if let Some(h) = num.strip_prefix(['x', 'X']) {
                u32::from_str_radix(h, 16).ok()
            } else {
                num.parse::<u32>().ok()
            };
            v.map(|v| char::from_u32(v).unwrap_or('\u{FFFD}').to_string())
        } else {
            match name {
                "amp" => Some("&".into()),
                "lt" => Some("<".into()),
                "gt" => Some(">".into()),
                "quot" => Some("\"".into()),
                "apos" => Some("'".into()),
                "nbsp" => Some("\u{a0}".into()),
                "laquo" => Some("«".into()),
                "raquo" => Some("»".into()),
                "mdash" => Some("—".into()),
                "ndash" => Some("–".into()),
                "hellip" => Some("…".into()),
                "copy" => Some("©".into()),
                "reg" => Some("®".into()),
                "trade" => Some("™".into()),
                "rsquo" => Some("’".into()),
                "lsquo" => Some("‘".into()),
                "rdquo" => Some("”".into()),
                "ldquo" => Some("“".into()),
                "bull" => Some("•".into()),
                "middot" => Some("·".into()),
                "deg" => Some("°".into()),
                "euro" => Some("€".into()),
                "times" => Some("×".into()),
                _ => None,
            }
        };
        match ch {
            Some(c) if !name.is_empty() => {
                out.push_str(&c);
                rest = &rest[end + semi as usize..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `strip_tags`: видимый текст страницы.
pub fn strip_tags(s: &str) -> String {
    let s = drop_hidden_blocks(s);
    // переводы строк на месте <br>, </p>, </div>, </li>, </hN>, </tr>
    let mut t = String::with_capacity(s.len());
    let last = s.rfind('>').map_or(0, |i| i + 1);
    let mut i = 0;
    let b = s.as_bytes();
    while i < last {
        if b[i] == b'<' {
            if let Some(close) = s[i..last].find('>').map(|x| i + x) {
                let tag = s[i + 1..close].trim().to_ascii_lowercase();
                let nl = tag.starts_with("br") && tag[2..].trim_end_matches('/').trim().is_empty()
                    || matches!(tag.as_str(), "/p" | "/div" | "/li" | "/tr")
                    || (tag.len() == 3
                        && tag.starts_with("/h")
                        && tag.as_bytes()[2].is_ascii_digit());
                t.push_str(if nl { "\n" } else { " " });
                i = close + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        t.push(ch);
        i += ch.len_utf8();
    }
    t.push_str(&s[last.max(i)..]);
    let t = unescape(&t);
    // [ \t\r\f\v]+ → пробел; пустые строки — одна
    let mut o = String::with_capacity(t.len());
    let mut prev_space = false;
    for c in t.chars() {
        if matches!(c, ' ' | '\t' | '\r' | '\x0c' | '\x0b') {
            if !prev_space {
                o.push(' ');
            }
            prev_space = true;
        } else {
            o.push(c);
            prev_space = false;
        }
    }
    // \n\s*\n+ → \n: пустые строки между строками текста убираются
    let lines: Vec<&str> = o
        .split('\n')
        .enumerate()
        .filter(|(i, l)| *i == 0 || !l.trim().is_empty())
        .map(|(_, l)| l)
        .collect();
    lines.join("\n").trim().to_string()
}

fn page_body(page: &str) -> &str {
    let last = page.rfind('>').map_or(0, |i| i + 1);
    if let Some(o) = find_ci(&page[..last], "<body", 0) {
        if let Some(e) = page[o..].find('>').map(|x| o + x + 1) {
            if let Some(c) = page[e..].to_ascii_lowercase().rfind("</body>") {
                return &page[e..e + c];
            }
        }
    }
    page
}

fn tag_bodies<'a>(page: &'a str, opener: &str, closer: &str) -> Vec<(&'a str, &'a str)> {
    let mut out = vec![];
    let last = page.rfind('>').map_or(0, |i| i + 1);
    let mut pos = 0;
    while let Some(o) = page[pos..last].find(opener).map(|x| pos + x) {
        let Some(gt) = page[o..last].find('>').map(|x| o + x + 1) else {
            break;
        };
        let Some(stop) = page[gt..].find(closer).map(|x| gt + x) else {
            break;
        };
        out.push((&page[o..gt], &page[gt..stop]));
        pos = stop + closer.len();
    }
    out
}

fn qs_param(url: &str, key: &str) -> Option<String> {
    let q = url.split_once('?')?.1.split('#').next().unwrap_or("");
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == key).then(|| {
            percent_encoding::percent_decode_str(&v.replace('+', " "))
                .decode_utf8_lossy()
                .into_owned()
        })
    })
}

/// `ddg_search`: выдача DuckDuckGo HTML.
pub fn ddg_search(query: &str, n: usize) -> Result<Vec<Value>, String> {
    let q: String =
        percent_encoding::utf8_percent_encode(query, percent_encoding::NON_ALPHANUMERIC).collect();
    let (page, _) = fetch(
        &format!("https://html.duckduckgo.com/html/?q={q}"),
        10.0,
        1_500_000,
    )?;
    let mut results: Vec<Value> = vec![];
    for (open, body) in tag_bodies(
        &page,
        "<a rel=\"nofollow\" class=\"result__a\" href=\"",
        "</a>",
    ) {
        let href = open
            .split("href=\"")
            .nth(1)
            .and_then(|h| h.split('"').next())
            .unwrap_or("");
        let href = unescape(href);
        let mut u = qs_param(&href, "uddg")
            .filter(|x| !x.is_empty())
            .unwrap_or(href.clone());
        if u.starts_with("//") {
            u = format!("https:{u}");
        }
        results.push(json!({"title": strip_tags(body), "url": u, "snippet": ""}));
    }
    let snippets: Vec<String> = tag_bodies(&page, "<a class=\"result__snippet\"", "</a>")
        .into_iter()
        .map(|(_, s)| strip_tags(s))
        .collect();
    for (i, sn) in snippets.into_iter().enumerate().take(results.len()) {
        results[i]["snippet"] = json!(sn);
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = vec![];
    for r in results {
        let url = r["url"].as_str().unwrap_or("").to_string();
        if !seen.insert(url.clone()) || url.contains("duckduckgo.com") {
            continue;
        }
        out.push(r);
        if out.len() >= n {
            break;
        }
    }
    Ok(out)
}

pub fn fetch_page_text(url: &str, max_chars: usize) -> String {
    match fetch(url, 8.0, 1_500_000) {
        Ok((page, ctype))
            if ctype.contains("html") || ctype.contains("text") || ctype.contains("json") =>
        {
            strip_tags(page_body(&page))
                .chars()
                .take(max_chars)
                .collect()
        }
        _ => String::new(),
    }
}

/// `build_search_context`: запросы формулирует модель узла, поиск, чтение первых страниц.
/// -> (контекст для промпта, источники, запросы).
pub fn build_search_context(
    app: &App,
    prompt: &str,
    node: &str,
    n_results: usize,
    n_pages: usize,
    status: &dyn Fn(&str),
) -> (String, Vec<Value>, Vec<String>) {
    status("Формулирую поисковые запросы…");
    let timeout = crate::util::as_int(app.cfg().settings.pointer("/llm/timeout_s"))
        .filter(|v| *v != 0)
        .unwrap_or(180)
        .min(90);
    let r = crate::llm::quick_llm(
        app,
        node,
        "Ты формулируешь поисковые запросы. Верни только JSON-массив из 1–3 коротких запросов (строк) на языке вопроса, без пояснений.",
        &format!("Вопрос пользователя:\n{}", prompt.chars().take(1500).collect::<String>()),
        120,
        timeout,
    );
    let mut queries: Vec<String> =
        match crate::llm::extract_json(r.get("content").and_then(Value::as_str).unwrap_or("")) {
            Some(Value::Array(a)) => a
                .iter()
                .map(crate::util::py_str)
                .filter(|x| !x.trim().is_empty())
                .map(|x| x.chars().take(150).collect())
                .take(3)
                .collect(),
            _ => vec![],
        };
    if queries.is_empty() {
        queries = vec![prompt
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(150)
            .collect()];
    }
    status(&format!(
        "Поиск в интернете: {}",
        queries.join("; ").chars().take(80).collect::<String>()
    ));
    let mut results: Vec<Value> = vec![];
    let mut seen = std::collections::HashSet::new();
    for q in &queries {
        if let Ok(rs) = ddg_search(q, n_results) {
            for r in rs {
                if seen.insert(r["url"].as_str().unwrap_or("").to_string()) {
                    results.push(r);
                }
            }
        }
        if results.len() >= n_results {
            break;
        }
    }
    results.truncate(n_results);
    status(&format!("Читаю {} страниц…", n_pages.min(results.len())));
    let texts: Vec<String> = std::thread::scope(|sc| {
        let hs: Vec<_> = results
            .iter()
            .take(n_pages)
            .map(|r| {
                let url = r["url"].as_str().unwrap_or("").to_string();
                sc.spawn(move || fetch_page_text(&url, 5000))
            })
            .collect();
        hs.into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let mut sources = vec![];
    let mut blocks = vec![];
    for (i, r) in results.iter().enumerate() {
        let text = texts.get(i).cloned().unwrap_or_default();
        let (title, url, snip) = (
            r["title"].as_str().unwrap_or(""),
            r["url"].as_str().unwrap_or(""),
            r["snippet"].as_str().unwrap_or(""),
        );
        sources.push(json!({"n": i + 1, "title": title, "url": url, "snippet": snip, "fetched": !text.is_empty()}));
        let mut block = format!("[{}] {title}\nURL: {url}\nФрагмент: {snip}", i + 1);
        if !text.is_empty() {
            block += &format!("\nТекст страницы: {text}");
        }
        blocks.push(block);
    }
    let ctx = format!(
        "=== РЕЗУЛЬТАТЫ ПОИСКА В ИНТЕРНЕТЕ (запросы: {}) ===\n\n{}\n=== КОНЕЦ РЕЗУЛЬТАТОВ ===",
        queries.join("; "),
        blocks.join("\n\n")
    );
    (ctx, sources, queries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globals_and_html() {
        assert!(!ip_is_global("127.0.0.1".parse().unwrap()));
        assert!(!ip_is_global("100.101.1.2".parse().unwrap()));
        assert!(!ip_is_global("192.168.1.1".parse().unwrap()));
        assert!(!ip_is_global("::1".parse().unwrap()));
        assert!(!ip_is_global("fd7a:115c::1".parse().unwrap()));
        assert!(ip_is_global("8.8.8.8".parse().unwrap()));
        assert!(!public_web_url("file:///etc/passwd"));
        assert!(!public_web_url("http://localhost/x"));
        assert!(!public_web_url("http://user@example.com/"));
        let t = strip_tags("<html><body><script>x()</script><p>Привет &amp; мир</p><br/>строка<style>a{}</style></body></html>");
        assert_eq!(t, "Привет & мир\n\nстрока".replace("\n\n", "\n"));
        assert_eq!(join_url("https://a.b/c/d", "/e"), "https://a.b/e");
        assert_eq!(join_url("https://a.b/c/d", "e"), "https://a.b/c/e");
    }
}
