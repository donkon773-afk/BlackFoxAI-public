//! Секреты на диске: шифрование DPAPI текущей учётной записи Windows и атомарная запись.
//!
//! Файл, скопированный на другой ПК или открытый под другим пользователем, не расшифруется.
//! `entropy` — метка программы и версии формата: профиль одной программы не прочитать как
//! профиль другой. Перенесено из `onepc/src/store.rs` (OnePC Plus 1.0).

use anyhow::{Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::path::Path;

/// Зашифровать для текущей учётной записи.
pub fn protect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, entropy, true)
}

/// Расшифровать то, что зашифровано [`protect`] этой же учётной записью с той же меткой.
pub fn unprotect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, entropy, false)
}

#[cfg(windows)]
fn dpapi(data: &[u8], entropy: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use std::ptr::null;
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    let blob = |d: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: d.len() as u32,
        pbData: d.as_ptr() as *mut u8,
    };
    let (input, entropy) = (blob(data), blob(entropy));
    let mut out = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                null(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
    };
    ensure!(ok != 0, "DPAPI: {}", std::io::Error::last_os_error());
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
    unsafe { LocalFree(out.pbData as _) };
    Ok(bytes)
}

#[cfg(not(windows))]
fn dpapi(_: &[u8], _: &[u8], _: bool) -> Result<Vec<u8>> {
    anyhow::bail!("Защищённое хранилище есть только в Windows")
}

/// Запись через временный файл рядом: обрыв питания не оставит половину файла.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Значение из зашифрованного файла; `None`, если файла ещё нет.
pub fn load<T: DeserializeOwned>(path: &Path, entropy: &[u8]) -> Result<Option<T>> {
    if !path.exists() {
        return Ok(None);
    }
    let plain = unprotect(&std::fs::read(path)?, entropy)
        .map_err(|e| anyhow::anyhow!("Профиль создан другой учётной записью или ПК · {e}"))?;
    Ok(Some(serde_json::from_slice(&plain)?))
}

/// Сохранить значение зашифрованным и атомарно.
pub fn save<T: Serialize>(path: &Path, entropy: &[u8], value: &T) -> Result<()> {
    write_atomic(path, &protect(&serde_json::to_vec(value)?, entropy)?)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_wrong_label() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p").join("state.bin");
        save(&path, b"test/1", &vec![1, 2, 3]).unwrap();
        assert_eq!(load::<Vec<u8>>(&path, b"test/1").unwrap(), Some(vec![1, 2, 3]));
        assert!(load::<Vec<u8>>(&path, b"other/1").is_err());
        assert!(!std::fs::read(&path).unwrap().windows(3).any(|w| w == b"1,2"));
        assert_eq!(load::<Vec<u8>>(&dir.path().join("none"), b"x").unwrap(), None);
    }
}
