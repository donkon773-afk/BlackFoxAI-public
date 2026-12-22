//! Предпросмотр архива, присланного под видом документа (hub_archive_native.py). RAR4/RAR5/7z читает системная
//! libarchive (`archiveint.dll` из System32), остальные форматы — `arc`.
//!
//! Отдельный процесс, как в хабе, не нужен: инструмент и так исполняется в своём процессе со сроком.

use super::arc::{self, Limits};
use super::extract::Extracted;

type Bytes = arc::Bytes;

fn binary(note: &str) -> Extracted {
    (String::new(), "binary", note.to_string())
}

/// `preview(path, ext, name)`.
pub fn preview(data: &Bytes, ext: &str, name: &str) -> Extracted {
    if ext == ".7z" || ext == ".rar" {
        return read_archive(data, ext).unwrap_or_else(|note| binary(&note));
    }
    let name = arc::take_chars(name, 120);
    arc::archive_text(data, ext, name, &arc::inner_document, Limits::default())
        .unwrap_or_else(|_| binary("архив не читается: декодер остановлен или превышен предел ресурсов"))
}

const NO_LIB: &str = "системный декодер libarchive для RAR/7z недоступен";

#[cfg(not(windows))]
fn read_archive(_: &Bytes, _: &str) -> Result<Extracted, String> {
    Err(NO_LIB.into())
}

#[cfg(windows)]
use win::read_archive;

#[cfg(windows)]
mod win {
    use std::ffi::{c_char, c_int, c_uint, c_void, CStr};

    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

    use super::arc::{self, Limits, Reader};
    use super::{Bytes, Extracted, NO_LIB};

    const BROKEN: &str = "архив не читается: повреждён, метод не поддерживается или превышен предел ресурсов";

    type PNew = unsafe extern "C" fn() -> *mut c_void;
    type PInt = unsafe extern "C" fn(*mut c_void) -> c_int;
    type POpen = unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> c_int;
    type PNext = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int;
    type PStr = unsafe extern "C" fn(*mut c_void) -> *const c_char;
    type PType = unsafe extern "C" fn(*mut c_void) -> c_uint;
    type PSize = unsafe extern "C" fn(*mut c_void) -> i64;
    type PRead = unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> isize;

    /// Только нужный формат; ни записи на диск, ни внешних фильтров, ни запроса пароля.
    struct Lib {
        new: PNew,
        support: PInt,
        open: POpen,
        next: PNext,
        path_utf8: PStr,
        path: PStr,
        filetype: PType,
        size: PSize,
        size_set: PInt,
        hardlink: PStr,
        encrypted: PInt,
        read: PRead,
        error: PStr,
        free: PInt,
    }

    fn bindings(ext: &str, signature: &[u8]) -> Option<Lib> {
        let name: Vec<u16> = "archiveint.dll\0".encode_utf16().collect();
        // SAFETY: строка с нулём в конце; библиотека ищется только в System32
        let lib: HMODULE =
            unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if lib.is_null() {
            return None;
        }
        let format = if ext == ".7z" {
            c"archive_read_support_format_7zip"
        } else if signature.starts_with(b"Rar!\x1a\x07\x01\x00") {
            c"archive_read_support_format_rar5"
        } else {
            c"archive_read_support_format_rar"
        };
        macro_rules! f {
            ($name:expr, $t:ty) => {{
                // SAFETY: lib — загруженный модуль, тип совпадает с объявлением функции libarchive
                unsafe {
                    let p = GetProcAddress(lib, $name.as_ptr().cast())?;
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $t>(p)
                }
            }};
        }
        Some(Lib {
            new: f!(c"archive_read_new", PNew),
            support: f!(format, PInt),
            open: f!(c"archive_read_open_memory", POpen),
            next: f!(c"archive_read_next_header", PNext),
            path_utf8: f!(c"archive_entry_pathname_utf8", PStr),
            path: f!(c"archive_entry_pathname", PStr),
            filetype: f!(c"archive_entry_filetype", PType),
            size: f!(c"archive_entry_size", PSize),
            size_set: f!(c"archive_entry_size_is_set", PInt),
            hardlink: f!(c"archive_entry_hardlink", PStr),
            encrypted: f!(c"archive_entry_is_encrypted", PInt),
            read: f!(c"archive_read_data", PRead),
            error: f!(c"archive_error_string", PStr),
            free: f!(c"archive_read_free", PInt),
        })
    }

    struct Handle<'a>(&'a Lib, *mut c_void);

    impl Drop for Handle<'_> {
        fn drop(&mut self) {
            // SAFETY: дескриптор archive_read_new, освобождается один раз
            unsafe { (self.0.free)(self.1) };
        }
    }

    fn cstr(p: *const c_char) -> Option<Vec<u8>> {
        // SAFETY: строка libarchive или NULL
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_bytes().to_vec())
    }

    impl Handle<'_> {
        fn check(&self, code: i64) -> Result<(), String> {
            if code >= 0 {
                return Ok(());
            }
            // SAFETY: дескриптор жив
            let detail = cstr(unsafe { (self.0.error)(self.1) }).unwrap_or_default();
            let detail = String::from_utf8_lossy(&detail).to_lowercase();
            let has = |words: &[&str]| words.iter().any(|w| detail.contains(w));
            Err(if has(&["encryp", "passphrase", "password"]) {
                "архив зашифрован: для чтения нужна незашифрованная копия"
            } else if has(&["volume", "multi"]) {
                "многотомный архив: нужна полная однотомная копия"
            } else {
                BROKEN
            }
            .into())
        }

        fn read_data(&self, limit: usize) -> Result<Vec<u8>, String> {
            let mut buf = vec![0u8; 64 * 1024];
            let mut raw = vec![];
            while raw.len() <= limit {
                let want = buf.len().min(limit + 1 - raw.len());
                // SAFETY: в буфере не меньше want байт
                let n = unsafe { (self.0.read)(self.1, buf.as_mut_ptr().cast(), want) };
                self.check(n as i64)?;
                if n == 0 {
                    return Ok(raw);
                }
                raw.extend_from_slice(&buf[..n as usize]);
            }
            Err("размер записи превысил предел распаковки".into())
        }
    }

    /// `read_archive`.
    pub fn read_archive(data: &Bytes, ext: &str) -> Result<Extracted, String> {
        let signature = &data[..data.len().min(12)];
        if super::super::extract::signature_ext(signature) != ext {
            return Err("архив не читается: сигнатура формата отсутствует".into());
        }
        let lib = bindings(ext, signature).ok_or(NO_LIB)?;
        // SAFETY: без аргументов
        let raw = unsafe { (lib.new)() };
        if raw.is_null() {
            return Err("превышен предел памяти при разборе архива".into());
        }
        let h = Handle(&lib, raw);
        let mut reader = Reader::new(&arc::inner_document, Limits::default());
        if let Err(e) = walk(&h, data, &mut reader) {
            if !reader.has_rows() {
                return Err(e);
            }
            reader.notes.push(e);
        }
        let (text, note) = reader.result(if ext == ".7z" { "7z-архив" } else { "RAR-архив" });
        Ok((text, "text", note))
    }

    fn walk(h: &Handle<'_>, data: &Bytes, reader: &mut Reader<'_>) -> Result<(), String> {
        let (lib, lim) = (h.0, Limits::default());
        // SAFETY: дескриптор и данные живут до конца функции, длина передана точно
        unsafe {
            h.check((lib.support)(h.1).into())?;
            h.check((lib.open)(h.1, data.as_ptr().cast(), data.len()).into())?;
        }
        let mut entry: *mut c_void = std::ptr::null_mut();
        for _ in 0..lim.entries {
            // SAFETY: entry заполняет libarchive; поля читаются до следующего заголовка
            let code = unsafe { (lib.next)(h.1, &mut entry) };
            if code == 1 {
                return Ok(()); // ARCHIVE_EOF
            }
            h.check(code.into())?;
            // SAFETY: entry действителен до следующего заголовка
            let (name, size, mode, encrypted, link, size_set) = unsafe {
                (
                    cstr((lib.path_utf8)(entry)).or_else(|| cstr((lib.path)(entry))).unwrap_or_else(|| b"?".to_vec()),
                    (lib.size)(entry),
                    (lib.filetype)(entry) & 0o170000,
                    (lib.encrypted)(entry) != 0,
                    !(lib.hardlink)(entry).is_null(),
                    (lib.size_set)(entry) != 0,
                )
            };
            let (file, dir) = (mode == 0o100000, mode == 0o040000);
            let note = if encrypted {
                "зашифрован"
            } else if link || !(file || dir) {
                "ссылка или особый файл — не читается"
            } else if !size_set || size < 0 {
                "размер неизвестен"
            } else if size > lim.scan - reader.total {
                reader.notes.push("достигнут предел суммарного размера архива после распаковки".into());
                return Ok(());
            } else {
                ""
            };
            let name = String::from_utf8_lossy(&name).into_owned();
            let mut read = |limit| h.read_data(limit).map(Some).map_err(arc::ArcErr::Unreadable);
            reader.entry(&name, size.max(0), &mut read, dir, note).map_err(|e| e.message().to_string())?;
        }
        reader.notes.push("достигнут предел записей архива".into());
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use base64::Engine;

    // крошечные архивы из тестов хаба: RAR4, RAR5 и 7z с одним файлом note.txt, RAR5 с шифрованием имён
    const RAR4: &str = "UmFyIRoHAM+QcwAADQAAAAAAAAD98XQAgCgAHgAAAB4AAAACiQJYdAAAAAAUMAgAIAAAAG5vdGUudHh00J/RgNC40LLQtdGCIFVURi04IExvY2FsIHByb2JlBLB7AAAHAA==";
    const RAR5: &str = "UmFyIRoHAQAzkrXlCgEFBgAFAQGAgABdvbQMJAIDC54ABJ4AIIkCWHSAAAAIbm90ZS50eHQKAwJc8a06633dAdCf0YDQuNCy0LXRgiBVVEYtOCBMb2NhbCBwcm9iZR13VlEDBQQA";
    const SEVEN: &str = "N3q8ryccAAPg9mesKgAAAAAAAABoAAAAAAAAAMsY4P8AaCfWJ8cIE5IVU0idHWSSxTKsg0zZ4bzutcl2SNan7vjCzYac//4ziAABBAYAAQkqAAcLAQABIwMBAQVdAACAAAweAAgKAYkCWHQAAAUBERMAbgBvAHQAZQAuAHQAeAB0AAAAFAoBAFzxrTrrfd0BEgoBAFzxrTrrfd0BEwoBALmkyDrrfd0BFQYBACCAtoEAAA==";
    const LOCKED: &str = concat!(
        "UmFyIRoHAQCmGcP1IQQAAAEPhDLz6yhwhtzTAw6BRR9479+Iu9xgH6aCKnxJ/e3fcYTb3Uz2KrqtyNUPRR5zUwKw//7gbYckFM9Tf3FQ03X9p5cUzD/7QEBdz4BJkDL7NlGRvEt",
        "G0OS3aaL+TVH50MKVZmrN+j1yLTQ2v7Kde1/AfOn6lruK0kqvi0AtsFvunPbuJk437P4OnF56JyXWT1dYAK+GZOff8wnsHyva0P5qCzWmQ+qPLxysSU88XOCziKukGQoKg85Fu0BpJV",
        "WWwjj2o2Cs4n8rQ36O1Ojf97kThwgpYUbU7Nxu0XqseAmHdnORokSu0Q34aobXuOuX3gGkKTopCcLCsb24/yml"
    );
    const TEXT: &str = "Привет UTF-8 Local probe";

    fn answer(b64: &str, ext: &str) -> Extracted {
        let raw = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        preview(&raw.into(), ext, "probe")
    }

    #[test]
    fn native_rar_and_7z() {
        for (b64, ext, title) in [(RAR4, ".rar", "RAR-архив"), (RAR5, ".rar", "RAR-архив"), (SEVEN, ".7z", "7z-архив")] {
            let (text, kind, note) = answer(b64, ext);
            assert_eq!(kind, "text", "{title}: {note}");
            assert!(text.contains(title) && text.contains("note.txt") && text.contains(TEXT), "{text}");
        }
        let (text, kind, note) = answer(LOCKED, ".rar");
        assert!(kind == "binary" && note.contains("зашифрован") && !text.contains(TEXT), "{note}");
        let (_, kind, note) = answer(SEVEN, ".rar");
        assert_eq!((kind, note.as_str()), ("binary", "архив не читается: сигнатура формата отсутствует"));
        let (_, kind, note) = answer(&SEVEN[..60], ".7z");
        assert!(kind == "binary" && note.starts_with("архив не читается"), "{note}");
    }
}
