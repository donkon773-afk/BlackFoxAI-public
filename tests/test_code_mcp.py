"""Среда разработки через MCP (scope code) и /api/code: внешний агент правит код в сессии, человек подтверждает и сливает."""
import json
import os
import shutil
import subprocess
import threading
import time
import uuid
from pathlib import Path

import pytest

from test_code_workspace import TMP, _rm, git
from test_mcp_gateway import modern_body, modern_headers


@pytest.fixture
def project():
    TMP.mkdir(exist_ok=True)
    base = TMP / ("hub-code-" + uuid.uuid4().hex[:8])
    proj = base / "proj"
    proj.mkdir(parents=True)
    git(proj, "init", "-q", "-b", "main")
    git(proj, "config", "user.email", "t@t")
    git(proj, "config", "user.name", "t")
    (proj / "calc.py").write_text("def add(a, b):\n    return a - b\n", encoding="utf-8")
    git(proj, "add", "-A")
    git(proj, "commit", "-q", "-m", "init")
    yield proj
    shutil.rmtree(base, onerror=_rm)


def mcp(hub, token, tool, **args):
    body = json.loads(modern_body("tools/call", {"name": tool, "arguments": args}))
    st, r = hub["anon"].call("/api/mcp", body, headers=modern_headers(token, "tools/call", tool))
    assert st == 200, r
    res = r["result"]
    return res["isError"], (res.get("structuredContent") or {}), res["content"][0]["text"]


@pytest.fixture
def tokens(hub):
    admin = hub["admin"]
    admin.call("/api/mcp/admin", {"action": "enable"})
    code = admin.call("/api/mcp/admin", {"action": "issue", "name": "cloud-agent", "scopes": ["read", "code"]})[1]
    read = admin.call("/api/mcp/admin", {"action": "issue", "name": "reader"})[1]
    yield {"code": code["token"], "read": read["token"]}
    for t in (code, read):
        admin.call("/api/mcp/admin", {"action": "revoke", "id": t["record"]["id"]})
    admin.call("/api/mcp/admin", {"action": "disable"})


def test_code_api_requires_admin(hub):
    assert hub["user"].call("/api/code", {"action": "state"})[0] == 403
    assert hub["anon"].call("/api/code", {"action": "state"})[0] == 401
    st, r = hub["admin"].call("/api/code", {"action": "workspace_add", "path": "C:\\"})
    assert st == 400 and "широкая" in r["error"]


def test_read_token_does_not_see_code_tools(hub, tokens):
    body = json.loads(modern_body("tools/list"))
    names = lambda tok: [t["name"] for t in hub["anon"].call("/api/mcp", body, headers=modern_headers(tok, "tools/list"))[1]["result"]["tools"]]
    assert not any(n.startswith("code_") for n in names(tokens["read"]))
    assert "code_edit_file" in names(tokens["code"])
    body = json.loads(modern_body("tools/call", {"name": "code_workspaces", "arguments": {}}))
    st, r = hub["anon"].call("/api/mcp", body, headers=modern_headers(tokens["read"], "tools/call", "code_workspaces"))
    assert r["error"]["code"] == -32602                                       # для read-токена инструмента не существует


def test_cloud_agent_edits_runs_with_approval_and_human_merges(hub, tokens, project):
    admin, tok = hub["admin"], tokens["code"]
    st, r = admin.call("/api/code", {"action": "workspace_add", "path": str(project), "name": "calc"})
    assert st == 200, r
    ws_id = r["workspace"]["id"]
    try:
        err, data, _ = mcp(hub, tok, "code_workspaces")
        assert not err and data["workspaces"] == [{"id": ws_id, "name": "calc"}]           # путь наружу не отдаётся
        err, sess, _ = mcp(hub, tok, "code_session_create", workspace_id=ws_id, title="fix add")
        assert not err and sess["branch"].startswith("bf-agent/")
        sid = sess["id"]
        err, data, _ = mcp(hub, tok, "code_read_file", session_id=sid, path="calc.py")
        assert not err and "return a - b" in data["result"]
        err, _, text = mcp(hub, tok, "code_read_file", session_id=sid, path="../../secret.txt")
        assert err and ("недопустимый" in text or "за пределы" in text)
        err, data, _ = mcp(hub, tok, "code_edit_file", session_id=sid, path="calc.py", old="a - b", new="a + b")
        assert not err
        assert "a - b" in (project / "calc.py").read_text(encoding="utf-8")                # рабочий каталог пользователя не тронут
        err, data, _ = mcp(hub, tok, "code_git_diff", session_id=sid)
        assert "+    return a + b" in data["result"]
        err, data, _ = mcp(hub, tok, "code_find_files", session_id=sid, pattern="*.py")
        assert not err and data["result"].strip() == "calc.py"
        err, data, _ = mcp(hub, tok, "code_events", session_id=sid)
        assert not err and any(e.get("name") == "edit_file" and e.get("origin") == "mcp:cloud-agent" for e in data["events"])
        err, again, _ = mcp(hub, tok, "code_events", session_id=sid, after=data["cursor"])
        assert again["events"] == [] and again["cursor"] == data["cursor"]

        # команда ждёт человека; человек видит её в /api/code events и подтверждает
        out = {}
        cmd = "python -c \"import calc; assert calc.add(2, 3) == 5; print('tests-ok')\""
        t = threading.Thread(target=lambda: out.update(r=mcp(hub, tok, "code_run_command", session_id=sid, command=cmd)), daemon=True)
        t.start()
        pending = None
        for _ in range(100):
            ev = admin.call("/api/code", {"action": "events", "id": sid, "after": 0})[1]
            pending = next((e for e in ev["events"] if e.get("status") == "pending"), None)
            if pending:
                break
            time.sleep(0.2)
        assert pending and pending["origin"] == "mcp:cloud-agent"
        feed = admin.call("/api/terminal")[1]["events"]                         # та же команда видна в «Терминале» с кнопками
        mine = [e for e in feed if e.get("code_session") == sid]
        assert any(e["kind"] == "command" and e["status"] == "pending" and e["event_id"] == pending["id"] and "calc.add" in e["command"] for e in mine)
        assert any(e["kind"] == "code" and e["action"] == "edit_file" and e["ok"] for e in mine)
        assert hub["user"].call("/api/code", {"action": "approve", "id": sid, "event_id": pending["id"], "approve": True})[0] == 403
        assert admin.call("/api/code", {"action": "approve", "id": sid, "event_id": pending["id"], "approve": True})[0] == 200
        t.join(60)
        err, data, _ = out["r"]
        assert not err and "tests-ok" in data["result"] and "exit=0" in data["result"]

        err, data, _ = mcp(hub, tok, "code_commit", session_id=sid, message="fix add")
        assert not err and data["commit"]
        st, r = admin.call("/api/code", {"action": "merge", "id": sid})
        assert st == 200 and r["merged_into"] == "main"
        assert "return a + b" in (project / "calc.py").read_text(encoding="utf-8")

        events = admin.call("/api/security/audit", {"limit": 300})[1]["events"]
        names = {e["event"] for e in events}
        assert {"code_session", "code_edit", "code_run", "code_approve", "code_commit", "code_merge"} <= names
        assert tok not in json.dumps(events)
    finally:
        for s in admin.call("/api/code", {"action": "state"})[1]["sessions"]:
            admin.call("/api/code", {"action": "discard", "id": s["id"]})
        admin.call("/api/code", {"action": "workspace_remove", "ws_id": ws_id})


def test_folder_of_a_studio_project_cannot_leave_the_registry(hub, project):
    admin = hub["admin"]
    st, r = admin.call("/api/code", {"action": "workspace_add", "path": str(project), "name": "calc"})
    assert st == 200
    ws_id = r["workspace"]["id"]
    st, r = admin.call("/api/studio", {"action": "project_create", "name": "Калькулятор", "path": str(project)})
    assert st == 200 and r["project"]["ws_id"] == ws_id
    pid = r["project"]["id"]
    st, r = admin.call("/api/code", {"action": "workspace_remove", "ws_id": ws_id})
    assert st == 400 and "Калькулятор" in r["error"]
    assert any(w["id"] == ws_id for w in admin.call("/api/code", {"action": "state"})[1]["workspaces"])
    assert admin.call("/api/studio", {"action": "project_delete", "id": pid})[0] == 200
    assert admin.call("/api/code", {"action": "workspace_remove", "ws_id": ws_id})[0] == 200


def test_mcp_git_follows_the_same_rule(hub, tokens, project):
    """scope code: сводка идёт без карточки, патч ждёт человека; отказ приходит ошибкой, команда не исполняется."""
    tok, admin = tokens["code"], hub["admin"]
    ws_id = admin.call("/api/code", {"action": "workspace_add", "path": str(project), "name": "git"})[1]["workspace"]["id"]
    try:
        err, created, _ = mcp(hub, tok, "code_session_create", workspace_id=ws_id, title="git")
        assert not err
        sid = created["id"]

        err, data, _ = mcp(hub, tok, "code_run_command", session_id=sid, command="git log --oneline -1")
        assert not err and "init" in data["result"] and "exit=0" in data["result"]
        assert not [e for e in admin.call("/api/code", {"action": "events", "id": sid, "after": 0})[1]["events"] if e.get("status") == "pending"]

        out = {}
        t = threading.Thread(target=lambda: out.update(r=mcp(hub, tok, "code_run_command", session_id=sid, command="git log -p -1")), daemon=True)
        t.start()
        pending = None
        for _ in range(100):
            ev = admin.call("/api/code", {"action": "events", "id": sid, "after": 0})[1]
            pending = next((e for e in ev["events"] if e.get("status") == "pending"), None)
            if pending:
                break
            time.sleep(0.2)
        assert pending and pending["command"] == "git log -p -1"
        assert admin.call("/api/code", {"action": "approve", "id": sid, "event_id": pending["id"], "approve": False})[0] == 200
        t.join(30)
        err, _, text = out["r"]
        assert err and "отклонена" in text and "return a - b" not in text
    finally:
        for s in admin.call("/api/code", {"action": "state"})[1]["sessions"]:
            admin.call("/api/code", {"action": "discard", "id": s["id"]})
        admin.call("/api/code", {"action": "workspace_remove", "ws_id": ws_id})
