//! Текст JSON ровно как у Python `json.dumps(value, ensure_ascii=False[, indent=N])`.
//!
//! От этих байтов зависит цепочка журнала безопасности (HMAC считается по тексту строки) и вид файлов
//! состояния, которые пишет Python (`secrets.json` — `indent=2`, `lockout.json` — `indent=1`).
//!
//! Отличия от `serde_json`: разделители `", "` и `": "`, дробные числа в записи `repr(float)`
//! (`1e+16`, `1.5e-05`). Порядок ключей — порядок вставки (`serde_json` собран с `preserve_order`).
//! Вне контракта: целые за пределами `i64`/`u64`, `NaN` и бесконечности, строки с одиночными суррогатами.

use std::io;

use serde::Serialize;
use serde_json::ser::{Formatter, Serializer};
use serde_json::Value;

/// `json.dumps(value, ensure_ascii=False)`.
pub fn to_string<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<String> {
    render(value, None)
}

/// `json.dumps(value, ensure_ascii=False, indent=indent)`.
pub fn to_string_indent<T: Serialize + ?Sized>(
    value: &T,
    indent: usize,
) -> serde_json::Result<String> {
    render(value, Some(indent))
}

/// `json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)` — канонический вид:
/// ключи объектов на всех уровнях по порядку кодовых точек, без пробелов. Им подписывается манифест выпуска.
pub fn to_canonical<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<String> {
    let mut value = serde_json::to_value(value)?;
    sort_keys(&mut value);
    write(&value, None, true)
}

fn sort_keys(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.sort_keys(); // строки Rust сравниваются по байтам UTF-8 — это порядок кодовых точек, как у Python
            map.values_mut().for_each(sort_keys);
        }
        Value::Array(items) => items.iter_mut().for_each(sort_keys),
        _ => {}
    }
}

fn render<T: Serialize + ?Sized>(value: &T, indent: Option<usize>) -> serde_json::Result<String> {
    write(value, indent, false)
}

fn write<T: Serialize + ?Sized>(
    value: &T,
    indent: Option<usize>,
    tight: bool,
) -> serde_json::Result<String> {
    let mut out = Vec::with_capacity(128);
    let mut ser = Serializer::with_formatter(
        &mut out,
        PyFormatter {
            indent,
            depth: 0,
            has_value: false,
            tight,
        },
    );
    value.serialize(&mut ser)?;
    Ok(String::from_utf8(out).expect("serde_json пишет UTF-8"))
}

struct PyFormatter {
    indent: Option<usize>,
    depth: usize,
    has_value: bool,
    /// Разделители без пробелов: `,` и `:`.
    tight: bool,
}

impl PyFormatter {
    fn newline<W: ?Sized + io::Write>(&self, w: &mut W) -> io::Result<()> {
        if let Some(n) = self.indent {
            w.write_all(b"\n")?;
            for _ in 0..self.depth * n {
                w.write_all(b" ")?;
            }
        }
        Ok(())
    }

    fn open<W: ?Sized + io::Write>(&mut self, w: &mut W, bracket: &[u8]) -> io::Result<()> {
        self.depth += 1;
        self.has_value = false;
        w.write_all(bracket)
    }

    fn close<W: ?Sized + io::Write>(&mut self, w: &mut W, bracket: &[u8]) -> io::Result<()> {
        self.depth -= 1;
        if self.has_value {
            self.newline(w)?;
        }
        w.write_all(bracket)
    }

    fn item<W: ?Sized + io::Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if !first {
            w.write_all(if self.indent.is_some() || self.tight {
                b","
            } else {
                b", "
            })?;
        }
        self.newline(w)
    }
}

impl Formatter for PyFormatter {
    fn begin_array<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.open(w, b"[")
    }

    fn end_array<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.close(w, b"]")
    }

    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.item(w, first)
    }

    fn end_array_value<W: ?Sized + io::Write>(&mut self, _w: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }

    fn begin_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.open(w, b"{")
    }

    fn end_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.close(w, b"}")
    }

    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.item(w, first)
    }

    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(if self.tight { b":" } else { b": " })
    }

    fn end_object_value<W: ?Sized + io::Write>(&mut self, _w: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }

    fn write_f64<W: ?Sized + io::Write>(&mut self, w: &mut W, value: f64) -> io::Result<()> {
        w.write_all(py_float_repr(value).as_bytes())
    }

    fn write_f32<W: ?Sized + io::Write>(&mut self, w: &mut W, value: f32) -> io::Result<()> {
        w.write_all(py_float_repr(f64::from(value)).as_bytes())
    }
}

/// `repr(float)` Python: кратчайшая запись, которая читается обратно в то же число; показатель степени —
/// при порядке меньше −4 или от 16 и выше, со знаком и минимум двумя цифрами.
pub fn py_float_repr(value: f64) -> String {
    let sci = format!("{value:e}"); // кратчайшие цифры: "1.2345e16", "-0e0", "5e-324"
    let (mantissa, exp) = sci.split_once('e').expect("запись с показателем степени");
    let exp: i32 = exp.parse().expect("показатель степени — целое");
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    if !(-4..16).contains(&exp) {
        let exp_sign = if exp < 0 { '-' } else { '+' };
        return format!("{sign}{mantissa}e{exp_sign}{:02}", exp.abs());
    }
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    if exp < 0 {
        return format!("{sign}0.{}{digits}", "0".repeat((-exp - 1) as usize));
    }
    let int_len = exp as usize + 1;
    if digits.len() <= int_len {
        format!("{sign}{digits}{}.0", "0".repeat(int_len - digits.len()))
    } else {
        format!("{sign}{}.{}", &digits[..int_len], &digits[int_len..])
    }
}
