"""Bastion Э1 (ADR L9, M3-частично): журнал безопасности без текстов чатов.
Запрос пользователя и ответ модели (msg_user, msg_assistant), вмешательство в задачу, задание агенту-кодеру — длиной,
а не текстом; просмотр чужого чата (thread_supervised) — id чата, а не его название. security.audit.chat_text=true
возвращает текст (по желанию владельца, умолчание выключено, §2.11)."""
import importlib.util
import json
import time

import pytest

from conftest import ROOT

MARK = "SECRET-CHAT-MARK-4242"


@pytest.fixture()
def hs(tmp_path, monkeypatch):
    monkeypatch.setenv("BLACKFOX_DATA", str(tmp_path))
    spec = importlib.util.spec_from_file_location("audit_hub_%d" % id(tmp_path), ROOT / "hub_server.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def test_audit_text_default_is_length(hs):
    assert hs.DEFAULT_SETTINGS["security"]["audit"]["chat_text"] is False
    assert hs.audit_text("привет " + MARK) == "%d симв." % len("привет " + MARK)
    hs.config.settings["security"]["audit"]["chat_text"] = True
    assert hs.audit_text(MARK * 10, 30) == (MARK * 10)[:30]


def test_thread_supervised_writes_id_not_title(hs):
    t = {"id": "th-123", "title": "Обсуждение " + MARK, "visibility": "private", "owner_id": "u-owner", "owner_name": "София"}
    hs.note_supervision(t, "super_admin", "u-admin", "127.0.0.1")
    log = (hs.DATA_DIR / "security.log").read_text(encoding="utf-8")
    ev = [json.loads(l) for l in log.splitlines() if '"thread_supervised"' in l]
    assert ev and "th-123" in ev[0]["detail"] and MARK not in log and "Обсуждение" not in log


def test_no_chat_text_in_sources():
    """Все места, где в security.log уходил текст чата или запроса, идут через audit_text."""
    src = (ROOT / "hub_server.py").read_text(encoding="utf-8")
    for ev, needle in (("msg_user", "audit_text(prompt, 8000)"), ("msg_assistant", "audit_text(res['content'], 8000)"),
                       ("task_steer", "audit_text(text)"), ("code_agent", "audit_text(prompt)")):
        line = next(l for l in src.splitlines() if 'security.audit("%s"' % ev in l)
        assert needle in line, ev
    assert "thread.get('title'" not in src[src.index("def note_supervision"):src.index("def visible_thread_summaries")]


def test_hub_chat_prompt_not_in_security_log(hub):
    """Живая копия хаба: запрос в чат пишет msg_user длиной; маркера из текста в security.log нет."""
    prompt = "Вопрос " + MARK
    st, r = hub["user"].call("/api/execute", {"prompt": prompt, "mode": "single", "target_node": "pc_primary"})
    assert st == 200, r
    log_path = hub["data"] / "security.log"
    deadline = time.time() + 10
    while time.time() < deadline and '"msg_user"' not in log_path.read_text(encoding="utf-8"):
        time.sleep(0.2)
    log = log_path.read_text(encoding="utf-8")
    ev = [json.loads(l) for l in log.splitlines() if '"msg_user"' in l]
    assert ev and ev[-1]["detail"].endswith("%d симв." % len(prompt))
    assert MARK not in log
