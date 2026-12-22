//! PATH из реестра Windows для поиска программ пакета «Инструменты» (hub_toolbox/core.py `_registry_path`).
//!
//! У долго работающего хаба переменная окружения PATH — та, что была при запуске: программа, поставленная потом
//! через winget, дописывает свою папку только в реестр. Поэтому, как Python, хаб читает `Path` машины
//! (`HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`) и пользователя (`HKCU\Environment`) при
//! каждой проверке и раскрывает в нём переменные окружения по правилам `os.path.expandvars` (ntpath).

use std::path::PathBuf;

/// `_registry_path()`: папки из `Path` реестра (машина, затем пользователь), с раскрытыми переменными. Не Windows —
/// пусто.
pub fn registry_path() -> Vec<PathBuf> {
    let mut out = vec![];
    for value in raw_values() {
        for part in value.split(';') {
            if part.trim().is_empty() {
                continue;
            }
            out.push(PathBuf::from(expandvars(part, |k| std::env::var(k).ok())));
        }
    }
    out
}

#[cfg(windows)]
fn raw_values() -> Vec<String> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_NOEXPAND,
        RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    };
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    // значение как есть (`winreg.QueryValueEx`): REG_EXPAND_SZ не раскрывается системой — это делает expandvars
    fn read(hive: HKEY, key: &str) -> Option<String> {
        let (key, name) = (wide(key), wide("Path"));
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        for _ in 0..4 {
            let mut size: u32 = 0;
            // SAFETY: указатели на живые буферы с нулём в конце; первый вызов только узнаёт размер
            let rc = unsafe {
                RegGetValueW(
                    hive,
                    key.as_ptr(),
                    name.as_ptr(),
                    flags,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut size,
                )
            };
            if rc != 0 {
                return None;
            }
            let mut buf = vec![0u16; (size as usize).div_ceil(2) + 1];
            let mut got = (buf.len() * 2) as u32;
            // SAFETY: буф размером `got` байт принадлежит этой функции
            let rc = unsafe {
                RegGetValueW(
                    hive,
                    key.as_ptr(),
                    name.as_ptr(),
                    flags,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut got,
                )
            };
            if rc == 234 {
                continue; // ERROR_MORE_DATA: значение выросло между вызовами
            }
            if rc != 0 {
                return None;
            }
            let n = (got as usize / 2).min(buf.len());
            let text = &buf[..n];
            let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
            return Some(String::from_utf16_lossy(&text[..end]));
        }
        None
    }
    [
        (
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ),
        (HKEY_CURRENT_USER, "Environment"),
    ]
    .into_iter()
    .filter_map(|(hive, key)| read(hive, key))
    .collect()
}

#[cfg(not(windows))]
fn raw_values() -> Vec<String> {
    vec![]
}

/// `ntpath.expandvars(path)`: `%VAR%`, `$VAR`, `${VAR}`; `%%` и `$$` — сам знак; в одинарных кавычках не раскрывается;
/// неизвестная переменная остаётся как написана.
pub fn expandvars(path: &str, env: impl Fn(&str) -> Option<String>) -> String {
    if !path.contains('$') && !path.contains('%') {
        return path.to_string();
    }
    let varchar = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let s: Vec<char> = path.chars().collect();
    let mut res = String::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        match c {
            '\'' => match s[i + 1..].iter().position(|&x| x == '\'') {
                Some(j) => {
                    res.extend(&s[i..=i + 1 + j]);
                    i += j + 2;
                }
                None => {
                    res.extend(&s[i..]);
                    i = s.len();
                }
            },
            '%' if s.get(i + 1) == Some(&'%') => {
                res.push('%');
                i += 2;
            }
            '%' => match s[i + 1..].iter().position(|&x| x == '%') {
                Some(j) => {
                    let var: String = s[i + 1..i + 1 + j].iter().collect();
                    match env(&var) {
                        Some(v) => res.push_str(&v),
                        None => {
                            res.push('%');
                            res.push_str(&var);
                            res.push('%');
                        }
                    }
                    i += j + 2;
                }
                None => {
                    res.extend(&s[i..]);
                    i = s.len();
                }
            },
            '$' if s.get(i + 1) == Some(&'$') => {
                res.push('$');
                i += 2;
            }
            '$' if s.get(i + 1) == Some(&'{') => match s[i + 2..].iter().position(|&x| x == '}') {
                Some(j) => {
                    let var: String = s[i + 2..i + 2 + j].iter().collect();
                    match env(&var) {
                        Some(v) => res.push_str(&v),
                        None => {
                            res.push_str("${");
                            res.push_str(&var);
                            res.push('}');
                        }
                    }
                    i += j + 3;
                }
                None => {
                    res.extend(&s[i..]);
                    i = s.len();
                }
            },
            '$' => {
                let mut j = i + 1;
                while j < s.len() && varchar(s[j]) {
                    j += 1;
                }
                let var: String = s[i + 1..j].iter().collect();
                match env(&var).filter(|_| !var.is_empty()) {
                    Some(v) => res.push_str(&v),
                    None => {
                        res.push('$');
                        res.push_str(&var);
                    }
                }
                i = j;
            }
            _ => {
                res.push(c);
                i += 1;
            }
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(k: &str) -> Option<String> {
        match k.to_ascii_uppercase().as_str() {
            "ROOT" => Some(r"C:\Win".into()),
            "HOME_DIR" => Some(r"D:\u".into()),
            _ => None,
        }
    }

    #[test]
    fn expandvars_like_ntpath() {
        // ожидания сняты с ntpath.expandvars (Python 3.12) при ROOT=C:\Win, HOME_DIR=D:\u
        let cases = [
            (r"%ROOT%\system32", r"C:\Win\system32"),
            (r"%root%\x", r"C:\Win\x"),
            (r"%NOPE%\x", r"%NOPE%\x"),
            ("100%%", "100%"),
            ("a%b", "a%b"),
            (r"$HOME_DIR\bin", r"D:\u\bin"),
            (r"${ROOT}\a", r"C:\Win\a"),
            (r"${NOPE}\a", r"${NOPE}\a"),
            ("${ROOT", "${ROOT"),
            ("$$x", "$x"),
            ("$ x", "$ x"),
            ("$NOPE-1", "$NOPE-1"),
            (r"'%ROOT%'\%ROOT%", r"'%ROOT%'\C:\Win"),
            (r"O'Brien\%ROOT%", r"O'Brien\%ROOT%"),
            ("%ROOT%%ROOT%", r"C:\WinC:\Win"),
            ("plain", "plain"),
        ];
        for (src, want) in cases {
            assert_eq!(expandvars(src, env), want, "{src}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn registry_path_reads_system_path() {
        // только чтение: у Windows в Path машины всегда есть папка system32
        let dirs = registry_path();
        assert!(
            dirs.iter()
                .any(|d| d.to_string_lossy().to_lowercase().ends_with("system32")),
            "{dirs:?}"
        );
    }
}
