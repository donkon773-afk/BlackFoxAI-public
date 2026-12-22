//! Второй путь калькулятора: выражение в записи Python, расчёт в Decimal (80 цифр) с жёсткими пределами.

use std::sync::LazyLock;

use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{Signed, ToPrimitive};

use super::dec::{digits, Dec, Fail};
use super::parse::{parse, Bad, Node};
use crate::t_text::pyre::{replace, template, Rx};

const PREC: i64 = 80;
const MAX_POWER: i64 = 10000;
const MAX_FACT: u32 = 1000;
const MAX_DIGITS: i64 = 4000;
/// Глубже Python отвечает RecursionError.
const MAX_DEPTH: usize = 990;
const FUNCS: &str = "abs, ceil, exp, fact, factorial, floor, ln, log, max, min, round, sqrt";
const PI: &str = "3.1415926535897932384626433832795028841971693993751058209749445923078164062862089986280348";
const E: &str = "2.7182818284590452353602874713526624977572470936999595749669676277240766303535475945713821";
pub const TOO_BIG: &str = "Слишком большое число (больше 4000 разрядов)";

enum Stop {
    Text(String),
    /// Недопустимое действие или бесконечность там, где нужно целое.
    Math(&'static str),
}
type R = Result<Dec, Stop>;

impl From<Fail> for Stop {
    fn from(f: Fail) -> Stop {
        match f {
            Fail::Overflow => Stop::Text(TOO_BIG.into()),
            _ => Stop::Math("[<class 'decimal.InvalidOperation'>]"),
        }
    }
}

fn stop<T>(m: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Text(m.into()))
}

fn guard(v: Dec) -> R {
    if v.inf {
        return stop("Результат не является конечным числом");
    }
    if !v.is_zero() && v.adjusted() > MAX_DIGITS {
        return stop(TOO_BIG);
    }
    if digits(&v.int) > MAX_DIGITS {
        return stop("Слишком много значащих цифр в результате (больше 4000)");
    }
    Ok(v)
}

/// `int(value)`: дробная часть отбрасывается.
fn whole(v: &Dec) -> Result<BigInt, Stop> {
    if v.inf {
        return Err(Stop::Math("cannot convert Infinity to integer"));
    }
    Ok(v.as_int().unwrap_or_else(|| {
        let (q, _) = v.div_rem(&Dec::int(1), MAX_DIGITS * 2).unwrap_or((Dec::int(0), Dec::int(0)));
        q.as_int().unwrap_or_default()
    }))
}

fn power(base: &Dec, exp: &Dec) -> R {
    if !exp.inf && exp.as_int().is_none() {
        return stop("Степень должна быть целым числом (для корня используйте sqrt)");
    }
    let Some(e) = whole(exp)?.to_i64().filter(|e| e.abs() <= MAX_POWER) else {
        return stop("Слишком большая степень: максимум 10000");
    };
    if base.is_zero() && e < 0 {
        return stop("Деление на ноль: ноль в отрицательной степени");
    }
    if base.inf {
        return Err(whole(base).err().unwrap_or(Stop::Math("")));
    }
    let Some(b) = base.as_int() else { return guard(base.pow(e, PREC)?) };
    // целая степень считается точно, но не длиннее, чем нужно для ответа
    let (n, size) = (e.unsigned_abs() as u32, (digits(b.magnitude()) - 1) * e.abs());
    if e >= 0 {
        return if size > MAX_DIGITS { stop(TOO_BIG) } else { guard(Dec::big(&b.pow(n))) };
    }
    if size > 1_100_000 {
        let zero = Dec::int(1).div(&Dec::infinity(b.is_negative() && n.is_odd()), PREC);
        return Ok(zero?);
    }
    guard(Dec::int(1).div(&Dec::big(&b.pow(n)), PREC)?)
}

fn factorial(x: &Dec) -> R {
    if x.is_neg() || (!x.inf && x.as_int().is_none()) {
        return stop("Факториал считаем только от целого неотрицательного числа");
    }
    let Some(n) = whole(x)?.to_u32().filter(|n| *n <= MAX_FACT) else {
        return stop("Факториал больше 1000 не считаем (слишком длинное число)");
    };
    Ok(Dec::big(&(1..=n).product()))
}

fn call(name: &str, args: &[Dec]) -> R {
    let count = |ok: bool, need: &str| if ok { Ok(()) } else { stop(format!("Функции «{name}» нужно чисел: {need}")) };
    match name {
        "min" | "max" => count(args.len() > 1, "два или больше")?,
        "round" | "log" => count(matches!(args.len(), 1 | 2), "одно или два")?,
        _ => count(args.len() == 1, "одно")?,
    }
    let x = &args[0];
    let not_positive = x.is_zero() || x.is_neg();
    Ok(match name {
        "sqrt" if x.is_neg() => return stop("Квадратный корень из отрицательного числа не берётся"),
        "sqrt" => x.sqrt(PREC)?,
        "abs" => x.abs(PREC)?,
        "min" => args.iter().fold(x, |m, v| if v < m { v } else { m }).clone(),
        "max" => args.iter().fold(x, |m, v| if v > m { v } else { m }).clone(),
        "ln" if not_positive => return stop("Натуральный логарифм только от положительного числа"),
        "ln" => x.ln(PREC)?,
        "log" if not_positive => return stop("Логарифм только от положительного числа"),
        "log" => match args.get(1) {
            None => x.log10(PREC)?,
            Some(b) if b.is_zero() || b.is_neg() || *b == Dec::int(1) => {
                return stop("Основание логарифма — положительное число, не равное 1");
            }
            Some(b) => x.ln(PREC)?.div(&b.ln(PREC)?, PREC)?,
        },
        "exp" => x.exp(PREC)?,
        "round" => {
            let k = args.get(1).map_or(Ok(BigInt::default()), whole)?;
            let Some(k) = k.to_i64().filter(|k| k.abs() <= 100) else {
                return stop("Округлять можно не больше чем до 100 знаков");
            };
            x.quantize(-k, false, PREC)?
        }
        "floor" | "ceil" => {
            let n = whole(x)?;
            let part = x.as_int().is_none();
            let up = part && if name == "ceil" { !x.neg } else { x.neg };
            let step = if x.neg { -1 } else { 1 };
            Dec::big(&if up { n + step } else { n })
        }
        _ => factorial(x)?,
    })
}

fn value(node: &Node, depth: usize) -> R {
    if depth > MAX_DEPTH {
        return stop("Слишком глубокая вложенность данных");
    }
    match node {
        Node::Num(v) => Ok(v.clone()),
        Node::Const(_) => stop("В выражении допустимы только числа"),
        Node::Name(n) => match n.as_str() {
            "pi" => Ok(Dec::parse(PI)?),
            "e" => Ok(Dec::parse(E)?),
            _ => stop(format!("Неизвестное имя «{n}». Константы: pi, e; функции: {FUNCS}")),
        },
        Node::Unary(op, v) => {
            let v = value(v, depth + 1)?;
            match *op {
                "+" => Ok(v),
                "-" => Ok(v.minus(PREC)?),
                _ => stop("Недопустимая унарная операция"),
            }
        }
        Node::Binary(op, a, b) => {
            let (a, b) = (value(a, depth + 1)?, value(b, depth + 1)?);
            binary(op, &a, &b)
        }
        Node::Call { func, args, keywords } => {
            let name = match &**func {
                Node::Name(n) if FUNCS.split(", ").any(|f| f == n) && !keywords => n,
                _ => return stop(format!("Разрешены только функции: {FUNCS}")),
            };
            let args = args.iter().map(|a| value(a, depth + 1)).collect::<Result<Vec<_>, _>>()?;
            match call(name, &args) {
                Err(Stop::Math(m)) => stop(format!("Функция не смогла вычислить: {m}")),
                v => guard(v?),
            }
        }
        Node::Other(_) => stop(only_numbers()),
    }
}

fn only_numbers() -> String {
    format!("В выражении можно только числа, скобки, + - * / % // ** и функции: {FUNCS}")
}

fn binary(op: &str, a: &Dec, b: &Dec) -> R {
    if matches!(op, "/" | "//" | "%") && b.is_zero() {
        return stop("Деление на ноль");
    }
    guard(match op {
        "+" => a.add(b, PREC)?,
        "-" => a.sub(b, PREC)?,
        "*" => a.mul(b, PREC)?,
        "/" => a.div(b, PREC)?,
        // бесконечность нацело: частное бесконечно, а остатка нет
        "//" if a.inf && !b.inf => Dec::infinity(a.neg != b.neg),
        "//" => a.div_rem(b, PREC)?.0,
        "%" => a.div_rem(b, PREC)?.1,
        "**" => return power(a, b),
        _ => return stop("Операция не поддерживается: используйте + - * / % // **"),
    })
}

/// «5!» → «fact(5)».
fn postfix_factorial(mut s: String) -> String {
    static MARK: LazyLock<Rx> = LazyLock::new(|| Rx::fixed(r"(\d+(?:\.\d+)?)\s*!"));
    let with = template(&MARK, r"fact(\1)").unwrap_or_default();
    for _ in 0..8 {
        let text: Vec<char> = s.chars().collect();
        let mut it = MARK.find_iter(&text);
        let found: Vec<_> = std::iter::from_fn(|| it.next().ok().flatten()).collect();
        if found.is_empty() {
            break;
        }
        s = replace(&text, &found, &with);
    }
    s
}

pub fn evaluate(expr: &str) -> Result<Dec, String> {
    let s = expr.replace(['×', '·'], "*").replace('÷', "/").replace(['−', '–'], "-").replace('^', "**");
    let tree = parse(&postfix_factorial(s)).map_err(|e| match e {
        Bad::Syntax(m) => format!("Не удалось разобрать выражение: {m}"),
        Bad::Text("") => only_numbers(),
        Bad::Text(m) => m.into(),
    })?;
    value(&tree, 0).and_then(guard).map_err(|e| match e {
        Stop::Text(m) => m,
        Stop::Math(_) => "Не удалось вычислить выражение (переполнение или деление на ноль)".into(),
    })
}
