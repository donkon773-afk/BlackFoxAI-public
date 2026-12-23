//! То, что программа помнит между запусками: язык, цвет и место окна. Строки «ключ=значение».
use std::{fmt::Write, path::Path};

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub lang: Option<String>,
    pub ground: (u8, u8, u8),
    pub on: (u8, u8, u8),
    pub pos: Option<(i32, i32)>,
    pub size: (u32, u32),
    pub max: bool,
}

impl Default for State {
    fn default() -> Self {
        Self { lang: None, ground: (0xf2, 0x71, 0x1c), on: (0x17, 0x12, 0x0d), pos: None, size: (1280, 860), max: false }
    }
}

pub fn rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let h = hex.strip_prefix('#').filter(|h| h.len() == 6 && h.is_ascii())?;
    let p = |i| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some((p(0)?, p(2)?, p(4)?))
}

impl State {
    /// Испорченные строки пропускаются: из-за файла настроек программа не должна не открыться.
    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
            match k {
                "lang" => s.lang = crate::pages::known(v).map(Into::into),
                "ground" => s.ground = rgb(v).unwrap_or(s.ground),
                "on" => s.on = rgb(v).unwrap_or(s.on),
                "max" => s.max = v == "1",
                "pos" => s.pos = pair(v),
                "size" => s.size = pair(v).filter(|(w, h)| *w >= 320 && *h >= 320).unwrap_or(s.size),
                _ => {}
            }
        }
        s
    }

    pub fn text(&self) -> String {
        let hex = |c: (u8, u8, u8)| format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2);
        let mut t = format!("ground={}\non={}\nsize={},{}\nmax={}\n", hex(self.ground), hex(self.on), self.size.0, self.size.1, self.max as u8);
        if let Some(l) = &self.lang {
            let _ = writeln!(t, "lang={l}");
        }
        if let Some((x, y)) = self.pos {
            let _ = writeln!(t, "pos={x},{y}");
        }
        t
    }

    pub fn load(file: &Path) -> Self {
        Self::parse(&std::fs::read_to_string(file).unwrap_or_default())
    }
}

fn pair<T: std::str::FromStr>(v: &str) -> Option<(T, T)> {
    let (a, b) = v.split_once(',')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_a_round_trip() {
        let s = State { lang: Some("uk".into()), ground: (1, 2, 255), on: (9, 9, 9), pos: Some((-1200, 40)), size: (900, 700), max: true };
        assert_eq!(State::parse(&s.text()), s);
    }

    #[test]
    fn broken_file_gives_defaults() {
        assert_eq!(State::parse("lang=de\nground=#zzzzzz\nsize=1,1\npos=a,b\nмусор"), State::default());
        assert_eq!(rgb("#ффф"), None);
    }
}
