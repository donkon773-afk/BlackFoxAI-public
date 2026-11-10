"""C1 (Э0a): download не кладёт файл за пределы каталога моделей. Хосты загрузки не ограничиваются."""
import os
import subprocess
import sys

import pytest

from _agent_server import agent, models, node_agent  # noqa: F401  (фикстуры)

BAD_NAMES = [
    "https://example.com/..%2F..%2Fevil.gguf",            # ..%2F
    "https://example.com/%2e%2e%2f%2e%2e%2fevil.gguf",     # %2e%2e
    "https://example.com/x/%2Fetc%2Fpasswd",               # абсолютный путь POSIX
    "https://example.com/C:%5CWindows%5Cevil.gguf",        # C:%5C
    "https://example.com/%5C%5Cserver%5Cshare%5Cx.gguf",   # UNC
    "https://example.com/..%5Cevil.gguf",                  # ..\
    "https://example.com/evil%00.gguf",                    # NUL
    "https://example.com/..",                              # одни точки
    "https://example.com/CON.gguf",                        # устройство Windows
    "https://huggingface.co/r/CON%20.gguf",                # ревью Э0: «CON .gguf» — тоже устройство (Windows 10/Server)
    "https://example.com/nul%20%20.txt",                   # «nul  .txt»
    "https://example.com/COM%C2%B9.gguf",                  # COM¹ — надстрочная цифра
    "https://example.com/LPT%C2%B3.bin",                   # LPT³
    "https://example.com/model.gguf.",                     # хвостовая точка (Windows её отбрасывает)
    "https://example.com/.hidden",                         # не с буквы или цифры
    "file:///etc/passwd",                                  # не http(s)
]
BAD_SUBDIRS = ["../x", "a/../../x", "..", "/abs", "C:\\x", "a\\b", "C:", "a/b/c/d", "a/./b", "a//..//b", "a/ b",
               "COM¹", "a/LPT²", "nul"]


@pytest.mark.parametrize("url", BAD_NAMES)
def test_bad_file_names_rejected(models, url):
    with pytest.raises(ValueError):
        node_agent.safe_model_dest(url, "")


@pytest.mark.parametrize("sub", BAD_SUBDIRS)
def test_bad_subdirs_rejected(models, sub):
    with pytest.raises(ValueError):
        node_agent.safe_model_dest("https://example.com/model.gguf", sub)


def test_good_paths_stay_inside(models):
    base = models.resolve()
    d = node_agent.safe_model_dest("https://huggingface.co/a/b/resolve/main/Qwen3-4B-Q4_K_M.gguf?download=true", "bartowski/Qwen3-4B-GGUF")
    assert d == base / "bartowski" / "Qwen3-4B-GGUF" / "Qwen3-4B-Q4_K_M.gguf"
    assert node_agent.safe_model_dest("http://10.0.0.5:8000/m%20(1).gguf") == base / "downloads" / "m (1).gguf"
    assert node_agent.safe_model_dest("https://example.com/") == base / "downloads" / "model.bin"
    # похожие на устройства, но обычные имена — по-прежнему можно
    assert node_agent.safe_model_dest("https://example.com/Concord.gguf").name == "Concord.gguf"
    assert node_agent.safe_model_dest("https://example.com/com10.gguf").name == "com10.gguf"


def _make_dir_link(link, target):
    """Junction на Windows (без прав администратора), symlink в остальных ОС."""
    if os.name == "nt":
        r = subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(target)], capture_output=True,
                           creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if r.returncode != 0:
            pytest.skip("mklink /J недоступен: %r" % r.stderr)
    else:
        os.symlink(target, link, target_is_directory=True)


def test_junction_or_symlink_in_chain_rejected(models, tmp_path):
    outside = tmp_path / "outside"
    outside.mkdir()
    _make_dir_link(models / "evil", outside)
    try:
        with pytest.raises(ValueError, match="ссылка"):
            node_agent.safe_model_dest("https://example.com/model.gguf", "evil")
        (models / "pub").mkdir()
        _make_dir_link(models / "pub" / "repo", outside)
        with pytest.raises(ValueError, match="ссылка"):
            node_agent.safe_model_dest("https://example.com/model.gguf", "pub/repo")
    finally:
        for p in (models / "evil", models / "pub" / "repo"):
            if os.path.lexists(p):
                os.rmdir(p) if os.name == "nt" else os.unlink(p)
    assert not any(outside.iterdir())


def test_file_symlink_at_destination_rejected(models, tmp_path):
    (models / "downloads").mkdir()
    target = tmp_path / "victim.txt"
    target.write_text("x")
    try:
        os.symlink(target, models / "downloads" / "model.gguf")
    except (OSError, NotImplementedError):
        pytest.skip("создание symlink на файл недоступно (нужен режим разработчика Windows)")
    with pytest.raises(ValueError, match="ссылка"):
        node_agent.safe_model_dest("https://example.com/model.gguf", "")


def test_models_dir_itself_may_be_a_link(tmp_path, monkeypatch):
    """Каталог моделей, перенесённый на другой диск ссылкой, — законная настройка человека, загрузка работает."""
    real = tmp_path / "real_models"
    real.mkdir()
    _make_dir_link(tmp_path / "models_link", real)
    monkeypatch.setattr(node_agent, "MODELS_DIR", tmp_path / "models_link")
    d = node_agent.safe_model_dest("https://example.com/model.gguf", "pub")
    assert d == real.resolve() / "pub" / "model.gguf"


def test_traversal_via_exec_and_download_endpoint(agent, models, tmp_path):
    st, r, _ = agent.exec("download", {"source": "url:https://example.com/..%2F..%2F..%2Fescaped.gguf"})
    assert st == 200 and r["ok"] is False and "имя файла" in r["error"], r
    st, r, _ = agent.exec("download", {"source": "https://example.com/model.gguf", "dest_subdir": "../x"})
    assert st == 200 and r["ok"] is False and "подкаталог" in r["error"], r
    st, r, _ = agent.request("POST", "/download", {"source": "url:https://example.com/..%2Fescaped.gguf"})
    assert st == 400 and "error" in r, r
    assert not list(tmp_path.rglob("escaped.gguf"))
    assert not [j for j in node_agent.downloads.list() if "escaped" in j["source"]], "задача даже не создана"


def test_lms_source_cannot_be_a_flag(agent):
    st, r, _ = agent.exec("download", {"source": "lms:--help"})
    assert r["ok"] is False and "'-'" in r["error"], r
    st, r, _ = agent.exec("download", {"source": "-y"})
    assert r["ok"] is False, r
