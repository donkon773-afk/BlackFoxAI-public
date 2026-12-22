//! Вызовы программ хаба из Студии через коннектор «Программы ПК» (apps): `call` у machines, workshop, maps, radio,
//! net, knowledge, git и graphics исполняет сам хаб. Python: hub_parts/31_toolbox.py `_vm_studio_attempt`,
//! `_workshop_studio_attempt`, `_maps_studio_attempt`, `_radio_studio_attempt`, `_net_studio_attempt`,
//! `_code_studio_attempt`, `_graphics_studio_attempt` (обёртки `Agent.attempt`) и `_studio_ctx` (`vm_guard`,
//! `vm_guest`, `maps_owner`, `code_user`).
//!
//! Каждый вызов — своя карточка подтверждения человеку (без «разрешать всегда» и без автоподтверждения), повторный
//! пароль там, где его требует программа, проверка прав сессии до и после карточки, kill-switch, danger_gate
//! (channel `studio`), запись аудита и результат модели страницами `apps_mcp.paged`. Процесс apps_mcp.py полномочий
//! не получает: он по-прежнему отвечает только на find и describe, а схемы `call` проверяются здесь
//! (tools_apps_mcp.rs).

use std::sync::Arc;

use serde_json::{json, Map, Value};

use super::Folder;
use crate::app::App;
use crate::studio::access::Delivery;
use crate::studio::turn::{Seat, Turn};
use crate::studio::{is_super, sv, SCtx, Studio};

#[path = "tools_apps_mcp.rs"]
mod mcp;

use mcp::{Fail, R};

/// Программа хаба, чей `call` перехватывается.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Prog {
    Machines,
    Workshop,
    Maps,
    Radio,
    Net,
    Code,
    Graphics,
}

impl Prog {
    fn of(tool: &str) -> Option<Prog> {
        Some(match tool {
            "machines" => Prog::Machines,
            "workshop" => Prog::Workshop,
            "maps" => Prog::Maps,
            "radio" => Prog::Radio,
            "net" => Prog::Net,
            "knowledge" | "git" => Prog::Code,
            "graphics" => Prog::Graphics,
            _ => return None,
        })
    }

    /// Событие аудита отказа.
    fn denied(self) -> &'static str {
        match self {
            Prog::Machines => "vm_model_denied",
            Prog::Workshop => "workshop_model_denied",
            Prog::Maps => "maps_model_denied",
            Prog::Radio => "radio_model_denied",
            Prog::Net => "net_model_denied",
            Prog::Code => "code20_model_denied",
            Prog::Graphics => "graphics_model_denied",
        }
    }

    /// Общий текст отказа, когда текст исключения модели не показывается.
    fn generic(self) -> &'static str {
        match self {
            Prog::Machines => "Ошибка управления машиной",
            Prog::Workshop => "Ошибка мастерской",
            Prog::Maps => "Ошибка карты",
            Prog::Radio => "Ошибка радио",
            Prog::Net => "Ошибка сетевого инструмента",
            Prog::Code => "Не удалось выполнить действие",
            Prog::Graphics => "Ошибка графики",
        }
    }

    /// Классы исключений программ, чей текст получает модель (`isinstance(exc, (...))` обёртки). `AppError`
    /// apps_mcp показывается всегда, `AppError` менеджера веб-приложений — только у карт.
    fn shown(self) -> &'static [&'static str] {
        match self {
            Prog::Machines | Prog::Workshop => &["VMError", "BudgetError"],
            Prog::Maps => &["MapsError", "AppError"],
            Prog::Radio => &["RadioError", "BudgetError"],
            Prog::Net => &["NetError", "BudgetError"],
            Prog::Code => &["KnowledgeError"],
            Prog::Graphics => &["GraphicsError", "BudgetError"],
        }
    }

    /// Перехватывает ли обёртка исключение (`except (...)`): ValueError и OSError с наследниками ловят все,
    /// остальное — по своему списку; неперехваченное уходит в «внутреннюю ошибку» хода.
    fn caught(self, class: &str) -> bool {
        let family = match class {
            "KeyError" | "IndexError" | "TypeError" | "AttributeError" => class,
            "HTTPException" | "RemoteDisconnected" | "IncompleteRead" | "BadStatusLine" => {
                "HTTPException"
            }
            _ => return true,
        };
        let extra: &[&str] = match self {
            Prog::Machines | Prog::Workshop => &[],
            Prog::Maps => &["KeyError", "IndexError", "HTTPException"],
            Prog::Radio | Prog::Code => &["KeyError", "HTTPException"],
            Prog::Net | Prog::Graphics => &["KeyError", "TypeError"],
        };
        extra.contains(&family)
    }
}

/// Ответ программы модели: текст и снимок экрана (data URL), если он есть.
type Done = (String, Option<String>);

// ---- права сессии (`_studio_ctx`) --------------------------------------------------------------------------------

/// Сессия инициатора хода: только по её удостоверению, без заголовков клиента.
fn session(app: &App, ctx: &SCtx) -> Option<Value> {
    if ctx.token.is_empty() {
        return None;
    }
    app.sec().session(&ctx.token, false)
}

/// `vm_guard(changing)`: вошедший супер-админ той же роли, сессия хода жива; изменение — ещё и с повторным
/// паролем (у DevAdmin тоже: ворота очереди его не требуют, программа требует).
fn vm_guard(app: &App, ctx: &SCtx, changing: bool) -> bool {
    let Some(s) = session(app, ctx) else {
        return false;
    };
    let role = sv(&s, "role");
    is_super(&role)
        && role == ctx.role()
        && ctx.guard(app, if changing { "stepup" } else { "admin" })
        && (!changing || app.sec().stepup_ok(&ctx.token))
}

/// `ctx['maps_owner']` (`_maps_owner(h)`): учётная запись, а у входа по роли — своя сессия.
fn maps_owner(app: &App, ctx: &SCtx) -> Option<String> {
    let s = session(app, ctx)?;
    let uid = crate::util::str_or_empty(s.get("user_id"));
    Some(if uid.is_empty() {
        format!(
            "session:{}",
            crate::util::py_str(s.get("key").unwrap_or(&Value::Null))
        )
    } else {
        format!("account:{uid}")
    })
}

/// `ctx['code_user']` (`_code_user(session)`): личность Gitea вошедшего.
fn code_user(app: &App, ctx: &SCtx) -> Option<String> {
    session(app, ctx).map(|s| crate::knowledge::code_user(&s))
}

/// `ctx['vm_guest'](body)`: пароль гостя, который человек сам разрешил модели этой сессии на 5 минут.
fn vm_guest(app: &App, ctx: &SCtx, body: &Map<String, Value>) -> Option<String> {
    let s = session(app, ctx)?;
    if !vm_guard(app, ctx, true) {
        return None;
    }
    crate::toolbox::vm::guest_password(&s, &Value::Object(body.clone()))
}

// ---- общее ------------------------------------------------------------------------------------------------------

/// Шаги одного вызова: карточка, ворота, квитанция очереди, аудит.
struct Run<'s, 'd, 'a> {
    studio: &'s Studio,
    t: &'s Turn,
    delivery: &'d mut Option<Delivery<'a>>,
    app: Arc<App>,
    ip: String,
}

impl Run<'_, '_, '_> {
    fn ctx(&self) -> &SCtx {
        &self.t.ctx
    }

    fn guard(&self, changing: bool) -> bool {
        vm_guard(&self.app, self.ctx(), changing)
    }

    fn halted(&self) -> bool {
        crate::exec::halted(&self.app)
    }

    /// Карточка без «разрешать всегда»: `t.ask(tool, title, text, limit=None)`; решение нужно каждый раз.
    fn ask(&self, tool: &str, title: &str, text: &str) -> bool {
        self.t
            .ask_full(self.studio, tool, title, text, "", None, "")
    }

    /// `danger_gate(channel=studio)`: true — исполнение запрещено защитой хаба.
    fn gated(&self, action: String, args: Value) -> bool {
        let d = crate::exec::DangerCtx {
            channel: "studio".into(),
            node: "hub".into(),
            action,
            args,
            who: self.ctx().get("who"),
            role: Some(self.t.role.clone()),
            ip: self.ip.clone(),
            ..Default::default()
        };
        crate::exec::danger_gate(&self.app, &d).is_some()
    }

    /// `delivery.dispatch()`: начало эффекта в журнале очереди (QueueConflict).
    fn dispatch(&mut self) -> R<()> {
        match self.delivery.as_mut() {
            Some(d) => d
                .dispatch()
                .map_err(|e| Fail::prog("QueueConflict", Some(e.msg))),
            None => Ok(()),
        }
    }

    fn audit(&self, event: &str, detail: &str) {
        self.app.audit(event, &self.ip, detail, &self.t.role);
    }
}

/// Результат программы модели: `paged(json.dumps(result, ensure_ascii=False))`.
fn answer(result: &Value) -> String {
    mcp::paged(&mcp::dumps(result), None)
}

fn body_value(body: &Map<String, Value>) -> Value {
    Value::Object(body.clone())
}

// ---- перехват ---------------------------------------------------------------------------------------------------

impl Folder {
    /// Обёртки `Agent.attempt`: `connector` к `apps` с действием `call` у программы хаба исполняет хаб.
    /// None — другой вызов: обычный путь `attempt`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apps_attempt(
        &mut self,
        studio: &Arc<Studio>,
        t: &Arc<Turn>,
        seat: &Seat,
        name: &str,
        args: &Value,
        delivery: &mut Option<Delivery<'_>>,
    ) -> Option<(String, bool)> {
        if name != "connector" || sv(args, "server") != "apps" {
            return None;
        }
        let values = args.get("args").filter(|v| v.is_object())?;
        if values.get("action") != Some(&json!("call")) {
            return None;
        }
        let tool = sv(args, "tool");
        let prog = Prog::of(&tool)?;
        let mut run = Run {
            studio,
            t,
            delivery,
            app: t.app.clone(),
            ip: t.ctx.get("ip"),
        };
        let result = match prog {
            Prog::Machines => self.machines(&mut run, seat, name, args, values),
            Prog::Workshop => self.workshop(&mut run, seat, name, args, values),
            Prog::Maps => self.maps(&mut run, seat, name, args, values),
            Prog::Radio => self.radio(&mut run, seat, name, args, values),
            Prog::Net => self.net(&mut run, seat, name, args, values),
            Prog::Code => self.code(&mut run, seat, name, args, &tool, values),
            Prog::Graphics => self.graphics(&mut run, seat, name, args, values),
        };
        Some(match result {
            Ok((text, image)) => {
                if image.is_some() {
                    self.image = image;
                }
                (text, true)
            }
            Err(f) if f.crash || !prog.caught(f.class) => {
                (format!("внутренняя ошибка ({})", f.class), false)
            }
            Err(f) => {
                run.audit(prog.denied(), f.class);
                let text = match f.text {
                    Some(text) if f.own || prog.shown().contains(&f.class) => text,
                    _ => prog.generic().to_string(),
                };
                (text, false)
            }
        })
    }

    /// Коннектор apps подключён к этой модели (`connector` в наборе, `apps` в её коннекторах и в коннекторах хода).
    fn apps_wired(&self, seat: &Seat) -> bool {
        self.names(seat).contains(&"connector")
            && self.connector_names.iter().any(|n| n == "apps")
            && self
                .connectors
                .as_ref()
                .is_some_and(|c| c.names().iter().any(|n| n == "apps"))
    }

    /// Общие проверки до разбора аргументов: коннектор подключён, режим не запрещает, ход и хаб не остановлены.
    #[allow(clippy::too_many_arguments)]
    fn apps_ready(
        &self,
        run: &Run<'_, '_, '_>,
        seat: &Seat,
        name: &str,
        args: &Value,
        class: &'static str,
        unwired: &str,
        refused: &str,
    ) -> R<()> {
        if !self.apps_wired(seat) {
            return Err(Fail::own(class, unwired));
        }
        if self.policy(&run.app, seat, name, args).0 == "deny" || run.t.stopped() || run.halted() {
            return Err(Fail::own(class, refused));
        }
        Ok(())
    }

    /// `_vm_studio_attempt`: машины хаба.
    fn machines(
        &self,
        run: &mut Run<'_, '_, '_>,
        seat: &Seat,
        name: &str,
        args: &Value,
        values: &Value,
    ) -> R<Done> {
        let own = |m: &str| Fail::own("VMError", m);
        if !is_super(&run.t.role) || !run.guard(false) {
            return Err(own("Для машин войдите как супер-админ"));
        }
        self.apps_ready(
            run,
            seat,
            name,
            args,
            "VMError",
            "Подключите дополнение программ к этому чату",
            "Действие машины сейчас запрещено",
        )?;
        let (action, mut body) = mcp::machines(values)?;
        let changing = !mcp::VM_READ.contains(&action);
        if !run.guard(changing) {
            return Err(own(
                "Повторите пароль супер-админа и отправьте запрос заново",
            ));
        }
        let title = mcp::title(&mcp::VM, action).unwrap_or(action);
        let shown = format!("{title}\n{}", mcp::shown(&body_value(&body)));
        if !run.ask("Машины", title, &shown) {
            return Err(own("Действие машины отклонено человеком"));
        }
        if !run.guard(changing) || run.t.stopped() || run.halted() {
            return Err(own("Подтверждение истекло или действие остановлено"));
        }
        let id = body.get("id").cloned().unwrap_or_else(|| json!("список"));
        if run.gated(action.to_string(), json!({"id": id})) {
            return Err(own("Действие запрещено защитой хаба"));
        }
        if action == "vm_exec" {
            let Some(password) = vm_guest(&run.app, run.ctx(), &body) else {
                return Err(own("Во вкладке «Машины» выполните команду с данными гостя и разрешите их использование моделью на 5 минут"));
            };
            body.insert("guest_password".into(), json!(password));
        }
        run.dispatch()?;
        let mut result = crate::toolbox::vm::model_action(&run.app, action, &body_value(&body))
            .map_err(|(class, text)| Fail::prog(class, text))?;
        let detail: String = crate::util::py_str(&id).chars().take(120).collect();
        run.audit(action, &format!("модель: {detail}"));
        let image = result
            .shift_remove("png_b64")
            .map(|v| crate::util::py_str(&v))
            .filter(|i| !i.is_empty());
        // Картинка идёт в зрительный контекст модели, а не строкой base64.
        Ok((
            answer(&Value::Object(result)),
            image.map(|i| format!("data:image/png;base64,{i}")),
        ))
    }

    /// `_workshop_studio_attempt`: действия гостя Мастерской.
    fn workshop(
        &self,
        run: &mut Run<'_, '_, '_>,
        seat: &Seat,
        name: &str,
        args: &Value,
        values: &Value,
    ) -> R<Done> {
        let own = |m: &str| Fail::own("VMError", m);
        if !is_super(&run.t.role) || !run.guard(true) {
            return Err(own("Войдите как супер-админ и повторите пароль"));
        }
        self.apps_ready(
            run,
            seat,
            name,
            args,
            "VMError",
            "Подключите дополнение программ к этому чату",
            "Действие мастерской сейчас запрещено",
        )?;
        let (action, body) = mcp::workshop(values)?;
        let title = mcp::title(&mcp::WORKSHOP, action).unwrap_or(action);
        let shown = format!("{title}\n{}", mcp::shown(&body_value(&body)));
        if action.starts_with("radio_") && action != "radio_status" {
            return Err(own("Управляйте радио во вкладке «Радио»: там приёмник учитывается как отдельный ресурс"));
        }
        if !run.ask("Мастерская", title, &shown) {
            return Err(own("Действие отклонено человеком"));
        }
        if !run.guard(true) || run.t.stopped() || run.halted() {
            return Err(own("Подтверждение истекло или действие остановлено"));
        }
        let program = body
            .get("program")
            .cloned()
            .unwrap_or_else(|| json!("workshop"));
        if run.gated(
            format!("workshop_{action}"),
            json!({"program": program}),
        ) {
            return Err(own("Действие запрещено защитой хаба"));
        }
        run.dispatch()?;
        let werr = |e: crate::toolbox::vm::workshop::WErr| {
            Fail::prog(e.kind(), e.text().map(str::to_string))
        };
        let shop = crate::toolbox::vm::workshop::get(&run.app).map_err(werr)?;
        let result = shop
            .call(&run.app, action, body_value(&body))
            .map_err(werr)?;
        run.audit(&format!("workshop_{action}"), "модель: workshop");
        let empty = vec![];
        let parts = result
            .get("content")
            .and_then(Value::as_array)
            .unwrap_or(&empty);
        let mut images = vec![];
        let mut texts = vec![];
        for part in parts {
            if part.get("type") == Some(&json!("image"))
                && part.get("mimeType") == Some(&json!("image/png"))
            {
                images.push(part.get("data").cloned().unwrap_or(Value::Null));
            }
            if part.get("type") == Some(&json!("text")) {
                match part.get("text") {
                    None => texts.push(String::new()),
                    Some(Value::String(s)) => texts.push(s.clone()),
                    // "\n".join со значением не-строкой
                    Some(_) => return Err(Fail::crash("TypeError")),
                }
            }
        }
        let image = match images.first() {
            None => None,
            Some(Value::String(s)) => Some(format!("data:image/png;base64,{s}")),
            // "data:..." + None
            Some(_) => return Err(Fail::crash("TypeError")),
        };
        Ok((mcp::paged(&texts.join("\n"), None), image))
    }

    /// `_maps_studio_attempt`: маршрут, измерение, поиск и показ слоя на карте человека.
    fn maps(
        &self,
        run: &mut Run<'_, '_, '_>,
        seat: &Seat,
        name: &str,
        args: &Value,
        values: &Value,
    ) -> R<Done> {
        let own = |m: &str| Fail::own("MapsError", m);
        let owner = maps_owner(&run.app, run.ctx());
        let Some(owner) = owner.filter(|_| run.guard(false)) else {
            return Err(own("Для карт модели войдите как супер-админ"));
        };
        self.apps_ready(
            run,
            seat,
            name,
            args,
            "MapsError",
            "Подключите дополнение программ к этому чату",
            "Действие с картой сейчас запрещено",
        )?;
        let (action, body) = mcp::maps(values)?;
        let title = mcp::title(&mcp::MAPS, action).unwrap_or(action);
        if !run.ask("Карты", title, &mcp::shown(&body_value(&body))) {
            return Err(own("Действие с картой отклонено человеком"));
        }
        if !run.guard(false) || run.t.stopped() || run.halted() {
            return Err(own("Подтверждение истекло или действие остановлено"));
        }
        if run.gated(format!("maps_{action}"), json!({"name": action})) {
            return Err(own("Действие запрещено защитой хаба"));
        }
        run.dispatch()?;
        let result = crate::maps::model_call(&run.app, &owner, action, &body_value(&body))
            .map_err(|e| Fail::prog(e.kind, e.shown.then_some(e.msg)))?;
        run.audit(&format!("maps_model_{action}"), "подтверждено человеком");
        Ok((answer(&result), None))
    }

    /// `_radio_studio_attempt`: приёмники, обзор диапазона, события и трафик (позиции — только на карте человека).
    fn radio(
        &self,
        run: &mut Run<'_, '_, '_>,
        seat: &Seat,
        name: &str,
        args: &Value,
        values: &Value,
    ) -> R<Done> {
        let own = |m: &str| Fail::own("RadioError", m);
        let owner = maps_owner(&run.app, run.ctx());
        let Some(owner) = owner.filter(|_| is_super(&run.t.role) && run.guard(false)) else {
            return Err(own("Для радио модели войдите как супер-админ"));
        };
        self.apps_ready(
            run,
            seat,
            name,
            args,
            "RadioError",
            "Подключите дополнение программ к этому чату",
            "Действие радио сейчас запрещено",
        )?;
        let (action, body) = mcp::radio(values)?;
        let changing = action == "scan";
        if !run.guard(changing) {
            return Err(own("Повторите пароль супер-админа"));
        }
        let title = mcp::title(&mcp::RADIO, action).unwrap_or(action);
        if !run.ask("Радио", title, &mcp::shown(&body_value(&body))) {
            return Err(own("Действие радио отклонено человеком"));
        }
        if !run.guard(changing) || run.t.stopped() || run.halted() {
            return Err(own("Подтверждение истекло или действие остановлено"));
        }
        if run.gated(format!("radio_{action}"), json!({"action": action})) {
            return Err(own("Действие запрещено защитой хаба"));
        }
        run.dispatch()?;
        let mut result = crate::radio::run::manager(&run.app)
            .call(&run.app, &owner, action, &body_value(&body))
            .map_err(|e| Fail::prog(e.kind(), mcp::radio_text(&e)))?;
        let key = |v: &Value, k: &str| v.get(k).cloned().ok_or(Fail::prog("KeyError", None));
        if action == "active" {
            // В модель идут пики; массивы графика иначе вытесняют их из короткого ответа.
            result = json!({"active": key(&result, "active")?, "noise_db": key(&result, "noise_db")?});
        }
        if action == "traffic" {
            // Позиции остаются на карте человека: в модель уходит только число объектов.
            let features = key(&key(&result, "geojson")?, "features")?;
            let n = match &features {
                Value::Array(a) => a.len(),
                Value::Object(m) => m.len(),
                Value::String(s) => s.chars().count(),
                _ => return Err(Fail::crash("TypeError")),
            };
            result = json!({"objects": n, "note": "Позиции доступны на локальной карте во вкладке «Карты»"});
        }
        run.audit(&format!("radio_model_{action}"), "подтверждено человеком");
        Ok((answer(&result), None))
    }

    /// `_net_studio_attempt`: сетевая диагностика.
    fn net(
        &self,
        run: &mut Run<'_, '_, '_>,
        seat: &Seat,
        name: &str,
        args: &Value,
        values: &Value,
    ) -> R<Done> {
        let own = |m: &str| Fail::own("NetError", m);
        let owner = maps_owner(&run.app, run.ctx());
        let Some(owner) = owner.filter(|_| is_super(&run.t.role) && run.guard(false)) else {
            return Err(own("Для сетевых инструментов модели войдите как супер-админ"));
        };
        self.apps_ready(
            run,
            seat,
            name,
            args,
            "NetError",
            "Подключите дополнение программ к этому чату",
            "Действие сети сейчас запрещено",
        )?;
        let (action, mut body) = mcp::net(values)?;
        let changing = !mcp::NET_READ.contains(&action);
        if !run.guard(changing) {
            return Err(own("Повторите пароль супер-админа"));
        }
        if action == "scan" {
            // человек видит в карточке ту сеть, которую обойдёт обзор
            let network = crate::hub_net::scan_confirm(body.get("range"), body.get("ports"))
                .map_err(|m| Fail::prog("NetError", Some(m)))?;
            body.insert("confirm".into(), json!(network));
        }
        let title = mcp::title(&mcp::NET, action).unwrap_or(action);
        if !run.ask("Сеть", title, &mcp::shown(&body_value(&body))) {
            return Err(own("Действие сети отклонено человеком"));
        }
        if !run.guard(changing) || run.t.stopped() || run.halted() {
            return Err(own("Подтверждение истекло или действие остановлено"));
        }
        if run.gated(format!("net_{action}"), json!({"action": action})) {
            return Err(own("Действие запрещено защитой хаба"));
        }
        run.dispatch()?;
        let result = crate::hub_net::model_call(&run.app, &owner, action, &body_value(&body))
            .map_err(|(class, text)| Fail::prog(class, text))?;
        run.audit(&format!("net_model_{action}"), "подтверждено человеком");
        Ok((mcp::paged(&mcp::dumps(&result), values.get("offset")), None))
    }

    /// `_code_studio_attempt`: знания (поиск, состояние, переиндексация) и Git от личности вошедшего.
    #[allow(clippy::too_many_arguments)]
    fn code(
        &self,
        run: &mut Run<'_, '_, '_>,
        seat: &Seat,
        name: &str,
        args: &Value,
        program: &str,
        values: &Value,
    ) -> R<Done> {
        let own = |m: &str| Fail::own("KnowledgeError", m);
        if !run.guard(false) || !self.apps_wired(seat) {
            return Err(own("Подключите программы к чату и войдите как супер-админ"));
        }
        self.apps_ready(
            run,
            seat,
            name,
            args,
            "KnowledgeError",
            "Подключите программы к чату и войдите как супер-админ",
            "Действие сейчас запрещено",
        )?;
        let (action, body) = mcp::code_program(program, values)?;
        let git = program == "git";
        let changing = (!git && action == "reindex")
            || (git && matches!(action, "create_issue" | "open_pr"));
        let docs_only = body.get("docs_only").is_none_or(|v| crate::util::truthy(Some(v)));
        // Частное чтение и Git требуют те же верхние права и step-up, что HTTP.
        let privileged = git || action != "search" || !docs_only;
        if !run.guard(privileged) {
            return Err(own("Повторите пароль супер-админа"));
        }
        if changing || privileged {
            let titles: &[(&str, &str)] = if git { &mcp::GIT } else { &mcp::KNOWLEDGE };
            let title = mcp::title(titles, action).unwrap_or(action);
            if !run.ask("Код и знания", title, &mcp::shown(&body_value(&body))) {
                return Err(own("Действие отклонено человеком"));
            }
        }
        if !run.guard(privileged) || run.t.stopped() || run.halted() {
            return Err(own("Подтверждение истекло или действие остановлено"));
        }
        if run.gated(format!("{program}_{action}"), json!({"action": action})) {
            return Err(own("Действие запрещено защитой хаба"));
        }
        run.dispatch()?;
        let app = run.app.clone();
        let knowledge = crate::knowledge::knowledge(&app);
        let kfail = |e: crate::knowledge::KErr| {
            use crate::knowledge::KErr;
            match e {
                KErr::Knowledge(m) => Fail::prog("KnowledgeError", Some(m)),
                KErr::Shown(n, m) => Fail::prog(n, Some(m)),
                KErr::Other(n, _) => Fail::prog(n, None),
                KErr::Crash(n) => Fail::crash(n),
            }
        };
        let result = if git {
            // личность — сессия, на которой начат ход, а не текст модели
            let Some(user) = code_user(&app, run.ctx()) else {
                return Err(own("Войдите в учётную запись хаба"));
            };
            crate::code_apps::code_git(&app, action, &body_value(&body), &user).map_err(|e| {
                use crate::code_apps::CErr;
                match e {
                    CErr::Shown(n, m) => Fail::prog(n, Some(m)),
                    CErr::Other(n) => Fail::prog(n, None),
                    CErr::Crash(n) => Fail::crash(n),
                }
            })?
        } else if action == "search" {
            knowledge
                .search(
                    &crate::knowledge::settings_of(&app),
                    body.get("query"),
                    body.get("k"),
                    docs_only,
                )
                .map_err(kfail)?
        } else if action == "status" {
            knowledge.status().map_err(kfail)?
        } else {
            crate::hub_net::budget_check(&app, 512)
                .map_err(|m| Fail::prog("BudgetError", Some(m)))?;
            knowledge.start_reindex().map_err(kfail)?
        };
        run.audit(&format!("{program}_model_{action}"), "код и знания");
        Ok((answer(&result), None))
    }

    /// `_graphics_studio_attempt`: 3D-рендер, схемы и показ схемы человеку.
    fn graphics(
        &self,
        run: &mut Run<'_, '_, '_>,
        seat: &Seat,
        name: &str,
        args: &Value,
        values: &Value,
    ) -> R<Done> {
        let own = |m: &str| Fail::own("GraphicsError", m);
        let owner = maps_owner(&run.app, run.ctx());
        let Some(owner) = owner.filter(|_| is_super(&run.t.role) && run.guard(false)) else {
            return Err(own("Для графики модели войдите как супер-админ"));
        };
        self.apps_ready(
            run,
            seat,
            name,
            args,
            "GraphicsError",
            "Подключите программы к чату",
            "Действие графики сейчас запрещено",
        )?;
        let (action, body) = mcp::graphics(values)?;
        if !run.guard(true) {
            return Err(own("Повторите пароль владельца"));
        }
        let title = mcp::title(&mcp::GRAPHICS, action).unwrap_or(action);
        if !run.ask("Графика", title, &mcp::shown(&body_value(&body))) {
            return Err(own("Действие отклонено человеком"));
        }
        if !run.guard(true) || run.t.stopped() || run.halted() {
            return Err(own("Подтверждение истекло или действие остановлено"));
        }
        if run.gated(format!("graphics_{action}"), json!({"action": action})) {
            return Err(own("Действие запрещено защитой хаба"));
        }
        run.dispatch()?;
        let result = crate::graphics::call(&run.app, &owner, action, &body_value(&body))
            .map_err(|e| Fail::prog(e.kind, e.shown.then_some(e.msg)))?;
        run.audit(&format!("graphics_model_{action}"), "подтверждено человеком");
        Ok((answer(&result), None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caught_and_shown_like_python() {
        // TypeError ловят только сеть и графика, IndexError — только карты, AttributeError — никто
        assert!(Prog::Net.caught("TypeError") && Prog::Graphics.caught("TypeError"));
        assert!(!Prog::Machines.caught("TypeError") && !Prog::Code.caught("TypeError"));
        assert!(Prog::Maps.caught("IndexError") && !Prog::Radio.caught("IndexError"));
        assert!(!Prog::Maps.caught("AttributeError"));
        assert!(Prog::Workshop.caught("FileNotFoundError") && Prog::Code.caught("QueueConflict"));
        assert!(!Prog::Machines.caught("KeyError") && Prog::Radio.caught("KeyError"));
        // AppError менеджера веб-приложений виден только у карт
        assert!(Prog::Maps.shown().contains(&"AppError"));
        assert!(!Prog::Radio.shown().contains(&"AppError") && !Prog::Code.shown().contains(&"AppError"));
        assert!(!Prog::Maps.shown().contains(&"BudgetError"));
    }

    /// `vm_guard`, `maps_owner`, `code_user` и `vm_guest` — только по живой сессии хода.
    #[test]
    fn session_rights_of_turn() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let app = App::new(
            tmp.path().to_path_buf(),
            tmp.path().join("web"),
            data,
            19298,
        )
        .unwrap();
        app.update_settings(&json!({"security": {"enabled": true}}))
            .unwrap();
        let tok = |role: &str| {
            app.sec()
                .create_session(role, "127.0.0.1", role, "test", 12.0, role, "", "", None)
                .unwrap()
        };
        let ctx = |token: &str, role: &str| SCtx {
            v: json!({"role": role, "ip": "127.0.0.1"}),
            token: token.into(),
            initial_uid: String::new(),
            guarded: true,
        };
        let sup = tok("super_admin");
        let c = ctx(&sup, "super_admin");
        assert!(vm_guard(&app, &c, false) && !vm_guard(&app, &c, true));
        app.sec().set_stepup(&sup, 300);
        assert!(vm_guard(&app, &c, true));
        // роль хода другая, сессии нет, роль не верхняя
        assert!(!vm_guard(&app, &ctx(&sup, "admin"), false));
        assert!(!vm_guard(&app, &ctx("", "super_admin"), false));
        let adm = tok("admin");
        assert!(!vm_guard(&app, &ctx(&adm, "admin"), false));
        // DevAdmin: очередь пропускает без пароля, программа — нет
        let dev = tok("dev_admin");
        let d = ctx(&dev, "dev_admin");
        assert!(d.guard(&app, "stepup") && vm_guard(&app, &d, false) && !vm_guard(&app, &d, true));
        let key = crate::util::py_str(&app.sec().session(&sup, false).unwrap()["key"]);
        assert_eq!(maps_owner(&app, &c), Some(format!("session:{key}")));
        assert!(code_user(&app, &c).unwrap().starts_with("hub-"));
        assert_eq!(maps_owner(&app, &ctx("", "super_admin")), None);
        // пароль гостя не выдан — модель его не получает
        let body: Map<String, Value> = serde_json::from_value(json!({"id": "x", "username": "u"})).unwrap();
        assert_eq!(vm_guest(&app, &c, &body), None);
        app.sec().revoke(&sup);
        assert!(!vm_guard(&app, &c, false) && maps_owner(&app, &c).is_none());
    }

    #[test]
    fn programs_by_tool() {
        assert_eq!(Prog::of("git"), Some(Prog::Code));
        assert_eq!(Prog::of("knowledge"), Some(Prog::Code));
        assert_eq!(Prog::of("hubtools"), None);
        assert_eq!(Prog::of("apps_list"), None);
    }
}
