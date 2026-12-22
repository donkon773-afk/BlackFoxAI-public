//! `--hidden` закрывает свою консоль. Пока сети нет, агент сообщает причину ожидания — и раньше
//! падал на этой записи (код 101). Здесь он запускается со своей консолью, как из Планировщика.
use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path, time::Duration};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT},
    System::Threading::{
        CREATE_NEW_CONSOLE, CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
        TerminateProcess, WaitForSingleObject,
    },
};

struct Child(HANDLE);
impl Drop for Child {
    fn drop(&mut self) {
        // SAFETY: дескриптор процесса получен из CreateProcessW и закрывается один раз
        unsafe {
            TerminateProcess(self.0, 1);
            WaitForSingleObject(self.0, 5000);
            CloseHandle(self.0);
        }
    }
}

/// Запуск со своей (скрытой) консолью и без переданных stdin/stdout/stderr: `Command` так не умеет.
fn spawn(exe: &Path, args: &str) -> Child {
    let mut cmd: Vec<u16> = OsStr::new(&format!("\"{}\" {args}", exe.display())).encode_wide().chain([0]).collect();
    // SAFETY: строки и структуры живут до конца вызова, cb заполнен
    unsafe {
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.dwFlags = STARTF_USESHOWWINDOW; // wShowWindow = 0: SW_HIDE
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let ok = CreateProcessW(
            std::ptr::null(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_CONSOLE,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        );
        assert_ne!(ok, 0, "запуск bf-agent: {}", std::io::Error::last_os_error());
        CloseHandle(pi.hThread);
        Child(pi.hProcess)
    }
}

#[test]
fn hidden_agent_waits_for_network() {
    let dir = tempfile::tempdir().unwrap();
    // профиль лежит рядом с EXE — нужна своя копия
    let exe = dir.path().join("bf-agent.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_bf-agent"), &exe).unwrap();
    // 192.0.2.1 — адрес для документации: на машине его нет, как адреса LAN до подъёма сети
    let child = spawn(&exe, "--hidden --bind 192.0.2.1 --port 45999");
    // SAFETY: дескриптор открыт до конца теста
    let state = unsafe { WaitForSingleObject(child.0, 7000) };
    let mut code = 0;
    unsafe { GetExitCodeProcess(child.0, &mut code) };
    assert_eq!(state, WAIT_TIMEOUT, "агент должен ждать сеть, а не завершаться (код {code})");
    std::thread::sleep(Duration::from_millis(100));
    let log = std::fs::read_to_string(dir.path().join("profiles/default/audit.log")).unwrap_or_default();
    assert_eq!(log.matches("Ожидание запуска").count(), 1, "причина ожидания пишется в журнал один раз: {log:?}");
}
