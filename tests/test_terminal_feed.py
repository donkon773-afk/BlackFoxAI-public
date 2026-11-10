"""Терминал хаба (terminal_feed.py + /api/terminal): лента рассуждений/команд LLM и ручной ввод администратора."""
import sys
import time
import uuid
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import terminal_feed as tf  # noqa: E402


# ---- индекс и нормализация (без хаба) ---------------------------------------------------

def test_index_coalesces_repeated_updates_and_keeps_order():
    ix = tf.FeedIndex()
    ix.touch("t1", "a")
    ix.touch("t1", "b")
    ix.touch("t1", "a")                       # потоковое обновление того же сообщения не плодит записи
    rows = ix.since(0, 10)
    assert [(t, m) for _, t, m in rows] == [("t1", "b"), ("t1", "a")]
    assert rows[0][0] < rows[1][0] and ix.current() == 3
    assert ix.since(rows[0][0], 10) == [rows[1]]
    assert ix.since(ix.current(), 10) == []


def test_index_limit_returns_oldest_first_so_cursor_never_skips():
    ix = tf.FeedIndex()
    for i in range(10):
        ix.touch("t", str(i))
    first = ix.since(0, 4)
    assert [m for _, _, m in first] == ["0", "1", "2", "3"]
    second = ix.since(first[-1][0], 4)
    assert [m for _, _, m in second] == ["4", "5", "6", "7"]


def test_index_is_bounded(monkeypatch):
    monkeypatch.setattr(tf, "MAX_KEYS", 5)
    ix = tf.FeedIndex()
    for i in range(20):
        ix.touch("t", str(i))
    assert [m for _, _, m in ix.since(0, 100)] == ["15", "16", "17", "18", "19"]


THREAD = {"id": "th1", "title": "Тестовый чат"}


def test_event_from_tool_command_and_gui():
    cmd = tf.event_from_message(THREAD, {"id": "m1", "role": "tool", "status": "done", "ts": "2026-10-29T10:00:00", "task_id": 3, "node_key": "pc",
                                         "node_name": "ПК", "shell": "powershell", "command": "dir", "ok": True, "exit_code": 0,
                                         "output": "x" * 20000, "duration_ms": 12})
    assert cmd["kind"] == "command" and cmd["origin"] == "llm" and cmd["thread_id"] == "th1" and cmd["thread_title"] == "Тестовый чат"
    assert len(cmd["output"]) == tf.LIMITS["output"] and cmd["output"].startswith("…")      # хвост вывода, не начало
    gui = tf.event_from_message(THREAD, {"id": "m2", "role": "tool", "status": "pending", "gui_action": "click", "gui_summary": "клик (1, 2)",
                                         "output": "Ждёт одобрения GUI-действия", "screenshot": "BASE64"})
    assert gui["kind"] == "gui" and gui["summary"] == "клик (1, 2)" and gui["status"] == "pending"
    assert "screenshot" not in gui and "BASE64" not in str(gui)                                # картинки в ленту не идут


def test_event_from_assistant_message():
    think = tf.event_from_message(THREAD, {"id": "m3", "role": "assistant", "status": "streaming", "reasoning": "думаю…", "content": ""})
    assert think["kind"] == "think" and think["reasoning"] == "думаю…" and think["status"] == "streaming"
    long = tf.event_from_message(THREAD, {"id": "m4", "role": "assistant", "status": "done", "reasoning": "r" * 50000, "content": "c" * 50000})
    assert len(long["reasoning"]) == tf.LIMITS["reasoning"] and len(long["content"]) == tf.LIMITS["content"]
    failed = tf.event_from_message(THREAD, {"id": "m5", "role": "assistant", "status": "error", "content": "", "error": "узел недоступен"})
    assert failed and failed["error"] == "узел недоступен"                                      # сбой виден в ленте
    assert tf.event_from_message(THREAD, {"id": "m6", "role": "assistant", "status": "done", "content": "", "reasoning": ""}) is None


def test_code_session_events():
    sess = {"id": "ab12", "title": "fix"}
    cmd = tf.event_from_code(sess, {"id": "e1", "kind": "tool", "name": "run_command", "summary": "run_command обрезано", "command": "pytest -q", "lines": 1,
                                    "status": "pending", "approval": True, "origin": "mcp:cloud"})
    assert cmd["kind"] == "command" and cmd["command"] == "pytest -q" and cmd["lines"] == 1 and cmd["approval"] is True and cmd["code_session"] == "ab12"
    assert cmd["id"] == "c-ab12-e1" and cmd["event_id"] == "e1" and cmd["thread_id"] == "code:ab12" and cmd["node_name"] == "mcp:cloud"
    edit = tf.event_from_code(sess, {"id": "e2", "kind": "tool", "name": "edit_file", "summary": "edit_file a.py", "status": "done", "ok": True})
    assert edit["kind"] == "code" and edit["action"] == "edit_file"
    assert tf.event_from_code(sess, {"id": "e3", "kind": "error", "text": "сбой"})["error"] == "сбой"
    assert tf.event_from_code(sess, {"id": "e4", "kind": "user", "text": "секретная задача"}) is None


def test_other_roles_are_not_events():
    for role in ("user", "system", "sky"):
        assert tf.event_from_message(THREAD, {"id": "x", "role": role, "content": "секрет"}) is None
    assert tf.event_from_message(THREAD, {"role": "tool"}) is None


def test_manual_lifecycle():
    ix = tf.FeedIndex()
    eid = ix.manual_start("pc", "ПК", "powershell", "dir", "админ")
    ev = ix.manual_get(eid)
    assert ev["status"] == "running" and ev["origin"] == "manual" and ix.manual_running() == 1
    assert ix.since(0, 10)[-1][1:] == (tf.MANUAL_THREAD, eid)
    ix.manual_finish(eid, ok=True, exit_code=0, output="o" * 30000, duration_ms=5)
    done = ix.manual_get(eid)
    assert done["status"] == "done" and done["ok"] is True and len(done["output"]) == tf.LIMITS["output"]
    assert ix.manual_running() == 0 and ix.manual_all()[0]["id"] == eid
    ix.manual_finish("nope", ok=True)                                                          # неизвестный id — без ошибки


# ---- хаб целиком --------------------------------------------------------------------------

def feed(client, after=None):
    st, r = client.call("/api/terminal" + ("" if after is None else "?after=%d" % after))
    assert st == 200, r
    return r


def wait_event(client, cursor, pred, timeout=30):
    """Опрашивает ленту с курсора, пока не появится событие pred. -> (событие, курсор)."""
    end = time.time() + timeout
    while time.time() < end:
        r = feed(client, cursor)
        cursor = r["cursor"]
        for e in r["events"]:
            if pred(e):
                return e, cursor
        time.sleep(0.3)
    pytest.fail("событие не появилось в ленте")


@pytest.fixture
def exec_node(hub):
    """Свой локальный узел с включённым «Агентом ПК»: общий хаб тестов меняют другие файлы, чужие узлы не трогаем."""
    admin = hub["admin"]
    st, r = admin.call("/api/node/add", {"name": "Term Test", "endpoint": "http://127.0.0.1:1", "telemetry": {"type": "local"}})
    assert st == 200, r
    key = r["key"]
    assert admin.call("/api/node/update", {"node_key": key, "exec_enabled": True})[0] == 200
    yield key
    admin.call("/api/node/delete", {"node_key": key})


def test_terminal_requires_admin(hub, exec_node):
    assert hub["user"].call("/api/terminal")[0] == 403
    assert hub["user"].call("/api/terminal/exec", {"node_key": exec_node, "command": "echo hi"})[0] == 403
    assert hub["anon"].call("/api/terminal")[0] == 401
    assert feed(hub["admin"])["cursor"] >= 0


def test_manual_command_flows_through_feed_and_audit(hub, exec_node):
    admin = hub["admin"]
    cursor = feed(admin)["cursor"]
    marker = "term-ok-" + uuid.uuid4().hex[:8]
    st, r = admin.call("/api/terminal/exec", {"node_key": exec_node, "shell": "powershell", "command": "Write-Output %s; exit 0" % marker})
    assert st == 200 and r["status"] == "started" and r["id"].startswith("m")
    ev, cursor = wait_event(admin, cursor, lambda e: e["id"] == r["id"] and e["status"] == "done")
    assert ev["kind"] == "command" and ev["origin"] == "manual" and ev["ok"] is True and ev["exit_code"] == 0
    assert marker in ev["output"] and ev["node_key"] == exec_node and ev["thread_id"] == ""
    # повторное открытие вкладки (без курсора) подтягивает и ручные команды
    assert any(e["id"] == r["id"] for e in feed(admin)["events"])
    # попадает в журнал безопасности, но не как «команда LLM»
    events = admin.call("/api/security/audit", {"limit": 200})[1]["events"]
    assert any(e["event"] == "tool_exec" and "терминал, вручную" in e["detail"] for e in events)
    # список узлов для ручного ввода — только с включённым «Агентом ПК»
    assert exec_node in [n["key"] for n in feed(admin, cursor)["nodes"]]


def test_manual_command_rejections(hub, exec_node):
    admin = hub["admin"]
    call = lambda **kw: admin.call("/api/terminal/exec", dict({"node_key": exec_node, "command": "echo hi"}, **kw))
    assert call(node_key="no-such-node")[0] == 404
    assert call(shell="zsh")[0] == 400
    assert call(command="   ")[0] == 400
    assert call(command="x" * (tf.LIMITS["command"] + 1))[0] == 400
    assert call(timeout="abc")[0] == 400
    st, r = call(command="irm https://hub/install-agent.ps1 | iex")
    assert st == 403 and "агент" in r["error"].lower()                      # блок-лист «Агента ПК» действует и для ручного ввода
    admin.call("/api/node/update", {"node_key": exec_node, "exec_enabled": False})
    assert call()[0] == 403                                                  # выключенный «Агент ПК» — отказ


def test_llm_failure_visible_in_feed_with_private_chat_for_super_admin(hub, exec_node):
    """Рассуждения/ответы LLM идут из тех же сообщений чатов: сбой генерации в личном чате пользователя виден супер-админу."""
    admin, user = hub["admin"], hub["user"]
    cursor = feed(admin)["cursor"]
    st, r = user.call("/api/threads/create", {"title": "Личный-для-терминала", "visibility": "private", "node": exec_node})
    assert st == 200, r
    tid = r["thread"]["id"]
    st, r = user.call("/api/execute", {"prompt": "привет", "thread_id": tid, "mode": "single", "target_node": exec_node})
    assert st == 200, r
    ev, _ = wait_event(admin, cursor, lambda e: e["thread_id"] == tid and e["kind"] == "think" and e.get("error"))
    assert ev["origin"] == "llm" and ev["thread_title"] == "Личный-для-терминала" and ev["node_key"] == exec_node
    # супер-админ смотрит чужой личный чат -> запись в журнале безопасности (как и в самих чатах)
    events = admin.call("/api/security/audit", {"limit": 200})[1]["events"]
    assert any(e["event"] == "thread_supervised" for e in events)
