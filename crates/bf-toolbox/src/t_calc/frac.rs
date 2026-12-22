//! `legion_calc.py`: первый путь калькулятора — разбор простого выражения в точных дробях, в том числе словами
//! («847 умножить на 39»).

use std::sync::LazyLock;

use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Signed, ToPrimitive, Zero};
use regex::Regex;

use super::dec::digits;
use crate::t_text::uni;

const MAX_LEN: usize = 240;
const MAX_DIGITS: usize = 40;
const MAX_POWER: i64 = 64;
const MAX_RESULT_DIGITS: i64 = 200;
/// Больше вложенных скобок не выдерживает стек Python.
const MAX_NEST: usize = 197;

/// Несократимая дробь с положительным знаменателем.
#[derive(Clone)]
pub struct Frac {
    n: BigInt,
    d: BigInt,
}

pub enum Bad {
    /// `CalcError`: не наш случай, выражение разберёт основной калькулятор.
    Skip,
    Deep,
}

impl Frac {
    fn new(n: BigInt, d: BigInt) -> Frac {
        let g = n.gcd(&d) * if d.is_negative() { -1 } else { 1 };
        Frac { n: n / &g, d: d / g }
    }
    fn guard(self) -> Result<Frac, Bad> {
        let long = |n: &BigInt| digits(n.magnitude()) > MAX_RESULT_DIGITS;
        if long(&self.n) || long(&self.d) {
            return Err(Bad::Skip);
        }
        Ok(self)
    }

    /// Целое, конечная десятичная дробь или a/b.
    pub fn show(&self) -> String {
        let (mut rest, mut places) = (self.d.clone(), [0u32; 2]);
        for (n, p) in places.iter_mut().zip([2u32, 5]) {
            while (&rest % p).is_zero() {
                rest /= p;
                *n += 1;
            }
        }
        if !rest.is_one() {
            return format!("{}/{}", self.n, self.d);
        }
        let places = places[0].max(places[1]) as usize;
        let scaled = self.n.abs() * BigInt::from(10).pow(places as u32) / &self.d;
        let text = format!("{scaled:0>width$}", width = places + 1);
        let (a, b) = text.split_at(text.len() - places);
        let dot = if places > 0 { "." } else { "" };
        format!("{}{a}{dot}{b}", if self.n.is_negative() { "-" } else { "" })
    }
}

fn normalize(text: &str) -> String {
    static RULES: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        [
            (r"умножить\s+на|умноженное\s+на|помножить\s+на|times|multiplied\s+by", " * "),
            (r"разделить\s+на|делённое\s+на|деленное\s+на|поділити\s+на|divided\s+by", " / "),
            (r"плюс|plus|додати", " + "),
            (r"минус|minus|мінус", " - "),
            (r"[×·]", "*"),
            (r"÷", "/"),
            (r"[−–]", "-"),
            (r"\^", "**"),
        ]
        .map(|(re, with)| (Regex::new(re).expect("шаблон"), with))
        .into()
    });
    // между цифрами: «847 x 39», десятичная запятая, «10 : 4»
    static BETWEEN: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        [(r"([0-9])\s*[xх]\s*([0-9])", "$1*$2"), (r"([0-9]),([0-9])", "$1.$2"), (r"([0-9])\s*:\s*([0-9])", "$1/$2")]
            .map(|(re, with)| (Regex::new(re).expect("шаблон"), with))
            .into()
    });
    let mut s = uni::ascii_digits(&uni::split(text).collect::<Vec<_>>().join(" ").to_lowercase());
    for (re, with) in RULES.iter() {
        s = re.replace_all(&s, *with).into_owned();
    }
    for (re, with) in BETWEEN.iter() {
        // совпадения делят между собой цифру («1 x 2 x 3»), поэтому замена идёт дважды
        for _ in 0..2 {
            s = re.replace_all(&s, *with).into_owned();
        }
    }
    s
}

enum Tok {
    Num(Frac),
    Op(char),
    Pow,
}

fn tokens(s: &str) -> Result<Vec<Tok>, Bad> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:([0-9]+)(?:\.([0-9]+))?|\.([0-9]+))").expect("шаблон"));
    let (mut out, mut rest) = (vec![], s);
    while let Some(c) = rest.chars().next() {
        let mut len = c.len_utf8();
        if let Some(m) = NUMBER.captures(rest) {
            let part = |i: usize| m.get(i).map_or("", |g| g.as_str());
            let (int, frac) = (part(1), if m.get(3).is_some() { part(3) } else { part(2) });
            if int.len() + frac.len() > MAX_DIGITS {
                return Err(Bad::Skip);
            }
            let n = format!("{int}{frac}").parse().map_err(|_| Bad::Skip)?;
            out.push(Tok::Num(Frac::new(n, BigInt::from(10).pow(frac.len() as u32))));
            len = m[0].len();
        } else if rest.starts_with("**") {
            out.push(Tok::Pow);
            len = 2;
        } else if "+-*/%()".contains(c) {
            out.push(Tok::Op(c));
        } else if !uni::is_space(c) {
            return Err(Bad::Skip);
        }
        rest = &rest[len..];
    }
    Ok(out)
}

struct Parser {
    t: Vec<Tok>,
    i: usize,
    nest: usize,
}

impl Parser {
    /// Следующий знак, если он среди `ops`.
    fn op(&mut self, ops: &str) -> Option<char> {
        match self.t.get(self.i) {
            Some(Tok::Op(c)) if ops.contains(*c) => {
                self.i += 1;
                Some(*c)
            }
            _ => None,
        }
    }
    fn expr(&mut self) -> Result<Frac, Bad> {
        let mut v = self.term()?;
        while let Some(op) = self.op("+-") {
            let r = self.term()?;
            let right = &r.n * &v.d;
            let n = &v.n * &r.d + if op == '+' { right } else { -right };
            v = Frac::new(n, v.d * r.d).guard()?;
        }
        Ok(v)
    }
    fn term(&mut self) -> Result<Frac, Bad> {
        let mut v = self.unary()?;
        while let Some(op) = self.op("*/%") {
            let r = self.unary()?;
            v = match op {
                '*' => Frac::new(v.n * r.n, v.d * r.d),
                _ if r.n.is_zero() => return Err(Bad::Skip),
                '/' => Frac::new(v.n * r.d, v.d * r.n),
                _ if v.d.is_one() && r.d.is_one() => Frac::new(v.n.mod_floor(&r.n), BigInt::one()),
                _ => return Err(Bad::Skip),
            }
            .guard()?;
        }
        Ok(v)
    }
    fn unary(&mut self) -> Result<Frac, Bad> {
        match self.op("+-") {
            Some('-') => self.unary().map(|v| Frac { n: -v.n, d: v.d }),
            Some(_) => self.unary(),
            None => self.power(),
        }
    }
    fn power(&mut self) -> Result<Frac, Bad> {
        let base = self.atom()?;
        if !matches!(self.t.get(self.i), Some(Tok::Pow)) {
            return Ok(base);
        }
        self.i += 1;
        let exp = self.unary()?;
        let e = exp.n.to_i64().filter(|e| exp.d.is_one() && e.abs() <= MAX_POWER).ok_or(Bad::Skip)?;
        if base.n.is_zero() && e < 0 {
            return Err(Bad::Skip);
        }
        let (n, d) = (base.n.pow(e.unsigned_abs() as u32), base.d.pow(e.unsigned_abs() as u32));
        if e < 0 { Frac::new(d, n) } else { Frac::new(n, d) }.guard()
    }
    fn atom(&mut self) -> Result<Frac, Bad> {
        if self.op("(").is_some() {
            self.nest += 1;
            if self.nest > MAX_NEST {
                return Err(Bad::Deep);
            }
            let v = self.expr()?;
            self.nest -= 1;
            return self.op(")").map(|_| v).ok_or(Bad::Skip);
        }
        let Some(Tok::Num(v)) = self.t.get(self.i) else { return Err(Bad::Skip) };
        self.i += 1;
        Ok(v.clone())
    }
}

/// Точное значение арифметического выражения.
pub fn evaluate(text: &str) -> Result<Frac, Bad> {
    if text.chars().count() > MAX_LEN {
        return Err(Bad::Skip);
    }
    let t = tokens(&normalize(text))?;
    if !t.iter().any(|t| matches!(t, Tok::Pow | Tok::Op('+' | '-' | '*' | '/' | '%'))) {
        return Err(Bad::Skip);
    }
    let mut p = Parser { t, i: 0, nest: 0 };
    let v = p.expr()?;
    if p.i < p.t.len() {
        return Err(Bad::Skip);
    }
    Ok(v)
}
