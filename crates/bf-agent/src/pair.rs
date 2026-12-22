//! Сопряжение в консоли: `bf-agent --pair`.
//!
//! Узел запускается с `Confirm::Console`: в очередь подтверждений попадают только запросы
//! сопряжения. Человек у машины видит код того, кто просит (его же показывает BlackFox Link
//! или окно OnePC как «код этого ПК»), сверяет его и выбирает право. «Полный доступ» и
//! «Владелец» выдаются, только если процесс запущен администратором, как в окне OnePC.
use crate::{
    node::{Access, Node},
    wire::code,
};
use anyhow::{Result, bail};
use std::{
    io::{BufRead, Write},
    thread,
    time::{Duration, Instant},
};

/// Сколько узел ждёт ответа на запрос (`Node::ask`): позже ответ уже никому не нужен.
const ANSWER_WINDOW: Duration = Duration::from_secs(70);

pub const CHOICES: &str = "Какое право выдать?
  1 — мониторинг: только смотреть состояние
  2 — полный доступ: действия — с подтверждением; без окна они отклоняются
  3 — владелец: всё без вопросов (нужно, чтобы BlackFox Link управлял машиной)
  0 — отказать";

/// Ждёт одно входящее сопряжение до `wait` и спрашивает право у человека.
/// Возвращает код того, кто просил, и выданное право; `None` — отказано.
pub fn console(
    node: &Node,
    input: &mut impl BufRead,
    out: &mut impl Write,
    is_admin: bool,
    wait: Duration,
) -> Result<Option<(String, Access)>> {
    let deadline = Instant::now() + wait;
    loop {
        let next = node.prompts.lock().unwrap().pop_front();
        let Some(q) = next else {
            if Instant::now() >= deadline {
                bail!("Запрос сопряжения так и не пришёл");
            }
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        if !q.pairing {
            // Confirm::Console сюда другие запросы не ставит; на всякий случай — отказ
            let _ = q.answer.send(None);
            continue;
        }
        let who = code(&q.key);
        writeln!(out, "\nЗапрос сопряжения с адреса {}", q.source)?;
        writeln!(out, "Код устройства: {who}")?;
        writeln!(
            out,
            "Сверьте его с кодом, который показывает BlackFox Link («Код этого ПК»). Не совпадает — отказывайте."
        )?;
        let access = loop {
            writeln!(out, "{CHOICES}")?;
            write!(out, "Ваш выбор: ")?;
            out.flush()?;
            let mut line = String::new();
            if input.read_line(&mut line)? == 0 {
                let _ = q.answer.send(None);
                bail!("Ввод закрыт: сопряжение отклонено");
            }
            // PowerShell при передаче по конвейеру может приписать BOM
            let a = match line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') {
                "1" => Some(Access::Monitor),
                "2" => Some(Access::Full),
                "3" => Some(Access::Owner),
                "0" => None,
                _ => {
                    writeln!(out, "Введите 0, 1, 2 или 3.")?;
                    continue;
                }
            };
            if a.is_some_and(Access::full) && !is_admin {
                writeln!(
                    out,
                    "«{}» выдаётся только при запуске от имени администратора (pair_agent.bat запрашивает права сам).",
                    a.unwrap().label()
                )?;
                continue;
            }
            break a;
        };
        if q.since.elapsed() > ANSWER_WINDOW {
            writeln!(
                out,
                "Время ожидания ответа истекло. Запросите сопряжение ещё раз — жду."
            )?;
            continue;
        }
        let Some(a) = access else {
            let _ = q.answer.send(None);
            writeln!(out, "Отказано.")?;
            return Ok(None);
        };
        let _ = q.answer.send(Some(a));
        // разрешение записывает поток, который обслуживает запрос
        let saved = Instant::now();
        while saved.elapsed() < Duration::from_secs(5) {
            if node.grants.lock().unwrap().get(&q.key).map(|g| g.0) == Some(a) {
                writeln!(
                    out,
                    "Выдано право «{}» устройству {who}. Сохранено в профиле.",
                    a.label()
                )?;
                return Ok(Some((who, a)));
            }
            thread::sleep(Duration::from_millis(50));
        }
        bail!("Разрешение не сохранилось: подробности в audit.log профиля");
    }
}
