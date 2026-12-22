//! Оркестратор Студии (studio_orchestra.py): динамическая работа нескольких моделей над одним запросом.
//!
//! Два режима поверх обычных нейронов чата: у нейрона есть обязанность `duty`, у чата — поле `orch`.
//!
//! * solo «Оркестратор»: запрос решает ведущая модель (lead). Если задача ей не по силам, она отвечает строкой
//!   «⤴ ПЕРЕДАЮ: …» — хаб передаёт задачу тяжёлой модели (heavy) вместе с этой запиской.
//! * coop «Кооперация»: координатор делит запрос на части (блок ```plan с JSON). Лёгкие части идут исполнителям
//!   (worker) параллельно, сложные — тяжёлой модели; затем координатор собирает части в один ответ.
//!
//! Аудитор (auditor) проверяет итог; с `revise` автор один раз исправляет ответ. Решения принимают модели, исполняет
//! хаб: модель не вызовет модель вне схемы чата и не превысит число частей. Параллельные части — только на чтение.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::{json, Value};

use super::sv;
use super::turn::{build_messages, Seat, Turn};
use super::Studio;

const MAX_PARTS: usize = 6;
static HANDOFF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?si)\A\s*(?:⤴\s*)?ПЕРЕДАЮ\s*[:：]\s*(.*)").unwrap());
static VERDICT_BAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)ВЕРДИКТ\s*[:：]\s*ЕСТЬ\s+ОШИБКИ").unwrap());
static PLAN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```plan\s*\n(.*?)```").unwrap());

fn handoff_rule(heavy: &str) -> String {
    format!("Если задача тебе не по силам — нужна глубокая многошаговая логика, сложный или большой код, точная математика, \
или ты не уверен в верности ответа, — не решай её. Ответь одной строкой: «⤴ ПЕРЕДАЮ: <что нужно сделать и почему \
передаёшь>». Её получит более сильная модель «{heavy}». Простое решай сам и сразу.")
}

fn plan_rule(limit: usize, heavy: &str) -> String {
    format!("Ты координатор команды моделей. Раздели запрос на 2–{limit} независимые части, если в нём две и больше разных задач, \
вопросов или разделов, или если ответ получится большим. Тогда выведи только блок:\n\
```plan\n{{\"parts\": [{{\"task\": \"что сделать в этой части\", \"hard\": false}}]}}\n```\n\
hard: true — части, где нужна глубокая логика, сложный код или точные расчёты: их выполнит тяжёлая модель «{heavy}». \
Каждая часть понятна без остальных. Ответ на запрос не пиши: его соберёшь из результатов частей. \
Только если запрос — один короткий вопрос, ответь на него сам, без блока plan.")
}

fn part_rule(i: usize, n: usize, task: &str) -> String {
    format!("Ты выполняешь часть {i} из {n} общей задачи. Твоя часть: {task}\nДелай только свою часть, полностью и точно, без вступлений.")
}

const MERGE_RULE: &str = "Ниже результаты частей, на которые ты разделил запрос. Собери из них один цельный ответ пользователю: без повторов и \
противоречий, в логичном порядке, исправь явные ошибки частей. Не упоминай, что ответ собран из частей.";
const AUDIT_RULE: &str = "Ты аудитор. Проверь ответ ниже на вопрос пользователя: фактические ошибки, ошибки в коде и расчётах, пропущенные \
требования, риски. Первая строка — «ВЕРДИКТ: ВЕРНО» или «ВЕРДИКТ: ЕСТЬ ОШИБКИ». Дальше коротко: что не так и как \
исправить. Если всё верно — одна-две фразы, без пересказа ответа.";
const REVISE_RULE: &str =
    "Аудитор нашёл в твоём ответе ошибки. Исправь ответ по его замечаниям и выдай исправленный ответ целиком.";
const HEAVY_RULE: &str = "Тебе передали задачу как более сильной модели. Записка от модели, передавшей её, — ниже. Реши задачу полностью.";

fn chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `parse_plan`: -> [(task, hard)] или None, если плана нет (координатор ответил сам).
pub fn parse_plan(text: &str, limit: usize) -> Option<Vec<(String, bool)>> {
    let m = PLAN_RE.captures(text)?;
    let data: Value = serde_json::from_str(&m[1]).ok()?;
    let rows = if data.is_object() {
        data.get("parts").cloned().unwrap_or(Value::Null)
    } else {
        data
    };
    let mut parts = vec![];
    for row in rows.as_array().cloned().unwrap_or_default() {
        let task = if row.is_object() {
            match row.get("task") {
                Some(v) if crate::util::truthy(Some(v)) => crate::util::py_str(v),
                _ => String::new(),
            }
        } else if crate::util::truthy(Some(&row)) {
            crate::util::py_str(&row)
        } else {
            String::new()
        };
        let task = task.trim();
        if !task.is_empty() {
            parts.push((chars(task, 2000), row.get("hard") == Some(&json!(true))));
        }
    }
    parts.truncate(limit);
    (!parts.is_empty()).then_some(parts)
}

/// `handoff`: записка для тяжёлой модели — только если передача в начале ответа, а не упоминание в тексте.
pub fn handoff(text: &str) -> Option<String> {
    HANDOFF_RE.captures(text).map(|m| chars(m[1].trim(), 2000))
}

fn name_of(row: &Value) -> String {
    let n = sv(row, "name");
    if n.is_empty() {
        sv(row, "engine")
    } else {
        n
    }
}

struct Orchestra<'a> {
    studio: &'a Arc<Studio>,
    t: &'a Arc<Turn>,
    orch: Value,
    rows: Vec<Value>,
    n: AtomicUsize,
}

impl Orchestra<'_> {
    fn row(&self, duty: &str) -> Option<Value> {
        self.rows.iter().find(|r| sv(r, "duty") == duty).cloned()
    }

    /// Новый нейрон на один шаг: своя подпись в ленте, роль шага поверх роли нейрона.
    fn seat(&self, row: &Value, name: Option<&str>, role: &str) -> Seat {
        let pid = format!("o{}", self.n.fetch_add(1, Ordering::SeqCst) + 1);
        let mut r = row.clone();
        let name = name
            .map(str::to_string)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| name_of(row));
        r["id"] = json!(pid);
        r["name"] = json!(chars(&name, 80));
        let mut seat = Seat::new(self.studio, self.t, &r);
        seat.role = [sv(row, "role"), role.to_string()]
            .into_iter()
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        seat
    }

    /// Один шаг: модель отвечает, видя ответы `sources`. -> текст ответа ("" при сбое).
    fn run(&self, seat: &mut Seat, sources: &[Seat], parallel: bool) -> String {
        if self.t.stopped() {
            return String::new();
        }
        seat.parents = sources
            .iter()
            .filter(|s| !s.answer.is_empty())
            .map(|s| s.pid.clone())
            .collect();
        let mut pool: Vec<Seat> = sources.to_vec();
        pool.push(seat.clone());
        self.t.seat_state(&seat.pid, "wait");
        let messages = build_messages(self.studio, self.t, seat, &pool, parallel);
        // сбой шага не роняет ход: run_seat сам пишет ошибку в ленту и отдаёт ""
        seat.answer = super::turn::run_seat_pub(self.studio, self.t, seat, messages, parallel);
        seat.answer.clone()
    }

    /// Модель решает сама или передаёт тяжёлой. -> (кто ответил, текст).
    fn solve(
        &self,
        row: &Value,
        heavy: Option<&Value>,
        name: Option<&str>,
        extra_role: &str,
        sources: &[Seat],
        parallel: bool,
    ) -> (Seat, String) {
        let heavy = heavy.filter(|h| *h != row);
        let rule = heavy.map(|h| handoff_rule(&name_of(h))).unwrap_or_default();
        let join = |a: &str, b: &str| {
            [a, b]
                .into_iter()
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
        };
        let mut seat = self.seat(row, name, &join(extra_role, &rule));
        let text = self.run(&mut seat, sources, parallel);
        let note = if rule.is_empty() {
            None
        } else {
            handoff(&text)
        };
        let (Some(note), Some(heavy)) = (note, heavy) else {
            return (seat, text);
        };
        let hname = name_of(heavy);
        self.t.notice(&format!(
            "{} передаёт задачу модели «{hname}»: {}",
            seat.name,
            chars(&note, 300)
        ));
        let mut strong = self.seat(heavy, Some(&hname), &join(extra_role, HEAVY_RULE));
        let mut src = sources.to_vec();
        src.push(Seat::material(
            "h",
            &format!("{} (записка)", seat.name),
            &note,
        ));
        let text = self.run(&mut strong, &src, parallel);
        (strong, text)
    }

    fn solo(&self) -> Result<(Seat, String), String> {
        let lead = self
            .row("lead")
            .or_else(|| self.rows.first().cloned())
            .ok_or("В схеме нет ведущей модели")?;
        let heavy = self.row("heavy");
        Ok(self.solve(&lead, heavy.as_ref(), None, "", &[], false))
    }

    fn coop(&self) -> Result<(Seat, String), String> {
        let lead = self
            .row("lead")
            .or_else(|| self.rows.first().cloned())
            .ok_or("В схеме нет ведущей модели")?;
        let heavy = self.row("heavy");
        let workers: Vec<Value> = self
            .rows
            .iter()
            .filter(|r| sv(r, "duty") == "worker")
            .cloned()
            .collect();
        let limit = self.orch["parts"]
            .as_u64()
            .map(|x| x as usize)
            .unwrap_or(4)
            .min(MAX_PARTS);
        let lname = name_of(&lead);
        let mut planner = self.seat(
            &lead,
            Some(&sv(&lead, "name")),
            &plan_rule(limit, &name_of(heavy.as_ref().unwrap_or(&lead))),
        );
        let text = self.run(&mut planner, &[], false);
        let Some(parts) = parse_plan(&text, limit) else {
            return Ok((planner, text)); // простой запрос: координатор ответил сам
        };
        self.t.notice(&format!(
            "План: {} {} — {}",
            parts.len(),
            if parts.len() < 5 {
                "части"
            } else {
                "частей"
            },
            parts
                .iter()
                .map(|(task, hard)| format!(
                    "{}{}",
                    if *hard { "⚡ " } else { "" },
                    chars(task, 80)
                ))
                .collect::<Vec<_>>()
                .join("; ")
        ));
        let plan_note = Seat::material(
            "plan",
            &format!("{lname} (план)"),
            &parts
                .iter()
                .enumerate()
                .map(|(i, (task, _))| format!("{}. {task}", i + 1))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let pool = if workers.is_empty() {
            vec![lead.clone()]
        } else {
            workers
        };
        let n = parts.len();
        let results: Vec<Option<Seat>> = std::thread::scope(|sc| {
            let hs: Vec<_> = parts
                .iter()
                .enumerate()
                .map(|(i, (task, hard))| {
                    let who = match (&heavy, hard) {
                        (Some(h), true) => h.clone(),
                        _ => pool[i % pool.len()].clone(),
                    };
                    let (heavy, plan_note) = (&heavy, &plan_note);
                    sc.spawn(move || {
                        let name = format!("{} · часть {}", name_of(&who), i + 1);
                        let up = heavy.as_ref().filter(|h| **h != who);
                        let (seat, answer) = self.solve(
                            &who,
                            up,
                            Some(&name),
                            &part_rule(i + 1, n, task),
                            std::slice::from_ref(plan_note),
                            true,
                        );
                        Seat::material(
                            &format!("r{i}"),
                            &format!("Часть {} ({})", i + 1, seat.name),
                            &answer,
                        )
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().ok()).collect()
        });
        let finals: Vec<Seat> = results
            .into_iter()
            .flatten()
            .filter(|s| !s.answer.is_empty())
            .collect();
        if self.t.stopped() {
            return Ok((planner, String::new()));
        }
        if finals.is_empty() {
            self.t.error("Ни одна часть не выполнена: ответа нет");
            return Ok((planner, String::new()));
        }
        let mut merger = self.seat(
            &lead,
            Some(&format!("{} · сборка", sv(&lead, "name"))),
            MERGE_RULE,
        );
        let text = self.run(&mut merger, &finals, false);
        Ok((merger, text))
    }

    fn audit(&self, author: &Seat, text: String) -> String {
        let Some(auditor) = self.row("auditor") else {
            return text;
        };
        if self.orch["audit"] != json!(true) || text.is_empty() || self.t.stopped() {
            return text;
        }
        let mut judge = self.seat(
            &auditor,
            Some(&format!("{} · аудит", name_of(&auditor))),
            AUDIT_RULE,
        );
        let verdict = self.run(
            &mut judge,
            &[Seat::material("a", &author.name, &text)],
            false,
        );
        if !(self.orch["revise"] == json!(true) && VERDICT_BAD.is_match(&verdict)) {
            return text;
        }
        let base = self
            .rows
            .iter()
            .find(|r| sv(r, "engine") == author.engine && sv(r, "model") == author.model)
            .or(self.rows.first())
            .cloned()
            .unwrap_or_default();
        let mut fixer = self.seat(
            &base,
            Some(&format!("{} · исправление", author.name)),
            REVISE_RULE,
        );
        let fixed = self.run(
            &mut fixer,
            &[
                Seat::material("d", "Твой ответ", &text),
                Seat::material("v", &judge.name, &verdict),
            ],
            false,
        );
        if fixed.is_empty() {
            text
        } else {
            fixed
        }
    }
}

/// `run_orchestra`: ход чата с полем `orch`.
pub fn run(studio: &Arc<Studio>, t: &Arc<Turn>) {
    let chat = t.chat();
    let o = Orchestra {
        studio,
        t,
        orch: chat.get("orch").cloned().unwrap_or(json!({})),
        rows: chat["participants"].as_array().cloned().unwrap_or_default(),
        n: AtomicUsize::new(0),
    };
    let res = if o.orch["mode"] == "coop" {
        o.coop()
    } else {
        o.solo()
    };
    match res {
        Ok((author, text)) => {
            let text = o.audit(&author, text);
            if t.stopped() {
                t.notice("Остановлено");
            } else if !text.is_empty() && !crate::util::truthy(chat.get("no_memory")) {
                super::turn::memory_capture_pub(t, &text);
            }
        }
        Err(e) => t.error(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_and_handoff() {
        let p = parse_plan("x\n```plan\n{\"parts\": [{\"task\": \" a \", \"hard\": true}, {\"task\": \"\"}, \"b\"]}\n```", 6).unwrap();
        assert_eq!(p, vec![("a".to_string(), true), ("b".to_string(), false)]);
        assert!(parse_plan("```plan\nне json\n```", 6).is_none());
        assert!(parse_plan("ответ сам", 6).is_none());
        assert_eq!(
            parse_plan("```plan\n[\"1\",\"2\",\"3\"]\n```", 2)
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            handoff("  ⤴ ПЕРЕДАЮ: посчитать\nинтеграл").as_deref(),
            Some("посчитать\nинтеграл")
        );
        assert_eq!(handoff("передаю：сложное").as_deref(), Some("сложное"));
        assert!(handoff("ответ. ПЕРЕДАЮ: нет").is_none());
        assert!(VERDICT_BAD.is_match("вердикт: есть  ошибки"));
        assert!(!VERDICT_BAD.is_match("ВЕРДИКТ: ВЕРНО"));
    }
}
