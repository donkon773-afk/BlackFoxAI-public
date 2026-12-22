//! Разбор кода Python для хаба (`python_outline`, `python_syntax`, проверка кода в ответах): структура классов и
//! функций и первая ошибка синтаксиса. Код не исполняется, интерпретатор Python не нужен.

use crate::t_dev::py_parse::{self, Fail, Kind, Node};

/// Класс или функция; порядок — как в файле, вложенность — `depth`.
pub struct Definition {
    pub depth: usize,
    pub name: String,
    /// `class`, `def` или `async def`.
    pub kind: &'static str,
    /// Первая строка вместе с декораторами.
    pub start: u32,
    pub end: u32,
}

pub enum Problem {
    /// `kind` — класс исключения Python: SyntaxError, IndentationError или TabError.
    Syntax { kind: &'static str, line: u32, column: u32, message: String },
    TooDeep,
}

fn collect(nodes: &[Node], depth: usize, out: &mut Vec<Definition>) {
    for n in nodes {
        match n {
            Node::Block(body) => collect(body, depth, out),
            Node::Def(d) => {
                let kind = match d.kind {
                    Kind::Class => "class",
                    Kind::Function => "def",
                    Kind::Async => "async def",
                };
                out.push(Definition { depth, name: d.name.clone(), kind, start: d.start, end: d.end_line });
                collect(&d.body, depth + 1, out);
            }
        }
    }
}

/// Определения кода или первая ошибка — как `ast.parse`.
pub fn definitions(source: &str) -> Result<Vec<Definition>, Problem> {
    py_parse::with_tree(source, |tree| match tree {
        Ok(t) => {
            let mut out = vec![];
            collect(&t.body, 0, &mut out);
            Ok(out)
        }
        Err(Fail::Deep) => Err(Problem::TooDeep),
        Err(Fail::Syntax(e)) => {
            let kind = if e.msg.starts_with("inconsistent use of tabs") {
                "TabError"
            } else if e.msg.contains("indent") {
                "IndentationError"
            } else {
                "SyntaxError"
            };
            Err(Problem::Syntax { kind, line: e.line, column: e.offset as u32, message: e.msg })
        }
    })
}
