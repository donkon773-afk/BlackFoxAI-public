//! Автозапуск при входе в Windows через Планировщик заданий.
//! Задача выполняется с наивысшими правами без запроса UAC: только так узел без монитора
//! может работать в LAN и управлять окнами, запущенными от администратора.
//! Создать или удалить задачу может только локальный администратор.
//! Две задачи: окно OnePC (`OnePC Plus (<профиль>)`) и фоновый узел `bf-agent`
//! (`BlackFox Agent (<профиль>)`, ключи `bf-agent --autostart on|off`).
use anyhow::{Result, ensure};
use std::{os::windows::process::CommandExt, path::Path, process::Command};

const NO_WINDOW: u32 = 0x0800_0000;
pub fn task_name(profile: &str) -> String {
    format!("OnePC Plus ({profile})")
}
/// Имя задачи фонового узла `bf-agent`.
pub fn agent_task_name(profile: &str) -> String {
    format!("BlackFox Agent ({profile})")
}
const AGENT_DESCRIPTION: &str =
    "BlackFox Agent: узел машины запускается без окна при входе пользователя.";
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
/// Описание задачи окна OnePC.
pub fn task_xml(exe: &Path, profile: &str, user: &str) -> String {
    task_xml_with(
        exe,
        &format!("--auto --profile {profile}"),
        "OnePC Plus: узел запускается при входе пользователя и показывает окно.",
        user,
    )
}
/// Описание задачи фонового узла `bf-agent`.
pub fn agent_task_xml(exe: &Path, profile: &str, user: &str) -> String {
    task_xml_with(exe, &format!("--profile {profile}"), AGENT_DESCRIPTION, user)
}
/// Описание задачи. Ограничение времени выключено (по умолчанию schtasks убивает задачу
/// через 72 часа), запуск от батареи разрешён, при сбое три перезапуска раз в минуту.
pub fn task_xml_with(exe: &Path, args: &str, description: &str, user: &str) -> String {
    let dir = exe
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>{description}</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId><Delay>PT5S</Delay></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <RestartOnFailure><Interval>PT1M</Interval><Count>3</Count></RestartOnFailure>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>{args}</Arguments><WorkingDirectory>{dir}</WorkingDirectory></Exec></Actions>
</Task>
"#,
        description = escape(description),
        user = escape(user),
        exe = escape(&exe.display().to_string()),
        args = escape(args),
        dir = escape(&dir),
    )
}
fn current_user() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    match std::env::var("USERDOMAIN") {
        Ok(d) if !d.is_empty() => format!("{d}\\{user}"),
        _ => user,
    }
}
fn schtasks(args: &[&str]) -> Result<std::process::Output> {
    Ok(Command::new("schtasks")
        .args(args)
        .creation_flags(NO_WINDOW)
        .output()?)
}
fn exists(name: &str) -> bool {
    schtasks(&["/Query", "/TN", name]).is_ok_and(|o| o.status.success())
}
fn create(name: &str, xml: &str) -> Result<()> {
    ensure!(crate::node::admin(), "Автозапуск включает администратор");
    // Дескриптор временного файла закрывается сразу (into_temp_path): открытый NamedTempFile на Windows
    // не даёт schtasks прочитать XML («The process cannot access the file…»). Файл удаляется при выходе.
    let file = tempfile::Builder::new()
        .suffix(".xml")
        .tempfile()?
        .into_temp_path();
    // schtasks ждёт UTF-16 LE с BOM, как указано в объявлении XML.
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
    std::fs::write(&file, bytes)?;
    let path = file.display().to_string();
    let out = schtasks(&["/Create", "/TN", name, "/XML", &path, "/F"])?;
    ensure!(
        out.status.success(),
        "schtasks: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}
fn delete(name: &str) -> Result<()> {
    ensure!(crate::node::admin(), "Автозапуск выключает администратор");
    let out = schtasks(&["/Delete", "/TN", name, "/F"])?;
    ensure!(
        out.status.success(),
        "schtasks: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}
pub fn enabled(profile: &str) -> bool {
    exists(&task_name(profile))
}
pub fn enable(profile: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    create(&task_name(profile), &task_xml(&exe, profile, &current_user()))
}
pub fn disable(profile: &str) -> Result<()> {
    delete(&task_name(profile))
}
/// Автозапуск фонового узла `bf-agent --profile <имя>`.
pub fn agent_enabled(profile: &str) -> bool {
    exists(&agent_task_name(profile))
}
pub fn enable_agent(profile: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    create(
        &agent_task_name(profile),
        &agent_task_xml(&exe, profile, &current_user()),
    )
}
pub fn disable_agent(profile: &str) -> Result<()> {
    delete(&agent_task_name(profile))
}
/// Остановить фоновый узел из автозапуска (на время сопряжения в консоли).
pub fn end_agent(profile: &str) -> bool {
    schtasks(&["/End", "/TN", &agent_task_name(profile)]).is_ok_and(|o| o.status.success())
}
/// Снова запустить фоновый узел из автозапуска.
pub fn run_agent(profile: &str) -> bool {
    schtasks(&["/Run", "/TN", &agent_task_name(profile)]).is_ok_and(|o| o.status.success())
}
