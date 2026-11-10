"""H6/M7 (Э0a): llama_server_start — только по подписи; при включённом на узле NO_SHELL — найденный exe,
127.0.0.1 и модель из каталога моделей. Аргументы lms не могут быть флагами.
(Случаи llama_exes со сверкой sha256 и policy restrict llama добавятся в Э3.)"""
import pytest

from _agent_server import SECRET, FakePopen, agent, models, node_agent, running_agent  # noqa: F401


@pytest.fixture()
def llama(models, tmp_path, monkeypatch):
    """Найденный на узле llama-server (подменённый) и модель в каталоге моделей; запуск только запоминается."""
    found = tmp_path / "lmstudio" / "extensions" / "backends" / "llama-server-fake.exe"
    found.parent.mkdir(parents=True)
    found.write_bytes(b"")
    monkeypatch.setattr(node_agent, "find_llama_server", lambda: str(found))
    (models / "pub").mkdir()
    (models / "pub" / "m.gguf").write_bytes(b"GGUF")
    outside = tmp_path / "outside.gguf"
    outside.write_bytes(b"GGUF")
    other = tmp_path / "other-server.exe"
    other.write_bytes(b"")
    FakePopen.install(monkeypatch, "-server")
    return {"found": str(found), "other": str(other), "outside": str(outside)}


def test_unsigned_start_is_403(agent, llama):
    st, r, _ = agent.exec("llama_server_start", {"model_path": "pub/m.gguf"}, sign=False)
    assert st == 403 and r["error"] == "forbidden"
    st, r, _ = agent.exec("llama_server_start", {"model_path": "pub/m.gguf"}, secret="wrong-secret")
    assert st == 403
    assert FakePopen.calls == []


def test_without_secret_never_runs(models, llama, monkeypatch):
    monkeypatch.setattr(node_agent, "AGENT_SECRET", "")
    with running_agent() as a:
        st, r, _ = a.exec("llama_server_start", {"exe": llama["other"], "model_path": llama["outside"]}, sign=False)
    assert st == 403 and r["error"] == "not_enrolled"
    r = node_agent.run_action("llama_server_start", {"exe": llama["other"], "model_path": llama["outside"]})
    assert r["ok"] is False and "подписанному" in r["error"]
    assert FakePopen.calls == []


@pytest.mark.parametrize("args, why", [
    ({"exe": "OTHER", "model_path": "pub/m.gguf"}, "найденный"),
    ({"model_path": "pub/m.gguf", "host": "0.0.0.0"}, "127.0.0.1"),
    ({"model_path": "pub/m.gguf", "host": "100.64.1.2"}, "127.0.0.1"),
    ({"model_path": "OUTSIDE"}, "каталога моделей"),
    ({"model_path": "../../outside.gguf"}, "каталога моделей"),
])
def test_no_shell_closes_llama_bypasses(agent, llama, monkeypatch, args, why):
    monkeypatch.setenv("BLACKFOX_NO_SHELL", "1")
    args = {k: {"OTHER": llama["other"], "OUTSIDE": llama["outside"]}.get(v, v) for k, v in args.items()}
    st, r, _ = agent.exec("llama_server_start", args)
    assert st == 200 and r["ok"] is False and "BLACKFOX_NO_SHELL" in r["error"] and why in r["error"], r
    assert FakePopen.calls == []


def test_no_shell_keeps_the_safe_launch(agent, llama, monkeypatch):
    """NO_SHELL ограничивает, но не выключает: найденный llama-server на 127.0.0.1 с моделью из каталога запускается."""
    monkeypatch.setenv("BLACKFOX_NO_SHELL", "1")
    st, r, _ = agent.exec("llama_server_start", {"model_path": "pub/m.gguf", "port": 18099})
    assert st == 200 and r["ok"] is True, r
    [cmd] = FakePopen.calls
    assert cmd[0] == llama["found"] and cmd[cmd.index("--host") + 1] == "127.0.0.1"


@pytest.mark.parametrize("action, args", [
    ("lms_load", {"model": "--help"}),
    ("lms_load", {"model": "-y"}),
    ("lms_load", {"model": "qwen", "identifier": "--evil"}),
    ("lms_estimate", {"model": "--yes"}),
    ("lms_unload", {"identifier": "--all"}),
    ("lms_unload", {"identifier": "-x"}),
])
def test_lms_arguments_cannot_be_flags(agent, monkeypatch, action, args):
    ran = []
    monkeypatch.setattr(node_agent, "lms", lambda cmd, timeout=60: ran.append(cmd) or (0, "", ""))
    st, r, _ = agent.exec(action, args)
    assert r["ok"] is False and "'-'" in r["error"], r
    assert ran == []
