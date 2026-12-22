//! Точное десятичное число: то, что инструментам раздела нужно от `decimal.Decimal`.

use std::cmp::Ordering;

use num_bigint::BigInt;
use num_traits::{Signed, Zero};

/// Точность контекста Python по умолчанию (`getcontext().prec`).
pub const PREC: usize = 28;

/// Знак, цифры без ведущих нулей (у нуля — «0») и показатель степени: «0.30» и «0.3» — разная запись.
#[derive(Clone, Debug)]
pub struct Dec {
    neg: bool,
    digits: String,
    exp: i64,
}

/// `NUMBER`: необязательный знак, цифры с точкой, степень; только ASCII.
fn is_number(s: &str) -> bool {
    let b = s.as_bytes();
    let run = |mut i: usize| {
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        i
    };
    let start = usize::from(matches!(b.first(), Some(b'+' | b'-')));
    let mut i = run(start);
    let whole = i - start;
    if b.get(i) == Some(&b'.') {
        let end = run(i + 1);
        if whole == 0 && end == i + 1 {
            return false;
        }
        i = end;
    } else if whole == 0 {
        return false;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1 + usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        let end = run(i);
        if end == i {
            return false;
        }
        i = end;
    }
    i == b.len()
}

impl Dec {
    /// Число по записи, которую уже проверил разбор; `None` — степень вне пределов `decimal`.
    pub fn parse(s: &str) -> Option<Dec> {
        let (neg, s) = match s.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, s.strip_prefix('+').unwrap_or(s)),
        };
        let (mantissa, exp) = match s.find(['e', 'E']) {
            Some(i) => (&s[..i], s[i + 1..].parse::<i64>().ok()?),
            None => (s, 0),
        };
        let (whole, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits = [whole, frac].concat();
        let exp = exp.checked_sub(frac.len() as i64)?;
        if exp.abs() >= 1_000_000_000_000_000_000 {
            return None;
        }
        let digits = digits.trim_start_matches('0');
        Some(Dec { neg, digits: if digits.is_empty() { "0".into() } else { digits.into() }, exp })
    }

    /// `_num`: число из ячейки. Гигантские степени и длинные хвосты числом не считаются.
    pub fn from_cell(cell: &str) -> Option<Dec> {
        let token = super::strip(cell);
        if token.is_empty() || token.len() > 80 || !is_number(token) {
            return None;
        }
        let d = Dec::parse(token)?;
        (d.digits.len() <= 52 && (-18..=34).contains(&d.exp) && d.adjusted() < 34).then_some(d)
    }

    fn adjusted(&self) -> i64 {
        self.exp + self.digits.len() as i64 - 1
    }

    pub fn is_zero(&self) -> bool {
        self.digits == "0"
    }

    pub fn is_negative(&self) -> bool {
        self.neg && !self.is_zero()
    }

    /// Длина записи [`Dec::fixed`]: проверяется до того, как «1e999999999» займёт память.
    pub fn fixed_len(&self) -> usize {
        (self.digits.len() as i64).saturating_add(self.exp.abs()) as usize
    }

    /// `format(value, "f")`: запись без степени, хвостовые нули сохраняются.
    pub fn fixed(&self) -> String {
        let sign = if self.neg { "-" } else { "" };
        let d = &self.digits;
        if self.exp >= 0 {
            let zeros = if self.is_zero() { 0 } else { self.exp as usize };
            return format!("{sign}{d}{}", "0".repeat(zeros));
        }
        let frac = self.exp.unsigned_abs() as usize;
        if d.len() > frac {
            let (whole, tail) = d.split_at(d.len() - frac);
            format!("{sign}{whole}.{tail}")
        } else {
            format!("{sign}0.{}{d}", "0".repeat(frac - d.len()))
        }
    }

    pub fn to_f64(&self) -> f64 {
        let sign = if self.neg { "-" } else { "" };
        format!("{sign}{}e{}", self.digits, self.exp).parse().unwrap_or(f64::NAN)
    }

    fn big(&self) -> BigInt {
        let n: BigInt = self.digits.parse().unwrap_or_default();
        if self.neg {
            -n
        } else {
            n
        }
    }

    fn from_big(n: &BigInt, neg_zero: bool, exp: i64) -> Dec {
        Dec { neg: n.is_negative() || (n.is_zero() && neg_zero), digits: n.abs().to_string(), exp }
    }

    /// Целое число того же порядка, что `self`, при показателе `exp` не больше своего.
    fn aligned(&self, exp: i64) -> BigInt {
        self.big() * BigInt::from(10).pow((self.exp - exp) as u32)
    }

    /// Округление до `prec` значащих цифр, половина — к чётной.
    fn round(mut self, prec: usize) -> Dec {
        if self.digits.len() > prec {
            let tail = self.digits.split_off(prec);
            self.exp += tail.len() as i64;
            let odd = self.digits.as_bytes()[prec - 1] % 2 == 1;
            let rest = tail[1..].bytes().any(|c| c != b'0');
            let first = tail.as_bytes()[0];
            if first > b'5' || (first == b'5' && (rest || odd)) {
                let up: BigInt = self.digits.parse::<BigInt>().unwrap_or_default() + 1;
                self.digits = up.to_string();
                if self.digits.len() > prec {
                    self.digits.pop();
                    self.exp += 1;
                }
            }
        }
        self
    }

    pub fn abs(&self) -> Dec {
        Dec { neg: false, ..self.clone() }.round(PREC)
    }

    pub fn neg(&self) -> Dec {
        Dec { neg: !self.neg, ..self.clone() }
    }

    pub fn add(&self, other: &Dec, prec: usize) -> Dec {
        let exp = self.exp.min(other.exp);
        Dec::from_big(&(self.aligned(exp) + other.aligned(exp)), self.neg && other.neg, exp).round(prec)
    }

    pub fn sub(&self, other: &Dec) -> Dec {
        self.add(&other.neg(), PREC)
    }

    pub fn mul(&self, other: &Dec) -> Dec {
        Dec::from_big(&(self.big() * other.big()), self.neg != other.neg, self.exp + other.exp).round(PREC)
    }

    /// Частное неотрицательных чисел, делитель не ноль.
    pub fn div(&self, other: &Dec) -> Dec {
        let shift = (PREC + other.digits.len() + 1).saturating_sub(self.digits.len());
        let (a, b) = (self.big() * BigInt::from(10).pow(shift as u32), other.big());
        let (mut q, r) = (&a / &b, &a % &b);
        // ненулевой остаток не должен выглядеть точной половиной при округлении
        if !r.is_zero() && (&q % 5u8).is_zero() {
            q += 1;
        }
        Dec::from_big(&q, self.neg != other.neg, self.exp - other.exp - shift as i64).round(PREC)
    }

    /// `quantize(Decimal("0.1"), rounding=ROUND_HALF_UP)` для неотрицательного числа.
    pub fn tenths(&self) -> Dec {
        if self.exp >= -1 {
            return Dec::from_big(&self.aligned(-1), self.neg, -1);
        }
        let unit = BigInt::from(10).pow((-1 - self.exp) as u32);
        Dec::from_big(&((self.big() * 2 + &unit) / (unit * 2)), self.neg, -1)
    }
}

impl PartialEq for Dec {
    fn eq(&self, other: &Dec) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Dec {}
impl PartialOrd for Dec {
    fn partial_cmp(&self, other: &Dec) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
/// По значению: 1.0 и 1.00 равны.
impl Ord for Dec {
    fn cmp(&self, other: &Dec) -> Ordering {
        let sign = |d: &Dec| if d.is_zero() { 0 } else if d.neg { -1 } else { 1 };
        let by_sign = sign(self).cmp(&sign(other));
        if by_sign != Ordering::Equal || self.is_zero() {
            return by_sign;
        }
        let tail = |d: &Dec| d.digits.trim_end_matches('0').to_string();
        let size = self.adjusted().cmp(&other.adjusted()).then_with(|| tail(self).cmp(&tail(other)));
        if self.neg {
            size.reverse()
        } else {
            size
        }
    }
}
