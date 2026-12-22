//! Выражения Python: дерево и обратная запись в текст, как `ast.unparse` из CPython 3.12.

use unicode_general_category::{get_general_category, GeneralCategory as G};

pub type B = Box<Expr>;

/// Прибавка к кодам знаков, которые печатаются без изменений: имена Unicode из `\N{имя}` не расшифровываются.
pub const RAW: u32 = 0x20_0000;

/// Выражение с местом в коде: номера первой и последней лексемы.
pub struct Expr {
    pub e: E,
    pub t0: usize,
    pub t1: usize,
    /// Высота поддерева: предел вложенности, как у CPython.
    pub height: u32,
}

pub enum Const {
    None,
    True,
    False,
    Ellipsis,
    /// Десятичная запись; `None` — число длиннее предела `sys.set_int_max_str_digits`.
    Int(Option<String>),
    Float(f64),
    Imag(f64),
    /// Кодовые точки: в строке Python бывают одиночные суррогаты. Запись `\N{имя}` хранится как есть, см. `RAW`.
    Str(Vec<u32>, bool),
    Bytes(Vec<u8>),
}

pub enum FPart {
    Lit(Vec<u32>),
    Field { value: B, conv: Option<char>, spec: Option<Vec<FPart>> },
}

pub struct Comp {
    pub is_async: bool,
    pub target: Expr,
    pub iter: Expr,
    pub ifs: Vec<Expr>,
}

pub struct Param {
    pub name: String,
    pub ann: Option<Expr>,
    pub default: Option<Expr>,
}

#[derive(Default)]
pub struct Params {
    pub posonly: Vec<Param>,
    pub args: Vec<Param>,
    pub vararg: Option<Param>,
    pub kwonly: Vec<Param>,
    pub kwarg: Option<Param>,
}

pub enum E {
    Name(String),
    Const(Const),
    Joined(Vec<FPart>),
    Walrus(B, B),
    /// `and` — истина, `or` — ложь.
    Bool(bool, Vec<Expr>),
    Bin(&'static str, B, B),
    Unary(&'static str, B),
    Lambda(Box<Params>, B),
    IfExp { body: B, test: B, orelse: B },
    /// Ключ `None` — распаковка `**`.
    Dict(Vec<(Option<Expr>, Expr)>),
    Set(Vec<Expr>),
    List(Vec<Expr>),
    Tuple(Vec<Expr>),
    ListComp(B, Vec<Comp>),
    SetComp(B, Vec<Comp>),
    GenExp(B, Vec<Comp>),
    DictComp(B, B, Vec<Comp>),
    Await(B),
    Yield(Option<B>),
    YieldFrom(B),
    Compare(B, Vec<(&'static str, Expr)>),
    Call(B, Vec<Expr>, Vec<(Option<String>, Expr)>),
    Attr(B, String),
    Sub(B, B),
    Starred(B),
    Slice(Option<B>, Option<B>, Option<B>),
    /// Уже разобранное выражение без содержимого: название и слабее ли оно `|`.
    Stub(&'static str, bool),
}

impl Expr {
    /// Копия, которой хватает для проверки целей присваивания и текстов ошибок.
    pub fn skeleton(&self) -> Expr {
        let list = |v: &[Expr]| v.iter().map(Expr::skeleton).collect();
        let e = match &self.e {
            E::Name(n) => E::Name(n.clone()),
            E::List(v) => E::List(list(v)),
            E::Tuple(v) => E::Tuple(list(v)),
            E::Starred(a) => E::Starred(Box::new(a.skeleton())),
            E::Compare(a, v) => {
                let name = |x: &Expr| Expr { e: E::Name(String::new()), t0: x.t0, t1: x.t1, height: 1 };
                E::Compare(Box::new(a.skeleton()), v.iter().take(1).map(|(op, x)| (*op, name(x))).collect())
            }
            other => E::Stub(other.kind(), other.loose()),
        };
        Expr { e, t0: self.t0, t1: self.t1, height: self.height }
    }
}

impl E {
    /// Связывает слабее, чем `|`.
    pub fn loose(&self) -> bool {
        match self {
            E::Compare(..) | E::Bool(..) | E::Unary("not", _) | E::IfExp { .. } | E::Lambda(..) | E::Walrus(..) => true,
            E::Stub(_, loose) => *loose,
            _ => false,
        }
    }

    /// Высота дерева с этим узлом в корне.
    pub fn height(&self) -> u32 {
        let list = |v: &[Expr]| v.iter().map(|x| x.height).max().unwrap_or(0);
        let comps = |v: &[Comp]| v.iter().map(|c| c.target.height.max(c.iter.height).max(list(&c.ifs)) + 1).max().unwrap_or(0);
        fn parts(v: &[FPart]) -> u32 {
            let one = |p: &FPart| match p {
                FPart::Lit(_) => 1,
                FPart::Field { value, spec, .. } => value.height.max(spec.as_ref().map_or(0, |s| parts(s))) + 1,
            };
            v.iter().map(one).max().unwrap_or(0)
        }
        1 + match self {
            E::Name(_) | E::Const(_) | E::Stub(..) => 0,
            E::Joined(v) => parts(v),
            E::Walrus(a, b) | E::Bin(_, a, b) | E::Sub(a, b) => a.height.max(b.height),
            E::Bool(_, v) | E::Set(v) | E::List(v) | E::Tuple(v) => list(v),
            E::Unary(_, a) | E::Await(a) | E::YieldFrom(a) | E::Attr(a, _) | E::Starred(a) => a.height,
            E::Lambda(p, b) => {
                let all = p.posonly.iter().chain(&p.args).chain(&p.vararg).chain(&p.kwonly).chain(&p.kwarg);
                all.flat_map(|x| x.ann.iter().chain(&x.default)).map(|x| x.height + 1).max().unwrap_or(0).max(b.height)
            }
            E::IfExp { body, test, orelse } => body.height.max(test.height).max(orelse.height),
            E::Dict(v) => v.iter().map(|(k, v)| k.as_ref().map_or(0, |k| k.height).max(v.height)).max().unwrap_or(0),
            E::ListComp(a, c) | E::SetComp(a, c) | E::GenExp(a, c) => a.height.max(comps(c)),
            E::DictComp(a, b, c) => a.height.max(b.height).max(comps(c)),
            E::Yield(a) => a.as_ref().map_or(0, |a| a.height),
            E::Compare(a, v) => a.height.max(v.iter().map(|(_, x)| x.height).max().unwrap_or(0)),
            E::Call(f, a, k) => f.height.max(list(a)).max(k.iter().map(|(_, x)| x.height + 1).max().unwrap_or(0)),
            E::Slice(a, b, c) => [a, b, c].into_iter().flatten().map(|x| x.height).max().unwrap_or(0),
        }
    }

    /// `_PyPegen_get_expr_name`.
    pub fn kind(&self) -> &'static str {
        match self {
            E::Attr(..) => "attribute",
            E::Sub(..) => "subscript",
            E::Starred(_) => "starred",
            E::Name(_) => "name",
            E::List(_) => "list",
            E::Tuple(_) => "tuple",
            E::Lambda(..) => "lambda",
            E::Call(..) => "function call",
            E::Bool(..) | E::Bin(..) | E::Unary(..) => "expression",
            E::GenExp(..) => "generator expression",
            E::Yield(_) | E::YieldFrom(_) => "yield expression",
            E::Await(_) => "await expression",
            E::ListComp(..) => "list comprehension",
            E::SetComp(..) => "set comprehension",
            E::DictComp(..) => "dict comprehension",
            E::Dict(_) => "dict literal",
            E::Set(_) => "set display",
            E::Joined(_) => "f-string expression",
            E::Const(Const::None) => "None",
            E::Const(Const::True) => "True",
            E::Const(Const::False) => "False",
            E::Const(Const::Ellipsis) => "ellipsis",
            E::Const(_) => "literal",
            E::Compare(..) => "comparison",
            E::IfExp { .. } => "conditional expression",
            E::Walrus(..) => "named expression",
            E::Slice(..) => "slice",
            E::Stub(kind, _) => kind,
        }
    }
}

// ---- запись в текст ------------------------------------------------------------------------------------------------

const TUPLE: u8 = 2;
const YIELD: u8 = 3;
const TEST: u8 = 4;
const OR: u8 = 5;
const NOT: u8 = 7;
const CMP: u8 = 8;
const EXPR: u8 = 9;
const FACTOR: u8 = 15;
const POWER: u8 = 16;
const AWAIT: u8 = 17;
const ATOM: u8 = 18;

/// Глубже этого `ast.unparse` упирается в предел рекурсии, и вместо аргументов показывается «…».
const MAX_UNPARSE: u32 = 320;

fn printable(c: char) -> bool {
    c == ' '
        || !matches!(
            get_general_category(c),
            G::Control
                | G::Format
                | G::Surrogate
                | G::PrivateUse
                | G::Unassigned
                | G::LineSeparator
                | G::ParagraphSeparator
                | G::SpaceSeparator
        )
}

/// `str.isprintable` для кодовой точки (суррогаты не печатаются).
pub fn printable_cp(c: u32) -> bool {
    char::from_u32(c).is_some_and(printable)
}

fn escape(out: &mut String, c: u32) {
    match c {
        RAW.. => out.extend(char::from_u32(c - RAW)),
        9 => out.push_str("\\t"),
        10 => out.push_str("\\n"),
        13 => out.push_str("\\r"),
        92 => out.push_str("\\\\"),
        0..=0xff => out.push_str(&format!("\\x{c:02x}")),
        0x100..=0xffff => out.push_str(&format!("\\u{c:04x}")),
        _ => out.push_str(&format!("\\U{c:08x}")),
    }
}

/// `repr(str)` по кодовым точкам.
fn repr_cps(s: &[u32]) -> String {
    let has = |q: char| s.contains(&(q as u32));
    let q = if has('\'') && !has('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for &c in s {
        if c == q as u32 {
            out.push('\\');
            out.push(q);
        } else if c == 92 || !printable_cp(c) {
            escape(&mut out, c);
        } else {
            out.extend(char::from_u32(c));
        }
    }
    out.push(q);
    out
}

/// `repr(str)`.
pub fn repr(s: &str) -> String {
    repr_cps(&s.chars().map(|c| c as u32).collect::<Vec<_>>())
}

fn repr_bytes(b: &[u8]) -> String {
    let q = if b.contains(&b'\'') && !b.contains(&b'"') { b'"' } else { b'\'' };
    let mut out = format!("b{}", q as char);
    for &c in b {
        if c == q {
            out.push('\\');
            out.push(q as char);
        } else if c == b'\\' || !(32..127).contains(&c) {
            escape(&mut out, c.into());
        } else {
            out.push(c as char);
        }
    }
    out.push(q as char);
    out
}

fn float(v: f64) -> String {
    if v.is_infinite() {
        "1e309".into()
    } else {
        bf_proto::pyjson::py_float_repr(v)
    }
}

/// `ast.unparse(arguments)`.
pub fn params(p: &Params) -> String {
    let deep = |x: &Param| {
        [&x.ann, &x.default].into_iter().flatten().any(|e| e.height > MAX_UNPARSE || !fits(e))
    };
    let mut all = p.posonly.iter().chain(&p.args).chain(&p.vararg).chain(&p.kwonly).chain(&p.kwarg);
    if all.any(deep) {
        return "…".into();
    }
    let mut w = W(String::new());
    w.params(p);
    w.0
}

/// Нет числа длиннее предела Python: его запись в десятичном виде там — ошибка.
fn fits(e: &Expr) -> bool {
    let list = |v: &[Expr]| v.iter().all(fits);
    let comps = |v: &[Comp]| v.iter().all(|c| fits(&c.target) && fits(&c.iter) && list(&c.ifs));
    fn parts(v: &[FPart]) -> bool {
        v.iter().all(|p| match p {
            FPart::Lit(_) => true,
            FPart::Field { value, spec, .. } => fits(value) && spec.as_ref().is_none_or(|s| parts(s)),
        })
    }
    match &e.e {
        E::Const(Const::Int(n)) => n.is_some(),
        E::Name(_) | E::Const(_) | E::Stub(..) => true,
        E::Joined(v) => parts(v),
        E::Walrus(a, b) | E::Bin(_, a, b) | E::Sub(a, b) => fits(a) && fits(b),
        E::Bool(_, v) | E::Set(v) | E::List(v) | E::Tuple(v) => list(v),
        E::Unary(_, a) | E::Await(a) | E::YieldFrom(a) | E::Attr(a, _) | E::Starred(a) => fits(a),
        E::Lambda(p, b) => params(p) != "…" && fits(b),
        E::IfExp { body, test, orelse } => fits(body) && fits(test) && fits(orelse),
        E::Dict(v) => v.iter().all(|(k, v)| k.as_ref().is_none_or(fits) && fits(v)),
        E::ListComp(a, c) | E::SetComp(a, c) | E::GenExp(a, c) => fits(a) && comps(c),
        E::DictComp(a, b, c) => fits(a) && fits(b) && comps(c),
        E::Yield(a) => a.as_ref().is_none_or(|a| fits(a)),
        E::Compare(a, v) => fits(a) && v.iter().all(|(_, x)| fits(x)),
        E::Call(f, a, k) => fits(f) && list(a) && k.iter().all(|(_, x)| fits(x)),
        E::Slice(a, b, c) => [a, b, c].into_iter().flatten().all(|x| fits(x)),
    }
}

struct W(String);

impl W {
    fn put(&mut self, s: &str) {
        self.0.push_str(s);
    }

    fn seq<T>(&mut self, items: impl IntoIterator<Item = T>, mut f: impl FnMut(&mut Self, T)) {
        for (i, x) in items.into_iter().enumerate() {
            if i > 0 {
                self.put(", ");
            }
            f(self, x);
        }
    }

    /// Элементы кортежа: у единственного — запятая.
    fn items(&mut self, v: &[Expr]) {
        self.seq(v, |w, x| w.expr(x, TEST));
        if v.len() == 1 {
            self.put(",");
        }
    }

    fn wrap(&mut self, cond: bool, f: impl FnOnce(&mut Self)) {
        if cond {
            self.put("(");
        }
        f(self);
        if cond {
            self.put(")");
        }
    }

    fn comps(&mut self, v: &[Comp]) {
        for c in v {
            self.put(if c.is_async { " async for " } else { " for " });
            self.expr(&c.target, TUPLE);
            self.put(" in ");
            self.expr(&c.iter, OR);
            for x in &c.ifs {
                self.put(" if ");
                self.expr(x, OR);
            }
        }
    }

    fn param(&mut self, p: &Param) {
        self.put(&p.name);
        if let Some(a) = &p.ann {
            self.put(": ");
            self.expr(a, TEST);
        }
        if let Some(d) = &p.default {
            self.put("=");
            self.expr(d, TEST);
        }
    }

    fn params(&mut self, p: &Params) {
        let mut first = true;
        let mut comma = |w: &mut Self| {
            if !std::mem::take(&mut first) {
                w.put(", ");
            }
        };
        for (i, a) in p.posonly.iter().chain(&p.args).enumerate() {
            comma(self);
            self.param(a);
            if i + 1 == p.posonly.len() {
                self.put(", /");
            }
        }
        if p.vararg.is_some() || !p.kwonly.is_empty() {
            comma(self);
            self.put("*");
            if let Some(v) = &p.vararg {
                self.param(v);
            }
        }
        for a in &p.kwonly {
            comma(self);
            self.param(a);
        }
        if let Some(k) = &p.kwarg {
            comma(self);
            self.put("**");
            self.param(k);
        }
    }

    fn constant(&mut self, c: &Const) {
        match c {
            Const::None => self.put("None"),
            Const::True => self.put("True"),
            Const::False => self.put("False"),
            Const::Ellipsis => self.put("..."),
            Const::Int(n) => self.put(n.as_deref().unwrap_or("…")),
            Const::Float(v) => self.put(&float(*v)),
            Const::Imag(v) => {
                let s = float(*v);
                self.put(s.strip_suffix(".0").unwrap_or(&s));
                self.put("j");
            }
            Const::Str(s, u) => {
                if *u {
                    self.put("u");
                }
                self.put(&repr_cps(s));
            }
            Const::Bytes(b) => self.put(&repr_bytes(b)),
        }
    }

    fn expr(&mut self, x: &Expr, prec: u8) {
        match &x.e {
            E::Name(n) => self.put(n),
            E::Const(c) => self.constant(c),
            E::Joined(v) => self.joined(v),
            E::Walrus(a, b) => self.wrap(prec > 1, |w| {
                w.expr(a, ATOM);
                w.put(" := ");
                w.expr(b, ATOM);
            }),
            E::Bool(and, v) => {
                let own = if *and { OR + 1 } else { OR };
                self.wrap(prec > own, |w| {
                    // уровень растёт с каждым операндом — так устроен ast.unparse
                    for (i, x) in v.iter().enumerate() {
                        if i > 0 {
                            w.put(if *and { " and " } else { " or " });
                        }
                        w.expr(x, (own as usize + 1 + i).min(ATOM.into()) as u8);
                    }
                });
            }
            E::Bin(op, a, b) => {
                let own = match *op {
                    "|" => EXPR,
                    "^" => 10,
                    "&" => 11,
                    "<<" | ">>" => 12,
                    "+" | "-" => 13,
                    "**" => POWER,
                    _ => 14,
                };
                let (l, r) = if own == POWER { (own + 1, own) } else { (own, own + 1) };
                self.wrap(prec > own, |w| {
                    w.expr(a, l);
                    w.put(&format!(" {op} "));
                    w.expr(b, r);
                });
            }
            E::Unary(op, a) => {
                let own = if *op == "not" { NOT } else { FACTOR };
                self.wrap(prec > own, |w| {
                    w.put(op);
                    if own == NOT {
                        w.put(" ");
                    }
                    w.expr(a, own);
                });
            }
            E::Lambda(p, b) => self.wrap(prec > TEST, |w| {
                w.put("lambda");
                let at = w.0.len();
                w.params(p);
                if w.0.len() > at {
                    w.0.insert(at, ' ');
                }
                w.put(": ");
                w.expr(b, TEST);
            }),
            E::IfExp { body, test, orelse } => self.wrap(prec > TEST, |w| {
                w.expr(body, OR);
                w.put(" if ");
                w.expr(test, OR);
                w.put(" else ");
                w.expr(orelse, TEST);
            }),
            E::Dict(v) => {
                self.put("{");
                self.seq(v, |w, (k, v)| match k {
                    Some(k) => {
                        w.expr(k, TEST);
                        w.put(": ");
                        w.expr(v, TEST);
                    }
                    None => {
                        w.put("**");
                        w.expr(v, EXPR);
                    }
                });
                self.put("}");
            }
            E::Set(v) => {
                self.put("{");
                self.seq(v, |w, x| w.expr(x, TEST));
                self.put("}");
            }
            E::List(v) => {
                self.put("[");
                self.seq(v, |w, x| w.expr(x, TEST));
                self.put("]");
            }
            E::Tuple(v) => self.wrap(v.is_empty() || prec > TUPLE, |w| w.items(v)),
            E::ListComp(a, c) | E::SetComp(a, c) | E::GenExp(a, c) => {
                let (l, r) = match &x.e {
                    E::ListComp(..) => ("[", "]"),
                    E::SetComp(..) => ("{", "}"),
                    _ => ("(", ")"),
                };
                self.put(l);
                self.expr(a, TEST);
                self.comps(c);
                self.put(r);
            }
            E::DictComp(k, v, c) => {
                self.put("{");
                self.expr(k, TEST);
                self.put(": ");
                self.expr(v, TEST);
                self.comps(c);
                self.put("}");
            }
            E::Await(a) => self.wrap(prec > AWAIT, |w| {
                w.put("await ");
                w.expr(a, ATOM);
            }),
            E::Yield(a) => self.wrap(prec > YIELD, |w| {
                w.put("yield");
                if let Some(a) = a {
                    w.put(" ");
                    w.expr(a, ATOM);
                }
            }),
            E::YieldFrom(a) => self.wrap(prec > YIELD, |w| {
                w.put("yield from ");
                w.expr(a, ATOM);
            }),
            E::Compare(a, v) => self.wrap(prec > CMP, |w| {
                w.expr(a, CMP + 1);
                for (op, x) in v {
                    w.put(&format!(" {op} "));
                    w.expr(x, CMP + 1);
                }
            }),
            E::Call(f, args, kw) => {
                self.expr(f, ATOM);
                self.put("(");
                self.seq(args, |w, x| w.expr(x, TEST));
                if !args.is_empty() && !kw.is_empty() {
                    self.put(", ");
                }
                self.seq(kw, |w, (name, x)| {
                    match name {
                        Some(n) => w.put(&format!("{n}=")),
                        None => w.put("**"),
                    }
                    w.expr(x, TEST);
                });
                self.put(")");
            }
            E::Attr(a, n) => {
                self.expr(a, ATOM);
                if matches!(a.e, E::Const(Const::Int(_) | Const::True | Const::False)) {
                    self.put(" ");
                }
                self.put(".");
                self.put(n);
            }
            E::Sub(a, i) => {
                self.expr(a, ATOM);
                self.put("[");
                match &i.e {
                    E::Tuple(v) if !v.is_empty() => self.items(v),
                    _ => self.expr(i, TEST),
                }
                self.put("]");
            }
            E::Starred(a) => {
                self.put("*");
                self.expr(a, EXPR);
            }
            E::Stub(..) => self.put("…"),
            E::Slice(a, b, c) => {
                if let Some(a) = a {
                    self.expr(a, TEST);
                }
                self.put(":");
                if let Some(b) = b {
                    self.expr(b, TEST);
                }
                if let Some(c) = c {
                    self.put(":");
                    self.expr(c, TEST);
                }
            }
        }
    }

    fn field(&mut self, value: &Expr, conv: Option<char>, spec: &Option<Vec<FPart>>) {
        self.put("{");
        let mut inner = W(String::new());
        inner.expr(value, OR);
        if inner.0.starts_with('{') {
            self.put(" ");
        }
        self.put(&inner.0);
        if let Some(c) = conv {
            self.put(&format!("!{c}"));
        }
        if let Some(s) = spec {
            self.put(":");
            for p in s {
                match p {
                    FPart::Lit(t) => {
                        for &c in &braces(t) {
                            match c {
                                10 => self.put("\\n"),
                                34 | 39 | 92 => {
                                    self.put("\\");
                                    self.0.extend(char::from_u32(c));
                                }
                                _ => self.0.push(char::from_u32(c).unwrap_or('\u{fffd}')),
                            }
                        }
                    }
                    FPart::Field { value, conv, spec } => self.field(value, *conv, spec),
                }
            }
        }
        self.put("}");
    }

    fn joined(&mut self, v: &[FPart]) {
        const ALL: [&str; 4] = ["'", "\"", "\"\"\"", "'''"];
        let mut parts: Vec<(Vec<u32>, bool)> = vec![];
        for p in v {
            parts.push(match p {
                FPart::Lit(t) => (braces(t), true),
                FPart::Field { value, conv, spec } => {
                    let mut w = W(String::new());
                    w.field(value, *conv, spec);
                    (w.0.chars().map(|c| c as u32).collect(), false)
                }
            });
        }
        let mut quotes = ALL.to_vec();
        let mut out = vec![];
        let mut fallback = false;
        for (value, constant) in &parts {
            if *constant {
                let (text, new) = literal(value, &quotes);
                if !new.iter().any(|q| quotes.contains(q)) {
                    fallback = true;
                    break;
                }
                quotes = new;
                out.push(text);
            } else {
                let text: String = value.iter().filter_map(|c| char::from_u32(*c)).collect();
                if text.contains('\n') {
                    quotes.retain(|q| q.len() == 3);
                }
                let new: Vec<&str> = quotes.iter().copied().filter(|q| !text.contains(q)).collect();
                if !new.is_empty() {
                    quotes = new;
                }
                out.push(text);
            }
        }
        if fallback {
            quotes = vec!["'''"];
            out = parts
                .iter()
                .map(|(v, constant)| {
                    if !constant {
                        return v.iter().filter_map(|c| char::from_u32(*c)).collect();
                    }
                    let quoted: Vec<u32> = std::iter::once(34).chain(v.iter().copied()).collect();
                    let r = repr_cps(&quoted);
                    r[2..r.len() - 1].to_string()
                })
                .collect();
        }
        let q = quotes.first().copied().unwrap_or("'''");
        self.put(&format!("f{q}{}{q}", out.concat()));
    }
}

fn braces(t: &[u32]) -> Vec<u32> {
    t.iter().flat_map(|&c| std::iter::repeat_n(c, if c == 123 || c == 125 { 2 } else { 1 })).collect()
}

/// `_str_literal_helper(..., escape_special_whitespace=True)`: текст и подходящие кавычки.
fn literal(value: &[u32], quotes: &[&'static str]) -> (String, Vec<&'static str>) {
    let mut s = String::new();
    for &c in value {
        if c == 92 || !printable_cp(c) {
            escape(&mut s, c);
        } else {
            s.extend(char::from_u32(c));
        }
    }
    let mut possible: Vec<&'static str> = quotes.iter().copied().filter(|q| !s.contains(q)).collect();
    if possible.is_empty() {
        let r = repr_cps(value);
        let own = if r.starts_with('"') { "\"" } else { "'" };
        let q = quotes.iter().copied().find(|q| q.contains(own)).unwrap_or(own);
        return (r[1..r.len() - 1].to_string(), vec![q]);
    }
    if let Some(last) = s.chars().last() {
        possible.sort_by_key(|q| q.starts_with(last));
        if possible[0].starts_with(last) {
            s.insert(s.len() - 1, '\\');
        }
    }
    (s, possible)
}
