//! Учёт вызовов моделей на всех путях хаба: лента запросов (`/api/requests`), счётчик моделей (`/api/usage`) и
//! книга кредитов (`/api/credits`). Один вход на каждый вид вызова — как в Python, где учёт пишут несколько мест:
//!
//! - узел кластера — [`local_call`] из `llm::query_c` (hub_parts/10_llm.py `_usage_local` и `_request_feed_local`
//!   в конце `query_llm`): чат, консилиум, конвейер, test-lab, консоль «Терминала», Студия, задачи, Легион,
//!   код-агент, делегаты, MCP, проверка и прогрев узла, поиск в сети. Прямой `_query_llm` (консоль моделей,
//!   перевод узлом) учёта не пишет — это `llm::query_unmetered`;
//! - облако Sky — [`sky_ok`] / [`sky_failed`] из `Sky::call` (hub_parts/03_endpoints.py `_sky_usage`,
//!   `sky.on_usage`): счётчик, лента и оценка в долларах по цене владельца для агентов с API;
//! - свои модели Студии — [`own_call`] (studio_runtime.py `OwnProvider.complete`: `record_usage` и
//!   `record_billing`): счётчик и деньги OpenCode (`usage.cost`, `usage.opencode.allowance`), в ленту не пишутся;
//! - Claude CLI и Codex CLI Студии — studio/cli.rs `record_usage` (`usage_credits::usage_add`).
//!
//! Книга кредитов: [`Credits::add_tokens`] и [`Credits::add_billing`] (credits.py), баланс DeepSeek от самого
//! поставщика — [`credits_refresh`] (hub_parts/22_terminal.py `_credits_external`), в отчёт — поле `live`.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Timelike, Utc};
use serde_json::{json, Value};

use crate::app::App;
use crate::usage_credits::{self as uc, Credits};
use crate::util::{clip, py_str, str_or_empty, truthy};

const LONG_IN: f64 = 2.0;
const LONG_OUT: f64 = 1.5;
const KEEP_SESSIONS: usize = 300;
const CREDITS_FLUSH_S: u64 = 10;

// ---- узел кластера (query_llm) ------------------------------------------------------------------------------------

/// `_msg_chars(messages)`: символы текста сообщений (строка или части `{"text"}`).
fn msg_chars(messages: &[Value]) -> usize {
    messages
        .iter()
        .map(|m| match m.get("content") {
            Some(Value::String(s)) => s.chars().count(),
            Some(Value::Array(a)) => a
                .iter()
                .map(|p| {
                    p.get("text")
                        .and_then(Value::as_str)
                        .map_or(0, |t| t.chars().count())
                })
                .sum(),
            _ => 0,
        })
        .sum()
}

/// `a or b` Python для значений JSON.
fn or<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    if truthy(a) {
        a
    } else {
        b
    }
}

/// `_request_feed_local` + `_usage_local`: одна запись ленты и счётчика на запрос к узлу, какой бы путь его ни
/// вызвал. messages — сообщения, ушедшие узлу (с описанием среды и памятью), opts — параметры запроса
/// (`_memory_owner`, `_role`, `_channel`), res — ответ с `resources`.
pub fn local_call(app: &App, key: &str, messages: &[Value], opts: &Value, res: &Value) {
    if !res.is_object() {
        return;
    }
    let (name, cfg_model) = {
        let c = app.cfg();
        let n = c.nodes.get(key);
        (
            n.and_then(|n| n.get("name"))
                .filter(|v| truthy(Some(v)))
                .map(py_str)
                .unwrap_or_else(|| key.to_string()),
            n.and_then(|n| n.get("model")).cloned().unwrap_or(json!("")),
        )
    };
    let empty = json!({});
    let rs = res
        .get("resources")
        .filter(|v| v.is_object())
        .unwrap_or(&empty);
    let ctx = rs
        .get("context")
        .filter(|v| v.is_object())
        .unwrap_or(&empty);
    let value = |k: &str| ctx.get(k).and_then(|m| m.get("value")).cloned();
    let model = or(or(rs.get("model"), res.get("model")), Some(&cfg_model)).cloned();
    uc::request_add(
        app,
        json!({"request_id": rs.get("request_id"), "who": opts.get("_memory_owner"), "role": opts.get("_role"),
            "channel": opts.get("_channel"), "kind": "local", "node": key, "model": model,
            "tokens_in": value("prompt"), "tokens_out": value("completion"),
            "ttft_ms": or(rs.get("ttft_ms"), res.get("first_token_ms")),
            "latency_ms": or(rs.get("latency_ms"), res.get("latency_ms")),
            "ok": !truthy(res.get("error")), "error": res.get("error")}),
    );
    // _usage_local: неудачный вызов без ответа — 0 токенов; не сообщённые моделью токены оцениваются по длине текста
    let content = str_or_empty(res.get("content")) + &str_or_empty(res.get("reasoning"));
    let failed = res.get("error").is_some() && !truthy(res.get("cancelled"));
    let model = match res.get("model").filter(|v| truthy(Some(v))) {
        Some(m) => py_str(m),
        None => str_or_empty(Some(&cfg_model)),
    };
    let neuron = format!("node:{key}");
    if failed && content.is_empty() {
        uc::usage_add(
            app,
            &neuron,
            &name,
            "local",
            &model,
            Some(0),
            Some(0),
            false,
            0,
            0,
        );
        return;
    }
    let tout = crate::util::as_int(res.get("tokens")).filter(|t| *t > 0);
    uc::usage_add(
        app,
        &neuron,
        &name,
        "local",
        &model,
        crate::util::as_int(res.get("prompt_tokens")),
        tout,
        !failed,
        msg_chars(messages),
        content.chars().count(),
    );
}

// ---- облако Sky (Sky.on_usage → _sky_usage) -----------------------------------------------------------------------

/// `_sky_usage(a, ok, tin, tout, model, in_chars, out_chars, cached, session)`.
#[allow(clippy::too_many_arguments)]
fn sky_usage(
    app: &App,
    a: &Value,
    ok: bool,
    tin: Option<i64>,
    tout: Option<i64>,
    model: &str,
    in_chars: usize,
    out_chars: usize,
    cached: i64,
    session: &str,
) {
    let id = str_or_empty(a.get("id"));
    let acc = format!("sky:{id}");
    let name = match a.get("name").filter(|v| truthy(Some(v))) {
        Some(n) => py_str(n),
        None => id.clone(),
    };
    let first = |keys: &[&str]| -> String {
        if !model.is_empty() {
            return model.to_string();
        }
        keys.iter()
            .map(|k| str_or_empty(a.get(*k)))
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    };
    let shown = first(&["model", "provider"]);
    // CLI-клиенты и ящик не сообщают токены (0, 0) — тогда оценка по длине текста
    let unknown = out_chars > 0 && tin.unwrap_or(0) == 0 && tout.unwrap_or(0) == 0;
    uc::usage_add(
        app,
        &acc,
        &name,
        "cloud",
        &shown,
        if unknown { None } else { tin },
        if unknown { None } else { tout },
        ok,
        in_chars,
        out_chars,
    );
    let (i, o) = (tin.unwrap_or(0), tout.unwrap_or(0));
    if ok && (i != 0 || o != 0) && crate::sky::transport(crate::sky::s(a, "provider")) == "api" {
        // денег в ответе API нет: оценка по цене владельца; у DeepSeek в часы пик цена вдвое выше
        let factor = if crate::sky::s(a, "base_url").contains("api.deepseek.com") {
            deepseek_factor(Utc::now())
        } else {
            1.0
        };
        let mut c = uc::credits(app);
        c.add_tokens(
            &acc,
            &name,
            &first(&["model"]),
            i,
            o,
            cached,
            factor,
            session,
        );
        credits_later(&mut c);
    }
    uc::request_add(
        app,
        json!({"kind": "cloud", "channel": "sky", "node": acc, "model": shown, "tokens_in": tin, "tokens_out": tout,
            "ok": ok, "error": if ok { "" } else { "вызов облачного агента не удался" }}),
    );
}

/// `Sky._usage(a, True, …)` после ответа агента. in_chars — системный промпт с описанием среды и текст запроса.
pub fn sky_ok(app: &App, a: &Value, rep: &crate::sky::net::Reply, in_chars: usize, meta: &Value) {
    let session = or(meta.get("thread"), meta.get("_billing_session"))
        .filter(|v| truthy(Some(v)))
        .map(py_str)
        .unwrap_or_default();
    sky_usage(
        app,
        a,
        true,
        Some(rep.tin),
        Some(rep.tout),
        &rep.model,
        in_chars,
        rep.text.chars().count(),
        rep.cached,
        &session,
    );
}

/// `Sky._usage(a, False, …)` после сбоя. Провайдер списывает и за ответ, который отменили: отмена уже
/// отправленного запроса к API или CLI без известных токенов — оценкой по длине запроса (R11).
pub fn sky_failed(
    app: &App,
    a: &Value,
    transport: &str,
    err: &str,
    usage: Option<(i64, i64)>,
    model: &str,
    in_chars: usize,
) {
    let (tin, tout) = usage.unwrap_or((0, 0));
    if err == "задача остановлена" && tin == 0 && tout == 0 && matches!(transport, "api" | "cli")
    {
        sky_usage(app, a, false, None, None, model, in_chars, 0, 0, "");
    } else {
        sky_usage(app, a, false, Some(tin), Some(tout), model, 0, 0, 0, "");
    }
}

// ---- свои модели Студии ---------------------------------------------------------------------------------------

/// `credits.billing(usage)`: usage ответа OpenCode -> {"cost", "allowance", "source"} или None, если денег нет.
pub fn billing(usage: &Value) -> Option<Value> {
    let u = usage.as_object()?;
    let extra = u.get("opencode").filter(|v| v.is_object());
    let cost = uc::usd(u.get("cost"));
    let allowance = extra.and_then(|e| uc::usd(e.get("allowance")));
    let source = clip(
        &str_or_empty(extra.and_then(|e| e.get("billing_source"))),
        20,
    );
    (cost.is_some() || allowance.is_some())
        .then(|| json!({"cost": cost, "allowance": allowance, "source": source}))
}

/// `OwnModels.money(row, usage)`: деньги из ответа только для адресов OpenCode — чужой сервер мог бы прислать в
/// cost что угодно. Дописывает в ответ `billing` и (если не ноль) `cost`.
pub fn money_into(answer: &mut Value, row: &Value, usage: &Value) {
    if crate::studio::own::opencode_plan(&str_or_empty(row.get("url"))).is_empty() {
        return;
    }
    let Some(bill) = billing(usage) else {
        return;
    };
    let cost = bill["cost"].clone();
    answer["billing"] = bill;
    if truthy(Some(&cost)) {
        answer["cost"] = cost;
    }
}

/// `OwnProvider.complete`: `record_usage(seat.engine, seat.name, seat.name, prompt_tokens, tokens, ok)` и
/// `record_billing(модель карточки или имя места, billing)`. card_model — модель карточки своей модели.
pub fn own_call(app: &App, neuron: &str, name: &str, card_model: &str, res: &Value) {
    uc::usage_add(
        app,
        neuron,
        name,
        "cloud",
        name,
        crate::util::as_int(res.get("prompt_tokens")),
        crate::util::as_int(res.get("tokens")),
        !truthy(res.get("error")),
        0,
        0,
    );
    if let Some(bill) = res.get("billing").filter(|b| truthy(Some(b))) {
        let model = if card_model.is_empty() {
            name
        } else {
            card_model
        };
        let mut c = uc::credits(app);
        c.add_billing(model, bill);
        credits_later(&mut c);
    }
}

// ---- книга кредитов: запись (credits.Credits) --------------------------------------------------------------------

/// `Credits._later()`: отложенная запись на диск, не чаще раза в FLUSH_S.
fn credits_later(c: &mut Credits) {
    c.dirty = true;
    if !c.timer {
        c.timer = true;
        let _ = std::thread::Builder::new()
            .name("credits-flush".into())
            .spawn(|| {
                std::thread::sleep(Duration::from_secs(CREDITS_FLUSH_S));
                if let Some(app) = crate::app::global() {
                    uc::credits_flush(&app);
                }
            });
    }
}

/// Счётчики длины запросов API (`COUNTERS`).
#[derive(Default)]
struct Count {
    requests: i64,
    max_prompt: i64,
    long_requests: i64,
    long_sessions: i64,
    long_extra: f64,
}

impl Count {
    fn of(v: Option<&Value>) -> Count {
        let i = |k: &str| {
            v.and_then(|v| v.get(k))
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as i64
        };
        Count {
            requests: i("requests"),
            max_prompt: i("max_prompt"),
            long_requests: i("long_requests"),
            long_sessions: i("long_sessions"),
            long_extra: v
                .and_then(|v| v.get("long_extra"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        }
    }

    fn to_json(&self) -> Value {
        json!({"requests": self.requests, "max_prompt": self.max_prompt, "long_requests": self.long_requests,
            "long_sessions": self.long_sessions, "long_extra": self.long_extra})
    }
}

/// Сложение с сохранением вида числа: целое остаётся целым, дробное (прочитанное с диска) — дробным.
fn add_num(v: &Value, n: i64) -> Value {
    if v.is_f64() {
        json!(v.as_f64().unwrap_or(0.0) + n as f64)
    } else {
        json!(v.as_i64().unwrap_or(0) + n)
    }
}

impl Credits {
    /// `add_tokens(acc, name, model, tokens_in, tokens_out, cached, factor, session)`: ответ API без денег —
    /// стоимость по цене владельца. Цены ещё нет — токены ждут её в pending.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_tokens(
        &mut self,
        acc: &str,
        name: &str,
        model: &str,
        tokens_in: i64,
        tokens_out: i64,
        cached: i64,
        factor: f64,
        session: &str,
    ) {
        let acc = clip(acc, 90);
        let model = clip(if model.is_empty() { "—" } else { model }, 120);
        let (tin, tout) = (tokens_in.max(0), tokens_out.max(0));
        if acc.is_empty() {
            return;
        }
        let mut count = Count::of(self.t("counters").get(&acc));
        count.requests += 1;
        count.max_prompt = count.max_prompt.max(tin);
        let rule = uc::long_rule(&model);
        let price = self
            .price(&acc, &model)
            .and_then(|p| p.as_array().cloned())
            .filter(|p| !p.is_empty());
        if let Some(price) = price {
            let p = |i: usize| price.get(i).and_then(Value::as_f64).unwrap_or(0.0);
            // токены из кэша — по своей цене, если владелец её задал (третье число), иначе по цене входа
            let hit = tin.min(cached).max(0);
            let hit_price = if price.len() > 2 { p(2) } else { p(0) };
            let cost_in = factor * ((tin - hit) as f64 * p(0) + hit as f64 * hit_price) / 1e6;
            let cost_out = factor * tout as f64 * p(1) / 1e6;
            let extra = self.long_extra(
                &acc,
                &mut count,
                rule,
                tin,
                cost_in,
                cost_out,
                &clip(session, 80),
            );
            self.t_mut("counters").insert(acc.clone(), count.to_json());
            self.spend(
                &acc,
                Some(name),
                "estimate",
                &model,
                cost_in + cost_out + extra,
                1,
                1,
            );
            return;
        }
        self.t_mut("counters").insert(acc.clone(), count.to_json());
        {
            let pending = self.t_mut("pending");
            let table = pending.entry(acc.clone()).or_insert(json!({}));
            if !table.is_object() {
                *table = json!({});
            }
            let wait = table
                .as_object_mut()
                .unwrap()
                .entry(model.clone())
                .or_insert(json!([0, 0]));
            *wait = json!([add_num(&wait[0], tin), add_num(&wait[1], tout)]);
        }
        self.spend(&acc, Some(name), "estimate", &model, 0.0, 1, 1);
    }

    /// `_long_extra`: сколько добавить за длину. Для правила «вся сессия» при первом превышении доначисляется и
    /// за прежние запросы этой сессии; без номера сессии правило действует только на сам запрос.
    #[allow(clippy::too_many_arguments)]
    fn long_extra(
        &mut self,
        acc: &str,
        count: &mut Count,
        rule: Option<(i64, &str)>,
        tin: i64,
        cost_in: f64,
        cost_out: f64,
        session: &str,
    ) -> f64 {
        let Some((limit, scope)) = rule else {
            return 0.0;
        };
        let (mut long_now, mut earlier) = (tin > limit, 0.0);
        if scope == "session" && !session.is_empty() {
            let key = format!("{acc}|{session}");
            let sessions = self.t_mut("sessions");
            let state = sessions.shift_remove(&key);
            let f = |k: &str| {
                state
                    .as_ref()
                    .and_then(|s| s.get(k))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
            };
            let (mut s_in, mut s_out) = (f("in"), f("out"));
            let mut s_long = state.as_ref().and_then(|s| s.get("long")) == Some(&json!(true));
            if long_now && !s_long {
                earlier = s_in * (LONG_IN - 1.0) + s_out * (LONG_OUT - 1.0);
                s_long = true;
                count.long_sessions += 1;
            }
            long_now = long_now || s_long;
            s_in += cost_in;
            s_out += cost_out;
            // в конец: вытесняются давно молчащие
            sessions.insert(key, json!({"in": s_in, "out": s_out, "long": s_long}));
            while sessions.len() > KEEP_SESSIONS {
                let Some(first) = sessions.keys().next().cloned() else {
                    break;
                };
                sessions.shift_remove(&first);
            }
        }
        if !long_now {
            return 0.0;
        }
        let extra = cost_in * (LONG_IN - 1.0) + cost_out * (LONG_OUT - 1.0) + earlier;
        count.long_requests += 1;
        count.long_extra += extra;
        extra
    }

    /// `add_billing(model, bill)`: ответ OpenCode. Запрос Go сверх лимита списывается с баланса: тогда в ответе
    /// обе суммы.
    pub(crate) fn add_billing(&mut self, model: &str, bill: &Value) {
        if !truthy(Some(bill)) {
            return;
        }
        let cost = bill
            .get("cost")
            .filter(|v| truthy(Some(v)))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let allowance = bill.get("allowance").filter(|v| !v.is_null());
        let source = str_or_empty(bill.get("source"));
        if allowance.is_some() || source == "go" || source == "go-plus" {
            let name = match source.as_str() {
                "go-plus" => Some("OpenCode Go Plus"),
                "" => None,
                _ => Some("OpenCode Go"),
            };
            let amount = allowance.and_then(Value::as_f64).unwrap_or(0.0);
            self.spend(uc::GO, name, "allowance", model, amount, 1, 0);
        }
        if cost > 0.0 || source == "balance" {
            let name = uc::defaults_of(uc::BALANCE).map(|d| d.0);
            self.spend(uc::BALANCE, name, "balance", model, cost, 1, 0);
        }
    }
}

// ---- книга кредитов: внешние числа и отчёт ----------------------------------------------------------------------

const DEEPSEEK_URLS: [&str; 2] = ["https://api.deepseek.com", "https://api.deepseek.com/v1"];
const DEEPSEEK_BALANCE: &str = "https://api.deepseek.com/user/balance";
/// Только для проверок: адрес поддельного `/user/balance` (принимается лишь на 127.0.0.1 / localhost).
const DEEPSEEK_BALANCE_ENV: &str = "BLACKFOX_DEEPSEEK_BALANCE_URL";
const CREDITS_REFRESH_S: u64 = 300;

/// DeepSeek: в часы пик цена вдвое выше — будни 01–04 и 06–10 UTC (`deepseek_factor`).
pub fn deepseek_factor(now: DateTime<Utc>) -> f64 {
    let h = now.hour();
    if now.weekday().num_days_from_monday() < 5 && ((1..4).contains(&h) || (6..10).contains(&h)) {
        2.0
    } else {
        1.0
    }
}

/// `deepseek_balance(data)`: ответ GET /user/balance -> {"amount", "currency", "available"} или None.
/// Суммы приходят строками; берётся строка в долларах, иначе первая.
pub fn deepseek_balance(data: &Value) -> Option<Value> {
    let rows: Vec<&Value> = data
        .get("balance_infos")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|r| r.is_object() && uc::usd(r.get("total_balance")).is_some())
                .collect()
        })
        .unwrap_or_default();
    let row = rows
        .iter()
        .find(|r| r.get("currency") == Some(&json!("USD")))
        .or(rows.first())?;
    Some(json!({"amount": uc::usd(row.get("total_balance")),
        "currency": clip(&str_or_empty(row.get("currency")), 5),
        "available": data.get("is_available") != Some(&json!(false))}))
}

/// Баланс, который сообщил сам поставщик (`Credits.live`): не хранится на диске, обновляется хабом.
fn live() -> MutexGuard<'static, BTreeMap<String, Value>> {
    static L: Mutex<BTreeMap<String, Value>> = Mutex::new(BTreeMap::new());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

/// `set_live(acc, balance)`: None — запрос не удался, прежнее число остаётся.
pub fn set_live(acc: &str, balance: Option<Value>) {
    if let Some(mut b) = balance.filter(|b| truthy(Some(b))) {
        b["ts"] = json!(chrono::Local::now()
            .naive_local()
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string());
        live().insert(clip(acc, 90), b);
    }
}

/// В отчёт `report()`: `item["live"]` у тех счетов, чей баланс сообщил поставщик.
pub fn add_live(report: &mut Value) {
    let l = live();
    if let Some(accounts) = report.get_mut("accounts").and_then(Value::as_array_mut) {
        for a in accounts {
            if let Some(v) = a.get("id").and_then(Value::as_str).and_then(|id| l.get(id)) {
                a["live"] = v.clone();
            }
        }
    }
}

/// Счета OpenCode из своих моделей Студии (`credits_view`): Go и оплата по токенам видны до первого расхода.
pub fn own_known(app: &App) -> Vec<(String, String, String)> {
    let plans: HashSet<String> = match crate::studio::service(app) {
        Ok(s) => s
            .own
            .public()
            .iter()
            .map(|m| str_or_empty(m.get("plan")))
            .collect(),
        Err(_) => {
            println!("[!] credits: свои модели Студии: StudioError");
            HashSet::new()
        }
    };
    let mut known = vec![];
    for (plan, acc) in [("go", uc::GO), ("paid", uc::BALANCE)] {
        if plans.contains(plan) {
            if let Some((name, kind)) = uc::defaults_of(acc) {
                known.push((acc.to_string(), name.to_string(), kind.to_string()));
            }
        }
    }
    known
}

/// Адрес запроса баланса: настоящий, либо поддельный сервер проверок на этой же машине.
fn balance_url() -> String {
    match std::env::var(DEEPSEEK_BALANCE_ENV) {
        Ok(u) if loopback_url(&u) => u,
        _ => DEEPSEEK_BALANCE.to_string(),
    }
}

fn loopback_url(u: &str) -> bool {
    let Some(rest) = u
        .strip_prefix("http://")
        .or_else(|| u.strip_prefix("https://"))
    else {
        return false;
    };
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = match netloc.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => netloc.rsplit_once(':').map_or(netloc, |x| x.0),
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// Один запрос баланса DeepSeek. Ключ уходит только на адрес DeepSeek, заданный здесь, а не взятый из настроек.
fn fetch_balance(key: &str) -> Result<Value, String> {
    let headers = vec![
        ("Authorization".to_string(), format!("Bearer {key}")),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let (status, body, _) = crate::sky::net::exchange(
        "GET",
        &balance_url(),
        None,
        headers,
        Duration::from_secs(10),
        100_000,
    )?;
    if !(200..300).contains(&status) {
        return Err("HTTPError".into());
    }
    let text = String::from_utf8_lossy(&body);
    serde_json::from_str(&crate::util::py_json_compat(&text, false))
        .map_err(|_| "JSONDecodeError".to_string())
}

/// `_credits_external`: числа самих поставщиков — баланс DeepSeek по его API для включённых агентов
/// openai_compat с адресом DeepSeek. Лимиты подписок CLI сюда не входят.
pub fn credits_external(app: &App) {
    let agents = app
        .cfg()
        .settings
        .pointer("/sky/agents")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for agent in agents {
        let base = str_or_empty(agent.get("base_url"));
        if !(truthy(agent.get("enabled"))
            && agent.get("provider") == Some(&json!("openai_compat"))
            && DEEPSEEK_URLS.contains(&base.trim_end_matches('/')))
        {
            continue;
        }
        let key = crate::sky::of(app).keys().api_key(&agent);
        if key.is_empty() {
            continue;
        }
        let acc = format!("sky:{}", py_str(agent.get("id").unwrap_or(&Value::Null)));
        match fetch_balance(&key) {
            Ok(data) => set_live(&acc, deepseek_balance(&data)),
            Err(e) => println!(
                "[!] credits: баланс DeepSeek недоступен: {}",
                if e == "HTTPError" || e == "JSONDecodeError" {
                    e
                } else {
                    "URLError".into()
                }
            ),
        }
    }
}

struct Busy;

impl Drop for Busy {
    fn drop(&mut self) {
        REFRESH_BUSY.store(false, Ordering::SeqCst);
    }
}

static REFRESH_BUSY: AtomicBool = AtomicBool::new(false);

/// `credits_refresh(force)`: не чаще раза в CREDITS_REFRESH_S и вне запроса — опрос вкладки не ждёт сеть.
pub fn credits_refresh(_app: &App, force: bool) {
    static AT: Mutex<Option<Instant>> = Mutex::new(None);
    let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
    if !force && at.is_some_and(|t| t.elapsed() < Duration::from_secs(CREDITS_REFRESH_S)) {
        return;
    }
    if REFRESH_BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    *at = Some(Instant::now());
    drop(at);
    let started = std::thread::Builder::new()
        .name("credits-refresh".into())
        .spawn(|| {
            let _busy = Busy;
            if let Some(app) = crate::app::global() {
                credits_external(&app);
            }
        });
    if started.is_err() {
        REFRESH_BUSY.store(false, Ordering::SeqCst);
    }
}

/// `atexit`: несохранённые счётчик моделей и книга кредитов — на диск при штатной остановке.
pub fn flush(app: &App) {
    uc::usage_flush(app);
    uc::credits_flush(app);
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn book() -> (tempfile::TempDir, Credits) {
        let d = tempfile::tempdir().unwrap();
        let c = Credits::load(d.path().join("credits.json"));
        (d, c)
    }

    fn acc<'a>(r: &'a Value, id: &str) -> &'a Value {
        r["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == id)
            .unwrap()
    }

    fn set_price(c: &mut Credits, acc: &str, model: &str, p: &[f64]) {
        let v: Vec<Value> = p.iter().map(|x| json!(x)).collect();
        let pc = v.get(2);
        c.set_price_for_test(acc, model, &v[0], &v[1], pc);
    }

    impl Credits {
        fn set_price_for_test(
            &mut self,
            acc: &str,
            model: &str,
            a: &Value,
            b: &Value,
            c: Option<&Value>,
        ) {
            let prices = self.t_mut("prices");
            let e = prices.entry(acc.to_string()).or_insert(json!({}));
            let mut p = vec![a.clone(), b.clone()];
            if let Some(c) = c {
                p.push(c.clone());
            }
            e[model] = json!(p);
        }
    }

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} != {b}");
    }

    fn spent(c: &Credits, acc: &str) -> f64 {
        c.t("total")[acc][1].as_f64().unwrap()
    }

    #[test]
    fn billing_reads_only_sane_numbers() {
        assert_eq!(
            billing(&json!({"cost": 0.00412, "opencode": {"billing_source": "balance"}})),
            Some(json!({"cost": 0.00412, "allowance": null, "source": "balance"}))
        );
        assert_eq!(
            billing(
                &json!({"cost": 0, "opencode": {"billing_source": "go-plus", "allowance": "0.02"}})
            ),
            Some(json!({"cost": 0.0, "allowance": 0.02, "source": "go-plus"}))
        );
        assert_eq!(billing(&json!({"prompt_tokens": 5})), None);
        assert_eq!(billing(&json!("x")), None);
        for bad in [json!(-1), json!(true), json!("abc"), json!(1e9), json!([1])] {
            assert_eq!(billing(&json!({"cost": bad})), None, "{bad}");
        }
    }

    #[test]
    fn studio_takes_money_only_from_opencode() {
        let usage = json!({"prompt_tokens": 7, "completion_tokens": 3, "cost": 0.004, "opencode": {"billing_source": "balance"}});
        let mut a = json!({});
        money_into(
            &mut a,
            &json!({"url": crate::studio::own::PAID_URL}),
            &usage,
        );
        assert_eq!(
            a,
            json!({"billing": {"cost": 0.004, "allowance": null, "source": "balance"}, "cost": 0.004})
        );
        let mut a = json!({});
        money_into(
            &mut a,
            &json!({"url": crate::studio::own::GO_URL}),
            &json!({"cost": 0, "opencode": {"billing_source": "go", "allowance": 0.01}}),
        );
        assert_eq!(
            a,
            json!({"billing": {"cost": 0.0, "allowance": 0.01, "source": "go"}}),
            "в пределах лимита Go ход бесплатный"
        );
        let mut a = json!({});
        money_into(
            &mut a,
            &json!({"url": "http://192.168.1.5:8080/v1"}),
            &usage,
        );
        assert_eq!(a, json!({}), "чужой сервер деньги не диктует");
        money_into(
            &mut a,
            &json!({"url": crate::studio::own::GO_URL}),
            &json!({"prompt_tokens": 1}),
        );
        assert_eq!(a, json!({}));
    }

    #[test]
    fn balance_is_anchor_minus_what_hub_spent() {
        let (_d, mut c) = book();
        c.add_billing(
            "claude-opus",
            &json!({"cost": 1.5, "allowance": null, "source": "balance"}),
        );
        c.add_billing(
            "claude-opus",
            &json!({"cost": 0.25, "allowance": null, "source": "balance"}),
        );
        let r = c.report(&[]);
        let a = acc(&r, uc::BALANCE);
        assert_eq!(a["spent"], 1.75);
        assert_eq!(a["calls"], 2);
        assert_eq!(a["kind"], "balance");
        assert_eq!(a["name"], "OpenCode, оплата по токенам");
    }

    #[test]
    fn go_allowance_and_overflow_to_balance() {
        let (_d, mut c) = book();
        let go = |v: f64, s: &str| json!({"cost": 0.0, "allowance": v, "source": s});
        c.add_billing("glm-5.3", &go(2.0, "go"));
        c.add_billing("glm-5.3", &go(1.0, "go-plus"));
        c.add_billing("kimi-k3", &go(0.5, "go-plus"));
        let r = c.report(&[]);
        let a = acc(&r, uc::GO);
        assert_eq!(a["name"], "OpenCode Go Plus");
        assert_eq!(a["kind"], "allowance");
        assert_eq!(
            r["accounts"].as_array().unwrap().len(),
            1,
            "в пределах лимита баланс не тратится"
        );
        assert_eq!(
            (a["h5"].as_f64(), a["calls"].as_i64()),
            (Some(3.5), Some(3))
        );
        c.add_billing(
            "glm-5.3",
            &json!({"cost": 0.3, "allowance": 0.0, "source": "go"}),
        );
        let r = c.report(&[]);
        assert_eq!(
            acc(&r, uc::BALANCE)["spent"],
            0.3,
            "сверх лимита: Go списал с баланса"
        );
        assert_eq!(acc(&r, uc::GO)["name"], "OpenCode Go");
        c.add_billing("m", &json!({"cost": 0.0, "allowance": 0.1, "source": ""}));
        assert_eq!(
            acc(&c.report(&[]), uc::GO)["name"],
            "OpenCode Go",
            "без источника имя прежнее"
        );
    }

    #[test]
    fn tokens_wait_for_price_then_become_spend() {
        let (_d, mut c) = book();
        c.add_tokens(
            "sky:gem",
            "Gemini",
            "gemini-2.5-pro",
            1_000_000,
            100_000,
            0,
            1.0,
            "",
        );
        let r = c.report(&[]);
        let a = acc(&r, "sky:gem");
        assert_eq!(a["spent"], 0.0);
        assert_eq!(a["models"][0]["pending"], json!([1_000_000, 100_000]));
        assert_eq!(a["kind"], "estimate");
        assert_eq!(a["est"], 1);
        assert_eq!(
            a["context"],
            json!({"requests": 1, "max_prompt": 1_000_000, "long_requests": 0, "long_sessions": 0, "long_extra": 0.0})
        );
        c.add_tokens("sky:gem", "Gemini", "gemini-2.5-pro", 10, 20, 0, 1.0, "");
        assert_eq!(
            acc(&c.report(&[]), "sky:gem")["models"][0]["pending"],
            json!([1_000_010, 100_020])
        );
        c.add_tokens("sky:x", "X", "", 1, 2, 0, 1.0, "");
        assert_eq!(acc(&c.report(&[]), "sky:x")["models"][0]["model"], "—");
    }

    #[test]
    fn cached_input_tokens_cost_their_own_price() {
        let (_d, mut c) = book();
        set_price(&mut c, "sky:v", "m", &[4.0, 20.0, 0.2]);
        c.add_tokens("sky:v", "Vertex", "m", 1_000_000, 100_000, 600_000, 1.0, "");
        approx(spent(&c, "sky:v"), 0.4 * 4.0 + 0.6 * 0.2 + 0.1 * 20.0);
        c.add_tokens("sky:v", "Vertex", "m", 1_000_000, 0, 5_000_000, 1.0, "");
        approx(spent(&c, "sky:v"), 0.4 * 4.0 + 0.6 * 0.2 + 2.0 + 0.2);
        set_price(&mut c, "sky:v", "plain", &[4.0, 20.0]);
        let before = spent(&c, "sky:v");
        c.add_tokens("sky:v", "Vertex", "plain", 1_000_000, 0, 600_000, 1.0, "");
        approx(spent(&c, "sky:v") - before, 4.0);
    }

    #[test]
    fn deepseek_peak_hours_double_the_price() {
        let utc = |day, hour| Utc.with_ymd_and_hms(2026, 11, day, hour, 30, 0).unwrap();
        assert_eq!(deepseek_factor(utc(30, 2)), 2.0);
        assert_eq!(deepseek_factor(utc(30, 7)), 2.0);
        assert_eq!(deepseek_factor(utc(30, 5)), 1.0);
        assert_eq!(deepseek_factor(utc(30, 12)), 1.0);
        assert_eq!(deepseek_factor(utc(29, 2)), 1.0, "воскресенье");
        let (_d, mut c) = book();
        set_price(&mut c, "sky:d", "*", &[0.15, 0.6, 0.003]);
        c.add_tokens(
            "sky:d",
            "DeepSeek",
            "deepseek-flash",
            1_000_000,
            100_000,
            800_000,
            2.0,
            "",
        );
        approx(
            spent(&c, "sky:d"),
            2.0 * (0.2 * 0.15 + 0.8 * 0.003 + 0.1 * 0.6),
        );
    }

    #[test]
    fn price_follows_the_model_that_answered() {
        let (_d, mut c) = book();
        for (m, p) in [
            ("*", [2.0, 10.0]),
            ("gpt-6-luna", [0.1, 0.5]),
            ("gpt-6.2-astra", [8.0, 40.0]),
            ("gpt-5", [1.25, 10.0]),
            ("gpt-5-mini", [0.25, 2.0]),
        ] {
            set_price(&mut c, "sky:g", m, &p);
        }
        let mut cost = |m: &str| {
            let before = c
                .t("total")
                .get("sky:g")
                .map_or(0.0, |r| r[1].as_f64().unwrap());
            c.add_tokens("sky:g", "GPT", m, 100_000, 100_000, 0, 1.0, "");
            ((spent(&c, "sky:g") - before) * 1e6).round() / 1e6
        };
        assert_eq!(cost("gpt-6-luna"), 0.06);
        assert_eq!(cost("gpt-6.2-astra"), 4.8);
        assert_eq!(cost("gpt-6.2-astra-2026-11-12"), 4.8);
        assert_eq!(cost("gpt-5-2025-08-07"), 1.125);
        assert_eq!(cost("gpt-5-mini-2025-08-07"), 0.225);
        assert_eq!(cost("some-new-model"), 1.2);
    }

    #[test]
    fn long_request_rule_applies_to_that_request_only() {
        let (_d, mut c) = book();
        set_price(&mut c, "sky:g", "*", &[1.0, 10.0]);
        c.add_tokens(
            "sky:g",
            "Gemini",
            "gemini-3.1-pro",
            300_000,
            1_000,
            0,
            1.0,
            "",
        );
        approx(spent(&c, "sky:g"), 0.3 * 2.0 + 0.01 * 1.5);
        c.add_tokens(
            "sky:g",
            "Gemini",
            "gemini-3.1-pro",
            100_000,
            1_000,
            0,
            1.0,
            "",
        );
        assert_eq!(spent(&c, "sky:g"), 0.725);
        let k = &c.t("counters")["sky:g"];
        assert_eq!(
            (
                k["requests"].as_i64(),
                k["long_requests"].as_i64(),
                k["max_prompt"].as_i64()
            ),
            (Some(2), Some(1), Some(300_000))
        );
        assert_eq!(k["long_extra"], 0.305);
    }

    #[test]
    fn full_session_rule_charges_earlier_requests() {
        let (_d, mut c) = book();
        set_price(&mut c, "sky:o", "*", &[1.0, 10.0]);
        // числа — как у credits.py бит в бит (тот же порядок действий с float)
        c.add_tokens("sky:o", "GPT", "gpt-5.5", 100_000, 1_000, 0, 1.0, "s1");
        assert_eq!(spent(&c, "sky:o"), 0.11);
        c.add_tokens("sky:o", "GPT", "gpt-5.5", 300_000, 1_000, 0, 1.0, "s1");
        // этот запрос ×2/×1,5 и доначисление за прежний запрос сессии
        assert_eq!(spent(&c, "sky:o"), 0.83);
        c.add_tokens("sky:o", "GPT", "gpt-5.5", 10_000, 0, 0, 1.0, "s1");
        assert_eq!(spent(&c, "sky:o"), 0.85);
        c.add_tokens("sky:o", "GPT", "gpt-5.5", 10_000, 0, 0, 1.0, "s2");
        assert_eq!(spent(&c, "sky:o"), 0.86);
        let k = &c.t("counters")["sky:o"];
        assert_eq!(
            k,
            &json!({"requests": 4, "max_prompt": 300_000, "long_requests": 2, "long_sessions": 1, "long_extra": 0.42000000000000004})
        );
        assert_eq!(
            c.t("sessions").keys().collect::<Vec<_>>(),
            ["sky:o|s1", "sky:o|s2"]
        );
        assert_eq!(c.t("sessions")["sky:o|s1"]["long"], true);
    }

    #[test]
    fn deepseek_balance_parses_strings() {
        assert_eq!(
            deepseek_balance(
                &json!({"is_available": true, "balance_infos": [{"currency": "CNY", "total_balance": "110.00"}, {"currency": "USD", "total_balance": "4.20"}]})
            ),
            Some(json!({"amount": 4.2, "currency": "USD", "available": true}))
        );
        assert_eq!(
            deepseek_balance(
                &json!({"is_available": false, "balance_infos": [{"currency": "CNY", "total_balance": "0.00"}]})
            ),
            Some(json!({"amount": 0.0, "currency": "CNY", "available": false}))
        );
        assert_eq!(
            deepseek_balance(&json!({"balance_infos": [{"total_balance": "много"}]})),
            None
        );
        assert_eq!(deepseek_balance(&json!([])), None);
    }

    #[test]
    fn live_balance_goes_into_report_and_failure_keeps_it() {
        set_live(
            "sky:unit_deepseek",
            Some(json!({"amount": 4.2, "currency": "USD", "available": true})),
        );
        set_live("sky:unit_deepseek", None);
        let mut r = json!({"accounts": [{"id": "sky:unit_deepseek"}, {"id": "sky:other"}]});
        add_live(&mut r);
        assert_eq!(r["accounts"][0]["live"]["amount"], 4.2);
        assert!(r["accounts"][0]["live"]["ts"].is_string());
        assert!(r["accounts"][1].get("live").is_none());
    }

    #[test]
    fn test_balance_address_only_on_this_machine() {
        assert!(loopback_url("http://127.0.0.1:19777/user/balance"));
        assert!(loopback_url("http://localhost:1/x"));
        assert!(loopback_url("https://[::1]:5/user/balance"));
        assert!(!loopback_url("http://127.0.0.1.evil.example/user/balance"));
        assert!(!loopback_url("https://api.deepseek.com/user/balance"));
        assert!(!loopback_url("ftp://127.0.0.1/x"));
    }

    #[test]
    fn local_request_is_written_to_feed() {
        let d = tempfile::tempdir().unwrap();
        let app = App::new(
            d.path().to_path_buf(),
            d.path().join("web"),
            d.path().join("data"),
            19788,
        )
        .unwrap();
        std::fs::create_dir_all(&app.data_dir).unwrap();
        let res = json!({"content": "ответ", "model": "qwen", "latency_ms": 900, "first_token_ms": 120,
            "resources": {"request_id": "abc", "model": "qwen", "ttft_ms": 120, "latency_ms": 900,
                "context": {"prompt": {"value": 50}, "completion": {"value": 9}}}});
        let opts = json!({"_memory_owner": "alice", "_role": "admin", "_channel": "chat"});
        local_call(
            &app,
            "pc_primary",
            &[json!({"role": "user", "content": "вопрос"})],
            &opts,
            &res,
        );
        local_call(
            &app,
            "pc_primary",
            &[],
            &Value::Null,
            &json!({"error": "узел отключён", "content": ""}),
        );
        local_call(&app, "pc_primary", &[], &Value::Null, &json!("не объект"));
        let text = std::fs::read_to_string(app.data_dir.join("requests.jsonl")).unwrap();
        let rows: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows.len(), 2, "ответ не-объект в ленту не идёт");
        assert_eq!(
            (rows[0]["who"].as_str(), rows[0]["ok"].as_bool()),
            (Some("alice"), Some(true))
        );
        assert_eq!(
            (
                &rows[0]["tokens_in"],
                &rows[0]["tokens_out"],
                &rows[0]["ttft_ms"]
            ),
            (&json!(50), &json!(9), &json!(120))
        );
        assert_eq!(
            (
                rows[0]["channel"].as_str(),
                rows[0]["request_id"].as_str(),
                rows[0]["model"].as_str()
            ),
            (Some("chat"), Some("abc"), Some("qwen"))
        );
        assert_eq!(
            (rows[1]["who"].as_str(), rows[1]["ok"].as_bool()),
            (Some(""), Some(false))
        );
        assert_eq!(
            (rows[1]["error"].as_str(), rows[1]["node"].as_str()),
            (Some("узел отключён"), Some("pc_primary"))
        );
        assert_eq!(rows[1]["tokens_in"], Value::Null);
    }

    #[test]
    fn message_chars_count_text_parts() {
        let m = [
            json!({"role": "user", "content": "абв"}),
            json!({"role": "user", "content": [{"type": "text", "text": "де"}, {"type": "image_url"}]}),
        ];
        assert_eq!(msg_chars(&m), 5);
    }
}
