//! Программы хаба «Инструменты» (пакет hub_toolbox) как инструмент модели `toolbox` (studio_runtime.Agent.toolbox*).
//! Весь каталог из 80+ программ в системный промпт не входит: модель подбирает нужные через `search`, читает параметры
//! одного через `help` и запускает через `run`. Входные файлы — вложения хода и рабочая папка (проверки read_file),
//! выходные пишутся в `save` по правилам write_file. Исполнение — общий вход пакета `crate::toolbox::runner_run`:
//! инструмент, перенесённый или добавленный в пакет, становится доступен модели без правок здесь.

use serde_json::{json, Value};

use super::{err, Folder};
use crate::code_ws::{clean_rel, CResult};
use crate::studio::turn::Turn;
use crate::studio::{clip, sv, Studio};
use crate::toolbox::{self as tb, Arg, FileArg, Tool};
use crate::util::{py_str, str_or_empty, truthy};

/// сколько находок показывает поиск
const SEARCH_LIMIT: usize = 15;
/// общий объём входных файлов одного вызова — как у /api/toolbox
const INPUT_LIMIT: usize = 24 * 1024 * 1024;
/// и на выходные файлы
const SAVE_LIMIT: usize = 24 * 1024 * 1024;
/// строки таблицы результата, которые модель видит целиком
const TABLE_ROWS: usize = 20;
const STOP_WORDS: [&str; 24] = [
    "на",
    "со",
    "как",
    "для",
    "или",
    "не",
    "ни",
    "по",
    "из",
    "об",
    "это",
    "что",
    "чтобы",
    "мне",
    "его",
    "их",
    "она",
    "они",
    "при",
    "без",
    "есть",
    "нужно",
    "можно",
    "",
];
const FILE_FORM: &str =
    "{\"attachment\": \"имя вложения\"} или {\"path\": \"путь в рабочей папке\"}";

fn risk_text(risk: &str) -> &str {
    match risk {
        "safe" => "безопасный: расчёт над переданными данными",
        "net" => "работа с сетью, запуск подтверждает человек",
        "system" => "чтение состояния и файлов машины, запуск подтверждает человек",
        "change" => "изменение машины, только супер-админ, запуск подтверждает человек",
        other => other,
    }
}

fn param_type(ty: &str) -> &str {
    match ty {
        "str" => "строка",
        "text" => "текст",
        "int" => "целое число",
        "float" => "число",
        "bool" => "да/нет",
        "choice" => "вариант из списка",
        "file" => "файл",
        "files" => "несколько файлов",
        "path" => "путь на машине (только уровни system и change)",
        other => other,
    }
}

/// `tool.model`: доступен нейросетям.
fn for_models(tool: &Tool) -> bool {
    tool.desc().get("model").is_none_or(|m| truthy(Some(m)))
}

fn help_of(tool: &Tool) -> String {
    str_or_empty(tool.desc().get("help"))
}

/// `hub_toolbox.all_tools()`: порядок каталога — раздел, затем название.
fn all_tools() -> Vec<&'static Tool> {
    let pkg = tb::package();
    let place = |t: &Tool| {
        let cat = tool_category(t);
        pkg.categories
            .iter()
            .position(|c| c.as_str() == Some(cat.as_str()))
            .unwrap_or(usize::MAX)
    };
    let mut out: Vec<&'static Tool> = pkg.tools.iter().collect();
    out.sort_by(|a, b| place(a).cmp(&place(b)).then_with(|| a.title.cmp(&b.title)));
    out
}

fn tool_category(tool: &Tool) -> String {
    str_or_empty(tool.desc().get("category"))
}

/// Слова запроса для подбора: первые 5 символов слова от двух символов, без служебных слов.
fn search_words(query: &str) -> Vec<String> {
    let low = query.to_lowercase();
    let mut words: Vec<String> = vec![];
    for w in low.split(|c: char| {
        !(c.is_ascii_digit() || c.is_ascii_lowercase() || ('а'..='я').contains(&c) || c == 'ё')
    }) {
        if w.chars().count() < 2 || STOP_WORDS.contains(&w) {
            continue;
        }
        let head: String = w.chars().take(5).collect();
        if !words.contains(&head) {
            words.push(head);
        }
    }
    words
}

/// `Agent.toolbox_table`: таблица результата — компактный текст для модели.
pub(super) fn table_text(table: Option<&Value>) -> String {
    let Some(table) = table.filter(|t| t.is_object()) else {
        return String::new();
    };
    let empty = vec![];
    let columns = table["columns"].as_array().unwrap_or(&empty);
    let rows = table["rows"].as_array().unwrap_or(&empty);
    if columns.is_empty() && rows.is_empty() {
        return String::new();
    }
    let mut lines = vec![columns.iter().map(py_str).collect::<Vec<_>>().join(" | ")];
    for row in rows.iter().take(TABLE_ROWS) {
        lines.push(
            row.as_array()
                .into_iter()
                .flatten()
                .map(|v| {
                    clip(
                        &if v.is_null() {
                            String::new()
                        } else {
                            py_str(v)
                        },
                        200,
                    )
                })
                .collect::<Vec<_>>()
                .join(" | "),
        );
    }
    if rows.len() > TABLE_ROWS {
        lines.push(format!(
            "… всего строк: {} (показаны первые {TABLE_ROWS})",
            rows.len()
        ));
    }
    lines.join("\n")
}

/// `Agent.toolbox_files_note`: выходные файлы, которые модель не сохранила — имена, размеры и как сохранить.
fn files_note(files: &[FileArg], how: &str) -> String {
    let shown = files
        .iter()
        .take(20)
        .map(|f| format!("{} ({} байт)", f.name, f.data.len()))
        .collect::<Vec<_>>()
        .join(", ");
    let more = if files.len() > 20 {
        format!(" и ещё {}", files.len() - 20)
    } else {
        String::new()
    };
    format!("Выходные файлы: {shown}{more}. Чтобы записать их в рабочую папку, {how}.")
}

/// `Agent.toolbox_charge`: проверить объём входного файла и списать из общего бюджета вызова.
fn charge(label: &str, name: &str, size: usize, budget: &mut usize) -> CResult<()> {
    if size > tb::max_file() {
        return Err(err(format!(
            "{label}: файл «{name}» больше {} МБ",
            tb::max_file() / 1_048_576
        )));
    }
    if size > *budget {
        return Err(err(format!(
            "{label}: входные файлы вместе больше {} МБ",
            INPUT_LIMIT / 1_048_576
        )));
    }
    *budget -= size;
    Ok(())
}

fn action_of(args: &Value) -> String {
    str_or_empty(args.get("action")).trim().to_string()
}

fn save_of(args: &Value) -> String {
    str_or_empty(args.get("save")).trim().to_string()
}

impl Folder {
    /// `Agent.toolbox_allowed`: виден ли модели инструмент toolbox. Роль user его не получает, пока не получает
    /// остальные инструменты; в «Разговоре» — только над вложениями хода, без рабочей папки.
    pub(super) fn toolbox_allowed(&self) -> bool {
        if self.job.is_some() || matches!(self.role.as_str(), "" | "user") {
            return false;
        }
        if self.mode == "chat" {
            return self.first_file.is_some();
        }
        matches!(
            self.mode.as_str(),
            "plan" | "default" | "acceptEdits" | "bypass"
        )
    }

    /// `Agent.toolbox_policy`: уровни net/system/change подтверждает человек (ключ toolbox:<id>), запись save — как write_file.
    pub(super) fn toolbox_policy(&self, args: &Value) -> (&'static str, String) {
        if action_of(args) != "run" {
            // search и help читают каталог; неверное действие объяснит сам инструмент
            return ("allow", "toolbox".into());
        }
        let Ok(tool) = tb::get_tool(str_or_empty(args.get("tool")).trim()) else {
            return ("allow", "toolbox".into());
        };
        if !for_models(tool) || !tb::allowed(tool, &self.role) {
            // инструмент сверх роли не виден ни в search, ни в run
            return ("deny", "toolbox".into());
        }
        let save = !save_of(args).is_empty();
        if matches!(tool.risk.as_str(), "net" | "system" | "change") {
            // запуск с записью файлов — отдельное правило: «разрешать всегда» для чтения не разрешает запись
            return (
                "ask",
                format!("toolbox:{}{}", tool.id, if save { ":save" } else { "" }),
            );
        }
        if save {
            return (
                if self.mode == "acceptEdits" {
                    "allow"
                } else {
                    "ask"
                },
                "write".into(),
            );
        }
        ("allow", format!("toolbox:{}", tool.id))
    }

    /// `Agent.toolbox_save_refused`: запись save идёт по правилам write_file. Проверка до карточки.
    pub(super) fn toolbox_save_refused(&self, args: &Value) -> String {
        if action_of(args) != "run" {
            return String::new();
        }
        let save = save_of(args);
        if save.is_empty() {
            return String::new();
        }
        if self.parallel {
            return "save недоступен: несколько моделей работают одновременно и делили бы одни файлы"
                .into();
        }
        if !matches!(self.mode.as_str(), "default" | "acceptEdits" | "bypass") {
            return "save недоступен в этом режиме; вызовите без save — файлы вернутся списком имён и размеров".into();
        }
        if let Err(e) = self.session.resolve(Some(&json!(save)), true, false) {
            return e.0;
        }
        self.path_refused(Some(&json!(save)))
    }

    /// `Agent.toolbox`: search — подбор по словам, help — параметры одного, run — запуск с проверками хаба.
    pub(super) fn toolbox(
        &mut self,
        studio: &Studio,
        t: &Turn,
        args: &Value,
        delivery: &mut Option<crate::studio::access::Delivery<'_>>,
    ) -> CResult<String> {
        match action_of(args).as_str() {
            "search" => self.toolbox_search(args),
            "help" => self.toolbox_help(args),
            "run" => self.toolbox_run(studio, t, args, delivery),
            _ => Err(err(
                "toolbox: action — \"search\", \"help\" или \"run\"",
            )),
        }
    }

    /// `Agent.toolbox_search`: инструменты, подходящие словам запроса и видимые этой роли.
    fn toolbox_search(&self, args: &Value) -> CResult<String> {
        let query = str_or_empty(args.get("query"))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if query.is_empty() {
            return Err(err(
                "toolbox search: укажите query — слова задачи, например \"статистика текста\"",
            ));
        }
        let words = search_words(&query);
        if words.is_empty() {
            return Err(err("toolbox search: в запросе нет слов для подбора"));
        }
        let mut found: Vec<(usize, &Tool)> = vec![];
        for tool in all_tools() {
            if !for_models(tool) || !tb::allowed(tool, &self.role) {
                continue;
            }
            let about = format!("{} {} {}", tool.id, tool.title, help_of(tool)).to_lowercase();
            let score = words.iter().filter(|w| about.contains(w.as_str())).count();
            if score > 0 {
                found.push((score, tool));
            }
        }
        // устойчивая сортировка: порядок каталога (раздел, название) сохраняется
        found.sort_by(|a, b| b.0.cmp(&a.0));
        if found.is_empty() {
            return Ok("Подходящих инструментов не нашлось. Опишите задачу другими словами или уточните запрос.".into());
        }
        let lines: Vec<String> = found
            .iter()
            .take(SEARCH_LIMIT)
            .map(|(_, tool)| {
                let note = if !tool.needs.is_empty() && !tb::available(tool) {
                    format!(" (программа не установлена: {})", tool.needs.join(", "))
                } else {
                    String::new()
                };
                format!(
                    "- {} — {}: {}{note}",
                    tool.id,
                    tool.title,
                    clip(&help_of(tool), 200)
                )
            })
            .collect();
        let more = if found.len() > SEARCH_LIMIT {
            format!(
                "\n…и ещё {}: уточните запрос; help покажет параметры одного.",
                found.len() - SEARCH_LIMIT
            )
        } else {
            String::new()
        };
        Ok(format!(
            "Подходящие инструменты ({} из {}):\n{}{more}",
            found.len().min(SEARCH_LIMIT),
            found.len(),
            lines.join("\n")
        ))
    }

    /// `Agent.toolbox_help`: параметры одного инструмента — что передавать в run.
    fn toolbox_help(&self, args: &Value) -> CResult<String> {
        let tool = self.toolbox_tool(args.get("tool"))?;
        let mut lines = vec![
            format!(
                "{} — {}. Уровень: {}.",
                tool.id,
                tool.title,
                risk_text(&tool.risk)
            ),
            clip(&help_of(tool), 1000),
        ];
        if !tool.needs.is_empty() {
            lines.push(format!(
                "Требует внешнюю программу: {} ({}).",
                tool.needs.join(" или "),
                if tb::available(tool) {
                    "установлена"
                } else {
                    "не установлена"
                }
            ));
        }
        if tool.params.is_empty() {
            lines.push("Параметров нет: вызывайте run с args {}.".into());
            return Ok(lines.join("\n"));
        }
        lines.push("Параметры:".into());
        let described = tool.desc().get("params").and_then(Value::as_array);
        for (i, p) in tool.params.iter().enumerate() {
            let mut extra = vec![];
            if p.required {
                extra.push("обязательный".to_string());
            }
            if !p.default.is_null() {
                extra.push(format!("по умолчанию: {}", py_str(&p.default)));
            }
            if !p.choices.is_empty() {
                extra.push(format!(
                    "варианты: {}",
                    p.choices.iter().map(py_str).collect::<Vec<_>>().join(", ")
                ));
            }
            let mut row = format!(
                "- {} — {} ({}{})",
                p.name,
                p.label,
                param_type(&p.ty),
                if extra.is_empty() {
                    String::new()
                } else {
                    format!("; {}", extra.join("; "))
                }
            );
            let help = described
                .and_then(|d| d.get(i))
                .map(|d| str_or_empty(d.get("help")))
                .unwrap_or_default();
            if !help.is_empty() {
                row.push_str(": ");
                row.push_str(&help);
            }
            lines.push(row);
            if matches!(p.ty.as_str(), "file" | "files") {
                lines.push(format!("  файл задают как {FILE_FORM}"));
            }
        }
        Ok(lines.join("\n"))
    }

    /// `Agent.toolbox_tool`: инструмент по идентификатору, видимый этой роли; сверх роли его как будто нет.
    fn toolbox_tool(&self, raw: Option<&Value>) -> CResult<&'static Tool> {
        let ident = str_or_empty(raw).trim().to_string();
        if ident.is_empty() {
            return Err(err(
                "toolbox: укажите tool — идентификатор инструмента (подберите через search)",
            ));
        }
        let tool = tb::get_tool(&ident).map_err(|e| err(format!("toolbox: {e}")))?;
        if !for_models(tool) || !tb::allowed(tool, &self.role) {
            return Err(err(
                "toolbox: такого инструмента нет; доступные ищите через search",
            ));
        }
        Ok(tool)
    }

    /// `Agent.toolbox_run`: запуск программы хаба. Входные файлы — вложения хода и рабочая папка, выходные — в save
    /// по правилам write_file. Исполнение — отдельным процессом со сроком, как у вкладки «Инструменты».
    fn toolbox_run(
        &mut self,
        studio: &Studio,
        t: &Turn,
        args: &Value,
        delivery: &mut Option<crate::studio::access::Delivery<'_>>,
    ) -> CResult<String> {
        let tool = self.toolbox_tool(args.get("tool"))?;
        if tool.risk != "safe" {
            // kill-switch и событие danger_exec
            crate::studio::actions::gate_pub(
                &t.app,
                &t.ctx,
                "studio_toolbox",
                json!({"tool": tool.id, "chat": t.cid}),
            )
            .map_err(|e| err(e.msg))?;
        }
        let values = self.toolbox_args(studio, t, tool, args.get("args"))?;
        tb::validate(tool, &values).map_err(|e| err(format!("toolbox: {e}")))?;
        if let Some(d) = delivery.as_mut() {
            d.dispatch().map_err(|e| err(e.msg))?;
        }
        let started = std::time::Instant::now();
        let answer = tb::runner_run(&t.app, tool, &values, &t.role);
        let ok = answer.ok;
        t.app.audit(
            "studio_toolbox",
            &t.ctx.get("ip"),
            &format!(
                "{} risk={} ok={} ({} мс)",
                tool.id,
                tool.risk,
                if ok { "True" } else { "False" },
                started.elapsed().as_millis()
            ),
            &t.role,
        );
        if !ok {
            let error = if answer.error.is_empty() {
                "инструмент завершился с ошибкой".to_string()
            } else {
                answer.error
            };
            if error.contains("Не установлена программа") {
                if let Some(d) = delivery.as_mut() {
                    // отказ до исполнения: программы нет, ничего не запускалось
                    d.not_sent = true;
                }
            }
            return Err(err(format!("toolbox: {error}")));
        }
        let files = answer.files;
        let save = save_of(args);
        let mut parts = vec![];
        if truthy(Some(&answer.text)) {
            parts.push(py_str(&answer.text).trim().to_string());
        }
        let table = table_text(answer.table.as_ref());
        if !table.is_empty() {
            parts.push(table);
        }
        if !files.is_empty() {
            if save.is_empty() {
                parts.push(files_note(
                    &files,
                    "повторите вызов с полем save — относительной папкой рабочей папки",
                ));
            } else {
                // инструмент уже отработал: эффект подтверждён и при отказе записи в папку
                let written = self.toolbox_save(&save, &files);
                if let Some(d) = delivery.as_mut() {
                    d.confirmed = true;
                }
                match written {
                    Ok(written) => parts.push(format!(
                        "Сохранены файлы (в {save}): {}",
                        written.join(", ")
                    )),
                    Err(e) => {
                        parts.push(format!("Файлы не сохранены: {}", e.0));
                        parts.push(files_note(&files, "исправьте save и повторите вызов"));
                    }
                }
            }
        }
        if parts.is_empty() {
            return Ok("Инструмент завершился без текста и файлов.".into());
        }
        Ok(parts.join("\n\n"))
    }

    /// `Agent.toolbox_args`: файловые параметры — из вложений хода и рабочей папки, остальные — как прислала модель.
    /// Значения проверяет пакет (`validate`): инструмент получает только проверенные поля, лишние отклоняются.
    fn toolbox_args(
        &self,
        studio: &Studio,
        t: &Turn,
        tool: &Tool,
        raw: Option<&Value>,
    ) -> CResult<tb::Args> {
        let empty = serde_json::Map::new();
        let raw = match raw {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(m)) => m,
            Some(_) => {
                return Err(err("toolbox: args — объект с параметрами инструмента"));
            }
        };
        let mut unknown: Vec<&String> = raw
            .keys()
            .filter(|k| !tool.params.iter().any(|p| &p.name == *k))
            .collect();
        if !unknown.is_empty() {
            unknown.sort();
            return Err(err(format!(
                "toolbox: лишние поля — {}",
                unknown
                    .iter()
                    .take(5)
                    .map(|k| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        let mut budget = INPUT_LIMIT;
        let mut out: tb::Args = vec![];
        for p in &tool.params {
            let Some(value) = raw.get(&p.name) else {
                continue;
            };
            let unset = match value {
                Value::Null => true,
                Value::String(s) => s.is_empty(),
                Value::Array(a) => a.is_empty(),
                Value::Object(m) => m.is_empty(),
                _ => false,
            };
            if unset {
                // не задан: пакет подставит значение по умолчанию
                continue;
            }
            let label = format!("«{}»", p.label);
            let arg = match p.ty.as_str() {
                "file" => Arg::F(self.toolbox_file_arg(studio, t, &label, value, &mut budget)?),
                "files" => {
                    let one = [value.clone()];
                    let items: &[Value] = value.as_array().map(Vec::as_slice).unwrap_or(&one);
                    let mut files = vec![];
                    for item in items {
                        files.push(self.toolbox_file_arg(studio, t, &label, item, &mut budget)?);
                    }
                    Arg::Fs(files)
                }
                _ if value.is_object() => {
                    return Err(err(format!(
                        "toolbox: параметр {label} — текст, а не объект; файл задают как {{\"attachment\"}} или {{\"path\"}}"
                    )));
                }
                _ => Arg::J(value.clone()),
            };
            out.push((p.name.clone(), arg));
        }
        Ok(out)
    }

    /// `Agent.toolbox_file_arg`: {"attachment": "имя вложения"} или {"path": "путь в рабочей папке"}.
    fn toolbox_file_arg(
        &self,
        studio: &Studio,
        t: &Turn,
        label: &str,
        spec: &Value,
        budget: &mut usize,
    ) -> CResult<FileArg> {
        let Some(m) = spec
            .as_object()
            .filter(|m| m.contains_key("attachment") || m.contains_key("path"))
        else {
            return Err(err(format!("{label}: файл задают как {FILE_FORM}")));
        };
        if m.keys().any(|k| k != "attachment" && k != "path") {
            return Err(err(format!("{label}: лишние поля в описании файла")));
        }
        match m.get("attachment").filter(|v| !v.is_null()) {
            Some(name) => self.toolbox_attachment(studio, t, label, name, budget),
            None => self.toolbox_path_file(label, m.get("path"), budget),
        }
    }

    /// `Agent.toolbox_attachment`: вложение хода как файловый аргумент; доступ перепроверяется, как у чтения вложения.
    fn toolbox_attachment(
        &self,
        _studio: &Studio,
        t: &Turn,
        label: &str,
        name: &Value,
        budget: &mut usize,
    ) -> CResult<FileArg> {
        let want = str_or_empty(Some(name)).trim().to_string();
        let field = |f: &Value, k: &str| py_str(f.get(k).unwrap_or(&Value::Null));
        let Some(meta) = t
            .files
            .iter()
            .find(|f| want == field(f, "id") || want == field(f, "name"))
        else {
            let known = t
                .files
                .iter()
                .map(|f| field(f, "name"))
                .collect::<Vec<_>>()
                .join(", ");
            let known = if known.is_empty() {
                "нет".to_string()
            } else {
                known
            };
            return Err(err(format!(
                "{label}: нет такого вложения; доступны: {}",
                known.chars().take(300).collect::<String>()
            )));
        };
        let shown = field(meta, "name");
        let fid = sv(meta, "id");
        if crate::studio::actions::resolve_files(&t.app, &json!([fid]), &t.ctx).is_err() {
            return Err(err(format!(
                "{label}: нет доступа к вложению «{shown}»"
            )));
        }
        let source = crate::files::store(&t.app).ok().and_then(|s| s.path(&fid));
        let Some(source) = source.filter(|p| p.is_file()) else {
            return Err(err(format!("{label}: вложение «{shown}» недоступно")));
        };
        let Ok(data) = std::fs::read(&source) else {
            return Err(err(format!(
                "{label}: вложение «{shown}» не прочиталось"
            )));
        };
        charge(label, &shown, data.len(), budget)?;
        let name = str_or_empty(meta.get("name"));
        Ok(FileArg {
            name: if name.is_empty() {
                "файл".into()
            } else {
                name
            },
            data,
        })
    }

    /// `Agent.toolbox_path_file`: файл рабочей папки как файловый аргумент — те же проверки, что read_file.
    fn toolbox_path_file(
        &self,
        label: &str,
        rel: Option<&Value>,
        budget: &mut usize,
    ) -> CResult<FileArg> {
        if self.mode == "chat" {
            return Err(err(format!(
                "{label}: в «Разговоре» файл берут только из вложений: {{\"attachment\": \"имя\"}}"
            )));
        }
        let rel = str_or_empty(rel).trim().to_string();
        let path = self.session.resolve(Some(&json!(rel)), false, false)?;
        let shown: String = rel.chars().take(120).collect();
        if !path.is_file() {
            return Err(err(format!("{label}: файл не найден: {shown}")));
        }
        let Ok(data) = std::fs::read(&path) else {
            return Err(err(format!("{label}: файл не прочитался: {shown}")));
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        charge(label, &name, data.len(), budget)?;
        Ok(FileArg { name, data })
    }

    /// `Agent.toolbox_save`: выходные файлы в папку рабочей папки. Все пути и общий объём проверяются до первой записи,
    /// правила — те же, что у write_file. -> относительные пути.
    fn toolbox_save(&self, folder: &str, files: &[FileArg]) -> CResult<Vec<String>> {
        let parts = clean_rel(Some(&json!(folder)), true)?;
        let mut plan: Vec<(String, std::path::PathBuf, &[u8])> = vec![];
        let mut total = 0usize;
        for f in files {
            let flat = f.name.replace('\\', "/");
            let name: String = flat
                .rsplit('/')
                .next()
                .unwrap_or("")
                .trim()
                .chars()
                .take(120)
                .collect();
            let Ok(name_parts) = clean_rel(Some(&json!(name)), false) else {
                return Err(err(format!(
                    "инструмент вернул недопустимое имя файла: {}",
                    f.name.chars().take(80).collect::<String>()
                )));
            };
            let rel = parts
                .iter()
                .chain(name_parts.iter())
                .cloned()
                .collect::<Vec<_>>()
                .join("/");
            if plan.iter().any(|(r, _, _)| r == &rel) {
                return Err(err(format!("два выходных файла с именем {name}")));
            }
            let full = self.session.resolve(Some(&json!(rel)), false, false)?;
            let refused = self.path_refused(Some(&json!(rel)));
            if !refused.is_empty() {
                return Err(err(refused));
            }
            let shown: String = rel.chars().take(120).collect();
            if full.exists() && !full.is_file() {
                return Err(err(format!("на месте файла лежит папка: {shown}")));
            }
            // чужую работу молча не затираем
            if full.is_file() && std::fs::read(&full).ok().as_deref() != Some(f.data.as_slice()) {
                return Err(err(format!(
                    "файл уже есть и отличается: {shown} — укажите другую папку в save"
                )));
            }
            total += f.data.len();
            plan.push((rel, full, &f.data));
        }
        if total > SAVE_LIMIT {
            return Err(err(format!(
                "выходные файлы вместе больше {} МБ",
                SAVE_LIMIT / 1_048_576
            )));
        }
        let _io = self.session.lock_io();
        for (_, full, data) in &plan {
            let write = || -> std::io::Result<()> {
                if let Some(parent) = full.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(full, data)
            };
            write().map_err(|e| {
                err(format!(
                    "записать не удалось: {}",
                    crate::studio::registry_import::os_name(&e)
                ))
            })?;
        }
        Ok(plan.into_iter().map(|(rel, _, _)| rel).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_words_like_python() {
        // первые 5 символов, слова от двух символов, служебные слова отброшены
        assert_eq!(
            search_words("Статистика текста для меня и JSON"),
            vec!["стати", "текст", "меня", "json"]
        );
        assert!(search_words("на и в").is_empty());
        assert_eq!(search_words("ёлка-2 q"), vec!["ёлка"]);
    }

    #[test]
    fn catalog_order_is_category_then_title() {
        let tools = all_tools();
        let pkg = tb::package();
        let place = |t: &Tool| {
            pkg.categories
                .iter()
                .position(|c| c.as_str() == Some(tool_category(t).as_str()))
                .unwrap()
        };
        for pair in tools.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            assert!(
                (place(a), a.title.as_str()) <= (place(b), b.title.as_str()),
                "{} / {}",
                a.id,
                b.id
            );
        }
        assert_eq!(tools.len(), pkg.tools.len());
        assert!(!for_models(tb::get_tool("system.free_memory").unwrap()));
    }

    #[test]
    fn table_and_files_text() {
        assert_eq!(table_text(None), "");
        assert_eq!(table_text(Some(&json!({"columns": [], "rows": []}))), "");
        let rows: Vec<Value> = (0..22).map(|i| json!([i, null, "x"])).collect();
        let text = table_text(Some(&json!({"columns": ["a", "b", "c"], "rows": rows})));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "a | b | c");
        assert_eq!(lines[1], "0 |  | x");
        assert_eq!(lines.len(), 22);
        assert_eq!(lines[21], "… всего строк: 22 (показаны первые 20)");
        let files = vec![FileArg {
            name: "a.txt".into(),
            data: vec![1, 2, 3],
        }];
        assert_eq!(
            files_note(&files, "сделайте так"),
            "Выходные файлы: a.txt (3 байт). Чтобы записать их в рабочую папку, сделайте так."
        );
    }

    #[test]
    fn charge_limits() {
        let mut budget = 10;
        assert!(charge("«Файл»", "a", 4, &mut budget).is_ok());
        assert_eq!(budget, 6);
        let e = charge("«Файл»", "a", 7, &mut budget).unwrap_err();
        assert_eq!(e.0, "«Файл»: входные файлы вместе больше 24 МБ");
        let mut big = usize::MAX;
        let e = charge("«Файл»", "a", tb::max_file() + 1, &mut big).unwrap_err();
        assert_eq!(e.0, "«Файл»: файл «a» больше 32 МБ");
    }
}
