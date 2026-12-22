//! Графика: POST /api/graphics и редактор схем /x/drawio/. Python: hub_graphics.py, hub_parts/31_toolbox.py
//! (`r_graphics`, `configure_graphics_gateway`, `halt_blocks`).
//!
//! Перенесено 1:1: проверки прав (супер-админ и step-up для изменяющих действий), kill-switch, danger_gate, аудит;
//! личная папка владельца — состояние, схемы (создание из текста или mxGraph XML с очисткой, импорт drawio/SVG/PNG,
//! просмотр с безопасным SVG-превью, экспорт, показ человеку, удаление), результаты рендера; статика draw.io из
//! проверенной папки со своей CSP. Подготовка пакетов из архивов (install) и рендер Blender (render, stop) —
//! в graphics_jobs.rs, проверка сцены и сценарий bpy — в graphics_scene.rs.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::api::{Ctx, Handler};
use crate::app::{is_super_admin_role, App};
use crate::http::{Req, Resp};
use crate::maps::{
    gate, halted_resp, maps_owner, require_stepup, resolve, role_of, sha_hex, AppErr, Res,
};

pub const READ_ACTIONS: [&str; 4] = ["status", "get", "export", "result"];
const CHANGE_ACTIONS: [&str; 7] = [
    "install", "render", "diagram", "import", "show", "delete", "stop",
];
pub const MAX_XML: usize = 2 * 1024 * 1024;
pub const MAX_IMAGE: u64 = 24 * 1024 * 1024;
pub const DRAW_EXT: [&str; 18] = [
    ".html",
    ".js",
    ".css",
    ".json",
    ".xml",
    ".txt",
    ".svg",
    ".png",
    ".jpg",
    ".jpeg",
    ".gif",
    ".ico",
    ".webp",
    ".woff",
    ".woff2",
    ".ttf",
    ".properties",
    ".wasm",
];
pub const DRAW_CSP: &str = "default-src 'none'; script-src 'self' 'unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; worker-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

pub fn gerr(msg: impl Into<String>) -> AppErr {
    AppErr::shown("GraphicsError", msg)
}

/// Маршрут /api/graphics под kill-switch (`halt_blocks`): всё, кроме чтения и остановки.
pub fn halt_blocks(path: &str, body: &Value) -> Option<bool> {
    if path != "/api/graphics" {
        return None;
    }
    let a = body.get("action").and_then(Value::as_str);
    Some(!a.is_some_and(|a| READ_ACTIONS.contains(&a) || a == "stop"))
}

pub fn post_handler(path: &str) -> Option<Handler> {
    match path {
        "/api/graphics" => Some(r_graphics),
        _ => None,
    }
}

fn root(app: &App) -> PathBuf {
    resolve(&crate::maps::owner_home(
        app,
        "graphics",
        "BLACKFOX_GRAPHICS",
    ))
}

fn home(root: &Path, owner: &str) -> Res<PathBuf> {
    if owner.is_empty() {
        return Err(gerr("Войдите в хаб"));
    }
    Ok(root.join("users").join(sha_hex(owner)))
}

fn is_ident(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| {
        s.len() == 32
            && s.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

fn own_path(root: &Path, owner: &str, kind: &str, ident: &Value) -> Res<PathBuf> {
    let Some(id) = is_ident(ident) else {
        return Err(gerr("Неверный номер результата"));
    };
    let path = home(root, owner)?.join(kind).join(id);
    if !path.exists() {
        return Err(gerr("Результат не найден в вашей папке"));
    }
    Ok(path)
}

fn read_json(path: &Path) -> Res<Value> {
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}

fn key_str(v: &Value, k: &str) -> Res<Value> {
    v.get(k).cloned().ok_or(AppErr::other("KeyError"))
}

fn status_owner(root: &Path, owner: &str) -> Res<Value> {
    let manager = crate::graphics_jobs::manager(root);
    let home = home(root, owner)?;
    let mut paths: Vec<PathBuf> = std::fs::read_dir(home.join("diagrams"))
        .map(|r| {
            r.flatten()
                .map(|e| e.path().join("diagram.json"))
                .filter(|p| p.exists())
                .collect()
        })
        .unwrap_or_default();
    paths.sort();
    let mut diagrams = vec![];
    for p in paths.iter().take(100) {
        let d = read_json(p)?;
        diagrams.push(json!({"id": key_str(&d, "id")?, "title": key_str(&d, "title")?}));
    }
    let mut jobs = vec![];
    if let Ok(r) = std::fs::read_dir(home.join("renders")) {
        for e in r.flatten() {
            if e.path().join("done.json").exists() {
                let id = e.file_name().to_string_lossy().into_owned();
                jobs.push(json!({"id": id, "state": "done", "error": ""}));
            }
        }
    }
    // jobs.update(...): задания этого запуска хаба заменяют запись с тем же номером, новые — в конец
    for view in manager.owner_jobs(owner) {
        match jobs.iter_mut().find(|j| j["id"] == view["id"]) {
            Some(j) => *j = view,
            None => jobs.push(view),
        }
    }
    let skip = jobs.len().saturating_sub(100);
    let jobs: Vec<Value> = jobs.into_iter().skip(skip).collect();
    let sel_path = home.join("selected.json");
    let selection = if sel_path.exists() {
        read_json(&sel_path)?
    } else {
        json!({})
    };
    let get = |k: &str| selection.get(k).cloned().unwrap_or(json!(""));
    let packages = manager.packages();
    Ok(
        json!({"diagrams": diagrams, "jobs": jobs, "selected": get("id"), "selection_seq": get("seq"),
        "packages": packages}),
    )
}

fn label(v: &Value) -> Res<String> {
    match v.as_str() {
        Some(s) if s.chars().count() <= 200 && !s.chars().any(|c| (c as u32) < 32) => Ok(s.into()),
        _ => Err(gerr(
            "Название: до 200 букв и знаков без управляющих символов",
        )),
    }
}

fn random_hex() -> String {
    hex::encode(crate::util::random_bytes(16))
}

fn save(
    root: &Path,
    app: &App,
    owner: &str,
    text: &Value,
    title: &Value,
    ident: Option<&Value>,
) -> Res<Value> {
    let xml = crate::graphics_xml::diagram_xml(text)?;
    let title = label(title)?;
    check(app)?;
    let home = home(root, owner)?.join("diagrams");
    let (id, path) = match ident.filter(|v| crate::util::truthy(Some(v))) {
        Some(v) => {
            let p = own_path(root, owner, "diagrams", v)?;
            (v.as_str().unwrap().to_string(), p)
        }
        None => {
            if home.exists() && std::fs::read_dir(&home)?.count() >= 100 {
                return Err(gerr("Достигнут предел 100 схем. Удалите ненужные схемы"));
            }
            let id = random_hex();
            let p = home.join(&id);
            std::fs::create_dir_all(&p)?;
            (id, p)
        }
    };
    let data = json!({"id": id, "title": title, "xml": xml});
    let tmp = path.join("diagram.tmp");
    std::fs::write(&tmp, crate::util::dumps(&data))?;
    std::fs::rename(&tmp, path.join("diagram.json"))?;
    Ok(json!({"id": id, "title": title}))
}

fn get(root: &Path, owner: &str, ident: &Value) -> Res<Value> {
    let path = own_path(root, owner, "diagrams", ident)?.join("diagram.json");
    let mut data = read_json(&path)?;
    let xml = data
        .get("xml")
        .and_then(Value::as_str)
        .ok_or(AppErr::other("KeyError"))?
        .to_string();
    let svg = crate::graphics_xml::preview_svg(&xml)?;
    data.as_object_mut()
        .ok_or(AppErr::other("TypeError"))?
        .insert("svg".into(), svg.into());
    Ok(data)
}

fn check(app: &App) -> Res<()> {
    if crate::exec::halted(app) {
        return Err(gerr("Действие остановлено выключателем безопасности"));
    }
    Ok(())
}

/// `Graphics.call(owner, action, body)` для перенесённых действий (и для модели Студии, studio/tools_apps.rs).
pub(crate) fn call(app: &App, owner: &str, action: &str, body: &Value) -> Res<Value> {
    let root = root(app);
    if !READ_ACTIONS.contains(&action) && action != "stop" {
        check(app)?;
    }
    let b = |k: &str| body.get(k).cloned().unwrap_or(Value::Null);
    let title = || body.get("title").cloned().unwrap_or(json!("Схема"));
    match action {
        "status" => status_owner(&root, owner),
        "install" => crate::graphics_jobs::manager(&root).install(&b("program")),
        "render" => crate::graphics_jobs::manager(&root).render(owner, &b("scene_json")),
        "diagram" => save(
            &root,
            app,
            owner,
            &b("text"),
            &title(),
            body.get("diagram_id"),
        ),
        "import" => {
            let xml = crate::graphics_xml::import_diagram(&b("format"), &b("content"))?;
            save(&root, app, owner, &Value::String(xml), &title(), None)
        }
        "get" | "show" | "export" => {
            let ident = b("diagram_id");
            let data = get(&root, owner, &ident)?;
            if action == "show" {
                let h = home(&root, owner)?;
                std::fs::write(
                    h.join("selected.json"),
                    crate::util::dumps(&json!({"id": ident, "seq": random_hex()})),
                )?;
                return Ok(json!({"diagram_id": ident, "shown": true}));
            }
            if action == "export" {
                let kind = body.get("format").cloned().unwrap_or(json!("drawio"));
                let xml = data["xml"].as_str().unwrap_or("");
                return match kind.as_str() {
                    Some("drawio") => Ok(
                        json!({"content": crate::graphics_xml::export_drawio(xml)?, "format": kind}),
                    ),
                    Some("svg") => Ok(
                        json!({"content": crate::graphics_xml::export_svg(data["svg"].as_str().unwrap_or(""), xml)?, "format": kind}),
                    ),
                    _ => Err(gerr(
                        "Экспорт PNG выполняется в браузере из безопасного превью",
                    )),
                };
            }
            Ok(data)
        }
        "result" => {
            let path = own_path(&root, owner, "renders", &b("id"))?;
            if !path.join("done.json").is_file() {
                return Err(gerr("Дождитесь успешного окончания рендера"));
            }
            let kind = body.get("format").cloned().unwrap_or(json!("png"));
            let file = match kind.as_str() {
                Some("png") => path.join("render.png"),
                Some("blend") => path.join("scene.blend"),
                _ => return Err(gerr("Результат: png или blend")),
            };
            let size = std::fs::metadata(&file).map(|m| m.len()).ok();
            if !file.is_file() || size.unwrap_or(u64::MAX) > MAX_IMAGE {
                return Err(gerr("Файл отсутствует или больше 24 МБ"));
            }
            let raw = std::fs::read(&file)?;
            Ok(
                json!({"content": base64::engine::general_purpose::STANDARD.encode(raw), "format": kind}),
            )
        }
        "stop" => crate::graphics_jobs::manager(&root).stop_owner(owner, &b("id")),
        "delete" => {
            let kind = body.get("kind").cloned().unwrap_or(json!("diagrams"));
            let Some(kind) = kind
                .as_str()
                .filter(|k| matches!(*k, "diagrams" | "renders"))
            else {
                return Err(gerr("Выберите схему или рендер"));
            };
            let ident = b("id");
            let path = own_path(&root, owner, kind, &ident)?;
            crate::graphics_jobs::manager(&root).forget(
                owner,
                ident.as_str().unwrap_or(""),
                &path,
            )?;
            Ok(json!({"deleted": true}))
        }
        _ => Err(gerr("Неизвестное действие графики")),
    }
}

fn r_graphics(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let role = role_of(c);
    let ip = c.ip().to_string();
    match graphics_inner(c, body, &role) {
        Ok(r) => r,
        Err(e) => {
            c.app.audit("graphics_denied", &ip, e.kind, &role);
            // текст показывается только у GraphicsError, BudgetError (ответ 409) и AppError менеджера процессов
            let shown = e.shown && matches!(e.kind, "GraphicsError" | "BudgetError" | "AppError");
            let msg = if shown {
                e.msg
            } else {
                "Не удалось выполнить действие графики".into()
            };
            let code = if e.kind == "BudgetError" { 409 } else { 400 };
            Resp::json(code, &json!({"ok": false, "error": msg}))
        }
    }
}

fn graphics_inner(c: &mut Ctx<'_>, body: &Value, role: &str) -> Res<Resp> {
    let app = c.app;
    let owner = maps_owner(app, c.req)?;
    let Some(action) = body.get("action").and_then(Value::as_str) else {
        return Err(gerr("Выберите действие графики"));
    };
    if !READ_ACTIONS.contains(&action) && !CHANGE_ACTIONS.contains(&action) {
        return Err(gerr("Неизвестное действие графики"));
    }
    let changing = !READ_ACTIONS.contains(&action);
    if changing {
        if let Some(r) = require_stepup(
            c,
            role,
            "Графика и схемы",
            "Повторите пароль владельца для графики",
        ) {
            return Ok(r);
        }
        let halted = crate::exec::halted(app);
        if halted && action != "stop" {
            return Ok(halted_resp(app));
        }
        if !halted {
            if let Some(r) = gate(
                c,
                role,
                &owner,
                format!("graphics_{action}"),
                json!({"action": action}),
            ) {
                return Ok(r);
            }
        }
    }
    let mut result = call(app, &owner, action, body)?;
    app.audit(
        &format!("graphics_{action}"),
        c.ip(),
        &format!("графика: {action}"),
        role,
    );
    if let Some(m) = result.as_object_mut() {
        m.insert("ok".into(), true.into());
        m.insert("halted".into(), crate::exec::halted(app).into());
        m.insert("owner".into(), sha_hex(&owner).into());
    }
    Ok(Resp::json(200, &result))
}

// ---- /x/drawio/ ---------------------------------------------------------------------------------------------------

/// `Graphics.static(relative)`: только файлы редактора из проверенной папки.
fn static_path(root: &Path, relative: &str) -> Res<PathBuf> {
    let rel = if relative.is_empty() {
        "index.html"
    } else {
        relative
    };
    let not_found = || gerr("Файл редактора не найден. Подготовьте draw.io во вкладке «Графика»");
    let parts: Vec<&str> = rel
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if rel.starts_with('/')
        || relative.contains('\\')
        || relative.contains(':')
        || parts.contains(&"..")
    {
        return Err(not_found());
    }
    if parts
        .iter()
        .any(|p| matches!(*p, "WEB-INF" | "META-INF" | "connect"))
    {
        return Err(not_found());
    }
    let base = root.join("drawio");
    let mut path = base.clone();
    for p in &parts {
        path.push(p);
    }
    let path = resolve(&path);
    let ext = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .and_then(|n| {
            let n = n.trim_start_matches('.');
            n.rfind('.').map(|i| n[i..].to_lowercase())
        })
        .unwrap_or_default();
    if !path.starts_with(resolve(&base)) || !DRAW_EXT.contains(&ext.as_str()) || !path.is_file() {
        return Err(not_found());
    }
    Ok(path)
}

/// Шлюз только для /x/drawio/: статика из проверенной папки, отдельная CSP без изменения CSP хаба.
pub fn drawio_gateway(app: &App, req: &Req) -> Resp {
    if let Err(r) = app.gate(req, "/api/auth/status") {
        return r.closing();
    }
    let fail = |e: AppErr| {
        let msg = if e.shown {
            e.msg
        } else {
            "Файл редактора недоступен".into()
        };
        Resp::json(400, &json!({"error": msg})).closing()
    };
    let prefix = match crate::gateway::app_path(&req.target) {
        Ok((_, prefix)) => prefix,
        Err(_) => return fail(AppErr::other("ValueError")),
    };
    if let Some(r) = app.require_super(req, false, "Редактор схем") {
        return r.closing();
    }
    if app.request_session(req, false).is_none() {
        return Resp::json(403, &json!({"error": "Войдите в хаб"})).closing();
    }
    if crate::exec::halted(app) {
        return halted_resp(app).closing();
    }
    if !matches!(req.method.as_str(), "GET" | "HEAD") {
        return Resp::json(
            405,
            &json!({"error": "Редактор отдаёт только файлы. Сохраняйте схему через вкладку «Графика»"}),
        )
        .closing();
    }
    let raw = req.target.split(['?', '#']).next().unwrap_or("");
    let rest = &raw[prefix.len().min(raw.len())..];
    let relative = percent_encoding::percent_decode_str(rest)
        .decode_utf8_lossy()
        .into_owned();
    let path = match static_path(&root(app), &relative) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let data = match std::fs::read(&path) {
        Ok(d) => d,
        Err(_) => return fail(AppErr::other("OSError")),
    };
    let mut r = Resp::new(200);
    r.add("Content-Type", app.mime.guess(&path));
    r.add("Content-Security-Policy", DRAW_CSP);
    r.add("Cache-Control", "private, no-store");
    r.add("Content-Length", data.len().to_string());
    if req.method != "HEAD" {
        r.body = data;
    }
    let _ = is_super_admin_role(None);
    r.closing()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statics() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("drawio/js")).unwrap();
        std::fs::create_dir_all(root.join("drawio/WEB-INF")).unwrap();
        std::fs::write(root.join("drawio/index.html"), "x").unwrap();
        std::fs::write(root.join("drawio/js/app.js"), "x").unwrap();
        std::fs::write(root.join("drawio/WEB-INF/web.xml"), "x").unwrap();
        std::fs::write(root.join("secret.js"), "x").unwrap();
        assert!(static_path(root, "").unwrap().ends_with("index.html"));
        assert!(static_path(root, "js/app.js").is_ok());
        for bad in [
            "WEB-INF/web.xml",
            "../secret.js",
            "/etc/passwd",
            "js\\app.js",
            "c:x.js",
            "js/none.js",
            "js",
        ] {
            assert!(static_path(root, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn halt() {
        assert_eq!(
            halt_blocks("/api/graphics", &json!({"action": "status"})),
            Some(false)
        );
        assert_eq!(
            halt_blocks("/api/graphics", &json!({"action": "render"})),
            Some(true)
        );
        assert_eq!(halt_blocks("/api/radio", &json!({})), None);
    }
}
