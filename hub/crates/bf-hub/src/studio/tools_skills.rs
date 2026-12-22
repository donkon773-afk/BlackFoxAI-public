//! Скиллы реестра как инструменты модели: `use_skill`, `skill_file`, `skill_copy`
//! (studio_runtime.Agent: skill_row, model_skills, copy_plan, copy_note, skill_copy и вызовы SKILL_TOOLS).
//! Один перечень скиллов на prompt, use_skill, skill_file и skill_copy — `registry.for_model(off)`.

use std::path::PathBuf;

use serde_json::{json, Value};

use super::{err, sv, Folder, Studio};
use crate::studio::turn::Turn;
use crate::code_ws::{clean_rel, CResult};
use crate::util::str_or_empty;
use std::sync::Arc;

impl Folder {
    /// `Agent.skill_row`: скилл, доступный модели сейчас. Отключённый, закрытый для модели и выключенный
    /// в проекте для всех инструментов выглядят одинаково: его нет.
    fn skill_row(&self, name: Option<&Value>) -> CResult<Value> {
        let studio = self
            .studio
            .as_ref()
            .ok_or_else(|| err("реестр скиллов недоступен"))?;
        let off: Vec<String> = self
            .turn
            .as_ref()
            .map(|t| {
                t.project
                    .get("disabled_skills")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(crate::util::py_str).collect())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let want = str_or_empty(name);
        studio
            .registry
            .for_model(&off)
            .into_iter()
            .find(|s| sv(s, "name") == want)
            .ok_or_else(|| err("скилл не найден"))
    }

    /// `Agent.copy_plan`: что запишет skill_copy -> ([(файл скилла, путь в рабочей папке)]).
    pub(super) fn copy_plan(&self, args: &Value) -> CResult<Vec<(PathBuf, String)>> {
        let studio = self
            .studio
            .as_ref()
            .ok_or_else(|| err("реестр скиллов недоступен"))?;
        let row = self.skill_row(args.get("name"))?;
        let (files, single) = studio
            .registry
            .pick(&row, args.get("path").unwrap_or(&Value::Null))
            .map_err(|e| err(e.0))?;
        let to = clean_rel(args.get("to"), false)?.join("/");
        if single {
            let dest = if self
                .session
                .resolve(Some(&json!(to)), false, false)
                .map(|p| p.is_dir())
                .unwrap_or(false)
            {
                format!("{}/{}", to, files[0].1)
            } else {
                to
            };
            Ok(vec![(files[0].0.clone(), dest)])
        } else {
            Ok(files
                .into_iter()
                .map(|(path, inner)| (path, format!("{to}/{inner}")))
                .collect())
        }
    }

    /// `Agent.copy_note`: для карточки skill_copy — какие файлы появятся в рабочей папке.
    pub(super) fn copy_note(&self, args: &Value) -> String {
        let Ok(plan) = self.copy_plan(args) else {
            return String::new();
        };
        let mut rows: Vec<String> = plan
            .iter()
            .take(30)
            .map(|(_, dest)| {
                format!(
                    "- {}",
                    crate::code_agent::visible(dest)
                        .chars()
                        .take(200)
                        .collect::<String>()
                )
            })
            .collect();
        if plan.len() > 30 {
            rows.push(format!("…и ещё {}", plan.len() - 30));
        }
        format!("\nбудет записано файлов: {}\n{}", plan.len(), rows.join("\n"))
    }

    /// Вызов `use_skill` / `skill_file`: инструкция или текстовый файл скилла.
    pub(super) fn skill_tool(
        &mut self,
        studio: &Studio,
        name: &str,
        args: &Value,
    ) -> CResult<String> {
        // Тот же текст второй раз контекст только занимает: у локальной модели инструкция скилла — заметная доля окна.
        let key = format!(
            "{name}|{}|{}",
            str_or_empty(args.get("name")),
            if name == "use_skill" {
                str_or_empty(args.get("arguments"))
            } else {
                str_or_empty(args.get("path"))
            }
        );
        if self.loaded.contains(&key) {
            return Ok("Уже загружено в этом ходе: текст есть выше в разговоре, повторно он не добавляется. Продолжайте по нему.".into());
        }
        let row = self.skill_row(args.get("name"))?;
        let text = if name == "use_skill" {
            studio
                .registry
                .model_text(&row, &str_or_empty(args.get("arguments")))
                .map_err(|e| err(e.0))?
        } else {
            studio
                .registry
                .read_file(&row, args.get("path").unwrap_or(&Value::Null))
                .map_err(|e| err(e.0))?
        };
        self.loaded.insert(key);
        Ok(text)
    }

    /// `Agent.skill_copy`: файлы скилла в рабочую папку как запись — все пути проверяются до первого файла.
    pub(super) fn skill_copy(
        &mut self,
        _studio: &Arc<Studio>,
        _t: &Arc<Turn>,
        args: &Value,
        delivery: &mut Option<crate::studio::access::Delivery<'_>>,
    ) -> CResult<String> {
        let plan = self.copy_plan(args)?;
        // пока карточка ждала решения, импорт мог обновить скилл
        let refused = self.write_refused("skill_copy", args);
        if !refused.is_empty() {
            return Err(err(refused));
        }
        let mut targets: Vec<(PathBuf, PathBuf)> = vec![];
        for (source, dest) in &plan {
            let full = self.session.resolve(Some(&json!(dest)), false, false)?;
            targets.push((source.clone(), full));
        }
        if targets.iter().any(|(_, p)| p.exists() && !p.is_file()) {
            return Err(err("на месте файла лежит папка"));
        }
        if let Some(d) = delivery.as_mut() {
            if !targets.is_empty() {
                d.dispatch().map_err(|e| err(e.msg))?;
            }
        }
        let _io = self.session.lock_io();
        for (source, path) in &targets {
            let r = (|| -> std::io::Result<()> {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(source, path)?;
                Ok(())
            })();
            if let Err(e) = r {
                return Err(err(format!(
                    "копия не выполнена: {}",
                    crate::studio::registry_import::os_name(&e)
                )));
            }
        }
        Ok(format!(
            "скопировано файлов: {}, в {}",
            plan.len(),
            str_or_empty(args.get("to"))
        ))
    }
}
