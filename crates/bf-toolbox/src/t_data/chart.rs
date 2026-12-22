//! Диаграммы SVG: столбчатая, линейная, круговая. Вид чисел — как у форматирования Python, до знака.

use std::f64::consts::PI;

use bf_proto::pyjson::py_float_repr;

use super::dec::{Dec, PREC};

const PALETTE: [&str; 10] = [
    "#4e79a7", "#f28e2b", "#e15759", "#76b7b2", "#59a14f", "#edc948", "#b07aa1", "#ff9da7", "#9c755f", "#bab0ac",
];

pub type Item = (String, Dec);

/// Координата: целые и дробные числа Python печатает по-разному («388» и «388.0»).
#[derive(Clone, Copy)]
enum N {
    I(i64),
    F(f64),
}

impl std::ops::Add<i64> for N {
    type Output = N;
    fn add(self, n: i64) -> N {
        match self {
            N::I(a) => N::I(a + n),
            N::F(a) => N::F(a + n as f64),
        }
    }
}

impl std::fmt::Display for N {
    /// `str(round(x, 2))`.
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            N::I(n) => write!(f, "{n}"),
            N::F(x) => f.write_str(&py_float_repr(format!("{x:.2}").parse().unwrap_or(*x))),
        }
    }
}

struct Style {
    size: u32,
    fill: &'static str,
    anchor: &'static str,
    weight: &'static str,
}

const LABEL: Style = Style { size: 13, fill: "#333", anchor: "start", weight: "normal" };
const TITLE: Style = Style { size: 18, weight: "bold", ..LABEL };
const VALUE: Style = Style { size: 12, fill: "#777", ..LABEL };

fn text(x: N, y: N, content: &str, s: &Style) -> String {
    let content = content.replace('&', "&amp;").replace('>', "&gt;").replace('<', "&lt;");
    format!(
        "<text x=\"{x}\" y=\"{y}\" font-family=\"Segoe UI, Arial, sans-serif\" font-size=\"{}\" text-anchor=\"{}\" \
         fill=\"{}\" font-weight=\"{}\">{content}</text>",
        s.size, s.anchor, s.fill, s.weight
    )
}

fn title_line(title: &str, y: i64) -> Vec<String> {
    if title.is_empty() {
        vec![]
    } else {
        vec![text(N::I(12), N::I(y), title, &TITLE)]
    }
}

fn num_label(value: &Dec) -> String {
    let s = value.fixed();
    if s.contains('.') {
        return s.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    s
}

type Picture = (i64, i64, Vec<String>);

fn bar(title: &str, items: &[Item]) -> Picture {
    let negatives = items.iter().any(|(_, v)| v.is_negative());
    let (row_h, bar_w) = (34, 520.0);
    let top = if title.is_empty() { 24 } else { 64 };
    let height = top + items.len() as i64 * row_h + 16;
    let origin = 230 + if negatives { 150 } else { 0 };
    let peak = items.iter().map(|(_, v)| v.abs()).max().map_or(1.0, |p| p.to_f64());
    let mut out = title_line(title, 34);
    out.push(format!(
        "<line x1=\"{origin}\" y1=\"{}\" x2=\"{origin}\" y2=\"{}\" stroke=\"#bbb\"/>",
        top - 6,
        height - 10
    ));
    for (i, (label, value)) in items.iter().enumerate() {
        let y = top + i as i64 * row_h;
        let length = if peak == 0.0 { 0.0 } else { value.abs().to_f64() / peak * bar_w };
        // max(length, 1): единица побеждает только большее, иначе число остаётся дробным
        let (width, edge) = if length >= 1.0 { (length, N::F(length)) } else { (1.0, N::I(1)) };
        if value.is_negative() {
            let left = match edge {
                N::F(l) => N::F(origin as f64 - l),
                N::I(l) => N::I(origin - l),
            };
            out.push(format!(
                "<rect x=\"{:.1}\" y=\"{}\" width=\"{width:.1}\" height=\"22\" fill=\"#e15759\"/>",
                origin as f64 - width,
                y + 6
            ));
            let style = Style { anchor: "end", ..VALUE };
            out.push(text(left + -8, N::I(y + 21), &num_label(value), &style));
        } else {
            out.push(format!(
                "<rect x=\"{origin}\" y=\"{}\" width=\"{width:.1}\" height=\"22\" fill=\"#4e79a7\"/>",
                y + 6
            ));
            out.push(text(edge + origin + 8, N::I(y + 21), &num_label(value), &VALUE));
        }
        out.push(text(N::I(12), N::I(y + 21), label, &LABEL));
    }
    (900, height, out)
}

fn line(title: &str, items: &[Item]) -> Picture {
    let (x0, x1, top, bottom) = (70.0, 880.0, 56.0, 400.0);
    let mut low = items.iter().map(|(_, v)| v).min().cloned().expect("строки есть");
    let mut high = items.iter().map(|(_, v)| v).max().cloned().expect("строки есть");
    // у равных чисел Python берёт первое по порядку, а max в Rust — последнее
    if let Some((_, first)) = items.iter().find(|(_, v)| *v == high) {
        high = first.clone();
    }
    if low == high {
        let one = Dec::parse("1").expect("число");
        let pad = if low.is_zero() { one } else { low.abs() };
        (low, high) = (low.sub(&pad), high.add(&pad, PREC));
    }
    let range = high.sub(&low);
    let span = range.to_f64();
    let mut out = title_line(title, 30);
    for frac in ["0.0", "0.25", "0.5", "0.75", "1.0"] {
        let part = Dec::parse(frac).expect("число");
        let y = bottom - part.to_f64() * (bottom - top);
        let tick = high.sub(&range.mul(&part));
        out.push(format!("<line x1=\"{x0}\" y1=\"{y:.1}\" x2=\"{x1}\" y2=\"{y:.1}\" stroke=\"#e6e6e6\"/>"));
        out.push(text(N::I(60), N::F(y + 4.0), &num_label(&tick), &Style { anchor: "end", ..VALUE }));
    }
    let count = items.len();
    let place = |i: usize| x0 + (x1 - x0) * i as f64 / (count - 1).max(1) as f64;
    let (mut points, mut dots) = (vec![], vec![]);
    for (i, (_, value)) in items.iter().enumerate() {
        let (x, y) = (place(i), bottom - value.sub(&low).to_f64() / span * (bottom - top));
        points.push(format!("{x:.1},{y:.1}"));
        dots.push(format!("<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"3.5\" fill=\"#4e79a7\"/>"));
    }
    out.push(format!(
        "<polyline points=\"{}\" fill=\"none\" stroke=\"#4e79a7\" stroke-width=\"2.5\"/>",
        points.join(" ")
    ));
    out.extend(dots);
    let style = Style { size: 11, anchor: "middle", ..VALUE };
    for i in (0..count).step_by(count.div_ceil(12).max(1)) {
        out.push(text(N::F(place(i)), N::I(422), &crate::py::clip(&items[i].0, 12), &style));
    }
    (920, 470, out)
}

fn pie(title: &str, items: &[Item]) -> Picture {
    let (cx, cy, radius, legend_x, row_h) = (210, 210, 150, 430, 26);
    let top = if title.is_empty() { 30 } else { 70 };
    let height = (cy * 2 + 40).max(top + items.len() as i64 * row_h + 20);
    let zero = Dec::parse("0").expect("число");
    let hundred = Dec::parse("100").expect("число");
    let total = items.iter().fold(zero, |sum, (_, v)| sum.add(v, PREC));
    let mut out = title_line(title, 34);
    let mut angle = -PI / 2.0;
    for (i, (label, value)) in items.iter().enumerate() {
        let share = value.to_f64() / total.to_f64();
        let end = angle + share * 2.0 * PI;
        let color = PALETTE[i % PALETTE.len()];
        if share >= 0.99999 {
            out.push(format!("<circle cx=\"{cx}\" cy=\"{cy}\" r=\"{radius}\" fill=\"{color}\"/>"));
        } else if share > 0.0005 {
            let point = |a: f64| (cx as f64 + radius as f64 * a.cos(), cy as f64 + radius as f64 * a.sin());
            let ((x1, y1), (x2, y2)) = (point(angle), point(end));
            let large = i32::from(share > 0.5);
            out.push(format!(
                "<path d=\"M {cx} {cy} L {x1:.1} {y1:.1} A {radius} {radius} 0 {large} 1 {x2:.1} {y2:.1} Z\" \
                 fill=\"{color}\"/>"
            ));
        }
        let percent = value.div(&total).mul(&hundred).tenths();
        let y = top + i as i64 * row_h;
        out.push(format!("<rect x=\"{legend_x}\" y=\"{y}\" width=\"14\" height=\"14\" fill=\"{color}\"/>"));
        let legend = format!("{label} — {} ({}%)", num_label(value), percent.fixed());
        out.push(text(N::I(legend_x + 24), N::I(y + 12), &legend, &LABEL));
        angle = end;
    }
    (900, height, out)
}

/// Документ SVG; `items` не пуст, для круговой — с положительной суммой.
pub fn svg(kind: &str, title: &str, items: &[Item]) -> String {
    let (width, height, inner) = match kind {
        "line" => line(title, items),
        "pie" => pie(title, items),
        _ => bar(title, items),
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" \
         height=\"{height}\" viewBox=\"0 0 {width} {height}\">\n<rect x=\"0\" y=\"0\" width=\"{width}\" \
         height=\"{height}\" fill=\"white\"/>\n{}\n</svg>\n",
        inner.join("\n")
    )
}
