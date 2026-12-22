//! Дата и время UTC по правилам `datetime` из Python 3.12.

use chrono::{DateTime, Datelike, NaiveDate, SecondsFormat, TimeDelta, Utc};

/// `datetime.fromtimestamp(t, utc)`. На Windows Python принимает не все годы — пределы сохранены.
pub fn from_unix(t: f64) -> Option<DateTime<Utc>> {
    if !t.is_finite() || t.abs() > 1e15 {
        return None;
    }
    let (mut secs, mut micros) = (t.trunc() as i64, (t.fract() * 1e6).round_ties_even() as i64);
    if micros >= 1_000_000 {
        (secs, micros) = (secs + 1, micros - 1_000_000);
    } else if micros < 0 {
        (secs, micros) = (secs - 1, micros + 1_000_000);
    }
    let range = if cfg!(windows) { -43_200..=32_536_850_399 } else { -62_135_596_800..=253_402_300_799 };
    range.contains(&secs).then(|| DateTime::from_timestamp(secs, micros as u32 * 1000))?
}

/// `isoformat()` с `Z` вместо `+00:00`.
pub fn iso(t: &DateTime<Utc>) -> String {
    let whole = t.timestamp_subsec_micros() == 0;
    t.to_rfc3339_opts(if whole { SecondsFormat::Secs } else { SecondsFormat::Micros }, true)
}

/// `datetime.timestamp()`: ближайшее дробное число к точному значению.
pub fn unix(t: &DateTime<Utc>) -> f64 {
    let micros = t.timestamp_micros();
    let sign = if micros < 0 { "-" } else { "" };
    let micros = micros.unsigned_abs();
    format!("{sign}{}.{:06}", micros / 1_000_000, micros % 1_000_000).parse().unwrap_or(0.0)
}

/// Чтение строки с нулём за концом, как в C.
struct Text<'a>(&'a [u8]);

impl Text<'_> {
    fn at(&self, i: usize) -> u8 {
        self.0.get(i).copied().unwrap_or(0)
    }

    fn digits(&self, p: &mut usize, n: usize) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            let c = self.at(*p);
            if !c.is_ascii_digit() {
                return None;
            }
            v = v * 10 + u32::from(c - b'0');
            *p += 1;
        }
        Some(v)
    }

    /// Где кончается дата: разделителем может быть любой знак.
    fn date_end(&self) -> usize {
        let len = self.0.len();
        let digit = |i: usize| self.at(i).is_ascii_digit();
        if len == 7 {
            return 7;
        }
        if self.at(4) == b'-' {
            if self.at(5) != b'W' {
                return 10;
            }
            // YYYY-Www-D или YYYY-Www и дефис-разделитель
            return if len > 8 && self.at(8) == b'-' && !(len > 10 && digit(10)) { 10 } else { 8 };
        }
        if self.at(4) == b'W' {
            let end = (7..len).find(|i| !digit(*i)).unwrap_or(len);
            return if end < 9 { end } else { 8 - end % 2 };
        }
        8
    }

    fn date(&self, end: usize) -> Option<NaiveDate> {
        let mut p = 0;
        let year = self.digits(&mut p, 4)? as i32;
        let dash = self.at(p) == b'-';
        p += dash as usize;
        let skip_dash = |p: &mut usize| {
            let good = !dash || self.at(*p) == b'-';
            *p += dash as usize;
            good.then_some(())
        };
        if self.at(p) == b'W' {
            p += 1;
            let week = self.digits(&mut p, 2)?;
            let mut day = 1;
            if p < end {
                skip_dash(&mut p)?;
                day = self.digits(&mut p, 1)?;
            }
            let day = day.checked_sub(1).filter(|d| *d < 7)?;
            return NaiveDate::from_isoywd_opt(year, week, chrono::Weekday::try_from(day as u8).ok()?)
                .filter(|d| year > 0 && (1..=9999).contains(&d.year()));
        }
        let month = self.digits(&mut p, 2)?;
        skip_dash(&mut p)?;
        let day = self.digits(&mut p, 2)?;
        NaiveDate::from_ymd_opt(year, month, day).filter(|_| year > 0)
    }

    /// ЧЧ, ММ, СС и микросекунды; последнее — осталось ли что-то после них.
    fn time(&self, mut p: usize, end: usize) -> Option<([u32; 4], bool)> {
        let mut v = [0; 4];
        let mut colons = true;
        for (i, x) in v.iter_mut().take(3).enumerate() {
            *x = self.digits(&mut p, 2)?;
            let c = self.at(p);
            p += 1;
            if i == 0 {
                colons = c == b':';
            }
            if p >= end {
                return Some((v, c != 0));
            }
            match c {
                b':' if colons => {}
                b'.' | b',' => break,
                _ if !colons => p -= 1,
                _ => return None,
            }
        }
        let n = (end - p).min(6);
        v[3] = self.digits(&mut p, n)? * 10u32.pow(6 - n as u32);
        while self.at(p).is_ascii_digit() {
            p += 1;
        }
        Some((v, self.at(p) != 0))
    }
}

/// `datetime.fromisoformat`, приведённое к UTC; без зоны время считается UTC.
pub fn parse_iso(s: &str) -> Option<DateTime<Utc>> {
    let t = Text(s.as_bytes());
    let len = s.len();
    if len < 7 {
        return None;
    }
    let mut p = t.date_end();
    let date = t.date(p)?;
    if len <= p {
        return Some(date.and_hms_opt(0, 0, 0)?.and_utc());
    }
    p += match t.at(p) {
        c if c & 0x80 == 0 => 1,
        c if c & 0xf0 == 0xe0 => 3,
        c if c & 0xf0 == 0xf0 => 4,
        _ => 2,
    };
    let zone = (p + 1..len).find(|i| matches!(t.at(*i), b'+' | b'-' | b'Z'));
    let zone = if matches!(t.at(p), b'+' | b'-' | b'Z') { p } else { zone.unwrap_or(len.max(p + 1)) };
    let ([h, m, s, us], more) = t.time(p, zone)?;
    let mut offset = TimeDelta::zero();
    if zone >= len {
        if more {
            return None;
        }
    } else if t.at(zone) == b'Z' {
        if zone + 1 != len {
            return None;
        }
    } else {
        let ([h, m, s, us], more) = t.time(zone + 1, len)?;
        let all = TimeDelta::microseconds(i64::from(h * 3600 + m * 60 + s) * 1_000_000 + i64::from(us));
        if more || all >= TimeDelta::days(1) {
            return None;
        }
        offset = if t.at(zone) == b'-' { -all } else { all };
    }
    let moment = date.and_hms_micro_opt(h, m, s, us).filter(|_| s < 60)?.and_utc() - offset;
    (1..=9999).contains(&moment.year()).then_some(moment)
}
