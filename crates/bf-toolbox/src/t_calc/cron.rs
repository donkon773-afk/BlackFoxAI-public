//! Расписание cron: разбор пяти полей, объяснение и ближайшие запуски.

use std::collections::BTreeSet;

use chrono::{Datelike, Days, Local, NaiveDateTime, Timelike};
use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive};
use serde_json::json;

use super::DAYS;
use crate::t_text::uni;
use crate::{Out, Res};

const MONTHS: [(&str, &str); 12] = [
    ("янв", "jan"), ("фев", "feb"), ("мар", "mar"), ("апр", "apr"), ("мая", "may"), ("июн", "jun"), ("июл", "jul"),
    ("авг", "aug"), ("сен", "sep"), ("окт", "oct"), ("ноя", "nov"), ("дек", "dec"),
];
const WEEK: [(&str, &str); 7] =
    [("вс", "sun"), ("пн", "mon"), ("вт", "tue"), ("ср", "wed"), ("чт", "thu"), ("пт", "fri"), ("сб", "sat")];

type Names = &'static [(&'static str, &'static str)];

struct Field {
    label: &'static str,
    lo: u32,
    hi: u32,
    names: Names,
}

impl Field {
    const fn new(label: &'static str, lo: u32, hi: u32, names: Names) -> Field {
        Field { label, lo, hi, names }
    }

    fn number(&self, token: &str) -> Result<BigInt, String> {
        let token = uni::strip(token).to_lowercase();
        if let Some(i) = self.names.iter().position(|n| n.0 == token || n.1 == token) {
            // месяцы считаются с 1, дни недели — с 0
            return Ok(BigInt::from(i as u32 + self.lo));
        }
        uni::int(&token, 10).ok_or_else(|| {
            let (label, lo, hi) = (self.label, self.lo, self.hi);
            format!("В поле «{label}» не знаю значения {}: нужны числа {lo}–{hi} или имена", uni::repr(&token))
        })
    }

    fn parse(&self, spec: &str) -> Result<BTreeSet<u32>, String> {
        let (label, lo, hi) = (self.label, BigInt::from(self.lo), BigInt::from(self.hi));
        let spec = uni::strip(spec).to_lowercase();
        if spec.is_empty() {
            return Err(format!("Поле «{label}» пустое"));
        }
        let mut values = BTreeSet::new();
        for part in spec.split(',').map(uni::strip) {
            if part.is_empty() {
                return Err(format!("Пустая часть в поле «{label}» (две запятые подряд?)"));
            }
            let (range, step) = part.split_once('/').map_or((part, None), |(r, s)| (r, Some(s)));
            let every = match step {
                None => BigInt::from(1),
                Some(s) => uni::int(s, 10)
                    .ok_or_else(|| format!("Шаг в поле «{label}» должен быть числом, а не {}", uni::repr(s)))?,
            };
            if !every.is_positive() {
                return Err(format!("Шаг в поле «{label}» должен быть положительным"));
            }
            let bare = range.trim_start_matches('-');
            let negative = !bare.is_empty() && bare.chars().all(uni::is_digit);
            let (start, end) = match range.split_once('-') {
                _ if matches!(range, "*" | "") => (lo.clone(), hi.clone()),
                Some((a, b)) if !negative => {
                    let (a, b) = (self.number(a)?, self.number(b)?);
                    if a > b {
                        return Err(format!("В поле «{label}» начало больше конца: {range}"));
                    }
                    (a, b)
                }
                _ => {
                    let v = self.number(range)?;
                    (v.clone(), if step.is_some() { hi.clone() } else { v })
                }
            };
            let mut v = start;
            while v <= end {
                match v.to_u32().filter(|n| (self.lo..=self.hi).contains(n)) {
                    Some(n) => values.insert(n),
                    None => return Err(format!("В поле «{label}» значение {v} вне диапазона {lo}–{hi}")),
                };
                v += &every;
            }
        }
        if values.is_empty() {
            return Err(format!("Поле «{label}» не задаёт ни одного значения"));
        }
        Ok(values)
    }

    fn full(&self, values: &BTreeSet<u32>) -> bool {
        values.len() as u32 == self.hi - self.lo + 1
    }

    fn explain(&self, values: &BTreeSet<u32>) -> String {
        let label = self.label;
        if self.full(values) {
            return format!("{label}: каждое значение");
        }
        let v: Vec<u32> = values.iter().copied().collect();
        if v.len() > 1 && v[0] == self.lo {
            let step = v[1] - v[0];
            if step > 1 && v.iter().copied().eq((self.lo..=self.hi).step_by(step as usize)) {
                return format!("{label}: каждые {step}, начиная с {}", self.lo);
            }
        }
        let show = |n: &u32| match self.names.get((n - self.lo) as usize) {
            Some(name) => name.0.to_string(),
            // минуты и часы — двумя цифрами
            None if self.lo == 0 => format!("{n:02}"),
            None => n.to_string(),
        };
        format!("{label}: {}", v.iter().map(show).collect::<Vec<_>>().join(", "))
    }
}

pub fn run(expression: &str) -> Res {
    at(expression, Local::now().naive_local())
}

fn at(expression: &str, now: NaiveDateTime) -> Res {
    const FIELDS: [Field; 5] = [
        Field::new("Минуты", 0, 59, &[]),
        Field::new("Часы", 0, 23, &[]),
        Field::new("День месяца", 1, 31, &[]),
        Field::new("Месяц", 1, 12, &MONTHS),
        Field::new("День недели", 0, 6, &WEEK),
    ];
    let parts: Vec<&str> = uni::split(expression).collect();
    if parts.len() != 5 {
        return Err("Cron-выражение — это ровно 5 полей: минуты часы день_месяца месяц день_недели. Пример: 30 9 * * \
                    1-5 — каждый будний день в 09:30"
            .into());
    }
    let mut sets = vec![];
    for (i, (field, part)) in FIELDS.iter().zip(parts).enumerate() {
        // воскресенье — и 0, и 7
        let wide = Field { hi: if i == 4 { 7 } else { field.hi }, ..*field };
        sets.push(wide.parse(part)?.into_iter().map(|v| if i == 4 { v % 7 } else { v }).collect::<BTreeSet<_>>());
    }
    let full: Vec<bool> = FIELDS.iter().zip(&sets).map(|(f, s)| f.full(s)).collect();
    let phrases: Vec<String> = FIELDS.iter().zip(&sets).map(|(f, s)| f.explain(s)).collect();
    let [minutes, hours, dom, month, dow] = &sets[..] else { unreachable!("полей ровно пять") };
    let head = match (hours.first(), minutes.first()) {
        (Some(h), Some(m)) if full[2..] == [true; 3] && hours.len() == 1 && minutes.len() == 1 => {
            format!("Каждый день в {h:02}:{m:02}")
        }
        _ => "Расписание по полям cron".into(),
    };
    let explain = format!("{head} — {}", phrases.join("; "));

    // дальше 8 лет не ищем: столько хватает и 29 февраля
    let mut runs = vec![];
    for day in (0..366 * 8).map_while(|n| now.date().checked_add_days(Days::new(n))) {
        let (by_date, by_week) =
            (dom.contains(&day.day()), dow.contains(&day.weekday().num_days_from_sunday()));
        // заданы и число, и день недели — хватает совпадения одного из них
        let fits = if full[2] || full[4] { by_date && by_week } else { by_date || by_week };
        if fits && month.contains(&day.month()) {
            let times = hours.iter().flat_map(|h| minutes.iter().filter_map(move |m| day.and_hms_opt(*h, *m, 0)));
            // запуск в текущую минуту уже идёт
            runs.extend(times.filter(|t| now.with_second(0).is_some_and(|now| *t > now)));
        }
        if runs.len() >= 5 {
            break;
        }
    }
    runs.truncate(5);
    let shown: Vec<String> = runs.iter().map(|r| r.format("%Y-%m-%d %H:%M").to_string()).collect();
    let mut lines = vec![
        format!("Выражение: {}", uni::strip(expression)),
        String::new(),
        explain.clone(),
        String::new(),
        "Ближайшие 5 запусков:".into(),
    ];
    if runs.is_empty() {
        lines.push("В ближайшие 8 лет запусков нет — проверьте поля (например, 31 февраля)".into());
    }
    let day_name = |r: &NaiveDateTime| DAYS[r.weekday().num_days_from_monday() as usize];
    lines.extend(runs.iter().zip(&shown).map(|(r, s)| format!("{s} ({})", day_name(r))));
    Ok(Out::text(lines.join("\n"))
        .table(&["Ближайший запуск"], shown.iter().map(|s| vec![json!(s)]).collect())
        .data(json!({"next": shown, "explain": explain})))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ожидания сняты с Python при том же «сейчас»: 2026-12-22 09:30:45.
    #[test]
    #[rustfmt::skip]
    fn next_runs() {
        let now = chrono::NaiveDate::from_ymd_opt(2026, 12, 22).and_then(|d| d.and_hms_opt(9, 30, 45)).unwrap();
        let cases: [(&str, &[&str]); 5] = [
            ("30 9 * * 1-5", &["2026-12-23 09:30", "2026-12-24 09:30", "2026-12-25 09:30", "2026-12-28 09:30", "2026-12-29 09:30"]),
            ("30 9 * * *", &["2026-12-23 09:30", "2026-12-24 09:30", "2026-12-25 09:30", "2026-12-26 09:30", "2026-12-27 09:30"]),
            ("*/20 9 13 * пт", &["2026-12-25 09:00", "2026-12-25 09:20", "2026-12-25 09:40", "2027-01-01 09:00", "2027-01-01 09:20"]),
            ("0 12 29 2 *", &["2028-02-29 12:00", "2032-02-29 12:00"]),
            ("5 0 1 1,июл *", &["2027-01-01 00:05", "2027-07-01 00:05", "2028-01-01 00:05", "2028-07-01 00:05", "2029-01-01 00:05"]),
        ];
        for (expression, want) in cases {
            assert_eq!(at(expression, now).unwrap().data["next"], json!(want), "{expression}");
        }
    }
}
