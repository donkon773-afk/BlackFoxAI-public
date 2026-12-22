//! data.sql: один читающий запрос по CSV в SQLite в памяти. SQLite собран из исходников крейта `libsqlite3-sys`.
//!
//! Защита та же, что в Python: таблицы загружаются до запрета, затем разрешены только чтение и три справочных
//! PRAGMA, опасные функции отключены, запрос по сроку прерывается, строк отдаётся не больше `MAX_RESULT`.

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr;
use std::time::{Duration, Instant};

use libsqlite3_sys as ffi;
use serde_json::Value;

use super::csv;
use super::dec::Dec;
use crate::FileArg;

const MAX_SQL_ROWS: usize = 100_000;
pub const MAX_RESULT: usize = 2000;
pub const SQL_TIME: Duration = Duration::from_secs(25);
/// Команд SQLite между проверками времени.
const SQL_STEP: c_int = 5_000;
const PRAGMAS: [&str; 3] = ["table_info", "table_list", "database_list"];
const FORBIDDEN: [&str; 5] = ["randomblob", "zeroblob", "load_extension", "readfile", "writefile"];

pub struct Answer {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// Строк больше, чем показано.
    pub more: bool,
}

/// Что видят обработчики SQLite во время запроса.
struct Guard {
    deadline: Instant,
    denied: RefCell<Option<String>>,
}

/// Имя из SQLite; пустой указатель — пустая строка.
///
/// # Safety
/// `p` — ноль или строка с нулём на конце, живая на время вызова.
unsafe fn name(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: условие функции
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

/// Разрешение на каждое действие запроса (`authorizer`).
unsafe extern "C" fn authorize(
    guard: *mut c_void,
    action: c_int,
    arg1: *const c_char,
    arg2: *const c_char,
    _database: *const c_char,
    _trigger: *const c_char,
) -> c_int {
    // SAFETY: guard — `Guard` из `Db::protect`, он живёт дольше соединения; строки передаёт SQLite
    let (guard, arg1, arg2) = unsafe { (&*guard.cast::<Guard>(), name(arg1), name(arg2)) };
    let why = match action {
        ffi::SQLITE_SELECT | ffi::SQLITE_READ | ffi::SQLITE_RECURSIVE => return ffi::SQLITE_OK,
        ffi::SQLITE_FUNCTION => {
            // имя функции SQLite передаёт вторым аргументом
            let function = arg2.to_lowercase();
            if !FORBIDDEN.contains(&function.as_str()) {
                return ffi::SQLITE_OK;
            }
            format!("функция {function} отключена")
        }
        ffi::SQLITE_PRAGMA if PRAGMAS.contains(&arg1.to_lowercase().as_str()) => return ffi::SQLITE_OK,
        _ => "разрешено только чтение".into(),
    };
    *guard.denied.borrow_mut() = Some(why);
    ffi::SQLITE_DENY
}

unsafe extern "C" fn out_of_time(guard: *mut c_void) -> c_int {
    // SAFETY: тот же `Guard`, что в `authorize`
    let guard = unsafe { &*guard.cast::<Guard>() };
    c_int::from(Instant::now() > guard.deadline)
}

struct Db {
    raw: *mut ffi::sqlite3,
    /// Адрес отдан SQLite: в `Box`, чтобы не менялся; освобождается после закрытия соединения.
    guard: Box<Guard>,
}

impl Drop for Db {
    fn drop(&mut self) {
        // SAFETY: соединение своё; запросы заимствуют `Db`, значит, уже завершены
        unsafe { ffi::sqlite3_close(self.raw) };
    }
}

struct Stmt<'a> {
    raw: *mut ffi::sqlite3_stmt,
    db: &'a Db,
}

impl Drop for Stmt<'_> {
    fn drop(&mut self) {
        // SAFETY: запрос создан в `Db::prepare` и завершается один раз
        unsafe { ffi::sqlite3_finalize(self.raw) };
    }
}

impl Db {
    fn open(limit: Duration) -> Result<Db, String> {
        let mut raw = ptr::null_mut();
        let flags = ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_MEMORY;
        // SAFETY: имя с нулём на конце, место под указатель своё; соединение закрывает `Drop` и при ошибке
        let rc = unsafe { ffi::sqlite3_open_v2(c":memory:".as_ptr(), &mut raw, flags, ptr::null()) };
        let guard = Box::new(Guard { deadline: Instant::now() + limit, denied: RefCell::new(None) });
        let db = Db { raw, guard };
        db.check(rc)?;
        for (name, args, f) in &MATH {
            let flags = ffi::SQLITE_UTF8 | ffi::SQLITE_DETERMINISTIC | ffi::SQLITE_INNOCUOUS;
            let data = ptr::from_ref(f).cast_mut().cast();
            // SAFETY: таблица функций статическая, `math` соответствует описанию xFunc
            db.check(unsafe {
                ffi::sqlite3_create_function_v2(db.raw, name.as_ptr(), *args, flags, data, Some(math), None, None, None)
            })?;
        }
        Ok(db)
    }

    /// С этого места — только чтение и только до срока.
    fn protect(&mut self, limit: Duration) -> Result<(), String> {
        self.guard.deadline = Instant::now() + limit;
        let guard = ptr::from_ref::<Guard>(&self.guard).cast_mut().cast();
        // SAFETY: guard живёт дольше соединения, обработчики читают его только по общей ссылке
        let rc = unsafe {
            ffi::sqlite3_progress_handler(self.raw, SQL_STEP, Some(out_of_time), guard);
            ffi::sqlite3_set_authorizer(self.raw, Some(authorize), guard)
        };
        self.check(rc)
    }

    fn message(&self) -> String {
        // SAFETY: соединение живое, строка копируется сразу
        unsafe { name(ffi::sqlite3_errmsg(self.raw)) }
    }

    fn check(&self, rc: c_int) -> Result<(), String> {
        if matches!(rc, ffi::SQLITE_OK | ffi::SQLITE_ROW | ffi::SQLITE_DONE) {
            Ok(())
        } else {
            Err(self.message())
        }
    }

    fn prepare(&self, sql: &str) -> Result<Stmt<'_>, String> {
        if sql.contains('\0') {
            return Err("the query contains a null character".into());
        }
        let len = c_int::try_from(sql.len()).map_err(|_| "query string is too large")?;
        let (mut raw, mut tail) = (ptr::null_mut(), ptr::null());
        // SAFETY: длина передана, оба указателя — на свои переменные
        let rc = unsafe { ffi::sqlite3_prepare_v2(self.raw, sql.as_ptr().cast(), len, &mut raw, &mut tail) };
        let stmt = Stmt { raw, db: self };
        self.check(rc)?;
        let used = (tail as usize).saturating_sub(sql.as_ptr() as usize);
        if !super::strip(sql.get(used..).unwrap_or("")).is_empty() {
            return Err("You can only execute one statement at a time.".into());
        }
        Ok(stmt)
    }

    fn exec(&self, sql: &str) -> Result<(), String> {
        self.prepare(sql)?.step().map(|_| ())
    }
}

impl Stmt<'_> {
    /// `true` — есть строка.
    fn step(&self) -> Result<bool, String> {
        // SAFETY: запрос живой
        let rc = unsafe { ffi::sqlite3_step(self.raw) };
        self.db.check(rc)?;
        Ok(rc == ffi::SQLITE_ROW)
    }

    fn insert(&self, row: &[&str]) -> Result<(), String> {
        for (i, cell) in row.iter().enumerate() {
            // SAFETY: SQLite копирует текст сразу (SQLITE_TRANSIENT), длина передана в байтах
            self.db.check(unsafe {
                ffi::sqlite3_bind_text(
                    self.raw,
                    i as c_int + 1,
                    cell.as_ptr().cast(),
                    cell.len() as c_int,
                    ffi::SQLITE_TRANSIENT(),
                )
            })?;
        }
        self.step()?;
        // SAFETY: запрос живой; ошибка выполнения уже проверена в `step`
        unsafe { ffi::sqlite3_reset(self.raw) };
        Ok(())
    }

    fn columns(&self) -> Vec<String> {
        // SAFETY: номера столбцов — в пределах числа столбцов, имя копируется сразу
        unsafe {
            (0..ffi::sqlite3_column_count(self.raw)).map(|i| name(ffi::sqlite3_column_name(self.raw, i))).collect()
        }
    }

    /// Значение текущей строки. Двоичное — как `str(bytes)`, бесконечность — словом: в JSON их нет.
    fn value(&self, i: usize, column: &str) -> Result<Value, String> {
        let i = i as c_int;
        // SAFETY: строка прочитана, столбец существует; байты копируются до следующего вызова SQLite
        unsafe {
            let bytes = |p: *const u8| match ffi::sqlite3_column_bytes(self.raw, i) as usize {
                n if n > 0 && !p.is_null() => std::slice::from_raw_parts(p, n).to_vec(),
                _ => vec![],
            };
            Ok(match ffi::sqlite3_column_type(self.raw, i) {
                ffi::SQLITE_NULL => Value::Null,
                ffi::SQLITE_INTEGER => ffi::sqlite3_column_int64(self.raw, i).into(),
                ffi::SQLITE_FLOAT => match ffi::sqlite3_column_double(self.raw, i) {
                    f if f.is_finite() => f.into(),
                    f => f.to_string().into(),
                },
                ffi::SQLITE_BLOB => bytes_repr(&bytes(ffi::sqlite3_column_blob(self.raw, i).cast())).into(),
                _ => String::from_utf8(bytes(ffi::sqlite3_column_text(self.raw, i)))
                    .map_err(|_| format!("в столбце «{column}» не текст UTF-8"))?
                    .into(),
            })
        }
    }
}

/// `str(bytes)`.
fn bytes_repr(data: &[u8]) -> String {
    let quote = if data.contains(&b'\'') && !data.contains(&b'"') { '"' } else { '\'' };
    let mut out = format!("b{quote}");
    for b in data {
        match b {
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\\' => out.push_str("\\\\"),
            b if char::from(*b) == quote => out.extend(['\\', quote]),
            0x20..=0x7e => out.push(char::from(*b)),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out.push(quote);
    out
}

// ---- математические функции --------------------------------------------------------------------------------------

/// SQLite в Python собран с SQLITE_ENABLE_MATH_FUNCTIONS, крейт этот ключ не ставит — функции добавляются здесь.
enum Math {
    /// Округление: целое остаётся целым.
    Whole(fn(f64) -> f64),
    One(fn(f64) -> f64),
    Two(fn(f64, f64) -> f64),
    /// Логарифм: от неположительного числа — NULL.
    Log(fn(f64) -> f64),
    /// `log(основание, число)`.
    LogBase,
    Pi,
}

static MATH: [(&CStr, c_int, Math); 30] = [
    (c"ceil", 1, Math::Whole(f64::ceil)),
    (c"ceiling", 1, Math::Whole(f64::ceil)),
    (c"floor", 1, Math::Whole(f64::floor)),
    (c"trunc", 1, Math::Whole(f64::trunc)),
    (c"ln", 1, Math::Log(f64::ln)),
    (c"log", 1, Math::Log(f64::log10)),
    (c"log10", 1, Math::Log(f64::log10)),
    (c"log2", 1, Math::Log(f64::log2)),
    (c"log", 2, Math::LogBase),
    (c"exp", 1, Math::One(f64::exp)),
    (c"pow", 2, Math::Two(f64::powf)),
    (c"power", 2, Math::Two(f64::powf)),
    (c"mod", 2, Math::Two(|a, b| a % b)),
    (c"acos", 1, Math::One(f64::acos)),
    (c"asin", 1, Math::One(f64::asin)),
    (c"atan", 1, Math::One(f64::atan)),
    (c"atan2", 2, Math::Two(f64::atan2)),
    (c"cos", 1, Math::One(f64::cos)),
    (c"sin", 1, Math::One(f64::sin)),
    (c"tan", 1, Math::One(f64::tan)),
    (c"cosh", 1, Math::One(f64::cosh)),
    (c"sinh", 1, Math::One(f64::sinh)),
    (c"tanh", 1, Math::One(f64::tanh)),
    (c"acosh", 1, Math::One(f64::acosh)),
    (c"asinh", 1, Math::One(f64::asinh)),
    (c"atanh", 1, Math::One(f64::atanh)),
    (c"sqrt", 1, Math::One(f64::sqrt)),
    (c"radians", 1, Math::One(f64::to_radians)),
    (c"degrees", 1, Math::One(f64::to_degrees)),
    (c"pi", 0, Math::Pi),
];

unsafe extern "C" fn math(ctx: *mut ffi::sqlite3_context, _count: c_int, args: *mut *mut ffi::sqlite3_value) {
    // SAFETY: данные функции — строка таблицы MATH; число аргументов SQLite проверяет по описанию функции
    unsafe {
        let f = &*ffi::sqlite3_user_data(ctx).cast::<Math>();
        let kind = |i: usize| ffi::sqlite3_value_numeric_type(*args.add(i));
        let arg = |i: usize| {
            matches!(kind(i), ffi::SQLITE_INTEGER | ffi::SQLITE_FLOAT).then(|| ffi::sqlite3_value_double(*args.add(i)))
        };
        let positive = |i: usize| arg(i).filter(|x| *x > 0.0);
        let result = match f {
            Math::Whole(_) if kind(0) == ffi::SQLITE_INTEGER => {
                return ffi::sqlite3_result_int64(ctx, ffi::sqlite3_value_int64(*args));
            }
            Math::Whole(f) | Math::One(f) => arg(0).map(f),
            Math::Two(f) => arg(0).zip(arg(1)).map(|(a, b)| f(a, b)),
            Math::Log(f) => positive(0).map(f),
            Math::LogBase => {
                // тип второго аргумента SQLite не проверяет: «1,5» — это 1
                let x = ffi::sqlite3_value_double(*args.add(1));
                positive(0).filter(|b| *b > 1.0 && x > 0.0).map(|b| x.ln() / b.ln())
            }
            Math::Pi => Some(std::f64::consts::PI),
        };
        match result {
            Some(x) => ffi::sqlite3_result_double(ctx, x),
            None => ffi::sqlite3_result_null(ctx),
        }
    }
}

// ---- запрос ------------------------------------------------------------------------------------------------------

/// `_check_single`: точка с запятой вне строк и комментариев не должна открывать второй запрос.
pub fn check_single(query: &str) -> Result<(), String> {
    let q: Vec<char> = query.chars().collect();
    let mut i = 0;
    while i < q.len() {
        match (q[i], q.get(i + 1)) {
            (quote @ ('\'' | '"' | '`'), _) => {
                let mut j = i + 1;
                loop {
                    match q.get(j) {
                        None => return Err(format!("В запросе не закрыта кавычка {quote}")),
                        Some(c) if *c != quote => j += 1,
                        Some(_) if quote != '`' && q.get(j + 1) == Some(&quote) => j += 2,
                        Some(_) => break,
                    }
                }
                i = j + 1;
            }
            ('-', Some('-')) => i = (i..q.len()).find(|k| q[*k] == '\n').map_or(q.len(), |k| k + 1),
            ('/', Some('*')) => {
                let end = (i + 2..q.len()).find(|k| q[*k] == '*' && q.get(k + 1) == Some(&'/'));
                i = end.ok_or("В запросе не закрыт комментарий /*")? + 2;
            }
            (';', _) if !q[i + 1..].iter().all(|c| super::is_space(*c)) => {
                return Err("Выполняйте по одному запросу за раз — после «;» в тексте есть ещё команды".into())
            }
            _ => i += 1,
        }
    }
    Ok(())
}

/// «007» и «-01» — похоже на код: такой столбец остаётся текстом.
fn is_id_like(cell: &str) -> bool {
    let b = cell.strip_prefix(['+', '-']).unwrap_or(cell).as_bytes();
    b.len() > 1 && b[0] == b'0' && b[1].is_ascii_digit()
}

fn load_table(db: &Db, table: &str, file: &FileArg, delim: &str) -> Result<(), String> {
    let (header, rows) = csv::read(&file.text()?, delim, MAX_SQL_ROWS)?;
    let quoted = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    let columns: Vec<String> = header
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let numeric = !rows.is_empty()
                && rows.iter().map(|r| super::strip(&r[i])).all(|cell| {
                    cell.is_empty() || (!is_id_like(cell) && Dec::from_cell(cell).is_some())
                });
            format!("{} {}", quoted(name), if numeric { "NUMERIC" } else { "TEXT" })
        })
        .collect();
    let fill = || {
        db.exec(&format!("CREATE TABLE {} ({})", quoted(table), columns.join(", ")))?;
        let marks = vec!["?"; header.len()].join(",");
        let insert = db.prepare(&format!("INSERT INTO {} VALUES ({marks})", quoted(table)))?;
        rows.iter().try_for_each(|row| insert.insert(&row.iter().map(|c| super::strip(c)).collect::<Vec<_>>()))
    };
    fill().map_err(|e: String| format!("таблица не загружена в SQLite: {e}"))
}

/// Загрузить файлы как t1…t5 и выполнить запрос.
pub fn run(files: &[FileArg], query: &str, delim: &str, limit: Duration) -> Result<Answer, String> {
    let mut db = Db::open(limit).map_err(|e| format!("SQLite не запустилась: {e}"))?;
    db.exec("BEGIN")?;
    for (i, file) in files.iter().enumerate() {
        load_table(&db, &format!("t{}", i + 1), file, delim).map_err(|e| format!("Файл «{}»: {e}", file.name))?;
    }
    db.exec("COMMIT")?;
    db.protect(limit)?;
    let done = select(&db, query);
    done.map_err(|e| {
        if e.contains("interrupted") {
            return format!("Запрос не уложился в {} с и остановлен", limit.as_secs());
        }
        if e.contains("not authorized") {
            let why = db.guard.denied.borrow().clone();
            return format!("Запрос отклонён: {}", why.unwrap_or_else(|| "разрешено только чтение".into()));
        }
        format!("Ошибка SQL: {}", crate::py::clip(&e, 300))
    })
}

fn select(db: &Db, query: &str) -> Result<Answer, String> {
    let stmt = db.prepare(query)?;
    // SAFETY: запрос живой
    let marks = unsafe { ffi::sqlite3_bind_parameter_count(stmt.raw) };
    if marks > 0 {
        return Err(format!(
            "Incorrect number of bindings supplied. The current statement uses {marks}, and there are 0 supplied."
        ));
    }
    let (columns, mut rows) = (stmt.columns(), vec![]);
    while stmt.step()? {
        if rows.len() == MAX_RESULT {
            return Ok(Answer { columns, rows, more: true });
        }
        rows.push(columns.iter().enumerate().map(|(i, c)| stmt.value(i, c)).collect::<Result<Vec<_>, _>>()?);
    }
    Ok(Answer { columns, rows, more: false })
}
