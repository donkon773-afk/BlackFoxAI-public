//! Раздел «Расчёты» (hub_toolbox/tools_calc.py).

mod cron;
mod dec;
mod expr;
mod frac;
mod parse;

use std::collections::HashMap;
use std::sync::LazyLock;

use chrono::{Datelike, Days, NaiveDate};
use regex::Regex;
use serde_json::{json, Value};

use crate::py::py_str;
use crate::t_text::uni;
use crate::{Out, Res, A};
use dec::{Dec, Fail};

const DAYS: [&str; 7] = ["понедельник", "вторник", "среда", "четверг", "пятница", "суббота", "воскресенье"];

pub fn run(id: &str, a: &A) -> Option<Res> {
    Some(match id {
        "calc.expression" => expression(a),
        "calc.units" => units(a),
        "calc.date" => date(a),
        "calc.statistics" => statistics(a),
        "calc.percent" => percent(a),
        "calc.cron" => cron::run(a.str("expression")),
        "calc.base" => base(a),
        _ => return None,
    })
}

/// Python здесь падает с исключением decimal: ответ — причина по-русски.
fn failed(f: Fail) -> String {
    match f {
        Fail::DivZero => "Не удалось посчитать: деление на ноль",
        _ => "Не удалось посчитать: слишком большое число или деление на ноль",
    }
    .into()
}

/// Число для ответа: до 30 знаков после точки и до 120 символов всего.
fn show(v: &Dec) -> String {
    // у 1e999999 нужны только первые цифры, а не миллион нулей
    let mut s = if v.exp > 130 && !v.is_zero() {
        Dec { exp: 130, ..v.clone() }.plain()
    } else if v.exp < -130 && v.adjusted() < -40 {
        format!("{}0.{}", if v.neg { "-" } else { "" }, "0".repeat(31))
    } else {
        v.plain()
    };
    if let Some(dot) = s.find('.') {
        if s.len() - dot - 1 > 30 {
            s.truncate(dot + 31);
            s.push('…');
        } else {
            s.truncate(s.trim_end_matches('0').trim_end_matches('.').len());
        }
    }
    if s.chars().count() > 120 {
        s = s.chars().take(119).chain(['…']).collect();
    }
    s
}

fn expression(a: &A) -> Res {
    let text = uni::strip(a.str("expression"));
    if text.is_empty() {
        return Err("Введите выражение, например 2 + 2 * 2".into());
    }
    let shown = match frac::evaluate(text) {
        Ok(v) => v.show(),
        Err(frac::Bad::Deep) => return Err(parse::TOO_DEEP.into()),
        Err(frac::Bad::Skip) => show(&expr::evaluate(text)?),
    };
    Ok(Out::text(format!("{text} = {shown}")).data(json!({"value": shown, "exact": true})))
}

// ---- единицы измерения -------------------------------------------------------------------------------------------

/// Группа, единица, название и сколько в ней основных единиц.
#[rustfmt::skip]
const UNITS: [(&str, &str, &str, f64); 42] = [
    ("длина", "mm", "миллиметр", 0.001), ("длина", "cm", "сантиметр", 0.01), ("длина", "m", "метр", 1.0),
    ("длина", "km", "километр", 1000.0), ("длина", "inch", "дюйм", 0.0254), ("длина", "ft", "фут", 0.3048),
    ("длина", "yd", "ярд", 0.9144), ("длина", "mi", "миля", 1609.344),
    ("масса", "mg", "миллиграмм", 0.001), ("масса", "g", "грамм", 1.0), ("масса", "kg", "килограмм", 1000.0),
    ("масса", "t", "тонна", 1e6), ("масса", "oz", "унция", 28.349523125), ("масса", "lb", "фунт", 453.59237),
    ("скорость", "mps", "метр в секунду", 1.0), ("скорость", "kmh", "километр в час", 1.0 / 3.6),
    ("скорость", "mph", "миля в час", 0.44704), ("скорость", "knot", "узел", 0.514444444),
    ("площадь", "mm2", "мм²", 1e-6), ("площадь", "cm2", "см²", 1e-4), ("площадь", "m2", "м²", 1.0),
    ("площадь", "ha", "гектар", 1e4), ("площадь", "km2", "км²", 1e6),
    ("объём", "ml", "миллилитр", 0.001), ("объём", "l", "литр", 1.0), ("объём", "m3", "кубометр", 1000.0),
    ("объём", "gal", "галлон США", 3.785411784),
    ("данные", "b", "байт", 1.0), ("данные", "kb", "КБ = 1000 байт", 1e3), ("данные", "mb", "МБ = 10⁶ байт", 1e6),
    ("данные", "gb", "ГБ = 10⁹ байт", 1e9), ("данные", "tb", "ТБ = 10¹² байт", 1e12),
    ("данные", "kib", "КиБ = 1024 байта", 1024.0), ("данные", "mib", "МиБ = 1024² байт", 1048576.0),
    ("данные", "gib", "ГиБ = 1024³ байт", 1073741824.0), ("данные", "tib", "ТиБ = 1024⁴ байт", 1099511627776.0),
    ("время", "ms", "миллисекунда", 0.001), ("время", "s", "секунда", 1.0), ("время", "min", "минута", 60.0),
    ("время", "h", "час", 3600.0), ("время", "day", "сутки", 86400.0), ("время", "week", "неделя", 604800.0),
];

/// Целое — без дробной части, прочее — `format(x, ".10g")`.
fn number(x: f64) -> String {
    if x == x.trunc() && x.abs() < 1e16 {
        return (x as i64).to_string();
    }
    let s = format!("{x:.9e}");
    let (digits, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let short = |s: &str| if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { s }.to_string();
    if (-4..10).contains(&exp) {
        return short(&format!("{x:.*}", (9 - exp) as usize));
    }
    let sign = if exp < 0 { '-' } else { '+' };
    format!("{}e{sign}{:02}", short(digits), exp.abs())
}

fn units(a: &A) -> Res {
    let value = a.float("value").unwrap_or(0.0);
    let (from, to) = (a.str("from_unit"), a.str("to_unit"));
    let temperature = |u: &str| matches!(u, "c" | "f" | "k");
    let (result, from_label, to_label) = if temperature(from) || temperature(to) {
        if !(temperature(from) && temperature(to)) {
            return Err("Температуру можно переводить только в температуру (°C, °F, K)".into());
        }
        let celsius = match from {
            "c" => value,
            "f" => (value - 32.0) * 5.0 / 9.0,
            _ => value - 273.15,
        };
        let result = match to {
            "c" => celsius,
            "f" => celsius * 9.0 / 5.0 + 32.0,
            _ => celsius + 273.15,
        };
        (result, from, to)
    } else {
        let find = |u: &str| UNITS.iter().find(|x| x.1 == u).ok_or_else(|| format!("Неизвестная единица «{u}»"));
        let (f, t) = (find(from)?, find(to)?);
        if f.0 != t.0 {
            return Err(format!(
                "«{from}» — это {}, а «{to}» — {}: переводить можно только внутри одной группы",
                f.0, t.0
            ));
        }
        (value * f.3 / t.3, f.2, t.2)
    };
    if !result.is_finite() {
        return Err("Результат слишком большой: такое число не представить".into());
    }
    Ok(Out::text(format!("{} {from_label} = {} {to_label}", number(value), number(result)))
        .data(json!({"value": result, "from": from, "to": to})))
}

// ---- даты --------------------------------------------------------------------------------------------------------

/// `date.fromisoformat`: 2026-11-30, 20261130, 2026-W49-1, 2026W491 и неделя без дня.
fn iso_date(s: &str) -> Option<NaiveDate> {
    let b = s.as_bytes();
    if !matches!(b.len(), 7 | 8 | 10) {
        return None;
    }
    let digits = |from: usize, n: usize| -> Option<u32> {
        let part = b.get(from..from + n)?;
        part.iter().try_fold(0, |v, c| c.is_ascii_digit().then(|| v * 10 + (c - b'0') as u32))
    };
    let year = digits(0, 4)? as i32;
    let sep = (b[4] == b'-') as usize;
    let at = 4 + sep;
    let dash = |i: usize| sep == 0 || b.get(i) == Some(&b'-');
    let date = if b.get(at) == Some(&b'W') {
        let week = digits(at + 1, 2)?;
        let day = if at + 3 < b.len() { dash(at + 3).then(|| digits(at + 3 + sep, 1))?? } else { 1 };
        let day = u8::try_from(day.checked_sub(1)?).ok()?;
        NaiveDate::from_isoywd_opt(year, week, chrono::Weekday::try_from(day).ok()?)?
    } else {
        let month = digits(at, 2)?;
        NaiveDate::from_ymd_opt(year, month, dash(at + 2).then(|| digits(at + 2 + sep, 2))??)?
    };
    (year > 0 && (1..=9999).contains(&date.year())).then_some(date)
}

fn date(a: &A) -> Res {
    let read = |k: &str, label: &str| {
        let raw = a.str(k);
        iso_date(uni::strip(raw)).ok_or_else(|| {
            let raw = uni::repr(raw);
            format!("Поле «{label}»: нужна дата в формате ГГГГ-ММ-ДД, например 2026-11-30 (получено: {raw})")
        })
    };
    let iso = |d: NaiveDate| d.format("%Y-%m-%d").to_string();
    let week_day = |d: NaiveDate| DAYS[d.weekday().num_days_from_monday() as usize];
    let plural = |n: i64| match (n.abs() % 100, n.abs() % 10) {
        (10..=20, _) => "дней",
        (_, 1) => "день",
        (_, 2..=4) => "дня",
        _ => "дней",
    };
    let first = read("date_a", "Дата")?;
    match a.str("action") {
        "weekday" => {
            return Ok(Out::text(format!("{} — {}", iso(first), week_day(first)))
                .data(json!({"date": iso(first), "weekday": week_day(first)})));
        }
        "add" => {
            let days = a.int("days").unwrap_or(0);
            let shift = Days::new(days.unsigned_abs());
            let to = if days < 0 { first.checked_sub_days(shift) } else { first.checked_add_days(shift) };
            let to = to
                .filter(|d| (1..=9999).contains(&d.year()))
                .ok_or("Дата получается за пределами 0001–9999 годов: столько дней прибавить нельзя")?;
            let text = format!("{} плюс {days} {} = {} ({})", iso(first), plural(days), iso(to), week_day(to));
            return Ok(Out::text(text).data(json!({"date": iso(to), "weekday": week_day(to)})));
        }
        _ => {}
    }
    let second = read("date_b", "Вторая дата")?;
    let days = (second - first).num_days();
    let (from, to) = (iso(first), iso(second));
    if a.str("action") == "diff" {
        return Ok(Out::text(format!("Разница между {from} и {to}: {days} {}", plural(days)))
            .data(json!({"days": days, "from": from, "to": to})));
    }
    if days < 0 {
        return Err(format!("Вторая дата ({to}) раньше первой ({from})"));
    }
    let start = first.weekday().num_days_from_monday() as i64;
    let count = days / 7 * 5 + (0..=days % 7).filter(|i| (start + i) % 7 < 5).count() as i64;
    Ok(Out::text(format!("Рабочих дней (пн–пт) с {from} по {to} включительно: {count}"))
        .data(json!({"workdays": count, "from": from, "to": to})))
}

// ---- статистика --------------------------------------------------------------------------------------------------

fn statistics(a: &A) -> Res {
    static NUMBER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$").expect("шаблон"));
    let split = |c: char| uni::is_space(c) || matches!(c, ',' | ';');
    let tokens: Vec<&str> = a.str("numbers").split(split).filter(|t| !t.is_empty()).collect();
    if tokens.is_empty() {
        return Err("Введите числа — по одному на строку или через пробел, запятую, точку с запятой".into());
    }
    if tokens.len() > 100_000 {
        return Err("Слишком много чисел (больше 100000)".into());
    }
    let mut values = vec![];
    for t in tokens {
        let ascii = uni::ascii_digits(t);
        if !NUMBER.is_match(&ascii) {
            return Err(format!("«{}» — не число", crate::py::clip(t, 40)));
        }
        values.push(Dec::parse(&ascii).map_err(failed)?);
    }
    summary(&values).map_err(failed)
}

fn summary(values: &[Dec]) -> Result<Out, Fail> {
    const PREC: i64 = 80;
    let len = values.len();
    let n = Dec::int(len as i64);
    let total = values.iter().try_fold(Dec::int(0), |s, v| s.add(v, PREC))?;
    let mean = total.div(&n, PREC)?;
    let mut ordered: Vec<&Dec> = values.iter().collect();
    ordered.sort();
    let (min, max, middle) = (ordered[0], ordered[len - 1], ordered[len / 2]);
    let median = if len % 2 == 1 {
        middle.clone()
    } else {
        ordered[len / 2 - 1].add(middle, PREC)?.div(&Dec::int(2), PREC)?
    };
    let mut counts: HashMap<_, usize> = HashMap::new();
    let keys: Vec<_> = values.iter().map(Dec::key).collect();
    for k in &keys {
        *counts.entry(k).or_default() += 1;
    }
    let top = counts.values().copied().max().unwrap_or(0);
    // каждая мода — один раз, в порядке появления и в той записи, что встретилась первой
    let modes: Vec<String> = keys
        .iter()
        .zip(values)
        .filter(|(k, _)| counts.get(k) == Some(&top) && counts.remove(k).is_some())
        .map(|(_, v)| show(v))
        .collect();
    let squares = values.iter().try_fold(Dec::int(0), |s, v| s.add(&v.sub(&mean, PREC)?.pow(2, PREC)?, PREC))?;
    let range = max.sub(min, PREC)?;
    let mut rows = vec![
        ("sum", "Сумма", show(&total)),
        ("mean", "Среднее арифметическое", show(&mean)),
        ("median", "Медиана", show(&median)),
        ("mode", "Мода (чаще всего)", modes.join(", ")),
        ("min", "Минимум", show(min)),
        ("max", "Максимум", show(max)),
        ("range", "Размах (макс − мин)", show(&range)),
    ];
    let variance = squares.div(&n, PREC)?;
    rows.push(("pvariance", "Дисперсия (генеральная)", show(&variance)));
    rows.push(("pstdev", "Среднее квадратичное отклонение", show(&variance.sqrt(PREC)?)));
    if len > 1 {
        let variance = squares.div(&Dec::int(len as i64 - 1), PREC)?;
        rows.push(("variance", "Дисперсия (выборочная)", show(&variance)));
        rows.push(("stdev", "Ср. квадратичное отклонение (выборочное)", show(&variance.sqrt(PREC)?)));
    }
    let mut data = json!({"count": len});
    let (mut text, mut table) = (format!("Количество: {len}"), vec![vec![json!("Количество"), json!(len)]]);
    for (key, label, value) in rows {
        text += &format!("\n{label}: {value}");
        table.push(vec![json!(label), json!(value)]);
        data[key] = value.into();
    }
    data["mode"] = modes.into();
    Ok(Out::text(text).table(&["Показатель", "Значение"], table).data(data))
}

// ---- проценты и кредит -------------------------------------------------------------------------------------------

fn percent(a: &A) -> Res {
    let read = |k: &str| {
        let s = a.json(k).map_or("0".into(), py_str);
        Dec::parse(&s).map_err(failed)
    };
    let (sum, rate, second) = (read("a")?, read("p")?, read("b")?);
    let mode = a.str("mode");
    if mode == "change" && sum.is_zero() {
        return Err("Первое значение («было») не должно быть нулём".into());
    }
    let n = a.int("n").unwrap_or(12);
    money(mode, &sum, &rate, &second, n, a.bool("inside")).map_err(failed)
}

fn money(mode: &str, a: &Dec, p: &Dec, b: &Dec, n: i64, inside: bool) -> Result<Out, Fail> {
    const PREC: i64 = 40;
    let round = |v: &Dec| v.quantize(-2, true, PREC);
    let cents = |v: &Dec| round(v).map(|v| v.plain());
    let hundred = Dec::int(100);
    let (text, data): (String, Value) = match mode {
        "percent" => {
            let part = cents(&a.mul(p, PREC)?.div(&hundred, PREC)?)?;
            let (p, a) = (show(p), show(a));
            (format!("{p}% от {a} = {part}"), json!({"part": part, "percent": p, "of": a}))
        }
        "nds" => {
            let by = if inside { hundred.add(p, PREC)? } else { hundred };
            let tax = a.mul(p, PREC)?.div(&by, PREC)?;
            let total = if inside { a.clone() } else { a.add(&tax, PREC)? };
            let (tax, total, a, p) = (cents(&tax)?, cents(&total)?, show(a), show(p));
            let text = format!("Сумма {a}, ставка {p}%: НДС = {tax}, итого {total}");
            (text, json!({"nds": tax, "total": total, "base": a, "rate": p}))
        }
        "change" => {
            let diff = b.sub(a, PREC)?;
            let change = diff.div(a, PREC)?.mul(&hundred, PREC)?;
            let sign = if change.is_neg() { "" } else { "+" };
            let (change, diff) = (show(&change), show(&diff));
            let text = format!("С {} до {}: изменение {sign}{change}% ({sign}{diff})", show(a), show(b));
            (text, json!({"change_percent": change, "change_abs": diff}))
        }
        _ => {
            let i = p.div(&hundred, PREC)?;
            let one = Dec::int(1);
            let periods = Dec::int(n);
            let payment = if i.is_zero() {
                a.div(&periods, PREC)?
            } else {
                let factor = one.sub(&one.add(&i, PREC)?.pow(-n, PREC)?, PREC)?;
                a.mul(&i, PREC)?.div(&factor, PREC)?
            };
            let payment = round(&payment)?;
            let total = payment.mul(&periods, PREC)?;
            let (over, payment, total) = (cents(&total.sub(a, PREC)?)?, payment.plain(), cents(&total)?);
            let text = format!(
                "Аннуитетный платёж: {payment} за период; периодов: {n}; всего к выплате: {total}; переплата: {over}"
            );
            (text, json!({"payment": payment, "periods": n, "total": total, "overpay": over}))
        }
    };
    Ok(Out::text(text).data(data))
}

// ---- системы счисления -------------------------------------------------------------------------------------------

fn base(a: &A) -> Res {
    let value = uni::strip(a.str("value"));
    let (from, to) = (a.int("from_base").unwrap_or(10) as u32, a.int("to_base").unwrap_or(16) as u32);
    if value.is_empty() {
        return Err("Введите число для перевода".into());
    }
    let n = uni::int(value, from).ok_or_else(|| {
        format!(
            "«{}» — не целое число в системе с основанием {from} (допустимы цифры 0–9 и буквы a–z; дробная часть не \
             поддерживается)",
            crate::py::clip(value, 40)
        )
    })?;
    let out = n.to_str_radix(to);
    Ok(Out::text(format!("{value} (основание {from}) = {out} (основание {to})"))
        .data(json!({"value": out, "base": to, "from_base": from})))
}
