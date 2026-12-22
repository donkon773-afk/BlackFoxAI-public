//! `decimal.Decimal` Python: точные десятичные числа с округлением до заданного числа цифр.
//!
//! Корень, экспонента и логарифмы — алгоритмы `_pydecimal.py`: они дают верно округлённый результат, поэтому совпадают
//! с libmpdec до последней цифры. Степень повторяет libmpdec: у неё округление промежуточных шагов видно в ответе.

use std::cmp::Ordering;

use num_bigint::{BigInt, BigUint, Sign};
use num_integer::Integer;
use num_traits::{One, Signed, ToPrimitive, Zero};

const EMAX: i64 = 999_999;
const EMIN: i64 = -999_999;

/// Сигналы, на которых Python бросает исключение.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fail {
    Invalid,
    DivZero,
    Overflow,
}
type R = Result<Dec, Fail>;

/// ± `int` · 10^`exp` или бесконечность.
#[derive(Clone, Debug)]
pub struct Dec {
    pub neg: bool,
    pub int: BigUint,
    pub exp: i64,
    pub inf: bool,
}

pub fn p10(n: i64) -> BigUint {
    BigUint::from(10u32).pow(n.max(0) as u32)
}

/// Сколько десятичных цифр в числе; у нуля — одна.
pub fn digits(n: &BigUint) -> i64 {
    if let Some(n) = n.to_u64() {
        return n.checked_ilog10().unwrap_or(0) as i64 + 1;
    }
    let low = ((n.bits() - 1) as f64 * std::f64::consts::LOG10_2) as i64;
    low + 1 + (*n >= p10(low + 1)) as i64
}

/// `n` без `drop` последних цифр, с округлением до ближайшего (половина — к чётному или вверх).
fn round_off(n: &BigUint, drop: i64, half_up: bool) -> BigUint {
    if drop > digits(n) + 1 {
        return BigUint::zero();
    }
    let unit = p10(drop);
    let (q, r) = n.div_rem(&unit);
    let up = match (r * 2u32).cmp(&unit) {
        Ordering::Greater => true,
        Ordering::Equal => half_up || q.is_odd(),
        Ordering::Less => false,
    };
    q + up as u32
}

impl Dec {
    fn new(neg: bool, int: BigUint, exp: i64) -> Dec {
        Dec { neg, int, exp, inf: false }
    }
    pub fn infinity(neg: bool) -> Dec {
        Dec { neg, int: BigUint::zero(), exp: 0, inf: true }
    }
    pub fn big(n: &BigInt) -> Dec {
        Dec::new(n.is_negative(), n.magnitude().clone(), 0)
    }
    pub fn int(n: i64) -> Dec {
        Dec::big(&n.into())
    }
    /// `Decimal(str)` для записи `[+-]цифры[.цифры][e[+-]цифры]` или `inf`; число не округляется.
    pub fn parse(s: &str) -> R {
        let (neg, body) = match s.strip_prefix('-') {
            Some(b) => (true, b),
            None => (false, s.strip_prefix('+').unwrap_or(s)),
        };
        if body == "inf" {
            return Ok(Dec::infinity(neg));
        }
        let (body, e) = body.split_once(['e', 'E']).unwrap_or((body, "0"));
        let (a, b) = body.split_once('.').unwrap_or((body, ""));
        let int: BigUint = format!("{a}{b}").parse().map_err(|_| Fail::Invalid)?;
        let len = digits(&int);
        let mut exp = e.parse::<i64>().unwrap_or(if e.starts_with('-') { i64::MIN / 2 } else { i64::MAX / 2 });
        exp -= b.len() as i64;
        if int.is_zero() {
            exp = exp.clamp(-1_999_999_999_999_999_997, 999_999_999_999_999_999);
        } else if exp + len > 1_000_000_000_000_000_000 || exp < -1_999_999_999_999_999_997 {
            return Err(Fail::Invalid);
        }
        Ok(Dec::new(neg, int, exp))
    }
    pub fn is_zero(&self) -> bool {
        !self.inf && self.int.is_zero()
    }
    pub fn is_neg(&self) -> bool {
        self.neg && !self.is_zero()
    }
    /// Порядок старшей цифры.
    pub fn adjusted(&self) -> i64 {
        digits(&self.int) + self.exp - 1
    }
    /// Целое значение, если дробной части нет.
    pub fn as_int(&self) -> Option<BigInt> {
        let int = if self.exp >= 0 || self.is_zero() {
            &self.int * p10(self.exp)
        } else if -self.exp > digits(&self.int) {
            return None;
        } else {
            let (q, r) = self.int.div_rem(&p10(-self.exp));
            r.is_zero().then_some(q)?
        };
        Some(BigInt::from_biguint(if self.neg { Sign::Minus } else { Sign::Plus }, int))
    }
    /// Ключ равенства значений: 1, 1.0 и 10e-1 — одно число.
    pub fn key(&self) -> (bool, BigUint, i64) {
        if self.is_zero() {
            return (false, BigUint::zero(), 0);
        }
        let (mut int, mut exp) = (self.int.clone(), self.exp);
        loop {
            let (q, r) = int.div_rem(&BigUint::from(10u32));
            if !r.is_zero() {
                return (self.neg, int, exp);
            }
            (int, exp) = (q, exp + 1);
        }
    }

    /// Округление результата до `prec` цифр (`_fix`).
    fn fix(mut self, prec: i64) -> R {
        let (tiny, top) = (EMIN - (prec - 1), EMAX - (prec - 1));
        if self.inf {
            return Ok(self);
        }
        if self.int.is_zero() {
            self.exp = self.exp.clamp(tiny, EMAX);
            return Ok(self);
        }
        let mut exp = digits(&self.int) + self.exp - prec;
        if exp > top {
            return Err(Fail::Overflow);
        }
        exp = exp.max(tiny);
        if self.exp < exp {
            self.int = round_off(&self.int, exp - self.exp, false);
            if digits(&self.int) > prec {
                self.int /= 10u32;
                exp += 1;
            }
            if exp > top {
                return Err(Fail::Overflow);
            }
            self.exp = exp;
        }
        Ok(self)
    }

    /// Унарный минус: округляет и снимает знак с нуля.
    pub fn minus(&self, prec: i64) -> R {
        Dec { neg: !self.neg && !self.is_zero(), ..self.clone() }.fix(prec)
    }
    pub fn abs(&self, prec: i64) -> R {
        Dec { neg: false, ..self.clone() }.fix(prec)
    }

    pub fn add(&self, o: &Dec, prec: i64) -> R {
        if self.inf || o.inf {
            if self.inf && o.inf && self.neg != o.neg {
                return Err(Fail::Invalid);
            }
            return Ok(if self.inf { self.clone() } else { o.clone() });
        }
        let low = self.exp.min(o.exp);
        if self.is_zero() && o.is_zero() {
            return Dec::new(self.neg && o.neg, BigUint::zero(), low).fix(prec);
        }
        if self.is_zero() || o.is_zero() {
            let v = if self.is_zero() { o } else { self };
            let exp = low.max(v.exp - prec - 1);
            return Dec::new(v.neg, &v.int * p10(v.exp - exp), exp).fix(prec);
        }
        let (big, small) = if self.exp < o.exp { (o, self) } else { (self, o) };
        // слагаемое далеко за последней цифрой влияет только на округление: хватит единицы на его месте
        let far = big.exp + (digits(&big.int) - prec - 2).min(-1);
        let small = if small.adjusted() < far { &Dec::new(small.neg, BigUint::one(), far) } else { small };
        let side = |d: &Dec, n: BigUint| BigInt::from_biguint(if d.neg { Sign::Minus } else { Sign::Plus }, n);
        let sum = side(big, &big.int * p10(big.exp - small.exp)) + side(small, small.int.clone());
        if sum.is_zero() {
            return Dec::new(false, BigUint::zero(), low).fix(prec);
        }
        Dec { exp: small.exp, ..Dec::big(&sum) }.fix(prec)
    }
    pub fn sub(&self, o: &Dec, prec: i64) -> R {
        self.add(&Dec { neg: !o.neg, ..o.clone() }, prec)
    }
    pub fn mul(&self, o: &Dec, prec: i64) -> R {
        let neg = self.neg != o.neg;
        if self.inf || o.inf {
            let zero = self.is_zero() || o.is_zero();
            return if zero { Err(Fail::Invalid) } else { Ok(Dec::infinity(neg)) };
        }
        Dec::new(neg, &self.int * &o.int, self.exp + o.exp).fix(prec)
    }
    pub fn div(&self, o: &Dec, prec: i64) -> R {
        let neg = self.neg != o.neg;
        match (self.inf, o.inf) {
            (true, true) => return Err(Fail::Invalid),
            (true, _) => return Ok(Dec::infinity(neg)),
            (_, true) => return Ok(Dec::new(neg, BigUint::zero(), EMIN - (prec - 1))),
            _ => {}
        }
        if o.is_zero() {
            return Err(if self.is_zero() { Fail::Invalid } else { Fail::DivZero });
        }
        let ideal = self.exp - o.exp;
        if self.is_zero() {
            return Dec::new(neg, BigUint::zero(), ideal).fix(prec);
        }
        let shift = digits(&o.int) - digits(&self.int) + prec + 1;
        let (mut q, r) = (&self.int * p10(shift)).div_rem(&(&o.int * p10(-shift)));
        let mut exp = ideal - shift;
        if !r.is_zero() {
            // след отброшенного остатка: без него половина округлилась бы не туда
            if (&q % 5u32).is_zero() {
                q += 1u32;
            }
        } else {
            while exp < ideal && (&q % 10u32).is_zero() {
                q /= 10u32;
                exp += 1;
            }
        }
        Dec::new(neg, q, exp).fix(prec)
    }
    /// Целое частное (к нулю) и остаток со знаком делимого.
    pub fn div_rem(&self, o: &Dec, prec: i64) -> Result<(Dec, Dec), Fail> {
        let neg = self.neg != o.neg;
        if self.inf || (o.is_zero() && self.is_zero()) {
            return Err(Fail::Invalid);
        }
        if o.is_zero() {
            return Err(Fail::DivZero);
        }
        let ideal = if o.inf { self.exp } else { self.exp.min(o.exp) };
        let gap = self.adjusted() - o.adjusted();
        if o.inf || self.is_zero() || gap <= -2 {
            let exp = ideal.max(self.exp - prec - 1);
            let rest = Dec::new(self.neg, &self.int * p10(self.exp - exp), exp).fix(prec)?;
            return Ok((Dec::new(neg, BigUint::zero(), 0), rest));
        }
        if gap <= prec {
            let (q, r) = (&self.int * p10(self.exp - ideal)).div_rem(&(&o.int * p10(o.exp - ideal)));
            if q < p10(prec) {
                return Ok((Dec::new(neg, q, 0), Dec::new(self.neg, r, ideal).fix(prec)?));
            }
        }
        Err(Fail::Invalid)
    }

    /// Степень с целым показателем (`mpd_qpow`).
    pub fn pow(&self, e: i64, prec: i64) -> R {
        let n = e.unsigned_abs();
        let neg = self.neg && n % 2 == 1;
        let one = || Dec::new(neg, BigUint::one(), 0);
        if self.is_zero() {
            return match e {
                0 => Err(Fail::Invalid),
                1.. => Ok(Dec::new(neg, BigUint::zero(), 0)),
                _ => Ok(Dec::infinity(neg)),
            };
        }
        if e == 0 {
            return Ok(one());
        }
        if self.inf {
            return Ok(if e > 0 { Dec::infinity(neg) } else { Dec::new(neg, BigUint::zero(), 0) });
        }
        let (_, int, exp) = self.key();
        if int.is_one() && exp == 0 {
            // 1.0 в степени 3 — 1.000
            let shift = if e < 0 { 0 } else { (-self.exp).saturating_mul(e).clamp(0, prec - 1) };
            return Ok(Dec::new(neg, p10(shift), -shift));
        }
        let work = prec + digits(&n.into()) + 2 + (e < 0) as i64;
        let base = if e < 0 { Dec::int(1).div(self, work)? } else { self.clone() };
        let mut v = base.clone();
        for bit in (0..n.ilog2()).rev() {
            v = v.mul(&v, work)?;
            if n >> bit & 1 == 1 {
                v = v.mul(&base, work)?;
            }
            if v.is_zero() {
                break;
            }
        }
        Dec { neg, ..v }.fix(prec)
    }

    /// `quantize`: ровно `-exp` знаков после точки.
    pub fn quantize(&self, exp: i64, half_up: bool, prec: i64) -> R {
        if self.inf || (!self.is_zero() && self.adjusted() - exp + 1 > prec) {
            return Err(Fail::Invalid);
        }
        let int = if self.is_zero() {
            BigUint::zero()
        } else if self.exp >= exp {
            &self.int * p10(self.exp - exp)
        } else {
            round_off(&self.int, exp - self.exp, half_up)
        };
        if digits(&int) > prec {
            return Err(Fail::Invalid);
        }
        Dec::new(self.neg, int, exp).fix(prec)
    }

    pub fn sqrt(&self, prec: i64) -> R {
        if self.is_zero() {
            return Dec::new(self.neg, BigUint::zero(), self.exp.div_euclid(2)).fix(prec);
        }
        if self.neg {
            return Err(Fail::Invalid);
        }
        if self.inf {
            return Ok(self.clone());
        }
        let len = digits(&self.int);
        let odd = self.exp.rem_euclid(2) == 1;
        let mut c = if odd { &self.int * 10u32 } else { self.int.clone() };
        let shift = prec + 1 - if odd { len / 2 + 1 } else { (len + 1) / 2 };
        let mut exact = true;
        if shift >= 0 {
            c *= p10(2 * shift);
        } else {
            let (q, r) = c.div_rem(&p10(-2 * shift));
            (c, exact) = (q, r.is_zero());
        }
        let mut n = c.sqrt();
        let mut exp = self.exp.div_euclid(2) - shift;
        if exact && &n * &n == c {
            n = if shift >= 0 { n / p10(shift) } else { n * p10(-shift) };
            exp += shift;
        } else if (&n % 5u32).is_zero() {
            n += 1u32;
        }
        Dec::new(false, n, exp).fix(prec)
    }

    pub fn exp(&self, prec: i64) -> R {
        if self.inf {
            return Ok(if self.neg { Dec::int(0) } else { self.clone() });
        }
        if self.is_zero() {
            return Ok(Dec::int(1));
        }
        let adj = self.adjusted();
        let near = |int: BigUint, exp| Dec::new(false, int, exp).fix(prec);
        if adj > 7 {
            // порядок ответа заведомо за пределами
            return near(BigUint::one(), if self.neg { EMIN - prec } else { EMAX + 1 });
        }
        if !self.neg && adj < -prec {
            return near(p10(prec) + 1u32, -prec);
        }
        if self.neg && adj < -prec - 1 {
            return near(p10(prec + 1) - 1u32, -prec - 1);
        }
        let c = Dec { exp: 0, ..self.clone() }.as_int().unwrap_or_default();
        until_sure(prec, prec + 3, |p| {
            // exp(x) = 10^q · exp(r): от числа отделяются целые ln 10
            let p = p + 2;
            let extra = adj.max(0);
            let shift = self.exp + p + extra;
            let c = if shift >= 0 { &c * big(p10(shift)) } else { c.div_floor(&big(p10(-shift))) };
            let (quot, rem) = c.div_mod_floor(&log10_digits(p + extra));
            let rem = div_nearest(&rem, &big(p10(extra)));
            let quot = quot.to_i64().unwrap_or(0);
            (div_nearest(&iexp(&rem, &big(p10(p))), &1000.into()), quot - p + 3)
        })
        .fix(prec)
    }

    pub fn ln(&self, prec: i64) -> R {
        if self.inf {
            return Ok(self.clone());
        }
        if self.key() == Dec::int(1).key() {
            return Ok(Dec::int(0));
        }
        until_sure(prec, prec - self.log_bound() + 2, |p| {
            let (log_d, f, p) = self.log_parts(p + 2);
            let log_ten = if f == 0 {
                BigInt::zero()
            } else {
                let extra = f.abs().ilog10() as i64;
                div_nearest(&(log10_digits(p + extra) * f), &big(p10(extra)))
            };
            (div_nearest(&(log_ten + log_d), &100.into()), 2 - p)
        })
        .fix(prec)
    }

    pub fn log10(&self, prec: i64) -> R {
        if self.inf {
            return Ok(self.clone());
        }
        let (_, int, exp) = self.key();
        if int.is_one() {
            return Dec::int(exp).fix(prec);
        }
        // у чисел рядом с 1 логарифм мал: оценка порядка та же, что у ln, с запасом на деление на ln 10
        until_sure(prec, prec - self.log_bound() + 3, |p| {
            let (log_d, f, p) = self.log_parts(p + 2);
            let m = big(p10(p));
            let log_d = div_nearest(&(log_d * &m), &log10_digits(p));
            (div_nearest(&(m * f + log_d), &100.into()), 2 - p)
        })
        .fix(prec)
    }

    /// Нижняя оценка порядка ln (`_ln_exp_bound`).
    fn log_bound(&self) -> i64 {
        let adj = self.adjusted();
        let len = |n: i64| digits(&(n as u64).into()) - 1;
        match adj {
            1.. => len(adj * 23 / 10),
            ..=-2 => len((-1 - adj) * 23 / 10),
            0 => {
                let num = &self.int - p10(-self.exp);
                let (a, b) = (num.to_string(), self.int.to_string());
                a.len() as i64 - b.len() as i64 - (a < b) as i64
            }
            _ => self.exp + digits(&(p10(-self.exp) - &self.int)) - 1,
        }
    }

    /// Число как d·10^f с d около 1: 10^p·ln d, f и p.
    fn log_parts(&self, p: i64) -> (BigInt, i64, i64) {
        let top = self.exp + digits(&self.int);
        let f = top - (top >= 1) as i64;
        let k = self.exp + p - f;
        let c = big(self.int.clone());
        let c = if k >= 0 { c * big(p10(k)) } else { div_nearest(&c, &big(p10(-k))) };
        (ilog(&c, &big(p10(p))), f, p)
    }

    /// `format(value, "f")`.
    pub fn plain(&self) -> String {
        let sign = if self.neg { "-" } else { "" };
        if self.inf {
            return format!("{sign}Infinity");
        }
        let mut s = self.int.to_string();
        if self.exp >= 0 {
            if !self.int.is_zero() {
                s.extend(std::iter::repeat_n('0', self.exp as usize));
            }
            return format!("{sign}{s}");
        }
        let k = -self.exp as usize;
        if s.len() <= k {
            s.insert_str(0, &"0".repeat(k + 1 - s.len()));
        }
        let (a, b) = s.split_at(s.len() - k);
        format!("{sign}{a}.{b}")
    }
}

impl PartialEq for Dec {
    fn eq(&self, o: &Dec) -> bool {
        self.cmp(o).is_eq()
    }
}
impl Eq for Dec {}
impl PartialOrd for Dec {
    fn partial_cmp(&self, o: &Dec) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Dec {
    fn cmp(&self, o: &Dec) -> Ordering {
        let sign = |d: &Dec| if d.is_zero() { 0 } else { 1 - 2 * d.neg as i32 };
        let size = |a: &Dec, b: &Dec| {
            if a.inf || b.inf {
                return a.inf.cmp(&b.inf);
            }
            let low = a.exp.min(b.exp);
            let order = a.adjusted().cmp(&b.adjusted());
            order.then_with(|| (&a.int * p10(a.exp - low)).cmp(&(&b.int * p10(b.exp - low))))
        };
        match sign(self).cmp(&sign(o)) {
            Ordering::Equal if self.is_zero() => Ordering::Equal,
            Ordering::Equal if self.neg => size(o, self),
            Ordering::Equal => size(self, o),
            other => other,
        }
    }
}

fn big(n: BigUint) -> BigInt {
    n.into()
}

/// Приближение с погрешностью до единицы повторяется точнее, пока округление до `prec` цифр не станет однозначным.
fn until_sure(prec: i64, mut p: i64, approx: impl Fn(i64) -> (BigInt, i64)) -> Dec {
    loop {
        let (c, exp) = approx(p);
        let int = c.magnitude().clone();
        let half = p10(digits(&int) - prec - 1) * 5u32;
        if !(&int % half).is_zero() {
            return Dec::new(c.is_negative(), int, exp);
        }
        p += 3;
    }
}

/// a / b до ближайшего целого, половина — к чётному.
fn div_nearest(a: &BigInt, b: &BigInt) -> BigInt {
    let (q, r) = a.div_mod_floor(b);
    let up = r * 2 + q.is_odd() as i32 > *b;
    q + up as i32
}

fn shift_nearest(x: &BigInt, n: u64) -> BigInt {
    div_nearest(x, &(BigInt::one() << n))
}

/// M·ln(x/M) (`_ilog`).
fn ilog(x: &BigInt, m: &BigInt) -> BigInt {
    const L: u64 = 8;
    let (mut y, mut r) = (x - m, 0u64);
    while if r <= L { y.abs() << (L - r) >= *m } else { y.abs() >> (r - L) >= *m } {
        let root = (m * (m + shift_nearest(&y, r))).magnitude().sqrt();
        y = div_nearest(&((m * &y) << 1), &(m + big(root)));
        r += 1;
    }
    let terms = (10 * digits(m.magnitude()) + 23) / 24;
    let shifted = shift_nearest(&y, r);
    let mut w = div_nearest(m, &terms.into());
    for k in (1..terms).rev() {
        w = div_nearest(m, &k.into()) - div_nearest(&(&shifted * w), m);
    }
    div_nearest(&(w * y), m)
}

/// M·exp(x/M) (`_iexp`).
fn iexp(x: &BigInt, m: &BigInt) -> BigInt {
    const L: u64 = 8;
    let r = ((x << L) / m).bits();
    let terms = (10 * digits(m.magnitude()) + 23) / 24;
    let mut y = div_nearest(x, &terms.into());
    let shift = m << r;
    for i in (1..terms).rev() {
        y = div_nearest(&(x * (&shift + y)), &(&shift * i));
    }
    for k in (0..r).rev() {
        let shift = m << (k + 2);
        y = div_nearest(&(&y * (&y + &shift)), &shift);
    }
    m + y
}

/// Целая часть 10^p·ln 10.
fn log10_digits(p: i64) -> BigInt {
    const GUARD: i64 = 12;
    let m = big(p10(p + GUARD));
    ilog(&(&m * 10), &m) / big(p10(GUARD))
}
