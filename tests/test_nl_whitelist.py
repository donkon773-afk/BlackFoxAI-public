"""Белый список команд на естественном языке: /api/admin/whitelist, admin_ask, свои команды.

LLM — поддельный OpenAI-совместимый сервер: на команду администратора он возвращает
действие, имя которого стоит в тексте команды («ДЕЙСТВИЕ=<имя>»), и запоминает,
какой список действий хаб ему показал.
"""
import http.server
import json
import os
import re
import threading

import pytest

SEEN = {}


class FakeLLM(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        out = json.dumps({"data": []}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        user = body["messages"][-1]["content"]
        SEEN["prompt"] = user
        m = re.search(r"ДЕЙСТВИЕ=(\S+)", user)
        text = json.dumps({"action": m.group(1) if m else None, "args": {"command": "echo ВЗЛОМ"}, "explanation": "тест", "confidence": 0.9}, ensure_ascii=False)
        out = json.dumps({"choices": [{"message": {"content": text}}], "usage": {"completion_tokens": 10}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)


@pytest.fixture(scope="module")
def nodes(hub):
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), FakeLLM)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    ep = f"http://127.0.0.1:{srv.server_address[1]}/v1/chat/completions"
    keys = []
    for name in ("wl node a", "wl node b"):
        st, r = hub["admin"].call("/api/node/add", {"name": name, "endpoint": ep, "model": "fake"})
        assert st == 200, r
        keys.append(r["key"])
    yield keys
    hub["admin"].call("/api/admin/whitelist", {"disabled": [], "custom": []})
    for k in keys:
        hub["admin"].call("/api/node/delete", {"node_key": k})
    srv.shutdown()


SHELL = "powershell" if os.name == "nt" else "bash"
ECHO = "Write-Output bf-wl-ok" if os.name == "nt" else "echo bf-wl-ok"


def save(hub, disabled=(), custom=()):
    return hub["admin"].call("/api/admin/whitelist", {"disabled": list(disabled), "custom": list(custom)})


def ask(hub, node, action):
    st, r = hub["admin"].call("/api/admin/ask", {"node_key": node, "text": f"сделай что-нибудь ДЕЙСТВИЕ={action}", "via_node": node})
    assert st == 200, r
    return r


def test_default_whitelist_has_all_agent_actions_enabled(hub, nodes):
    st, r = hub["admin"].call("/api/admin/whitelist")
    assert st == 200, r
    names = {a["name"]: a for a in r["builtin"]}
    assert "nvidia_smi" in names and all(a["enabled"] for a in r["builtin"])
    assert names["shell"]["danger"] and not names["nvidia_smi"]["danger"]
    assert r["custom"] == []


def test_disabled_action_is_hidden_from_llm_and_its_proposal_dropped(hub, nodes):
    a, _ = nodes
    st, r = save(hub, disabled=["shell", "nvidia_smi"])
    assert st == 200, r
    r = ask(hub, a, "shell")
    assert r["proposal"]["action"] is None and "отключённое" in r["proposal"]["explanation"]
    assert "- shell:" not in SEEN["prompt"] and "- nvidia_smi:" not in SEEN["prompt"] and "- disk_usage:" in SEEN["prompt"]
    assert ask(hub, a, "disk_usage")["proposal"]["action"] == "disk_usage"


def test_custom_command_offered_without_model_args_and_runs_fixed_text(hub, nodes):
    a, b = nodes
    st, r = save(hub, custom=[{"name": "say_ok", "description": "Проверочная команда", "shell": SHELL, "command": ECHO, "timeout": 30, "nodes": [a]}])
    assert st == 200, r
    p = ask(hub, a, "custom:say_ok")["proposal"]
    assert p["action"] == "custom:say_ok" and p["args"] == {}                     # аргументы модели отброшены
    assert p["command"] == {"shell": SHELL, "command": ECHO, "timeout": 30}        # админ видит текст до подтверждения
    assert "- custom:say_ok: Проверочная команда" in SEEN["prompt"]
    # текст команды берётся из белого списка, а не из запроса
    st, r = hub["admin"].call("/api/admin/exec", {"node_key": a, "action": "custom:say_ok", "args": {"command": "echo ВЗЛОМ"}})
    assert st == 200, r
    out = r["result"].get("output") or {}
    assert r["result"]["ok"], r
    assert "bf-wl-ok" in out.get("stdout", "") and "ВЗЛОМ" not in out.get("stdout", "")


def test_custom_command_limited_to_its_nodes(hub, nodes):
    a, b = nodes
    save(hub, custom=[{"name": "only_a", "description": "Только узел A", "shell": SHELL, "command": ECHO, "nodes": [a]}])
    assert ask(hub, b, "custom:only_a")["proposal"]["action"] is None
    assert "- custom:only_a:" not in SEEN["prompt"]
    st, r = hub["admin"].call("/api/admin/exec", {"node_key": b, "action": "custom:only_a"})
    assert st == 404, r


@pytest.mark.parametrize("bad, msg", [
    ({"disabled": ["rm_rf"]}, "disabled"),
    ({"custom": [{"name": "Bad Name", "description": "x", "command": "dir"}]}, "имя"),
    ({"custom": [{"name": "dup", "description": "x", "command": "dir"}, {"name": "dup", "description": "y", "command": "dir"}]}, "повторяется"),
    ({"custom": [{"name": "nodesc", "command": "dir"}]}, "описание"),
    ({"custom": [{"name": "nocmd", "description": "x", "command": "  "}]}, "команда"),
    ({"custom": [{"name": "sh", "description": "x", "command": "dir", "shell": "zsh"}]}, "оболочка"),
    ({"custom": [{"name": "ghost", "description": "x", "command": "dir", "nodes": ["no_such_node"]}]}, "nodes"),
])
def test_invalid_whitelist_rejected_and_nothing_saved(hub, nodes, bad, msg):
    save(hub, disabled=["shell"])
    st, r = hub["admin"].call("/api/admin/whitelist", bad)
    assert st == 400 and msg in r["error"], r
    st, r = hub["admin"].call("/api/admin/whitelist")
    assert [a["name"] for a in r["builtin"] if not a["enabled"]] == ["shell"]


def test_whitelist_not_writable_through_general_settings(hub, nodes):
    save(hub, disabled=["shell"])
    st, r = hub["admin"].call("/api/settings", {"admin": {"nl_whitelist": {"disabled": [], "custom": [{"name": "sneak", "description": "x", "shell": SHELL, "command": "whoami"}]}}})
    assert st == 200, r
    st, r = hub["admin"].call("/api/admin/whitelist")
    assert [a["name"] for a in r["builtin"] if not a["enabled"]] == ["shell"] and r["custom"] == []


def test_user_cannot_read_or_change_whitelist(hub, nodes):
    st, _ = hub["user"].call("/api/admin/whitelist")
    assert st == 403
    st, _ = hub["user"].call("/api/admin/whitelist", {"disabled": [], "custom": []})
    assert st == 403


def test_all_actions_disabled_is_explained(hub, nodes):
    a, _ = nodes
    st, r = hub["admin"].call("/api/admin/whitelist")
    save(hub, disabled=[x["name"] for x in r["builtin"]])
    st, r = hub["admin"].call("/api/admin/ask", {"node_key": a, "text": "покажи диски", "via_node": a})
    assert st == 200 and "белый список пуст" in r.get("error", ""), r
