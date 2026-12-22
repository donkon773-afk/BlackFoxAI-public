//! Разбор Python 3.12 по его грамматике (Grammar/python.gram): структура классов и функций и первая ошибка с её местом.
//!
//! Как и в CPython, проходов два: первый проверяет код, второй идёт только по коду с ошибкой и ищет ей точное
//! название (правила invalid_*). Как и `ast.parse`, не проверяет то, что находит уже компилятор: `return` вне функции,
//! `break` вне цикла, повтор имени аргумента.

use std::collections::HashMap;

use unicode_normalization::UnicodeNormalization;

use super::py_expr::{Comp, Const, Expr, FPart, Param, Params, B, E};
use super::py_lit;
use super::py_tok::{Bad, Lexer, SynErr, Tok, K};

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Class,
    Function,
    Async,
}

pub struct Def {
    pub kind: Kind,
    pub name: String,
    pub params: Params,
    pub line: u32,
    /// Первая строка вместе с декораторами.
    pub start: u32,
    pub end_line: u32,
    pub body: Vec<Node>,
}

/// Остальные операторы структуру не меняют и не хранятся.
pub enum Node {
    Def(Box<Def>),
    /// if, for, while, try, with: содержимое всех веток подряд.
    Block(Vec<Node>),
}

pub enum Fail {
    Syntax(SynErr),
    /// Слишком глубокая вложенность: у Python здесь RecursionError или MemoryError.
    Deep,
}

pub struct Tree {
    pub body: Vec<Node>,
    /// В строках есть `\N{имя}`; существует ли такое имя, не проверялось.
    pub named: bool,
}

/// Высота дерева, на которой останавливается CPython 3.12 (стек Windows).
const MAX_HEIGHT: u32 = 3000;
const MAX_RECURSION: u32 = 6000;
/// Поток разбора: рекурсия глубже обычного стека.
const STACK: usize = 512 << 20;

/// Разобрать код и, пока дерево живо, извлечь из него нужное.
pub fn with_tree<T: Send>(source: &str, f: impl FnOnce(Result<&Tree, Fail>) -> T + Send) -> T {
    if source.contains('\0') {
        let msg = "source code string cannot contain null bytes".into();
        return f(Err(Fail::Syntax(SynErr { line: 0, offset: 0, msg })));
    }
    let mut code = source.replace("\r\n", "\n").replace('\r', "\n");
    if !code.is_empty() && !code.ends_with('\n') {
        code.push('\n');
    }
    std::thread::scope(|s| {
        let work = || match parse(&code) {
            Ok(tree) => f(Ok(&tree)),
            Err(e) => f(Err(e)),
        };
        let thread = std::thread::Builder::new().stack_size(STACK).spawn_scoped(s, work);
        match thread.expect("поток разбора не создан").join() {
            Ok(v) => v,
            Err(e) => std::panic::resume_unwind(e),
        }
    })
}

fn parse(code: &str) -> Result<Tree, Fail> {
    let mut p = Parser {
        src: code,
        lex: Lexer::new(code.as_bytes()),
        toks: vec![],
        pos: 0,
        inv: false,
        depth: 0,
        fuel: 0,
        memo: HashMap::new(),
        named: false,
    };
    let stop = match p.file() {
        Ok(body) => return Ok(Tree { body, named: p.named }),
        Err(e) => e,
    };
    if let Stop::No = stop {
        let last = p.toks.len() - 1;
        (p.pos, p.depth, p.inv) = (0, 0, true);
        p.fuel = 300 * p.toks.len() as u64 + 100_000;
        let stop = match p.file() {
            Err(Stop::No) | Ok(_) => p.generic(last),
            Err(e) => e,
        };
        return Err(p.finish(stop));
    }
    Err(p.finish(stop))
}

enum Stop {
    /// Правило не подошло.
    No,
    Error(SynErr),
    Lexer(Bad),
    Deep,
}

type R<T> = Result<T, Stop>;

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Star,
    Del,
    For,
}

#[derive(Default)]
struct Args {
    pos: Vec<Expr>,
    kw: Vec<(Option<String>, Expr)>,
}

struct Parser<'a> {
    src: &'a str,
    lex: Lexer<'a>,
    toks: Vec<Tok>,
    pos: usize,
    /// Второй проход: работают правила invalid_*.
    inv: bool,
    depth: u32,
    fuel: u64,
    /// Выражения второго прохода по месту начала: конец и копия без содержимого.
    memo: HashMap<usize, Option<(usize, Expr)>>,
    named: bool,
}

/// Первый неподходящий элемент цели присваивания.
fn invalid_target(e: &Expr, kind: Target) -> Option<&Expr> {
    match &e.e {
        E::List(v) | E::Tuple(v) => v.iter().find_map(|x| invalid_target(x, kind)),
        E::Starred(_) if kind == Target::Del => Some(e),
        E::Starred(a) => invalid_target(a, kind),
        E::Compare(a, ops) if kind == Target::For => match ops.first() {
            Some(("in", _)) => invalid_target(a, kind),
            _ => None,
        },
        E::Name(_) | E::Sub(..) | E::Attr(..) | E::Stub("subscript" | "attribute", _) => None,
        _ => Some(e),
    }
}

fn single_target(e: &Expr) -> bool {
    matches!(e.e, E::Name(_) | E::Sub(..) | E::Attr(..) | E::Stub("subscript" | "attribute", _))
}

const AUG: [&str; 13] = ["+=", "-=", "*=", "@=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>=", "**=", "//="];

impl Parser<'_> {
    // ---- лексемы ----

    fn peek(&mut self) -> R<Tok> {
        if self.pos == self.toks.len() {
            let t = self.lex.token().map_err(Stop::Lexer)?;
            self.toks.push(t);
        }
        if self.inv {
            // запасной предел на случай многократного повтора разбора: дальше — общее «invalid syntax»
            self.fuel = self.fuel.saturating_sub(1);
            if self.fuel == 0 {
                return Err(Stop::No);
            }
        }
        Ok(self.toks[self.pos])
    }

    fn at(&mut self, s: &str) -> R<bool> {
        Ok(self.peek()?.s == s)
    }

    fn is(&mut self, k: K) -> R<bool> {
        Ok(self.peek()?.k == k)
    }

    fn eat(&mut self, s: &str) -> R<bool> {
        let yes = self.at(s)?;
        self.pos += yes as usize;
        Ok(yes)
    }

    fn eat_kind(&mut self, k: K) -> R<bool> {
        let yes = self.is(k)?;
        self.pos += yes as usize;
        Ok(yes)
    }

    fn need(&mut self, s: &str) -> R<()> {
        if self.eat(s)? { Ok(()) } else { Err(Stop::No) }
    }

    fn need_kind(&mut self, k: K) -> R<()> {
        if self.eat_kind(k)? { Ok(()) } else { Err(Stop::No) }
    }

    /// `&&'x'` грамматики: без этого знака продолжать нельзя.
    fn force(&mut self, s: &str) -> R<()> {
        if self.eat(s)? { Ok(()) } else { self.raise(self.pos, format!("expected '{s}'")) }
    }

    fn text(&self, i: usize) -> &str {
        &self.src[self.toks[i].a..self.toks[i].b]
    }

    /// Мягкое ключевое слово: обычное имя с особым смыслом в начале оператора.
    fn at_soft(&mut self, s: &str) -> R<bool> {
        Ok(self.is(K::Name)? && self.text(self.pos) == s)
    }

    fn name(&mut self) -> R<String> {
        self.need_kind(K::Name)?;
        let s = self.text(self.pos - 1);
        Ok(if s.is_ascii() { s.into() } else { s.nfkc().collect() })
    }

    /// Необязательная часть: не подошла — вернуться к её началу.
    fn opt<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<Option<T>> {
        let (pos, depth) = (self.pos, self.depth);
        match f(self) {
            Ok(v) => Ok(Some(v)),
            Err(Stop::No) => {
                (self.pos, self.depth) = (pos, depth);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    // ---- ошибки ----

    fn place(&self, i: usize) -> (u32, usize) {
        let t = self.toks[i];
        match t.k {
            K::Indent | K::Dedent | K::End => (t.line, 0),
            _ => (t.line, self.lex.chars(t.ls, t.a) + 1),
        }
    }

    /// Ошибка в известном месте.
    fn raise<T>(&self, i: usize, msg: impl Into<String>) -> R<T> {
        let (line, offset) = self.place(i);
        Err(Stop::Error(SynErr { line, offset, msg: msg.into() }))
    }

    /// Ошибка у последней прочитанной лексемы.
    fn raise_last<T>(&self, msg: impl Into<String>) -> R<T> {
        let last = self.toks.len() - 1;
        let (line, mut offset) = self.place(last);
        if offset == 0 {
            offset = self.lex.chars_to_cur();
        }
        Err(Stop::Error(SynErr { line, offset, msg: msg.into() }))
    }

    fn raise_target(&self, e: &Expr, kind: Target) -> R<()> {
        match invalid_target(e, kind) {
            Some(x) => {
                let verb = if kind == Target::Del { "delete" } else { "assign to" };
                self.raise(x.t0, format!("cannot {verb} {}", x.e.kind()))
            }
            None => Ok(()),
        }
    }

    fn generic(&self, last: usize) -> Stop {
        let r: R<()> = match self.toks[last].k {
            K::Indent => self.raise_last("unexpected indent"),
            K::Dedent => self.raise_last("unexpected unindent"),
            _ => self.raise(last, "invalid syntax"),
        };
        r.err().unwrap()
    }

    fn unclosed(&self) -> Option<SynErr> {
        let (c, line, ls, at) = *self.lex.parens.last()?;
        let msg = format!("'{}' was never closed", c as char);
        Some(SynErr { line, offset: self.lex.chars(ls, at) + 1, msg })
    }

    fn finish(&mut self, stop: Stop) -> Fail {
        let e = match stop {
            Stop::Deep | Stop::No => return Fail::Deep,
            Stop::Error(e) if e.msg == "unexpected indent" => e,
            Stop::Error(e) => self.rest(e),
            Stop::Lexer(Bad::Raised(e)) => e,
            Stop::Lexer(bad) => {
                let (offset, msg) = match bad {
                    Bad::Dedent => (self.lex.chars_to_cur(), "unindent does not match any outer indentation level"),
                    Bad::Tabs => (1, "inconsistent use of tabs and spaces in indentation"),
                    Bad::TooDeep => (1, "too many levels of indentation"),
                    Bad::Backslash => (
                        self.lex.chars(self.lex.buf, self.lex.cur),
                        "unexpected character after line continuation character",
                    ),
                    _ => (self.lex.chars_to_cur(), "unexpected EOF while parsing"),
                };
                let own = SynErr { line: self.lex.line, offset, msg: msg.into() };
                if matches!(bad, Bad::Eof) { self.unclosed().unwrap_or(own) } else { own }
            }
        };
        Fail::Syntax(e)
    }

    /// Ошибка лексем дальше по файлу важнее ошибки разбора: чаще всего она и есть причина.
    fn rest(&mut self, e: SynErr) -> SynErr {
        let line = self.toks.last().map_or(0, |t| t.line);
        loop {
            match self.lex.token() {
                Ok(t) if t.k == K::End => return e,
                Ok(_) => {}
                // ошибка в f-строке дальше по файлу не заменяет найденную
                Err(Bad::Raised(new)) => return if new.msg.contains("f-string") && new.line != line { e } else { new },
                Err(_) => {
                    let outer = self.lex.parens.last().is_some_and(|p| line > p.1);
                    return if outer { self.unclosed().unwrap_or(e) } else { e };
                }
            }
        }
    }

    fn node(&self, t0: usize, e: E) -> R<Expr> {
        let height = e.height();
        if height > MAX_HEIGHT {
            return Err(Stop::Deep);
        }
        Ok(Expr { e, t0, t1: self.pos.max(1) - 1, height })
    }

    fn deeper<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        if self.depth >= MAX_RECURSION {
            return Err(Stop::Deep);
        }
        self.depth += 1;
        let r = f(self);
        self.depth = self.depth.saturating_sub(1);
        r
    }

    // ---- операторы ----

    fn file(&mut self) -> R<Vec<Node>> {
        let body = self.statements()?;
        self.need_kind(K::End)?;
        Ok(body)
    }

    fn statements(&mut self) -> R<Vec<Node>> {
        let mut out = vec![];
        while !matches!(self.peek()?.k, K::End | K::Dedent) {
            self.statement(&mut out)?;
        }
        Ok(out)
    }

    fn statement(&mut self, out: &mut Vec<Node>) -> R<()> {
        let t = self.peek()?;
        let node = match t.s {
            "def" | "class" | "@" => Some(self.definition()?),
            "async" => Some(self.async_stmt()?),
            "if" => Some(self.if_stmt()?),
            "with" => Some(self.with_stmt(self.pos)?),
            "for" => Some(self.for_stmt(self.pos)?),
            "try" => Some(self.try_stmt()?),
            "while" => Some(self.while_stmt()?),
            _ => {
                if self.at_soft("match")? && self.opt(Self::match_stmt)?.is_some() {
                    return Ok(());
                }
                return self.simple_stmts();
            }
        };
        out.extend(node);
        Ok(())
    }

    fn simple_stmts(&mut self) -> R<()> {
        loop {
            self.simple_stmt()?;
            if !self.eat(";")? || self.is(K::Newline)? {
                return self.need_kind(K::Newline);
            }
        }
    }

    /// Двоеточие заголовка; его пропажа в конце строки называется отдельно.
    fn colon(&mut self) -> R<()> {
        if self.inv && self.is(K::Newline)? {
            return self.raise_last("expected ':'");
        }
        self.need(":")
    }

    /// Тело после двоеточия. `what` и `start` — что и на какой строке его требует.
    fn block(&mut self, what: &str, start: usize) -> R<Vec<Node>> {
        if self.is(K::Newline)? {
            self.pos += 1;
            if !self.eat_kind(K::Indent)? {
                if self.inv {
                    let line = self.toks[start].line;
                    return self.raise_last(format!("expected an indented block after {what} on line {line}"));
                }
                return Err(Stop::No);
            }
            let body = self.deeper(Self::statements)?;
            self.need_kind(K::Dedent)?;
            return Ok(body);
        }
        self.simple_stmts()?;
        Ok(vec![])
    }

    fn end_line(&self) -> u32 {
        let solid = |t: &&Tok| !matches!(t.k, K::Newline | K::Indent | K::Dedent | K::End);
        self.toks[..self.pos].iter().rev().find(solid).map_or(1, |t| t.end_line)
    }

    fn definition(&mut self) -> R<Node> {
        let first = self.pos;
        let mut decorated = false;
        while self.eat("@")? {
            self.named_expression()?;
            self.need_kind(K::Newline)?;
            decorated = true;
        }
        let start = self.pos;
        let mut node = match self.peek()?.s {
            "class" => self.class_def(),
            "async" if decorated => {
                self.pos += 1;
                self.function(start, Kind::Async)
            }
            "def" => self.function(start, Kind::Function),
            _ => Err(Stop::No),
        }?;
        if let Node::Def(d) = &mut node {
            d.start = self.toks[first].line;
        }
        Ok(node)
    }

    fn async_stmt(&mut self) -> R<Node> {
        let start = self.pos;
        self.pos += 1;
        match self.peek()?.s {
            "def" => self.function(start, Kind::Async),
            "with" => self.with_stmt(start),
            "for" => self.for_stmt(start),
            _ => Err(Stop::No),
        }
    }

    fn class_def(&mut self) -> R<Node> {
        let start = self.pos;
        self.pos += 1;
        let name = self.name()?;
        self.opt(Self::type_params)?;
        self.opt(|p| {
            p.need("(")?;
            p.arguments()?;
            p.need(")")
        })?;
        self.colon()?;
        let body = self.block("class definition", start)?;
        let (line, end_line) = (self.toks[start].line, self.end_line());
        Ok(Node::Def(Box::new(Def { kind: Kind::Class, name, params: Params::default(), line, start: line, end_line, body })))
    }

    fn function(&mut self, start: usize, kind: Kind) -> R<Node> {
        self.need("def")?;
        let name = self.name()?;
        self.opt(Self::type_params)?;
        self.force("(")?;
        let params = self.opt(|p| p.params(false))?.unwrap_or_default();
        self.need(")")?;
        self.opt(|p| {
            p.need("->")?;
            p.expression()
        })?;
        self.force(":")?;
        let body = self.block("function definition", start)?;
        let (line, end_line) = (self.toks[start].line, self.end_line());
        Ok(Node::Def(Box::new(Def { kind, name, params, line, start: line, end_line, body })))
    }

    fn type_params(&mut self) -> R<()> {
        self.need("[")?;
        self.type_param()?;
        while self.opt(|p| {
            p.need(",")?;
            p.type_param()
        })?
        .is_some()
        {}
        self.eat(",")?;
        self.need("]")
    }

    fn type_param(&mut self) -> R<()> {
        let kind = match self.peek()?.s {
            "*" => "TypeVarTuple",
            "**" => "ParamSpec",
            _ => "",
        };
        self.pos += !kind.is_empty() as usize;
        self.name()?;
        let colon = self.pos;
        let bound = self.opt(|p| {
            p.need(":")?;
            p.expression()
        })?;
        match bound {
            Some(e) if !kind.is_empty() => {
                let what = if matches!(e.e, E::Tuple(_)) { "constraints" } else { "bound" };
                self.raise(colon, format!("cannot use {what} with {kind}"))
            }
            _ => Ok(()),
        }
    }

    fn if_stmt(&mut self) -> R<Node> {
        let mut out = vec![];
        // elif в дереве Python — вложенный if
        let mut nested = 0;
        loop {
            let start = self.pos;
            let what = format!("'{}' statement", self.toks[start].s);
            self.pos += 1;
            self.named_expression()?;
            self.colon()?;
            out.extend(self.block(&what, start)?);
            if !self.at("elif")? {
                break;
            }
            nested += 1;
            if nested > MAX_HEIGHT {
                return Err(Stop::Deep);
            }
        }
        out.extend(self.else_block()?);
        Ok(Node::Block(out))
    }

    fn else_block(&mut self) -> R<Vec<Node>> {
        let start = self.pos;
        if !self.eat("else")? {
            return Ok(vec![]);
        }
        self.force(":")?;
        self.block("'else' statement", start)
    }

    fn while_stmt(&mut self) -> R<Node> {
        let start = self.pos;
        self.pos += 1;
        self.named_expression()?;
        self.colon()?;
        let mut out = self.block("'while' statement", start)?;
        out.extend(self.else_block()?);
        Ok(Node::Block(out))
    }

    fn for_stmt(&mut self, start: usize) -> R<Node> {
        self.need("for")?;
        let targets = self.pos;
        let found = self.opt(|p| {
            p.star_targets()?;
            p.need("in")
        })?;
        if found.is_none() {
            self.bad_for_target(targets)?;
            return Err(Stop::No);
        }
        self.star_expressions()?;
        self.colon()?;
        let mut out = self.block("'for' statement", start)?;
        out.extend(self.else_block()?);
        Ok(Node::Block(out))
    }

    fn bad_for_target(&mut self, targets: usize) -> R<()> {
        if self.inv {
            self.pos = targets;
            if let Some(e) = self.opt(Self::star_expressions)? {
                self.raise_target(&e, Target::For)?;
            }
        }
        Ok(())
    }

    fn with_stmt(&mut self, start: usize) -> R<Node> {
        self.need("with")?;
        let items = self.pos;
        let whole = |p: &mut Self, strict: bool, end: K| {
            let paren = p.opt(|p| {
                p.need("(")?;
                p.with_items(strict)?;
                p.eat(",")?;
                p.need(")")?;
                if p.is(end)? && (!strict || p.at(":")?) { Ok(()) } else { Err(Stop::No) }
            })?;
            if paren.is_none() {
                p.with_items(strict)?;
            }
            Ok(())
        };
        self.opt(|p| whole(p, true, K::Op))?;
        if self.inv && (self.pos == items || !self.at(":")?) {
            self.pos = items;
            if self.opt(|p| whole(p, false, K::Newline))?.is_some() && self.is(K::Newline)? {
                return self.raise_last("expected ':'");
            }
            return Err(Stop::No);
        }
        self.need(":")?;
        Ok(Node::Block(self.block("'with' statement", start)?))
    }

    fn with_items(&mut self, strict: bool) -> R<()> {
        self.with_item(strict)?;
        while self.opt(|p| {
            p.need(",")?;
            p.with_item(strict)
        })?
        .is_some()
        {}
        Ok(())
    }

    /// `strict` — после цели должны идти запятая, скобка или двоеточие.
    fn with_item(&mut self, strict: bool) -> R<()> {
        self.expression()?;
        let after = self.pos;
        let end = |p: &mut Self| Ok(matches!(p.peek()?.s, "," | ")" | ":"));
        let target = self.opt(|p| {
            p.need("as")?;
            p.star_target()?;
            if !strict || end(p)? { Ok(()) } else { Err(Stop::No) }
        })?;
        if target.is_none() && self.inv && self.eat("as")? {
            if let Some(e) = self.opt(Self::expression)? {
                if end(self)? {
                    self.raise_target(&e, Target::Star)?;
                }
            }
            self.pos = after;
        }
        Ok(())
    }

    fn try_stmt(&mut self) -> R<Node> {
        let start = self.pos;
        self.pos += 1;
        self.force(":")?;
        let mut out = self.block("'try' statement", start)?;
        if self.inv && !matches!(self.peek()?.s, "except" | "finally") {
            return self.raise_last("expected 'except' or 'finally' block");
        }
        let (mut star, mut handlers) = (None, vec![]);
        while self.at("except")? {
            let first = self.pos;
            let own = self.toks.get(first + 1).is_some_and(|t| t.s == "*") || {
                self.pos += 1;
                let own = self.at("*")?;
                self.pos = first;
                own
            };
            if star.is_some_and(|s| s != own) {
                if self.inv && self.opt(|p| p.handler_head(own))?.is_some() {
                    return self.raise(first, "cannot have both 'except' and 'except*' on the same 'try'");
                }
                return Err(Stop::No);
            }
            star = Some(own);
            self.handler_head(own)?;
            let what = if own { "'except*' statement" } else { "'except' statement" };
            let body = self.block(what, first)?;
            // содержимое except* в структуру кода не входит, как и в Python (узел TryStar)
            handlers.extend(body);
        }
        if star.is_some() {
            // порядок структуры кода — как у Python: else раньше обработчиков
            out.extend(self.else_block()?);
            out.extend(handlers);
        }
        let last = self.pos;
        if self.eat("finally")? {
            self.force(":")?;
            out.extend(self.block("'finally' statement", last)?);
        } else if star.is_none() {
            return Err(Stop::No);
        }
        Ok(Node::Block(if star == Some(true) { vec![] } else { out }))
    }

    /// `except …:` вместе с двоеточием.
    fn handler_head(&mut self, star: bool) -> R<()> {
        self.need("except")?;
        if star {
            self.need("*")?;
            if self.inv && (self.is(K::Newline)? || self.at(":")?) {
                return self.raise_last("expected one or more exception types");
            }
        } else if self.at(":")? || self.is(K::Newline)? {
            return self.colon();
        }
        let e = self.expression()?;
        if self.inv && self.at(",")? {
            let after = self.pos;
            let more = self.opt(|p| {
                p.pos += 1;
                p.expression()?;
                while p.opt(|p| {
                    p.need(",")?;
                    p.expression()
                })?
                .is_some()
                {}
                p.eat(",")?;
                p.as_name()?;
                p.need(":")
            })?;
            if more.is_some() {
                return self.raise(e.t0, "multiple exception types must be parenthesized");
            }
            self.pos = after;
        }
        self.as_name()?;
        self.colon()
    }

    fn as_name(&mut self) -> R<()> {
        self.opt(|p| {
            p.need("as")?;
            p.name()
        })?;
        Ok(())
    }

    // ---- простые операторы ----

    fn simple_stmt(&mut self) -> R<()> {
        let start = self.pos;
        let t = self.peek()?;
        match t.s {
            "pass" | "break" | "continue" => {
                self.pos += 1;
                Ok(())
            }
            "return" => {
                self.pos += 1;
                self.opt(Self::star_expressions)?;
                Ok(())
            }
            "raise" => {
                self.pos += 1;
                if self.opt(Self::expression)?.is_some() {
                    self.opt(|p| {
                        p.need("from")?;
                        p.expression()
                    })?;
                }
                Ok(())
            }
            "global" | "nonlocal" => {
                self.pos += 1;
                self.name()?;
                while self.eat(",")? {
                    self.name()?;
                }
                Ok(())
            }
            "assert" => {
                self.pos += 1;
                self.expression()?;
                self.opt(|p| {
                    p.need(",")?;
                    p.expression()
                })?;
                Ok(())
            }
            "del" => self.del_stmt(),
            "import" => self.import_stmt(),
            "from" => self.import_from(),
            "yield" => {
                let e = self.yield_expr()?;
                if self.inv && self.at("=")? {
                    return self.raise(e.t0, "assignment to yield expression not possible");
                }
                Ok(())
            }
            _ => {
                if self.inv {
                    if self.assignment_checked()? {
                        return Ok(());
                    }
                    self.pos = start;
                }
                if self.at_soft("type")? && self.opt(Self::type_alias)?.is_some() {
                    return Ok(());
                }
                if self.inv {
                    self.star_expressions()?;
                    return Ok(());
                }
                self.assignment()
            }
        }
    }

    fn type_alias(&mut self) -> R<()> {
        self.pos += 1;
        self.name()?;
        self.opt(Self::type_params)?;
        self.need("=")?;
        self.expression()?;
        Ok(())
    }

    fn right_side(&mut self) -> R<()> {
        if self.at("yield")? { self.yield_expr()? } else { self.star_expressions()? };
        Ok(())
    }

    /// Аннотация после цели; стоит на двоеточии.
    fn annotation(&mut self) -> R<()> {
        self.need(":")?;
        self.expression()?;
        self.opt(|p| {
            p.need("=")?;
            p.right_side()
        })?;
        Ok(())
    }

    fn at_aug(&mut self) -> R<Option<&'static str>> {
        let s = self.peek()?.s;
        Ok(AUG.contains(&s).then_some(s))
    }

    /// Выражение, присваивание или аннотация.
    fn assignment(&mut self) -> R<()> {
        let start = self.pos;
        let mut e = self.star_expressions()?;
        if single_target(&e) {
            // `(a, b): int` и `*a: int` не годятся, скобки вокруг одной цели — можно
            if self.at(":")? {
                return self.annotation();
            }
            if self.at_aug()?.is_some() {
                self.pos += 1;
                return self.right_side();
            }
        }
        debug_assert!(e.t0 >= start);
        while self.at("=")? && invalid_target(&e, Target::Star).is_none() {
            self.pos += 1;
            if self.at("yield")? {
                self.yield_expr()?;
                return if self.at("=")? { Err(Stop::No) } else { Ok(()) };
            }
            e = self.star_expressions()?;
        }
        if self.at("=")? { Err(Stop::No) } else { Ok(()) }
    }

    /// Правила `assignment` второго прохода; `true` — присваивание верное.
    fn assignment_checked(&mut self) -> R<bool> {
        let start = self.pos;
        let annotated = self.opt(|p| {
            let e = p.target()?;
            if !single_target(&e) || !p.at(":")? {
                return Err(Stop::No);
            }
            p.annotation()
        })?;
        if annotated.is_some() {
            return Ok(true);
        }
        let targets = |p: &mut Self| {
            let mut n = 0;
            while p.opt(|p| {
                p.star_targets()?;
                p.need("=")
            })?
            .is_some()
            {
                n += 1;
            }
            Ok(n)
        };
        if targets(self)? > 0 && self.opt(Self::right_side)?.is_some() && !self.at("=")? {
            return Ok(true);
        }
        self.pos = start;
        let augmented = self.opt(|p| {
            let e = p.target()?;
            if single_target(&e) && p.at_aug()?.is_some() { Ok(()) } else { Err(Stop::No) }
        })?;
        if augmented.is_some() {
            self.pos += 1;
            self.right_side()?;
            return Ok(true);
        }
        self.pos = start;
        if let Some(a) = self.opt(Self::star_named_expression)? {
            let annotation = |p: &mut Self| {
                p.need(":")?;
                p.expression()
            };
            if self.at(":")? && !matches!(a.e, E::Starred(_)) && self.opt(annotation)?.is_some() {
                let msg = match a.e {
                    E::List(_) => "only single target (not list) can be annotated",
                    E::Tuple(_) => "only single target (not tuple) can be annotated",
                    _ => "illegal target for annotation",
                };
                // место — вместе со скобками вокруг выражения
                let at = if matches!(a.e, E::List(_) | E::Tuple(_)) { a.t0 } else { a.t0.max(start) };
                return self.raise(at, msg);
            }
            if self.eat(",")? {
                while self.opt(Self::star_named_items)?.is_some() {}
                if self.opt(annotation)?.is_some() {
                    return self.raise(a.t0, "only single target (not tuple) can be annotated");
                }
            }
        }
        self.pos = start;
        targets(self)?;
        let last = self.pos;
        if let Some(e) = self.opt(Self::star_expressions)? {
            if self.at("=")? {
                self.raise_target(&e, Target::Star)?;
            }
        }
        self.pos = last;
        if self.at("yield")? {
            if let Some(e) = self.opt(Self::yield_expr)? {
                if self.at("=")? {
                    return self.raise(e.t0, "assignment to yield expression not possible");
                }
            }
        }
        self.pos = start;
        if let Some(e) = self.opt(Self::star_expressions)? {
            if self.at_aug()?.is_some() {
                self.pos += 1;
                if self.opt(Self::right_side)?.is_some() {
                    return self.raise(
                        e.t0,
                        format!("'{}' is an illegal expression for augmented assignment", e.e.kind()),
                    );
                }
            }
        }
        Ok(false)
    }

    fn del_stmt(&mut self) -> R<()> {
        self.pos += 1;
        let start = self.pos;
        let good = self.opt(|p| {
            let one = |p: &mut Self| {
                let e = p.target()?;
                if invalid_target(&e, Target::Del).is_none() { Ok(()) } else { Err(Stop::No) }
            };
            one(p)?;
            while p.opt(|p| {
                p.need(",")?;
                one(p)
            })?
            .is_some()
            {}
            p.eat(",")?;
            if p.at(";")? || p.is(K::Newline)? { Ok(()) } else { Err(Stop::No) }
        })?;
        if good.is_some() {
            return Ok(());
        }
        if self.inv {
            self.pos = start;
            let e = self.star_expressions()?;
            self.raise_target(&e, Target::Del)?;
        }
        Err(Stop::No)
    }

    fn dotted_name(&mut self) -> R<()> {
        self.name()?;
        while self.opt(|p| {
            p.need(".")?;
            p.name()
        })?
        .is_some()
        {}
        Ok(())
    }

    fn import_stmt(&mut self) -> R<()> {
        let start = self.pos;
        self.pos += 1;
        if self.inv {
            let from = self.opt(|p| {
                p.dotted_name()?;
                while p.opt(|p| {
                    p.need(",")?;
                    p.dotted_name()
                })?
                .is_some()
                {}
                p.need("from")?;
                p.dotted_name()
            })?;
            if from.is_some() {
                return self.raise(start, "Did you mean to use 'from ... import ...' instead?");
            }
            self.pos = start + 1;
        }
        self.dotted_name()?;
        self.as_name()?;
        while self.opt(|p| {
            p.need(",")?;
            p.dotted_name()?;
            p.as_name()
        })?
        .is_some()
        {}
        Ok(())
    }

    fn import_from(&mut self) -> R<()> {
        self.pos += 1;
        let mut dots = false;
        while self.eat(".")? || self.eat("...")? {
            dots = true;
        }
        if self.opt(Self::dotted_name)?.is_none() && !dots {
            return Err(Stop::No);
        }
        self.need("import")?;
        if self.eat("*")? {
            return Ok(());
        }
        let names = |p: &mut Self| {
            p.name()?;
            p.as_name()?;
            while p.opt(|p| {
                p.need(",")?;
                p.name()?;
                p.as_name()
            })?
            .is_some()
            {}
            Ok(())
        };
        if self.eat("(")? {
            names(self)?;
            self.eat(",")?;
            return self.need(")");
        }
        names(self)?;
        if self.eat(",")? {
            if self.inv && self.is(K::Newline)? {
                return self.raise_last("trailing comma not allowed without surrounding parentheses");
            }
            self.peek()?;
            return Err(Stop::No);
        }
        Ok(())
    }

    // ---- match ----

    fn match_stmt(&mut self) -> R<()> {
        let start = self.pos;
        self.pos += 1;
        if self.at("*")? {
            self.star_named_expression()?;
            if !self.at(",")? {
                return Err(Stop::No);
            }
        } else {
            self.named_expression()?;
        }
        if self.eat(",")? {
            self.opt(Self::star_named_items)?;
        }
        self.colon()?;
        self.need_kind(K::Newline)?;
        if !self.eat_kind(K::Indent)? {
            if self.inv {
                let line = self.toks[start].line;
                return self.raise_last(format!("expected an indented block after 'match' statement on line {line}"));
            }
            return Err(Stop::No);
        }
        let mut n = 0;
        while self.at_soft("case")? {
            if self.opt(Self::case_block)?.is_none() {
                break;
            }
            n += 1;
        }
        if n == 0 {
            return Err(Stop::No);
        }
        self.need_kind(K::Dedent)
    }

    fn case_block(&mut self) -> R<()> {
        let start = self.pos;
        self.pos += 1;
        self.open_patterns()?;
        self.opt(|p| {
            p.need("if")?;
            p.named_expression()
        })?;
        self.colon()?;
        self.block("'case' statement", start)?;
        Ok(())
    }

    /// Образцы через запятую без скобок; `*a` допустим только с запятой.
    fn open_patterns(&mut self) -> R<()> {
        let star = self.at("*")?;
        self.star_pattern()?;
        if !self.eat(",")? {
            return if star { Err(Stop::No) } else { Ok(()) };
        }
        self.pattern_list()
    }

    fn pattern_list(&mut self) -> R<()> {
        while self.opt(Self::star_pattern)?.is_some() && self.eat(",")? {}
        Ok(())
    }

    fn star_pattern(&mut self) -> R<()> {
        if self.eat("*")? {
            if self.at_soft("_")? {
                self.pos += 1;
                return Ok(());
            }
            return self.capture();
        }
        self.pattern()
    }

    /// Имя, в которое попадёт значение: не `_`, не вызов и не путь через точку.
    fn capture(&mut self) -> R<()> {
        if self.at_soft("_")? {
            return Err(Stop::No);
        }
        self.name()?;
        if matches!(self.peek()?.s, "." | "(" | "=") { Err(Stop::No) } else { Ok(()) }
    }

    fn pattern(&mut self) -> R<()> {
        self.deeper(|p| {
            p.closed_pattern()?;
            while p.opt(|p| {
                p.need("|")?;
                p.closed_pattern()
            })?
            .is_some()
            {}
            let after = p.pos;
            if !p.eat("as")? {
                return Ok(());
            }
            if p.opt(Self::capture)?.is_some() {
                return Ok(());
            }
            if p.inv {
                if p.at_soft("_")? {
                    return p.raise(p.pos, "cannot use '_' as a target");
                }
                if !p.is(K::Name)? {
                    if let Some(e) = p.opt(Self::expression)? {
                        return p.raise(e.t0, "invalid pattern target");
                    }
                }
            }
            p.pos = after;
            Ok(())
        })
    }

    fn pattern_number(&mut self) -> R<bool> {
        self.need_kind(K::Num)?;
        Ok(matches!(self.number(self.pos - 1)?, Const::Imag(_)))
    }

    fn literal_pattern(&mut self) -> R<()> {
        let t = self.peek()?;
        match t.k {
            K::Str | K::FStart => {
                self.strings()?;
                return Ok(());
            }
            K::Kw if matches!(t.s, "None" | "True" | "False") => {
                self.pos += 1;
                return Ok(());
            }
            _ => {}
        }
        self.eat("-")?;
        let at = self.pos;
        let imaginary = self.pattern_number()?;
        if !matches!(self.peek()?.s, "+" | "-") {
            return Ok(());
        }
        if imaginary {
            return self.raise(at, "real number required in complex literal");
        }
        self.pos += 1;
        let at = self.pos;
        if !self.pattern_number()? {
            return self.raise(at, "imaginary number required in complex literal");
        }
        Ok(())
    }

    fn closed_pattern(&mut self) -> R<()> {
        if self.opt(Self::literal_pattern)?.is_some() {
            return Ok(());
        }
        let t = self.peek()?;
        if t.k == K::Name {
            let start = self.pos;
            if self.opt(Self::capture)?.is_some() {
                return Ok(());
            }
            if self.at_soft("_")? {
                self.pos += 1;
                if !matches!(self.peek()?.s, "." | "(") {
                    return Ok(());
                }
                self.pos = start;
            }
            self.dotted_name()?;
            if self.at("(")? {
                return self.class_pattern();
            }
            // остаётся путь через точку: одиночное имя с `=` не подходит
            return if self.pos > start + 1 && !matches!(self.peek()?.s, "." | "=") { Ok(()) } else { Err(Stop::No) };
        }
        match t.s {
            "(" => {
                self.pos += 1;
                if self.eat(")")? {
                    return Ok(());
                }
                self.open_patterns()?;
                self.need(")")
            }
            "[" => {
                self.pos += 1;
                self.pattern_list()?;
                self.need("]")
            }
            "{" => self.mapping_pattern(),
            _ => Err(Stop::No),
        }
    }

    fn mapping_pattern(&mut self) -> R<()> {
        self.pos += 1;
        let item = |p: &mut Self| {
            if p.opt(Self::literal_pattern)?.is_none() {
                let at = p.pos;
                p.dotted_name()?;
                if p.pos == at + 1 {
                    return Err(Stop::No);
                }
            }
            p.need(":")?;
            p.pattern()
        };
        while !self.at("}")? {
            if self.eat("**")? {
                self.capture()?;
                self.eat(",")?;
                break;
            }
            item(self)?;
            if !self.eat(",")? {
                break;
            }
        }
        self.need("}")
    }

    fn class_pattern(&mut self) -> R<()> {
        self.pos += 1;
        let mut keywords = false;
        while !self.at(")")? {
            let keyword = self.opt(|p| {
                p.name()?;
                p.need("=")
            })?;
            let at = self.pos;
            self.pattern()?;
            if keywords && keyword.is_none() {
                if self.inv {
                    return self.raise(at, "positional patterns follow keyword patterns");
                }
                return Err(Stop::No);
            }
            keywords |= keyword.is_some();
            if !self.eat(",")? {
                break;
            }
        }
        self.need(")")
    }

    // ---- аргументы функций ----

    /// Аргументы `def` или `lambda`; место после них проверяет вызывающий.
    fn params(&mut self, lambda: bool) -> R<Params> {
        let close = if lambda { ":" } else { ")" };
        let mut out = Params::default();
        let (mut slash, mut star, mut default) = (false, false, false);
        loop {
            let at = self.pos;
            match self.peek()?.s {
                "/" => {
                    let none = out.args.is_empty() && !slash && !star;
                    if none && !self.inv {
                        break;
                    }
                    self.pos += 1;
                    let next = self.peek()?.s;
                    if self.inv {
                        let msg = if none && next == "," {
                            "at least one argument must precede /"
                        } else if star {
                            "/ must be ahead of *"
                        } else if slash {
                            "/ may appear only once"
                        } else if !none && next == "*" {
                            return self.raise(self.pos, "expected comma between / and *");
                        } else {
                            ""
                        };
                        if !msg.is_empty() {
                            return self.raise(at, msg);
                        }
                    }
                    if none || slash || star {
                        self.pos = at;
                        break;
                    }
                    slash = true;
                    out.posonly = std::mem::take(&mut out.args);
                }
                "*" => {
                    self.pos += 1;
                    if star {
                        if self.inv && (self.at(",")? || self.opt(|p| p.param(lambda))?.is_some()) {
                            return self.raise(at, "* argument may appear only once");
                        }
                        self.pos = at;
                        break;
                    }
                    star = true;
                    if self.at(",")? || self.at(close)? {
                        let bare = self.eat(",")? && !self.at(close)? && !self.at("**")?;
                        if !bare {
                            if self.inv {
                                let msg = "named arguments must follow bare *";
                                return if lambda { self.raise_last(msg) } else { self.raise(at, msg) };
                            }
                            self.pos = at;
                            break;
                        }
                        self.pos -= 1;
                    } else {
                        let name = self.name()?;
                        let ann = if !lambda && self.eat(":")? { Some(self.star_expression()?) } else { None };
                        if self.inv && self.at("=")? {
                            return self.raise(self.pos, "var-positional argument cannot have default value");
                        }
                        out.vararg = Some(Param { name, ann, default: None });
                    }
                }
                "**" => {
                    self.pos += 1;
                    let kwarg = self.param(lambda)?;
                    if self.inv {
                        if self.at("=")? {
                            return self.raise(self.pos, "var-keyword argument cannot have default value");
                        }
                        if self.eat(",")? {
                            let next = self.pos;
                            if self.is(K::Name)? || matches!(self.peek()?.s, "*" | "**" | "/") {
                                return self.raise(next, "arguments cannot follow var-keyword argument");
                            }
                            self.pos -= 1;
                        }
                    }
                    out.kwarg = Some(kwarg);
                    self.eat(",")?;
                    break;
                }
                "(" if self.inv && !default && !star && !slash => {
                    let good = self.opt(|p| {
                        p.pos += 1;
                        p.param(lambda)?;
                        while p.eat(",")? && !p.at(")")? {
                            p.param(lambda)?;
                        }
                        p.need(")")
                    })?;
                    if good.is_some() {
                        let what = if lambda { "Lambda expression" } else { "Function" };
                        return self.raise(at, format!("{what} parameters cannot be parenthesized"));
                    }
                    break;
                }
                _ => {
                    let Some(mut p) = self.opt(|p| p.param(lambda))? else { break };
                    if self.at("=")? {
                        let eq = self.pos;
                        self.pos += 1;
                        if self.inv && matches!(self.peek()?.s, ")" | ",") {
                            return self.raise(eq, "expected default value expression");
                        }
                        match self.opt(Self::expression)? {
                            Some(e) => p.default = Some(e),
                            None => {
                                self.pos = at;
                                break;
                            }
                        }
                        default = true;
                    } else if default && !star {
                        if self.inv && (self.at(",")? || self.at(close)?) {
                            return self.raise(at, "parameter without a default follows parameter with a default");
                        }
                        self.pos = at;
                        break;
                    }
                    if star { &mut out.kwonly } else { &mut out.args }.push(p);
                }
            }
            if !self.eat(",")? || self.at(close)? {
                break;
            }
        }
        Ok(out)
    }

    fn param(&mut self, lambda: bool) -> R<Param> {
        let name = self.name()?;
        let ann = if !lambda && self.eat(":")? { Some(self.expression()?) } else { None };
        Ok(Param { name, ann, default: None })
    }

    fn lambda(&mut self) -> R<Expr> {
        let t0 = self.pos;
        self.pos += 1;
        let params = self.opt(|p| p.params(true))?.unwrap_or_default();
        self.need(":")?;
        let body = self.expression()?;
        self.node(t0, E::Lambda(Box::new(params), Box::new(body)))
    }

    // ---- выражения ----

    fn star_expressions(&mut self) -> R<Expr> {
        self.sequence(Self::star_expression)
    }

    /// Одно выражение или кортеж без скобок.
    fn sequence(&mut self, item: fn(&mut Self) -> R<Expr>) -> R<Expr> {
        let t0 = self.pos;
        let first = item(self)?;
        if !self.eat(",")? {
            return Ok(first);
        }
        let mut v = vec![first];
        while let Some(e) = self.opt(item)? {
            v.push(e);
            if !self.eat(",")? {
                break;
            }
        }
        self.node(t0, E::Tuple(v))
    }

    fn star_expression(&mut self) -> R<Expr> {
        if self.at("*")? { self.starred() } else { self.expression() }
    }

    /// `'*' bitwise_or`.
    fn starred(&mut self) -> R<Expr> {
        let t0 = self.pos;
        self.need("*")?;
        let e = self.binary(0)?;
        self.node(t0, E::Starred(Box::new(e)))
    }

    fn star_named_expression(&mut self) -> R<Expr> {
        if self.at("*")? { self.starred() } else { self.named_expression() }
    }

    /// Элементы через запятую; второе значение — последней была запятая.
    fn star_named_items(&mut self) -> R<(Vec<Expr>, bool)> {
        let mut v = vec![self.star_named_expression()?];
        while self.eat(",")? {
            match self.opt(Self::star_named_expression)? {
                Some(e) => v.push(e),
                None => return Ok((v, true)),
            }
        }
        Ok((v, false))
    }

    fn walrus(&mut self) -> R<Option<Expr>> {
        let t0 = self.pos;
        if !self.is(K::Name)? {
            return Ok(None);
        }
        self.pos += 1;
        if !self.at(":=")? {
            self.pos = t0;
            return Ok(None);
        }
        self.pos = t0;
        let name = self.name()?;
        let name = self.node(t0, E::Name(name))?;
        self.pos += 1;
        let e = self.expression()?;
        self.node(t0, E::Walrus(Box::new(name), Box::new(e))).map(Some)
    }

    fn named_expression(&mut self) -> R<Expr> {
        let t0 = self.pos;
        if let Some(e) = self.walrus()? {
            return Ok(e);
        }
        let e = self.expression()?;
        self.named_tail(t0, e)
    }

    /// Окончание `named_expression`: за выражением не может идти `:=`.
    fn named_tail(&mut self, t0: usize, e: Expr) -> R<Expr> {
        if self.inv {
            let after = self.pos;
            if self.eat(":=")? {
                if self.opt(Self::expression)?.is_some() {
                    return self.raise(e.t0, format!("cannot use assignment expressions with {}", e.e.kind()));
                }
            } else if self.eat("=")? {
                let right = self.opt(|p| p.binary(0))?;
                if right.is_some() && !matches!(self.peek()?.s, "=" | ":=") {
                    if e.t1 == t0 && self.toks[t0].k == K::Name {
                        return self.raise(e.t0, "invalid syntax. Maybe you meant '==' or ':=' instead of '='?");
                    }
                    if (e.t0 > t0 || !e.e.loose()) && !self.starts_with_display(t0)? {
                        let kind = e.e.kind();
                        return self
                            .raise(e.t0, format!("cannot assign to {kind} here. Maybe you meant '==' instead of '='?"));
                    }
                }
            }
            self.pos = after;
        }
        if self.at(":=")? { Err(Stop::No) } else { Ok(e) }
    }

    /// `&(list | tuple | genexp | 'True' | 'None' | 'False')`.
    fn starts_with_display(&mut self, t0: usize) -> R<bool> {
        let s = self.toks[t0].s;
        if !matches!(s, "(" | "[") {
            return Ok(matches!(s, "True" | "None" | "False"));
        }
        let pos = std::mem::replace(&mut self.pos, t0);
        let atom = self.opt(Self::atom)?;
        self.pos = pos;
        Ok(atom.is_some_and(|a| a.t0 == t0 && matches!(a.e, E::List(_) | E::Tuple(_) | E::GenExp(..))))
    }

    fn expression(&mut self) -> R<Expr> {
        if !self.inv {
            return self.deeper(Self::plain_expression);
        }
        let start = self.pos;
        if let Some(known) = self.memo.get(&start) {
            return match known {
                Some((end, e)) => {
                    self.pos = *end;
                    Ok(e.skeleton())
                }
                None => Err(Stop::No),
            };
        }
        let r = self.deeper(Self::checked_expression);
        match &r {
            Ok(e) => {
                self.memo.insert(start, Some((self.pos, e.skeleton())));
            }
            Err(Stop::No) => {
                self.memo.insert(start, None);
            }
            Err(_) => {}
        }
        r
    }

    fn plain_expression(&mut self) -> R<Expr> {
        let t0 = self.pos;
        if self.at("lambda")? {
            return self.lambda();
        }
        let body = self.disjunction()?;
        self.conditional(t0, body)
    }

    /// `… if … else …` после первого операнда; без `else` остаётся сам операнд.
    fn conditional(&mut self, t0: usize, body: Expr) -> R<Expr> {
        let after = self.pos;
        if !self.eat("if")? {
            return Ok(body);
        }
        let Some(test) = self.opt(Self::disjunction)? else {
            self.pos = after;
            return Ok(body);
        };
        if self.inv && !matches!(self.peek()?.s, "else" | ":") {
            return self.raise(body.t0, "expected 'else' after 'if' expression");
        }
        let orelse = self.opt(|p| {
            p.need("else")?;
            p.expression()
        })?;
        match orelse {
            Some(orelse) => {
                let (body, test, orelse) = (Box::new(body), Box::new(test), Box::new(orelse));
                self.node(t0, E::IfExp { body, test, orelse })
            }
            None => {
                self.pos = after;
                Ok(body)
            }
        }
    }

    /// Выражение второго прохода: `invalid_expression` и `invalid_legacy_expression`.
    fn checked_expression(&mut self) -> R<Expr> {
        let t0 = self.pos;
        if self.eat("lambda")? {
            // в f-строке двоеточие lambda начинает формат
            self.opt(|p| p.params(true))?;
            if self.eat(":")? && self.is(K::FMid)? {
                return self.raise(t0, "f-string: lambda expressions are not allowed without parentheses");
            }
            self.pos = t0;
            return self.lambda();
        }
        let a = self.disjunction()?;
        let after = self.pos;
        // CPython сравнивает только длину имени: `c` и `ty` тоже считаются мягкими ключевыми словами
        let name = self.text(t0);
        let soft = self.toks[t0].k == K::Name && ["_", "case", "match", "type"].iter().any(|k| k.starts_with(name));
        let prefix = self.toks[t0].k == K::Name && self.toks.get(t0 + 1).is_some_and(|t| t.k == K::Str);
        let legacy = matches!(&a.e, E::Name(n) if n == "print" || n == "exec");
        if !soft && !prefix {
            self.inv = false;
            let b = self.opt(Self::expression);
            self.inv = true;
            if b?.is_some() && !legacy && self.toks[self.pos - 1].level > 0 {
                return self.raise(a.t0, "invalid syntax. Perhaps you forgot a comma?");
            }
            self.pos = after;
        }
        if self.toks[t0].k == K::Name {
            self.pos = t0 + 1;
            if !self.at("(")? && self.opt(Self::star_expressions)?.is_some() {
                let name = self.text(t0);
                if name == "print" || name == "exec" {
                    return self
                        .raise(t0, format!("Missing parentheses in call to '{name}'. Did you mean {name}(...)?"));
                }
            }
            self.pos = after;
        }
        self.conditional(t0, a)
    }

    fn yield_expr(&mut self) -> R<Expr> {
        let t0 = self.pos;
        self.need("yield")?;
        let from = self.opt(|p| {
            p.need("from")?;
            p.expression()
        })?;
        if let Some(e) = from {
            return self.node(t0, E::YieldFrom(Box::new(e)));
        }
        let e = self.opt(Self::star_expressions)?;
        self.node(t0, E::Yield(e.map(Box::new)))
    }

    fn disjunction(&mut self) -> R<Expr> {
        self.bool_chain("or", |p| p.bool_chain("and", Self::inversion))
    }

    fn bool_chain(&mut self, op: &str, item: impl Fn(&mut Self) -> R<Expr>) -> R<Expr> {
        let t0 = self.pos;
        let first = item(self)?;
        if !self.at(op)? {
            return Ok(first);
        }
        let mut v = vec![first];
        while let Some(e) = self.opt(|p| {
            p.need(op)?;
            item(p)
        })? {
            v.push(e);
        }
        if v.len() == 1 {
            return Ok(v.remove(0));
        }
        self.node(t0, E::Bool(op == "and", v))
    }

    fn inversion(&mut self) -> R<Expr> {
        let t0 = self.pos;
        if self.eat("not")? {
            let e = self.deeper(Self::inversion)?;
            return self.node(t0, E::Unary("not", Box::new(e)));
        }
        let first = self.binary(0)?;
        let mut v = vec![];
        while let Some(pair) = self.opt(|p| {
            let op = p.comparison_op()?;
            Ok((op, p.binary(0)?))
        })? {
            v.push(pair);
        }
        if v.is_empty() {
            return Ok(first);
        }
        self.node(t0, E::Compare(Box::new(first), v))
    }

    fn comparison_op(&mut self) -> R<&'static str> {
        let s = self.peek()?.s;
        match s {
            "==" | "!=" | "<=" | "<" | ">=" | ">" | "in" => {
                self.pos += 1;
                Ok(s)
            }
            "not" => {
                self.pos += 1;
                self.need("in")?;
                Ok("not in")
            }
            "is" => {
                self.pos += 1;
                Ok(if self.eat("not")? { "is not" } else { "is" })
            }
            _ => Err(Stop::No),
        }
    }

    /// Двухместные операции по старшинству, от `|` до `*`.
    fn binary(&mut self, min: u8) -> R<Expr> {
        let t0 = self.pos;
        let mut left = self.factor()?;
        loop {
            let op = self.peek()?.s;
            let level = match op {
                "|" => 1,
                "^" => 2,
                "&" => 3,
                "<<" | ">>" => 4,
                "+" | "-" => 5,
                "*" | "/" | "//" | "%" | "@" => 6,
                _ => return Ok(left),
            };
            if level <= min {
                return Ok(left);
            }
            let right = self.opt(|p| {
                p.pos += 1;
                p.binary(level)
            })?;
            let Some(right) = right else { return Ok(left) };
            left = self.node(t0, E::Bin(op, Box::new(left), Box::new(right)))?;
        }
    }

    fn factor(&mut self) -> R<Expr> {
        let t0 = self.pos;
        let op = self.peek()?.s;
        if matches!(op, "+" | "-" | "~") {
            self.pos += 1;
            let e = self.deeper(Self::factor)?;
            return self.node(t0, E::Unary(op, Box::new(e)));
        }
        let base = if op == "await" {
            self.pos += 1;
            let e = self.primary()?;
            self.node(t0, E::Await(Box::new(e)))?
        } else {
            self.primary()?
        };
        if !self.at("**")? {
            return Ok(base);
        }
        let right = self.opt(|p| {
            p.pos += 1;
            p.deeper(Self::factor)
        })?;
        match right {
            Some(e) => self.node(t0, E::Bin("**", Box::new(base), Box::new(e))),
            None => Ok(base),
        }
    }

    fn primary(&mut self) -> R<Expr> {
        let t0 = self.pos;
        let mut e = self.atom()?;
        loop {
            let after = self.pos;
            let boxed = |e| Box::new(e);
            match self.peek()?.s {
                "." => {
                    self.pos += 1;
                    if !self.is(K::Name)? {
                        self.pos = after;
                        return Ok(e);
                    }
                    let name = self.name()?;
                    e = self.node(t0, E::Attr(boxed(e), name))?;
                }
                "(" => match self.opt(Self::call_args)? {
                    Some(a) => e = self.node(t0, E::Call(boxed(e), a.pos, a.kw))?,
                    None => return Ok(e),
                },
                "[" => match self.opt(Self::subscript)? {
                    Some(i) => e = self.node(t0, E::Sub(boxed(e), boxed(i)))?,
                    None => return Ok(e),
                },
                _ => return Ok(e),
            }
        }
    }

    /// Одна цель присваивания без звёздочки.
    fn target(&mut self) -> R<Expr> {
        let e = self.primary()?;
        if invalid_target(&e, Target::Star).is_none() { Ok(e) } else { Err(Stop::No) }
    }

    fn star_target(&mut self) -> R<Expr> {
        let t0 = self.pos;
        if self.eat("*")? {
            let e = self.target()?;
            return self.node(t0, E::Starred(Box::new(e)));
        }
        self.target()
    }

    fn star_targets(&mut self) -> R<Expr> {
        self.sequence(Self::star_target)
    }

    fn call_args(&mut self) -> R<Args> {
        let open = self.pos;
        self.need("(")?;
        if self.eat(")")? {
            return Ok(Args::default());
        }
        let start = self.pos;
        let mut a = self.args()?;
        if a.pos.len() == 1 && a.kw.is_empty() && self.at_for()? && !matches!(a.pos[0].e, E::Starred(_)) {
            let comp = self.opt(|p| {
                let c = p.for_clauses()?;
                p.need(")")?;
                Ok(c)
            })?;
            if let Some(c) = comp {
                let e = a.pos.remove(0);
                a.pos.push(self.node(open, E::GenExp(Box::new(e), c))?);
                return Ok(a);
            }
        }
        self.end_args(start, &a)?;
        self.need(")")?;
        Ok(a)
    }

    /// Аргументы в скобках после имени класса.
    fn arguments(&mut self) -> R<()> {
        if self.at(")")? {
            return Ok(());
        }
        let start = self.pos;
        let a = self.args()?;
        self.end_args(start, &a)
    }

    /// Необязательная запятая после аргументов; дальше должна быть скобка.
    fn end_args(&mut self, start: usize, a: &Args) -> R<()> {
        let after = self.pos;
        self.eat(",")?;
        if self.at(")")? {
            return Ok(());
        }
        self.pos = after;
        if self.inv {
            self.bad_arguments(start, a)?;
        }
        Err(Stop::No)
    }

    fn at_for(&mut self) -> R<bool> {
        Ok(matches!(self.peek()?.s, "for" | "async"))
    }

    fn args(&mut self) -> R<Args> {
        let mut out = Args::default();
        // 0 — позиционные, 1 — именованные и `*`, 2 — именованные и `**`
        let mut stage = 0;
        loop {
            let before = self.pos;
            if !(out.pos.is_empty() && out.kw.is_empty()) && !self.eat(",")? {
                return Ok(out);
            }
            if stage == 0 {
                match self.opt(Self::positional)? {
                    Some(e) => {
                        out.pos.push(e);
                        continue;
                    }
                    None => stage = 1,
                }
            }
            if stage == 1 {
                match self.opt(|p| if p.at("*")? { Ok((None, p.starred_argument()?)) } else { p.keyword() })? {
                    Some((None, e)) => {
                        out.pos.push(e);
                        continue;
                    }
                    Some(k) => {
                        out.kw.push(k);
                        continue;
                    }
                    None => stage = 2,
                }
            }
            match self.opt(|p| if p.at("**")? { p.double_starred() } else { p.keyword() })? {
                Some(k) => out.kw.push(k),
                None if out.pos.is_empty() && out.kw.is_empty() => return Err(Stop::No),
                None => {
                    self.pos = before;
                    return Ok(out);
                }
            }
        }
    }

    fn positional(&mut self) -> R<Expr> {
        if self.at("*")? {
            return self.starred_argument();
        }
        let e = match self.walrus()? {
            Some(e) => e,
            None => self.expression()?,
        };
        if matches!(self.peek()?.s, "=" | ":=") { Err(Stop::No) } else { Ok(e) }
    }

    /// `'*' expression` в вызове и в индексе.
    fn starred_argument(&mut self) -> R<Expr> {
        let t0 = self.pos;
        self.need("*")?;
        let e = self.opt(Self::expression)?;
        if self.inv {
            match &e {
                None => return self.raise_last("Invalid star expression"),
                Some(_) => {
                    let after = self.pos;
                    if self.eat("=")? && self.opt(Self::expression)?.is_some() {
                        return self.raise(t0, "cannot assign to iterable argument unpacking");
                    }
                    self.pos = after;
                }
            }
        }
        match e {
            Some(e) => self.node(t0, E::Starred(Box::new(e))),
            None => Err(Stop::No),
        }
    }

    fn double_starred(&mut self) -> R<(Option<String>, Expr)> {
        let t0 = self.pos;
        self.need("**")?;
        let e = self.expression()?;
        if self.inv {
            let after = self.pos;
            if self.eat("=")? && self.opt(Self::expression)?.is_some() {
                return self.raise(t0, "cannot assign to keyword argument unpacking");
            }
            self.pos = after;
        }
        Ok((None, e))
    }

    fn keyword(&mut self) -> R<(Option<String>, Expr)> {
        let t0 = self.pos;
        let t = self.peek()?;
        if self.inv && matches!(t.s, "True" | "False" | "None") {
            self.pos += 1;
            if self.at("=")? {
                return self.raise(t0, format!("cannot assign to {}", t.s));
            }
            self.pos = t0;
        }
        if t.k == K::Name {
            let name = self.name()?;
            if self.eat("=")? {
                if self.inv && matches!(self.peek()?.s, "," | ")") {
                    return self.raise(t0, "expected argument value expression");
                }
                let e = self.expression()?;
                if self.inv && self.at_for()? && self.opt(Self::for_clauses)?.is_some() {
                    return self.raise(t0, "invalid syntax. Maybe you meant '==' or ':=' instead of '='?");
                }
                return Ok((Some(name), e));
            }
            self.pos = t0;
        }
        if self.inv {
            if let Some(e) = self.opt(Self::expression)? {
                if self.at("=")? {
                    return self.raise(
                        e.t0,
                        "expression cannot contain assignment, perhaps you meant \"==\"?",
                    );
                }
            }
        }
        Err(Stop::No)
    }

    fn bad_arguments(&mut self, start: usize, a: &Args) -> R<()> {
        const GENEXP: &str = "Generator expression must be parenthesized";
        let after = self.pos;
        let comma = self.eat(",")?;
        if comma && self.at("*")? {
            return self.raise(after, "iterable argument unpacking follows keyword argument unpacking");
        }
        self.pos = after;
        if self.at_for()? && self.opt(Self::for_clauses)?.is_some() {
            let single = a.pos.len() == 1 && a.kw.is_empty() && !matches!(a.pos[0].e, E::Starred(_));
            if single && self.at(",")? {
                return self.raise(a.pos[0].t0, GENEXP);
            }
            if a.pos.len() > 1 {
                return self.raise(a.pos[a.pos.len() - 1].t0, GENEXP);
            }
            if a.pos.len() == 1 && matches!(a.pos[0].e, E::Starred(_)) {
                return self.raise(start, "iterable unpacking cannot be used in comprehension");
            }
        }
        self.pos = after;
        if comma {
            self.pos += 1;
            if let Some(e) = self.opt(Self::expression)? {
                if self.at_for()? && self.opt(Self::for_clauses)?.is_some() {
                    return self.raise(e.t0, GENEXP);
                }
            }
            self.pos = after + 1;
            if self.opt(Self::args)?.is_some() {
                let unpacking = a.kw.iter().any(|(name, _)| name.is_none());
                let what = if unpacking { "keyword argument unpacking" } else { "keyword argument" };
                return self.raise_last(format!("positional argument follows {what}"));
            }
            self.pos = after;
        }
        Ok(())
    }

    fn subscript(&mut self) -> R<Expr> {
        self.need("[")?;
        let t0 = self.pos;
        let star = self.at("*")?;
        let first = self.slice()?;
        let mut comma = self.eat(",")?;
        let index = if comma || star {
            let mut v = vec![first];
            while comma {
                match self.opt(Self::slice)? {
                    Some(e) => v.push(e),
                    None => break,
                }
                comma = self.eat(",")?;
            }
            self.node(t0, E::Tuple(v))?
        } else {
            first
        };
        self.need("]")?;
        Ok(index)
    }

    fn slice(&mut self) -> R<Expr> {
        let t0 = self.pos;
        if self.at("*")? {
            return self.starred_argument();
        }
        if let Some(e) = self.walrus()? {
            return Ok(e);
        }
        let lower = if self.at(":")? { None } else { Some(self.expression()?) };
        if !self.eat(":")? {
            return match lower {
                Some(e) => self.named_tail(t0, e),
                None => Err(Stop::No),
            };
        }
        let upper = self.opt(Self::expression)?;
        let step = if self.eat(":")? { self.opt(Self::expression)? } else { None };
        self.node(t0, E::Slice(lower.map(Box::new), upper.map(Box::new), step.map(Box::new)))
    }

    fn for_clauses(&mut self) -> R<Vec<Comp>> {
        let mut out = vec![self.for_clause()?];
        while self.at_for()? {
            match self.opt(Self::for_clause)? {
                Some(c) => out.push(c),
                None => break,
            }
        }
        Ok(out)
    }

    fn for_clause(&mut self) -> R<Comp> {
        let is_async = self.eat("async")?;
        self.need("for")?;
        let targets = self.pos;
        let target = self.opt(|p| {
            let t = p.star_targets()?;
            p.need("in")?;
            Ok(t)
        })?;
        let Some(target) = target else {
            self.bad_for_target(targets)?;
            return Err(Stop::No);
        };
        let iter = self.disjunction()?;
        let mut ifs = vec![];
        while let Some(e) = self.opt(|p| {
            p.need("if")?;
            p.disjunction()
        })? {
            ifs.push(e);
        }
        Ok(Comp { is_async, target, iter, ifs })
    }

    // ---- атомы ----

    fn atom(&mut self) -> R<Expr> {
        let t0 = self.pos;
        let t = self.peek()?;
        let c = match t.k {
            K::Name => {
                let name = self.name()?;
                return self.node(t0, E::Name(name));
            }
            K::Num => {
                self.pos += 1;
                self.number(t0)?
            }
            K::Str | K::FStart => return self.strings(),
            K::Kw => {
                let c = match t.s {
                    "None" => Const::None,
                    "True" => Const::True,
                    "False" => Const::False,
                    _ => return Err(Stop::No),
                };
                self.pos += 1;
                c
            }
            K::Op => match t.s {
                "(" => return self.paren(),
                "[" => return self.list(),
                "{" => return self.braces(),
                "..." => {
                    self.pos += 1;
                    Const::Ellipsis
                }
                _ => return Err(Stop::No),
            },
            _ => return Err(Stop::No),
        };
        self.node(t0, E::Const(c))
    }

    fn number(&self, i: usize) -> R<Const> {
        py_lit::number(self.text(i))
            .map_err(|msg| Stop::Error(SynErr { line: self.toks[i].line, offset: 0, msg }))
    }

    /// Звёздочка перед элементом скобок, с которой не разобрался обычный путь.
    fn bad_star(&mut self) -> R<()> {
        if self.inv && self.at("*")? {
            let e = self.starred_argument()?;
            if self.at_for()? && self.opt(Self::for_clauses)?.is_some() {
                return self.raise(e.t0, "iterable unpacking cannot be used in comprehension");
            }
        }
        Ok(())
    }

    /// Первый элемент скобок.
    fn first_item(&mut self) -> R<Expr> {
        let start = self.pos;
        match self.opt(Self::star_named_expression)? {
            Some(e) => Ok(e),
            None => {
                self.pos = start;
                self.bad_star()?;
                Err(Stop::No)
            }
        }
    }

    fn paren(&mut self) -> R<Expr> {
        let t0 = self.pos;
        self.pos += 1;
        if self.eat(")")? {
            return self.node(t0, E::Tuple(vec![]));
        }
        if self.at("yield")? {
            let e = self.yield_expr()?;
            self.need(")")?;
            return Ok(e);
        }
        let at = self.pos;
        if self.inv && self.eat("**")? {
            self.expression()?;
            self.need(")")?;
            return self.raise(at, "cannot use double starred expression here");
        }
        let first = self.first_item()?;
        let starred = matches!(first.e, E::Starred(_));
        if self.eat(",")? {
            let mut v = vec![first];
            if let Some((rest, _)) = self.opt(Self::star_named_items)? {
                v.extend(rest);
            }
            self.need(")")?;
            return self.node(t0, E::Tuple(v));
        }
        if starred {
            if self.inv && self.at(")")? {
                return self.raise(at, "cannot use starred expression here");
            }
            self.pos = at;
            self.bad_star()?;
            return Err(Stop::No);
        }
        if self.eat(")")? {
            return Ok(first);
        }
        let c = self.for_clauses()?;
        self.need(")")?;
        self.node(t0, E::GenExp(Box::new(first), c))
    }

    /// `[a, b for …]`: цель генератора без скобок.
    fn bad_comprehension(&mut self, first: usize, several: bool) -> R<()> {
        if self.inv && several && self.at_for()? && self.opt(Self::for_clauses)?.is_some() {
            return self.raise(first, "did you forget parentheses around the comprehension target?");
        }
        Ok(())
    }

    fn list(&mut self) -> R<Expr> {
        let t0 = self.pos;
        self.pos += 1;
        if self.eat("]")? {
            return self.node(t0, E::List(vec![]));
        }
        let at = self.pos;
        self.first_item()?;
        self.pos = at;
        let (mut v, comma) = self.star_named_items()?;
        if self.eat("]")? {
            return self.node(t0, E::List(v));
        }
        self.bad_comprehension(v[0].t0, v.len() > 1 || comma)?;
        if v.len() > 1 || comma || !self.at_for()? {
            return Err(Stop::No);
        }
        if matches!(v[0].e, E::Starred(_)) {
            self.pos = at;
            self.bad_star()?;
            return Err(Stop::No);
        }
        let c = self.for_clauses()?;
        self.need("]")?;
        self.node(t0, E::ListComp(Box::new(v.remove(0)), c))
    }

    fn braces(&mut self) -> R<Expr> {
        let t0 = self.pos;
        self.pos += 1;
        if self.eat("}")? {
            return self.node(t0, E::Dict(vec![]));
        }
        let at = self.pos;
        if self.at("**")? {
            return self.dict(t0, None);
        }
        if !self.at("*")? && self.walrus()?.is_none() {
            let key = self.expression()?;
            if self.at(":")? {
                return self.dict(t0, Some(key));
            }
        }
        self.pos = at;
        self.first_item()?;
        self.pos = at;
        let (mut v, comma) = self.star_named_items()?;
        if self.eat("}")? {
            return self.node(t0, E::Set(v));
        }
        self.bad_comprehension(v[0].t0, v.len() > 1 || comma)?;
        if v.len() > 1 || comma || !self.at_for()? {
            return Err(Stop::No);
        }
        if matches!(v[0].e, E::Starred(_)) {
            self.pos = at;
            self.bad_star()?;
            return Err(Stop::No);
        }
        let c = self.for_clauses()?;
        self.need("}")?;
        self.node(t0, E::SetComp(Box::new(v.remove(0)), c))
    }

    /// Значение пары словаря; стоит на двоеточии.
    fn dict_value(&mut self) -> R<Expr> {
        let colon = self.pos;
        self.need(":")?;
        if self.inv {
            if matches!(self.peek()?.s, "}" | ",") {
                return self.raise(colon, "expression expected after dictionary key and ':'");
            }
            let at = self.pos;
            if self.at("*")? && self.opt(Self::starred)?.is_some() {
                return self.raise(at, "cannot use a starred expression in a dictionary value");
            }
        }
        self.expression()
    }

    fn dict(&mut self, t0: usize, key: Option<Expr>) -> R<Expr> {
        let mut v = vec![];
        match key {
            Some(k) => {
                let value = self.dict_value()?;
                if self.at_for()? {
                    let c = self.for_clauses()?;
                    self.need("}")?;
                    return self.node(t0, E::DictComp(Box::new(k), Box::new(value), c));
                }
                v.push((Some(k), value));
            }
            None => {
                let at = self.pos;
                self.pos += 1;
                let value = self.binary(0)?;
                if self.inv && self.at_for()? {
                    self.for_clauses()?;
                    self.need("}")?;
                    return self.raise(at, "dict unpacking cannot be used in dict comprehension");
                }
                v.push((None, value));
            }
        }
        while self.eat(",")? && !self.at("}")? {
            if self.eat("**")? {
                v.push((None, self.binary(0)?));
                continue;
            }
            let inv = std::mem::replace(&mut self.inv, false);
            let k = self.expression();
            self.inv = inv;
            let k = k?;
            if self.inv && !self.at(":")? {
                // место — последний знак ключа
                let last = self.toks[k.t1];
                let line = self.toks[k.t0].line;
                let offset = self.lex.chars(self.src[..last.b].rfind('\n').map_or(0, |i| i + 1).max(last.ls), last.b);
                let msg = "':' expected after dictionary key".into();
                return Err(Stop::Error(SynErr { line, offset, msg }));
            }
            v.push((Some(k), self.dict_value()?));
        }
        self.need("}")?;
        self.node(t0, E::Dict(v))
    }

    // ---- строки ----

    fn strings(&mut self) -> R<Expr> {
        let t0 = self.pos;
        let mut parts: Vec<FPart> = vec![];
        let mut bytes: Option<Vec<u8>> = None;
        let (mut text, mut formatted, mut unicode_mark) = (false, false, false);
        loop {
            let i = self.pos;
            match self.peek()?.k {
                K::Str => {
                    self.pos += 1;
                    let raw = self.text(i).to_string();
                    let quote = raw.find(['"', '\'']).unwrap_or(0);
                    let prefix = raw[..quote].to_ascii_lowercase();
                    let size = if raw.len() >= quote + 6 && raw[quote..].starts_with(&raw[quote..=quote].repeat(3)) {
                        3
                    } else {
                        1
                    };
                    let body = &raw[quote + size..raw.len() - size];
                    let is_raw = prefix.contains('r');
                    unicode_mark |= i == t0 && prefix == "u";
                    if prefix.contains('b') {
                        if !body.is_ascii() {
                            return self.raise(i, "bytes can only contain ASCII literal characters");
                        }
                        match py_lit::bytes(body.as_bytes(), is_raw) {
                            Ok(b) => bytes.get_or_insert_default().extend(b),
                            Err(msg) => return self.raise_last(msg),
                        }
                    } else {
                        text = true;
                        let s = self.decode(body, is_raw)?;
                        push_text(&mut parts, s);
                    }
                }
                K::FStart => {
                    (text, formatted) = (true, true);
                    self.fstring(&mut parts)?;
                }
                _ => break,
            }
        }
        if bytes.is_some() && text {
            return self.raise_last("cannot mix bytes and nonbytes literals");
        }
        if let Some(b) = bytes {
            return self.node(t0, E::Const(Const::Bytes(b)));
        }
        if formatted {
            parts.retain(|p| !matches!(p, FPart::Lit(s) if s.is_empty()));
            return self.node(t0, E::Joined(parts));
        }
        let s = match parts.pop() {
            Some(FPart::Lit(s)) => s,
            _ => vec![],
        };
        self.node(t0, E::Const(Const::Str(s, unicode_mark)))
    }

    fn decode(&mut self, body: &str, raw: bool) -> R<Vec<u32>> {
        match py_lit::unicode(body, raw) {
            Ok(d) => {
                self.named |= d.named;
                Ok(d.text)
            }
            Err(msg) => self.raise_last(msg),
        }
    }

    fn fstring(&mut self, parts: &mut Vec<FPart>) -> R<()> {
        let raw = self.text(self.pos).contains(['r', 'R']);
        self.pos += 1;
        // тексты расшифровываются, когда строка прочитана до конца
        let mut own: Vec<Result<usize, Vec<FPart>>> = vec![];
        loop {
            let i = self.pos;
            let t = self.peek()?;
            match t.k {
                K::FMid => {
                    self.pos += 1;
                    own.push(Ok(i));
                }
                K::FEnd => {
                    self.pos += 1;
                    break;
                }
                _ if t.s == "{" => {
                    let mut field = vec![];
                    self.deeper(|p| p.field(&mut field))?;
                    own.push(Err(field));
                }
                _ => return Err(Stop::No),
            }
        }
        for x in own {
            match x {
                Ok(i) => {
                    let s = self.text(i).to_string();
                    let s = self.decode(&s, raw)?;
                    push_text(parts, s);
                }
                Err(field) => {
                    for p in field {
                        match p {
                            FPart::Lit(s) => push_text(parts, s),
                            p => parts.push(p),
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// `{выражение=!r:формат}`.
    fn field(&mut self, out: &mut Vec<FPart>) -> R<()> {
        let open = self.pos;
        self.pos += 1;
        if self.inv {
            let s = self.peek()?.s;
            if matches!(s, "=" | "!" | ":" | "}") {
                return self.raise(self.pos, format!("f-string: valid expression required before '{s}'"));
            }
        }
        let value = if self.at("yield")? { self.opt(Self::yield_expr)? } else { self.opt(Self::star_expressions)? };
        let Some(value) = value else {
            return self.bad_field("f-string: expecting a valid expression after '{'");
        };
        let s = self.peek()?.s;
        if !matches!(s, "=" | "!" | ":" | "}") {
            return self.bad_field("f-string: expecting '=', or '!', or ':', or '}'");
        }
        let debug = self.eat("=")?;
        if debug && !matches!(self.peek()?.s, "!" | ":" | "}") {
            return self.bad_field("f-string: expecting '!', or ':', or '}'");
        }
        let end = self.toks[self.pos].a;
        let mut conv = None;
        let mark = self.pos;
        if self.eat("!")? {
            if !self.is(K::Name)? {
                let missing = matches!(self.peek()?.s, ":" | "}");
                return self.bad_field(if missing {
                    "f-string: missing conversion character"
                } else {
                    "f-string: invalid conversion character"
                });
            }
            let at = self.pos;
            let name = self.name()?;
            if self.toks[mark].b != self.toks[at].a {
                let msg = "f-string: conversion type must come right after the exclamanation mark";
                return self.raise(mark, msg);
            }
            match name.as_str() {
                "s" | "r" | "a" => conv = name.chars().next(),
                _ => {
                    let name = super::py_expr::repr(&name);
                    let msg = format!("f-string: invalid conversion character {name}: expected 's', 'r', or 'a'");
                    return self.raise(at, msg);
                }
            }
            if !matches!(self.peek()?.s, ":" | "}") {
                return self.bad_field("f-string: expecting ':' or '}'");
            }
        }
        let mut spec = None;
        if self.eat(":")? {
            let mut parts = vec![];
            loop {
                let i = self.pos;
                let t = self.peek()?;
                if t.k == K::FMid {
                    self.pos += 1;
                    let s = self.text(i).to_string();
                    let s = self.decode(&s, false)?;
                    push_text(&mut parts, s);
                } else if t.s == "{" {
                    if self.opt(|p| p.deeper(|p| p.field(&mut parts)))?.is_none() {
                        break;
                    }
                } else {
                    break;
                }
            }
            parts.retain(|p| !matches!(p, FPart::Lit(s) if s.is_empty()));
            spec = Some(parts);
            if !self.at("}")? {
                return self.bad_field("f-string: expecting '}', or format specs");
            }
        }
        if debug {
            let raw = &self.src[self.toks[open].b..end];
            push_text(out, without_comments(raw).chars().map(|c| c as u32).collect());
            if conv.is_none() && spec.is_none() {
                conv = Some('r');
            }
        }
        out.push(FPart::Field { value: B::new(value), conv, spec });
        if !self.eat("}")? {
            return self.bad_field("f-string: expecting '}'");
        }
        Ok(())
    }

    fn bad_field<T>(&mut self, msg: &str) -> R<T> {
        self.peek()?;
        if self.inv { self.raise(self.pos, msg) } else { Err(Stop::No) }
    }
}

fn push_text(parts: &mut Vec<FPart>, s: Vec<u32>) {
    match parts.last_mut() {
        Some(FPart::Lit(last)) => last.extend(s),
        _ => parts.push(FPart::Lit(s)),
    }
}

/// Текст поля `{x=}` без комментариев; решётка внутри строк — не комментарий.
fn without_comments(raw: &str) -> String {
    if !raw.contains('#') {
        return raw.into();
    }
    let (mut out, mut quote, mut comment) = (String::new(), None, false);
    for c in raw.chars() {
        match (comment, quote, c) {
            (true, _, '\n') => comment = false,
            (true, ..) => continue,
            (_, None, '#') => {
                comment = true;
                continue;
            }
            (_, None, '\'' | '"') => quote = Some(c),
            (_, Some(q), _) if q == c => quote = None,
            _ => {}
        }
        out.push(c);
    }
    out
}
