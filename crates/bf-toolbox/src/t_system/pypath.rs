//! Пути и маски по правилам Python: `str(Path(…))`, `suffix`, `expanduser` (pathlib 3.12) и `fnmatch.fnmatch`.

/// Разобранный путь (`PurePath._parse_path`): диск, корень и части без пустых и «.».
#[derive(Debug, PartialEq)]
pub struct PyPath {
    drive: String,
    root: String,
    tail: Vec<String>,
}

const SEP: char = if cfg!(windows) { '\\' } else { '/' };

/// `ntpath.splitroot` для пути, в котором «/» уже заменены на «\».
fn split_windows(p: &str) -> (&str, &str, &str) {
    if let Some(rest) = p.strip_prefix('\\') {
        if !rest.starts_with('\\') {
            return ("", &p[..1], rest);
        }
        // \\сервер\ресурс, \\?\UNC\сервер\ресурс, \\?\устройство
        let start = if p.get(..8).is_some_and(|h| h.eq_ignore_ascii_case(r"\\?\UNC\")) { 8 } else { 2 };
        let next = |from: usize| p[from..].find('\\').map(|i| i + from);
        return match next(start).and_then(|i| next(i + 1)) {
            Some(i) => (&p[..i], &p[i..i + 1], &p[i + 1..]),
            None => (p, "", ""),
        };
    }
    let mut chars = p.char_indices();
    if let (Some(_), Some((1, ':'))) = (chars.next(), chars.next()) {
        return match p[2..].strip_prefix('\\') {
            Some(rest) => (&p[..2], &p[2..3], rest),
            None => (&p[..2], "", &p[2..]),
        };
    }
    ("", "", p)
}

impl PyPath {
    pub fn parse(path: &str) -> Self {
        let path = if cfg!(windows) { path.replace('/', "\\") } else { path.to_string() };
        let (drive, mut root, rel) = if cfg!(windows) {
            split_windows(&path)
        } else {
            let slashes = path.len() - path.trim_start_matches('/').len();
            let keep = if slashes == 2 { 2 } else { slashes.min(1) };
            ("", &path[..keep], &path[slashes..])
        };
        if root.is_empty() && drive.starts_with('\\') && !drive.ends_with('\\') {
            let parts: Vec<&str> = drive.split('\\').collect();
            if (parts.len() == 4 && !matches!(parts[2], "?" | "." | "?." | "")) || parts.len() == 6 {
                root = "\\";
            }
        }
        let tail = rel.split(SEP).filter(|x| !x.is_empty() && *x != ".").map(String::from).collect();
        PyPath { drive: drive.into(), root: root.into(), tail }
    }

    /// `path.suffix`: расширение последней части с точкой или пустая строка.
    pub fn suffix(&self) -> &str {
        let name = self.tail.last().map_or("", String::as_str);
        match name.rfind('.') {
            Some(i) if i > 0 && i < name.len() - 1 => &name[i..],
            _ => "",
        }
    }

    /// `path.expanduser()`: `~` и `~имя` в начале относительного пути.
    pub fn expanduser(self, env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let user = match self.tail.first().and_then(|t| t.strip_prefix('~')) {
            Some(user) if self.drive.is_empty() && self.root.is_empty() => user.to_string(),
            _ => return Ok(self),
        };
        let fail = || "Не удалось определить домашнюю папку".to_string();
        let mut home = if cfg!(windows) {
            env("USERPROFILE").or_else(|| Some(env("HOMEDRIVE").unwrap_or_default() + &env("HOMEPATH")?))
        } else {
            env("HOME").filter(|_| user.is_empty())
        }
        .map(|h| PyPath::parse(&h))
        .ok_or_else(fail)?;
        let me = env("USERNAME");
        if !user.is_empty() && me.as_deref() != Some(&user) {
            // папка другого пользователя угадывается, только если своя названа по имени пользователя
            if me.is_none() || me.as_ref() != home.tail.last() {
                return Err(fail());
            }
            home.tail.pop();
            home.tail.push(user);
        }
        home.tail.extend(self.tail.into_iter().skip(1));
        Ok(home)
    }
}

impl std::fmt::Display for PyPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tail = self.tail.join(&SEP.to_string());
        if self.drive.is_empty() && self.root.is_empty() {
            if tail.is_empty() {
                return f.write_str(".");
            }
            if cfg!(windows) && !split_windows(&self.tail[0]).0.is_empty() {
                return write!(f, ".{SEP}{tail}");
            }
        }
        write!(f, "{}{}{tail}", self.drive, self.root)
    }
}

enum Item {
    Any,
    One,
    Char(char),
    /// Отрицание, отдельные знаки, диапазоны.
    Set(bool, Vec<char>, Vec<(char, char)>),
}

/// `[…]` без скобок и знака «!» → отдельные знаки и диапазоны (`fnmatch.translate`).
fn set(neg: bool, body: &[char]) -> Item {
    let mut chunks: Vec<Vec<char>> = vec![];
    if body.contains(&'-') {
        let (mut i, mut k) = (0, 1);
        while let Some(d) = (k..body.len()).find(|&x| body[x] == '-') {
            chunks.push(body[i..d].to_vec());
            i = d + 1;
            k = d + 3;
        }
        if i < body.len() {
            chunks.push(body[i..].to_vec());
        } else if let Some(last) = chunks.last_mut() {
            last.push('-');
        }
        for k in (1..chunks.len()).rev() {
            if chunks[k - 1].last() > chunks[k].first() {
                let next = chunks.remove(k);
                chunks[k - 1].pop();
                chunks[k - 1].extend(&next[1..]);
            }
        }
    } else {
        chunks.push(body.to_vec());
    }
    let ranges = chunks.windows(2).filter_map(|w| Some((*w[0].last()?, *w[1].first()?))).collect();
    Item::Set(neg, chunks.concat(), ranges)
}

/// `fnmatch.fnmatch(name, mask)`: в Windows без учёта регистра.
pub fn fnmatch(name: &str, mask: &str) -> bool {
    let norm = |s: &str| -> Vec<char> {
        if cfg!(windows) {
            s.replace('/', "\\").chars().flat_map(char::to_lowercase).collect()
        } else {
            s.chars().collect()
        }
    };
    let (name, pat) = (norm(name), norm(mask));
    let mut items = vec![];
    let mut i = 0;
    while i < pat.len() {
        let c = pat[i];
        i += 1;
        items.push(match c {
            '*' => Item::Any,
            '?' => Item::One,
            '[' => {
                let neg = pat.get(i) == Some(&'!');
                let from = i + usize::from(neg);
                // «]» сразу после скобки — обычный знак набора
                match (from + 1..pat.len()).find(|&j| pat[j] == ']') {
                    Some(end) => {
                        i = end + 1;
                        set(neg, &pat[from..end])
                    }
                    None => Item::Char('['),
                }
            }
            c => Item::Char(c),
        });
    }
    // возврат только к последней «*»: время не больше длина имени × длина маски
    let (mut n, mut p, mut star) = (0, 0, None);
    while n < name.len() {
        let c = name[n];
        let hit = match items.get(p) {
            Some(Item::Any) => {
                star = Some((p, n));
                p += 1;
                continue;
            }
            Some(Item::One) => true,
            Some(Item::Char(x)) => *x == c,
            Some(Item::Set(neg, chars, ranges)) => {
                (chars.contains(&c) || ranges.iter().any(|&(a, b)| (a..=b).contains(&c))) != *neg
            }
            None => false,
        };
        if hit {
            n += 1;
            p += 1;
        } else if let Some((sp, sn)) = star {
            star = Some((sp, sn + 1));
            n = sn + 1;
            p = sp + 1;
        } else {
            return false;
        }
    }
    items[p..].iter().all(|x| matches!(x, Item::Any))
}
