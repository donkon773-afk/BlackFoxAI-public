//! Точная арифметика Легиона (legion_calc.py): калькулятор в дробях без eval, проверка числового ответа,
//! неверные равенства в тексте модели и подстановка меток ⟦calc: …⟧. Ничего не исполняет.

use std::cmp::Ordering;
use std::sync::OnceLock;

use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Signed, ToPrimitive, Zero};
use regex::Regex;
use serde_json::{json, Value};

const MAX_LEN: usize = 240;
const MAX_DIGITS: usize = 40;
const MAX_POWER: i64 = 64;
const MAX_RESULT_DIGITS: usize = 200;
const MAX_CLAIM_LHS: usize = 160;
const MAX_EQUALS: usize = 200;

pub const CALC_RULE: &str = "Для любого точного вычисления не считай в уме: напиши ⟦calc: выражение⟧ (например ⟦calc: 847*39+128⟧), хаб сам подставит точное значение.";

/// Рациональное число (`fractions.Fraction`): знаменатель положителен, дробь несократима.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frac {
    pub n: BigInt,
    pub d: BigInt,
}

impl Frac {
    pub fn new(n: BigInt, d: BigInt) -> Frac {
        let (mut n, mut d) = (n, d);
        if d.is_negative() {
            n = -n;
            d = -d;
        }
        let g = n.gcd(&d);
        if !g.is_zero() && !g.is_one() {
            n /= &g;
            d /= &g;
        }
        Frac { n, d }
    }
    pub fn int(v: i64) -> Frac {
        Frac {
            n: BigInt::from(v),
            d: BigInt::one(),
        }
    }
    /// Десятичная запись `[+-]digits[.digits]` или `.digits` (как `Fraction(str)` для этих форм).
    pub fn parse(s: &str) -> Option<Frac> {
        let s = s.trim();
        let (neg, body) = match s.as_bytes().first() {
            Some(b'-') => (true, &s[1..]),
            Some(b'+') => (false, &s[1..]),
            _ => (false, s),
        };
        let (ip, fp) = body.split_once('.').unwrap_or((body, ""));
        if (ip.is_empty() && fp.is_empty())
            || !ip.bytes().all(|b| b.is_ascii_digit())
            || !fp.bytes().all(|b| b.is_ascii_digit())
            || (body.contains('.') && fp.is_empty() && ip.is_empty())
        {
            return None;
        }
        let digits = format!("{ip}{fp}");
        let n: BigInt = if digits.is_empty() {
            BigInt::zero()
        } else {
            digits.parse().ok()?
        };
        let d = BigInt::from(10u32).pow(fp.len() as u32);
        Some(Frac::new(if neg { -n } else { n }, d))
    }
    pub fn is_zero(&self) -> bool {
        self.n.is_zero()
    }
    fn add(&self, o: &Frac) -> Frac {
        Frac::new(&self.n * &o.d + &o.n * &self.d, &self.d * &o.d)
    }
    fn sub(&self, o: &Frac) -> Frac {
        Frac::new(&self.n * &o.d - &o.n * &self.d, &self.d * &o.d)
    }
    fn mul(&self, o: &Frac) -> Frac {
        Frac::new(&self.n * &o.n, &self.d * &o.d)
    }
    fn div(&self, o: &Frac) -> Frac {
        Frac::new(&self.n * &o.d, &self.d * &o.n)
    }
    fn neg(&self) -> Frac {
        Frac {
            n: -&self.n,
            d: self.d.clone(),
        }
    }
    fn powi(&self, e: i64) -> Frac {
        let k = e.unsigned_abs() as u32;
        let (n, d) = (self.n.pow(k), self.d.pow(k));
        if e < 0 {
            Frac::new(d, n)
        } else {
            Frac::new(n, d)
        }
    }
    fn is_int(&self) -> bool {
        self.d.is_one()
    }
}

impl PartialOrd for Frac {
    fn partial_cmp(&self, o: &Frac) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Frac {
    fn cmp(&self, o: &Frac) -> Ordering {
        (&self.n * &o.d).cmp(&(&o.n * &self.d))
    }
}

#[derive(Debug)]
pub struct CalcError(pub String);

fn ce(m: &str) -> CalcError {
    CalcError(m.into())
}

fn rx(p: &str) -> Regex {
    Regex::new(p).expect("legion_calc regex")
}

fn words() -> &'static Vec<(Regex, &'static str)> {
    static W: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    W.get_or_init(|| {
        vec![
            (
                rx(r"умножить\s+на|умноженное\s+на|помножить\s+на|times|multiplied\s+by"),
                "*",
            ),
            (
                rx(r"разделить\s+на|делённое\s+на|деленное\s+на|поділити\s+на|divided\s+by"),
                "/",
            ),
            (rx(r"плюс|plus|додати"), "+"),
            (rx(r"минус|minus|мінус"), "-"),
        ]
    })
}

/// Замена между двумя цифрами (`(?<=\d)…(?=\d)`): повторяется, пока есть совпадения (совпадения не перекрываются).
fn between_digits(s: &str, re: &Regex, with: &str) -> String {
    let mut cur = s.to_string();
    loop {
        let next = re
            .replace_all(&cur, format!("${{1}}{with}${{2}}").as_str())
            .into_owned();
        if next == cur {
            return cur;
        }
        cur = next;
    }
}

fn normalize(text: &str) -> String {
    let mut s = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    for (re, op) in words() {
        s = re.replace_all(&s, format!(" {op} ").as_str()).into_owned();
    }
    s = s
        .replace(['×', '·'], "*")
        .replace('÷', "/")
        .replace(['−', '–'], "-")
        .replace('^', "**");
    static R: OnceLock<[Regex; 3]> = OnceLock::new();
    let r = R.get_or_init(|| {
        [
            rx(r"(\d)\s*[xх]\s*(\d)"),
            rx(r"(\d),(\d)"),
            rx(r"(\d)\s*:\s*(\d)"),
        ]
    });
    s = between_digits(&s, &r[0], "*");
    s = between_digits(&s, &r[1], ".");
    s = between_digits(&s, &r[2], "/");
    s.trim().to_string()
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(Frac),
    Op(&'static str),
}

fn tokens(s: &str) -> Result<Vec<Tok>, CalcError> {
    let c: Vec<char> = s.chars().collect();
    let (mut out, mut i) = (vec![], 0);
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch.is_ascii_digit() || ch == '.' {
            // \d+(?:\.\d+)?|\.\d+
            let mut j = i;
            while j < c.len() && c[j].is_ascii_digit() {
                j += 1;
            }
            if j > i {
                if j + 1 < c.len() && c[j] == '.' && c[j + 1].is_ascii_digit() {
                    j += 1;
                    while j < c.len() && c[j].is_ascii_digit() {
                        j += 1;
                    }
                }
            } else {
                // точка: нужна хотя бы одна цифра после неё
                j = i + 1;
                while j < c.len() && c[j].is_ascii_digit() {
                    j += 1;
                }
                if j == i + 1 {
                    return Err(ce("число"));
                }
            }
            let m: String = c[i..j].iter().collect();
            if m.replace('.', "").len() > MAX_DIGITS {
                return Err(ce("слишком длинное число"));
            }
            out.push(Tok::Num(Frac::parse(&m).ok_or_else(|| ce("число"))?));
            i = j;
        } else if ch == '*' && c.get(i + 1) == Some(&'*') {
            out.push(Tok::Op("**"));
            i += 2;
        } else if let Some(op) = ["+", "-", "*", "/", "%", "(", ")"]
            .into_iter()
            .find(|o| o.starts_with(ch))
        {
            out.push(Tok::Op(op));
            i += 1;
        } else if ch.is_numeric() {
            // цифры других письменностей: `\d` в Python, но не в этом разборщике
            return Err(ce("число"));
        } else {
            return Err(CalcError(format!("недопустимый символ: {ch}")));
        }
    }
    Ok(out)
}

struct Parser {
    t: Vec<Tok>,
    i: usize,
}

fn guard(v: &Frac) -> Result<(), CalcError> {
    if v.n.abs().to_string().len() > MAX_RESULT_DIGITS || v.d.to_string().len() > MAX_RESULT_DIGITS
    {
        return Err(ce("слишком большое число"));
    }
    Ok(())
}

impl Parser {
    fn peek_op(&self) -> Option<&'static str> {
        match self.t.get(self.i) {
            Some(Tok::Op(o)) => Some(o),
            _ => None,
        }
    }
    fn expr(&mut self) -> Result<Frac, CalcError> {
        let mut v = self.term()?;
        while let Some(op @ ("+" | "-")) = self.peek_op() {
            self.i += 1;
            let r = self.term()?;
            v = if op == "+" { v.add(&r) } else { v.sub(&r) };
            guard(&v)?;
        }
        Ok(v)
    }
    fn term(&mut self) -> Result<Frac, CalcError> {
        let mut v = self.unary()?;
        while let Some(op @ ("*" | "/" | "%")) = self.peek_op() {
            self.i += 1;
            let r = self.unary()?;
            if op == "*" {
                v = v.mul(&r);
            } else if r.is_zero() {
                return Err(ce("деление на ноль"));
            } else if op == "/" {
                v = v.div(&r);
            } else {
                if !v.is_int() || !r.is_int() {
                    return Err(ce("остаток только для целых"));
                }
                v = Frac::new(v.n.mod_floor(&r.n), BigInt::one());
            }
            guard(&v)?;
        }
        Ok(v)
    }
    fn unary(&mut self) -> Result<Frac, CalcError> {
        match self.peek_op() {
            Some("-") => {
                self.i += 1;
                Ok(self.unary()?.neg())
            }
            Some("+") => {
                self.i += 1;
                self.unary()
            }
            _ => self.power(),
        }
    }
    fn power(&mut self) -> Result<Frac, CalcError> {
        let mut base = self.atom()?;
        if self.peek_op() == Some("**") {
            self.i += 1;
            let exp = self.unary()?;
            let e = exp
                .n
                .to_i64()
                .filter(|e| exp.is_int() && e.abs() <= MAX_POWER);
            let Some(e) = e else {
                return Err(CalcError(format!(
                    "степень должна быть целой и не больше {MAX_POWER}"
                )));
            };
            if base.is_zero() && e < 0 {
                return Err(ce("деление на ноль"));
            }
            base = base.powi(e);
            guard(&base)?;
        }
        Ok(base)
    }
    fn atom(&mut self) -> Result<Frac, CalcError> {
        match self.t.get(self.i).cloned() {
            Some(Tok::Op("(")) => {
                self.i += 1;
                let v = self.expr()?;
                if self.peek_op() != Some(")") {
                    return Err(ce("нет закрывающей скобки"));
                }
                self.i += 1;
                Ok(v)
            }
            Some(Tok::Num(f)) => {
                self.i += 1;
                Ok(f)
            }
            _ => Err(ce("ожидалось число")),
        }
    }
}

/// Точное значение арифметического выражения.
pub fn evaluate(text: &str) -> Result<Frac, CalcError> {
    if text.trim().is_empty() || text.chars().count() > MAX_LEN {
        return Err(ce("пустое или слишком длинное выражение"));
    }
    let toks = tokens(&normalize(text))?;
    if !toks
        .iter()
        .any(|t| matches!(t, Tok::Op("+" | "-" | "*" | "/" | "%" | "**")))
    {
        return Err(ce("нет действия"));
    }
    let mut p = Parser { t: toks, i: 0 };
    let v = p.expr()?;
    if p.i < p.t.len() {
        return Err(ce("лишние символы"));
    }
    Ok(v)
}

/// Дробь в виде ответа: целое, конечная десятичная дробь или a/b.
pub fn show(v: &Frac) -> String {
    if v.d.is_one() {
        return v.n.to_string();
    }
    let (mut d, mut n2, mut n5) = (v.d.clone(), 0u32, 0u32);
    let two = BigInt::from(2);
    let five = BigInt::from(5);
    while (&d % &two).is_zero() {
        d /= &two;
        n2 += 1;
    }
    while (&d % &five).is_zero() {
        d /= &five;
        n5 += 1;
    }
    if d.is_one() {
        let places = n2.max(n5) as usize;
        let scaled = v.n.abs() * BigInt::from(10).pow(places as u32) / &v.d;
        let mut text = scaled.to_string();
        while text.len() < places + 1 {
            text.insert(0, '0');
        }
        let (a, b) = text.split_at(text.len() - places);
        let s = format!("{a}.{b}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        return format!("{}{s}", if v.n.is_negative() { "-" } else { "" });
    }
    format!("{}/{}", v.n, v.d)
}

fn lead() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"(?i)^(?:what is|what's|calculate|compute|evaluate|сколько(?: будет)?|чему равно|вычисли|посчитай|скільки буде)\s*[:=]?\s*"))
}

fn tail() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"\s*=?\s*\??\s*$"))
}

/// Значение, если весь запрос — одно арифметическое выражение.
pub fn task_value(task: &str, strip_format: Option<&Regex>) -> Option<Frac> {
    if task.chars().count() > MAX_LEN + 60 {
        return None;
    }
    let mut clean = task.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(f) = strip_format {
        clean = f.replace_all(&clean, "").trim().to_string();
    }
    let c = lead().replace(&clean, "").into_owned();
    let c = tail().replace(&c, "").into_owned();
    let c = c.trim_end_matches([' ', '.', '!', '?']);
    evaluate(c).ok()
}

fn is_sep(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{202f}')
}

fn d(c: Option<&char>) -> bool {
    c.is_some_and(|c| c.is_ascii_digit())
}

fn run(c: &[char], i: usize, max: usize) -> usize {
    let mut j = i;
    while j < c.len() && j - i < max && c[j].is_ascii_digit() {
        j += 1;
    }
    j - i
}

/// `_ANSWER_NUM` в позиции i: конец совпадения.
fn answer_num_at(c: &[char], i: usize) -> Option<usize> {
    let mut p = i;
    if matches!(c.get(p), Some('+' | '-' | '−')) {
        p += 1;
    }
    let mut end = None;
    // \d{1,3}(?:[sep]\d{3}){1,12}(?!\d)
    let lead_max = run(c, p, 3);
    'outer: for lead in (1..=lead_max).rev() {
        let mut ends = vec![];
        let mut q = p + lead;
        while ends.len() < 12 && c.get(q).is_some_and(|&x| is_sep(x)) && run(c, q + 1, 3) == 3 {
            q += 4;
            ends.push(q);
        }
        for &e in ends.iter().rev() {
            if !d(c.get(e)) {
                end = Some(e);
                break 'outer;
            }
        }
    }
    if end.is_none() {
        let n = run(c, p, 40);
        if n == 0 {
            return None;
        }
        end = Some(p + n);
    }
    let mut e = end?;
    if matches!(c.get(e), Some('.' | ',')) {
        let n = run(c, e + 1, 40);
        if n > 0 {
            e += 1 + n;
        }
    }
    Some(e)
}

fn answer_nums(text: &str) -> Vec<String> {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (vec![], 0);
    while i < c.len() {
        match answer_num_at(&c, i) {
            Some(e) if e > i => {
                out.push(c[i..e].iter().collect());
                i = e;
            }
            _ => i += 1,
        }
    }
    out
}

fn frac_of_answer(raw: &str) -> Option<Frac> {
    let raw: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && !is_sep(*c))
        .collect::<String>()
        .replace('−', "-")
        .replace(',', ".");
    if raw.matches('.').count() > 1 {
        return None;
    }
    Frac::parse(&raw)
}

/// Число из короткого ответа модели.
pub fn answer_value(answer: &str) -> Option<Frac> {
    if answer.chars().count() > 400 {
        return None;
    }
    let text: String = answer
        .chars()
        .map(|c| {
            if matches!(c, '*' | '_' | '`' | '$' | '\\') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let found: Vec<Frac> = answer_nums(&text)
        .iter()
        .filter_map(|r| frac_of_answer(r))
        .collect();
    if found.is_empty() {
        return None;
    }
    if let Some((_, after)) = text.rsplit_once('=') {
        if let Some(first) = answer_nums(after).into_iter().next() {
            let raw: String = first
                .chars()
                .filter(|c| !c.is_whitespace() && !is_sep(*c))
                .collect::<String>()
                .replace('−', "-")
                .replace(',', ".");
            return Frac::parse(&raw);
        }
    }
    if found.iter().all(|f| *f == found[0]) {
        Some(found[0].clone())
    } else {
        None
    }
}

/// Сверка ответа на чисто арифметический запрос. None — запрос не арифметический.
pub fn check_answer(task: &str, answer: &str, strip_format: Option<&Regex>) -> Option<Value> {
    let expected = task_value(task, strip_format)?;
    let mut r = json!({"method": "arithmetic", "value": show(&expected), "model_answer": answer});
    match answer_value(answer) {
        None => {
            r["status"] = json!("mismatch");
            r["reason"] = json!("answer_not_numeric");
        }
        Some(got) => {
            r["status"] = json!(if got == expected {
                "verified"
            } else {
                "mismatch"
            })
        }
    }
    Some(r)
}

fn rounded(value: &Frac, rhs: &str, said: &Frac) -> bool {
    if value.is_int() {
        return false;
    }
    let Some(pos) = rhs.find(['.', ',']) else {
        return false;
    };
    let places = rhs[pos + 1..].split(['.', ',']).next().unwrap_or("").len() as u32;
    let half = Frac::new(
        BigInt::one(),
        BigInt::from(2) * BigInt::from(10).pow(places),
    );
    let diff = value.sub(said);
    let diff = if diff.n.is_negative() {
        diff.neg()
    } else {
        diff
    };
    diff <= half
}

const LHS_CHARS: &str = "0123456789 \t.,+-−*×·xх/÷:^() ";

/// `_RHS` сразу после «=»: число справа.
fn rhs_at(c: &[char], i: usize) -> Option<String> {
    let mut p = i;
    let mut sp = 0;
    while sp < 3 && matches!(c.get(p), Some(' ' | '\t')) {
        p += 1;
        sp += 1;
    }
    let start = p;
    if matches!(c.get(p), Some('+' | '-' | '−')) {
        p += 1;
    }
    let n = run(c, p, 40);
    if n == 0 {
        return None;
    }
    p += n;
    if matches!(c.get(p), Some('.' | ',')) {
        let k = run(c, p + 1, 40);
        if k > 0 {
            p += 1 + k;
        }
    }
    if d(c.get(p)) || (matches!(c.get(p), Some('.' | ',')) && d(c.get(p + 1))) {
        return None;
    }
    Some(c[start..p].iter().collect())
}

/// Неверные равенства «выражение = число» в тексте модели: (слева, сказано, верно).
pub fn wrong_claims(text: &str, limit: usize) -> Vec<(String, String, String)> {
    let c: Vec<char> = text.chars().take(20000).collect();
    let mut bad = vec![];
    let mut eq: isize = -1;
    for _ in 0..MAX_EQUALS {
        let from = (eq + 1) as usize;
        let Some(off) = c[from.min(c.len())..].iter().position(|&x| x == '=') else {
            break;
        };
        let e = from + off;
        eq = e as isize;
        if c.get(e + 1) == Some(&'=') || (e > 0 && "=<>!".contains(c[e - 1])) {
            continue;
        }
        let Some(rhs) = rhs_at(&c, e + 1) else {
            continue;
        };
        let mut start = e;
        while start > 0 && e - start < MAX_CLAIM_LHS && LHS_CHARS.contains(c[start - 1]) {
            start -= 1;
        }
        let mut lhs: String = c[start..e]
            .iter()
            .collect::<String>()
            .trim_matches([' ', '\t', '\u{a0}', ',', '.', ':'])
            .to_string();
        let mut value = None;
        for _ in 0..8 {
            if lhs.is_empty() || !lhs.chars().any(|ch| "+-−*×·xх/÷:^".contains(ch)) {
                break;
            }
            match evaluate(&lhs) {
                Ok(v) => {
                    value = Some(v);
                    break;
                }
                Err(_) => {
                    // \S*\s*
                    let cut = lhs
                        .char_indices()
                        .find(|(_, ch)| ch.is_whitespace())
                        .map(|(k, _)| k)
                        .unwrap_or(lhs.len());
                    let rest = lhs[cut..].trim_start_matches(char::is_whitespace);
                    let consumed = lhs.len() - rest.len();
                    lhs = if consumed > 0 {
                        rest.to_string()
                    } else {
                        String::new()
                    };
                }
            }
        }
        let Some(value) = value else {
            continue;
        };
        let Some(said) = Frac::parse(&rhs.replace('−', "-").replace(',', ".")) else {
            continue;
        };
        if value == said || rounded(&value, &rhs, &said) {
            continue;
        }
        bad.push((lhs, rhs, show(&value)));
        if bad.len() >= limit {
            break;
        }
    }
    bad
}

fn calc_mark() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"⟦\s*calc\s*:\s*([^⟧\n]{1,240})⟧"))
}

/// Хвост «= число» после метки (догадка модели), если он есть.
fn mark_tail(c: &[char], i: usize) -> usize {
    let mut p = i;
    let mut k = 0;
    while k < 3 && matches!(c.get(p), Some(' ' | '\t')) {
        p += 1;
        k += 1;
    }
    if !matches!(c.get(p), Some('=' | '≈')) {
        return i;
    }
    p += 1;
    k = 0;
    while k < 3 && matches!(c.get(p), Some(' ' | '\t')) {
        p += 1;
        k += 1;
    }
    if matches!(c.get(p), Some('+' | '-' | '−')) {
        p += 1;
    }
    let n = run(c, p, 40);
    if n == 0 {
        return i;
    }
    p += n;
    if matches!(c.get(p), Some('.' | ',')) {
        let f = run(c, p + 1, 40);
        if f > 0 {
            p += 1 + f;
        }
    }
    if d(c.get(p)) {
        return i;
    }
    p
}

/// Подставить значения вместо ⟦calc: …⟧: (текст, подставлено, не удалось).
pub fn fill_marks(text: &str) -> (String, usize, usize) {
    let (mut done, mut failed) = (0, 0);
    let mut out = String::new();
    let mut pos = 0;
    while let Some(m) = calc_mark().captures_at(text, pos) {
        let whole = m.get(0).unwrap();
        out.push_str(&text[pos..whole.start()]);
        let rest: Vec<char> = text[whole.end()..].chars().collect();
        let t = mark_tail(&rest, 0);
        let tail_bytes: usize = rest[..t].iter().map(|c| c.len_utf8()).sum();
        let end = whole.end() + tail_bytes;
        match evaluate(&m[1]) {
            Ok(v) => {
                done += 1;
                out.push_str(&show(&v));
            }
            Err(_) => {
                failed += 1;
                out.push_str(&text[whole.start()..end]);
            }
        }
        pos = end;
    }
    out.push_str(&text[pos..]);
    (out, done, failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculator() {
        assert_eq!(show(&evaluate("847 × 39 + 128").unwrap()), "33161");
        assert_eq!(show(&evaluate("1/4").unwrap()), "0.25");
        assert_eq!(show(&evaluate("1/3").unwrap()), "1/3");
        assert_eq!(show(&evaluate("2 ^ 10").unwrap()), "1024");
        assert_eq!(show(&evaluate("-7 % 3").unwrap()), "2");
        assert_eq!(show(&evaluate("17 плюс 25").unwrap()), "42");
        assert_eq!(show(&evaluate("3x4x5").unwrap()), "60");
        assert!(evaluate("1/0").is_err());
        assert!(evaluate("5").is_err());
        assert_eq!(show(&answer_value("Ответ: 33 161.").unwrap()), "33161");
        assert_eq!(
            show(&answer_value("847 × 39 + 128 = 33161").unwrap()),
            "33161"
        );
        assert!(answer_value("1 and 2").is_none());
        let w = wrong_claims("Итак, 2 + 2 = 5, а 1/3 = 0,333", 8);
        assert_eq!(w, vec![("2 + 2".into(), "5".into(), "4".into())]);
        let (t, n, f) = fill_marks("Итог ⟦calc: 847*39+128⟧ = 35033 и ⟦calc: x⟧");
        assert_eq!((t.as_str(), n, f), ("Итог 33161 и ⟦calc: x⟧", 1, 1));
        assert_eq!(show(&task_value("17 + 25 = ?", None).unwrap()), "42");
    }
}
