//! Вычистка секретов из текста (sky_support.py `redact`, `hide_pem`, `REDACT_PATTERNS`) без движка регулярных
//! выражений: каждый шаблон Python разобран вручную с тем же смыслом (`\b` — граница слова Unicode, жадные
//! повторы, `(?i)` — без учёта регистра).

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `\b` перед позицией i.
fn boundary(t: &[char], i: usize) -> bool {
    let prev = i > 0 && is_word(t[i - 1]);
    let next = i < t.len() && is_word(t[i]);
    prev != next
}

fn starts_with(t: &[char], i: usize, s: &str) -> bool {
    for (j, c) in (i..).zip(s.chars()) {
        if j >= t.len() || t[j] != c {
            return false;
        }
    }
    true
}

fn starts_with_ci(t: &[char], i: usize, s: &str) -> Option<usize> {
    let mut j = i;
    for c in s.chars() {
        if j >= t.len() || !t[j].to_lowercase().eq(c.to_lowercase()) {
            return None;
        }
        j += 1;
    }
    Some(j)
}

fn run(t: &[char], i: usize, ok: impl Fn(char) -> bool) -> usize {
    let mut j = i;
    while j < t.len() && ok(t[j]) {
        j += 1;
    }
    j
}

fn alnum(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

fn tok(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Один проход шаблона: matcher(t, i) -> Some((конец совпадения, замена)).
fn pass(
    text: &str,
    n: &mut usize,
    m: impl Fn(&[char], usize) -> Option<(usize, String)>,
) -> String {
    let t: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < t.len() {
        if let Some((end, rep)) = m(&t, i) {
            if end > i {
                out.push_str(&rep);
                *n += 1;
                i = end;
                continue;
            }
        }
        out.push(t[i]);
        i += 1;
    }
    out
}

fn sk_key(t: &[char], i: usize) -> Option<(usize, String)> {
    if !boundary(t, i) || !starts_with(t, i, "sk-") {
        return None;
    }
    let end = run(t, i + 3, tok);
    (end - (i + 3) >= 16).then(|| (end, "<ключ API скрыт>".into()))
}

fn github(t: &[char], i: usize) -> Option<(usize, String)> {
    if !boundary(t, i) {
        return None;
    }
    for p in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"] {
        if starts_with(t, i, p) {
            let end = run(t, i + 4, alnum);
            if end - (i + 4) >= 20 {
                return Some((end, "<токен GitHub скрыт>".into()));
            }
        }
    }
    if starts_with(t, i, "github_pat_") {
        let end = run(t, i + 11, |c| alnum(c) || c == '_');
        if end - (i + 11) >= 20 {
            return Some((end, "<токен GitHub скрыт>".into()));
        }
    }
    None
}

fn fixed(
    t: &[char],
    i: usize,
    prefix: &str,
    n: usize,
    ok: impl Fn(char) -> bool,
    rep: &str,
) -> Option<(usize, String)> {
    if !boundary(t, i) || !starts_with(t, i, prefix) {
        return None;
    }
    let s = i + prefix.chars().count();
    if s + n > t.len() || !t[s..s + n].iter().all(|c| ok(*c)) {
        return None;
    }
    boundary(t, s + n).then(|| (s + n, rep.to_string()))
}

fn slack(t: &[char], i: usize) -> Option<(usize, String)> {
    if !boundary(t, i) || !starts_with(t, i, "xox") || i + 4 >= t.len() {
        return None;
    }
    if !"abprs".contains(t[i + 3]) || t[i + 4] != '-' {
        return None;
    }
    let end = run(t, i + 5, |c| alnum(c) || c == '-');
    (end - (i + 5) >= 10).then(|| (end, "<токен Slack скрыт>".into()))
}

fn jwt(t: &[char], i: usize) -> Option<(usize, String)> {
    if i > 0 && tok(t[i - 1]) {
        return None;
    }
    // (?=([A-Za-z0-9_\-]*?\beyJ)): кратчайший префикс из символов токена, кончающийся на eyJ с границей слова перед ним
    let mut g1 = None;
    let mut j = i;
    loop {
        if starts_with(t, j, "eyJ") && boundary(t, j) {
            g1 = Some(j + 3);
            break;
        }
        if j < t.len() && tok(t[j]) {
            j += 1;
        } else {
            break;
        }
    }
    let g1 = g1?;
    let seg = |s: usize| -> Option<usize> {
        let e = run(t, s, tok);
        (e - s >= 10).then_some(e)
    };
    let e1 = seg(g1)?;
    if t.get(e1) != Some(&'.') {
        return None;
    }
    let e2 = seg(e1 + 1)?;
    if t.get(e2) != Some(&'.') {
        return None;
    }
    let e3 = seg(e2 + 1)?;
    let keep: String = t[i..g1 - 3].iter().collect();
    Some((e3, format!("{keep}<JWT скрыт>")))
}

fn bearer(t: &[char], i: usize) -> Option<(usize, String)> {
    if !boundary(t, i) {
        return None;
    }
    let after = starts_with_ci(t, i, "bearer").or_else(|| starts_with_ci(t, i, "basic"))?;
    let ws = run(t, after, char::is_whitespace);
    if ws == after {
        return None;
    }
    let end = run(t, ws, |c| c.is_ascii_alphanumeric() || "._~+/-".contains(c));
    if end - ws < 16 {
        return None;
    }
    let end = run(t, end, |c| c == '=');
    let keep: String = t[i..ws].iter().collect();
    Some((end, format!("{keep}<скрыто>")))
}

const WORDS: [&str; 9] = [
    "password",
    "passwd",
    "pwd",
    "пароль",
    "secret",
    "секрет",
    "token",
    "токен",
    "authorization",
];

fn keyword(t: &[char], i: usize) -> Option<(usize, String)> {
    if !boundary(t, i) {
        return None;
    }
    let mut cands: Vec<usize> = vec![];
    for w in WORDS.iter().take(8) {
        if let Some(e) = starts_with_ci(t, i, w) {
            cands.push(e);
        }
    }
    // api[_-]?key — в порядке альтернатив Python стоит перед authorization
    if let Some(e) = starts_with_ci(t, i, "api") {
        let e2 = if e < t.len() && (t[e] == '_' || t[e] == '-') {
            e + 1
        } else {
            e
        };
        if let Some(e3) = starts_with_ci(t, e2, "key") {
            cands.push(e3);
        } else if e2 != e {
            if let Some(e3) = starts_with_ci(t, e, "key") {
                cands.push(e3);
            }
        }
    }
    if let Some(e) = starts_with_ci(t, i, WORDS[8]) {
        cands.push(e);
    }
    for g1 in cands {
        let mut j = g1;
        if t.get(j) == Some(&'"') {
            j += 1;
        }
        j = run(t, j, char::is_whitespace);
        if !matches!(t.get(j), Some(':') | Some('=')) {
            continue;
        }
        j = run(t, j + 1, char::is_whitespace);
        if t.get(j) == Some(&'"') {
            j += 1;
        }
        let end = run(t, j, |c| !c.is_whitespace() && !"\"',;".contains(c));
        if end - j < 4 {
            continue;
        }
        let keep: String = t[i..j].iter().collect();
        return Some((end, format!("{keep}<скрыто>")));
    }
    None
}

/// `hide_pem`: закрытые ключи PEM целиком.
fn hide_pem(text: &str, n: &mut usize) -> String {
    fn find_marker(text: &str, from: usize, kind: &str) -> Option<(usize, usize)> {
        let head = format!("-----{kind} ");
        let mut pos = from;
        while let Some(off) = text[pos..].find(&head) {
            let s = pos + off;
            let rest = &text[s + head.len()..];
            let k = rest
                .char_indices()
                .find(|(_, c)| !(c.is_ascii_uppercase() || *c == ' '))
                .map_or(rest.len(), |(i, _)| i);
            // [A-Z ]* жадно, затем «PRIVATE KEY-----»: откатываемся к последнему подходящему окончанию
            let span = &rest[..k];
            let tail = &rest[k..];
            if tail.starts_with("-----") && span.ends_with("PRIVATE KEY") {
                return Some((s, s + head.len() + k + 5));
            }
            pos = s + 1;
        }
        None
    }
    let mut out = String::new();
    let mut pos = 0;
    while let Some((b0, b1)) = find_marker(text, pos, "BEGIN") {
        let Some((_, e1)) = find_marker(text, b1, "END") else {
            break;
        };
        out.push_str(&text[pos..b0]);
        out.push_str("<закрытый ключ скрыт>");
        pos = e1;
        *n += 1;
    }
    out.push_str(&text[pos..]);
    out
}

/// `redact(text, extra)`: (очищенный текст, число замен). extra — точные значения секретов хаба.
pub fn redact(text: &str, extra: &[String]) -> (String, usize) {
    if text.is_empty() {
        return (String::new(), 0);
    }
    let mut n = 0;
    let mut text = text.to_string();
    for s in extra {
        if s.chars().count() >= 6 && text.contains(s.as_str()) {
            n += text.matches(s.as_str()).count();
            text = text.replace(s.as_str(), "<секрет кластера скрыт>");
        }
    }
    text = hide_pem(&text, &mut n);
    text = pass(&text, &mut n, sk_key);
    text = pass(&text, &mut n, github);
    text = pass(&text, &mut n, |t, i| {
        fixed(
            t,
            i,
            "AKIA",
            16,
            |c| c.is_ascii_digit() || c.is_ascii_uppercase(),
            "<ключ AWS скрыт>",
        )
    });
    text = pass(&text, &mut n, |t, i| {
        fixed(t, i, "AIza", 35, tok, "<ключ Google скрыт>")
    });
    text = pass(&text, &mut n, slack);
    text = pass(&text, &mut n, jwt);
    text = pass(&text, &mut n, bearer);
    text = pass(&text, &mut n, keyword);
    (text, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        let r = |s: &str| redact(s, &[]).0;
        assert_eq!(
            r("key sk-ant-abcdefghijklmnop123 end"),
            "key <ключ API скрыт> end"
        );
        assert_eq!(r("sk-short"), "sk-short");
        assert_eq!(r("ghp_abcdefghijklmnopqrstuvwxyz"), "<токен GitHub скрыт>");
        assert_eq!(r("AKIAIOSFODNN7EXAMPLE x"), "<ключ AWS скрыт> x");
        assert_eq!(
            r("Authorization: Bearer abcdefghijklmnopqrstuv=="),
            "Authorization: <скрыто> <скрыто>"
        );
        assert_eq!(r("password=hunter22 ok"), "password=<скрыто> ok");
        assert_eq!(r("Пароль: секретик"), "Пароль: <скрыто>");
        assert_eq!(r("api_key = \"abcd1234\""), "api_key = \"<скрыто>\"");
        assert_eq!(
            r("t=eyJhbGciOiJIUzI1.eyJzdWIiOiIxMjM0.SflKxwRJSMeKKF2QT4fw"),
            "t=<JWT скрыт>"
        );
        assert_eq!(
            r("x eyJhbGciOiJIUzI1.eyJzdWIiOiIxMjM0.SflKxwRJSMeKKF2QT4fw y"),
            "x <JWT скрыт> y"
        );
        assert_eq!(
            r("a -----BEGIN RSA PRIVATE KEY-----\nzzz\n-----END RSA PRIVATE KEY----- b"),
            "a <закрытый ключ скрыт> b"
        );
        assert_eq!(
            redact("my s3cret-value here", &["s3cret-value".into()]).0,
            "my <секрет кластера скрыт> here"
        );
    }

    #[test]
    fn same_as_python() {
        // ожидаемое — вывод sky_support.redact на тех же строках
        let cases: &[(&str, &str)] = &[
            ("token: abcdefg", "token: <скрыто>"),
            ("TOKEN=\"xyz12345\"", "TOKEN=\"<скрыто>\""),
            ("my secret=supersecret,", "my secret=<скрыто>,"),
            ("pwd=1234", "pwd=<скрыто>"),
            ("passwd = qwertyuiop", "passwd = <скрыто>"),
            ("sk-proj-aaaaaaaaaaaaaaaaaaaa", "<ключ API скрыт>"),
            ("xsk-aaaaaaaaaaaaaaaaaaaa", "xsk-aaaaaaaaaaaaaaaaaaaa"),
            ("ghs_bbbbbbbbbbbbbbbbbbbbbbbbb", "<токен GitHub скрыт>"),
            ("github_pat_cccccccccccccccccccccc", "<токен GitHub скрыт>"),
            (
                "AIzaddddddddddddddddddddddddddddddddddd",
                "<ключ Google скрыт>",
            ),
            (
                "AIzadddddddddddddddddddddddddddddddddddd",
                "AIzadddddddddddddddddddddddddddddddddddd",
            ),
            ("xoxb-1234567890ab", "<токен Slack скрыт>"),
            ("basic   QWxhZGRpbjpvcGVuIHNlc2FtZQ==", "basic   <скрыто>"),
            (
                "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----",
                "<закрытый ключ скрыт>",
            ),
            (
                "a.eyJxxxxxxxxxxxx.yyyyyyyyyyyy.zzzzzzzzzzzz",
                "a.<JWT скрыт>",
            ),
            (
                "abc-eyJxxxxxxxxxxxx.yyyyyyyyyyyy.zzzzzzzzzzzz!",
                "abc-<JWT скрыт>!",
            ),
            ("Токен: значение1", "Токен: <скрыто>"),
            ("apikey=abcd1234", "apikey=<скрыто>"),
            ("api-key: 'abcd1234'", "api-key: 'abcd1234'"),
        ];
        for (src, want) in cases {
            assert_eq!(redact(src, &[]).0, *want, "{src}");
        }
    }
}
