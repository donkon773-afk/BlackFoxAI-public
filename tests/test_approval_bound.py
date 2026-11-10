"""Bastion Э0b, M11: подтверждение команды «Агента ПК» даёт только супер-админ, и оно привязано к узлу и sha256 команды.

Подтверждение одной команды не пропускает изменённую команду или другой узел (409); admin не подтверждает (403).
Умолчание tools.gui_approve="auto" не меняется (решение владельца 02.11).
"""
import importlib.util
import threading
import time

import pytest

from _bastion import FakeNode, add_agent_node, audit, start_hub
from conftest import ROOT


@pytest.fixture(scope="module")
def hs(tmp_path_factory):
    import os
    data = tmp_path_factory.mktemp("approve_unit")
    old = os.environ.get("BLACKFOX_DATA")
    os.environ["BLACKFOX_DATA"] = str(data)
    try:
        spec = importlib.util.spec_from_file_location("approval_hub", ROOT / "hub_server.py")
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
    finally:
        os.environ.pop("BLACKFOX_DATA", None) if old is None else os.environ.__setitem__("BLACKFOX_DATA", old)
    return mod


def test_sha_binds_node_and_command(hs):
    a = hs.approval_sha("pc", "powershell", "Get-Date")
    assert a == hs.approval_sha("pc", "powershell", "Get-Date")
    assert a != hs.approval_sha("pc", "powershell", "Get-Date; calc")
    assert a != hs.approval_sha("laptop", "powershell", "Get-Date")
    assert a != hs.approval_sha("pc", "cmd", "Get-Date")


def test_runner_rejects_approval_for_other_command(hs):
    r = hs.TaskRunner()
    ev = threading.Event()
    r.pending["m1"] = {"event": ev, "decision": None, "thread_id": "t", "node": "pc", "sha": hs.approval_sha("pc", "powershell", "Get-Date")}
    assert r.approve("m1", True, by="x", sha=hs.approval_sha("pc", "powershell", "Remove-Item C:\\ -Recurse")) is None
    assert r.pending["m1"]["decision"] is None and not ev.is_set()
    assert r.approve("m1", True, by="x", sha=hs.approval_sha("pc", "powershell", "Get-Date")) is True
    assert ev.is_set() and r.pending["m1"]["approved_sha"] == r.pending["m1"]["sha"]
    assert r.approve("nope", True) is False


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "approve_hub")
    fake = FakeNode()
    try:
        hub["fake"] = fake
        hub["node"] = add_agent_node(hub["super"], fake, "approve node", exec_enabled=True)
        yield hub
    finally:
        fake.close()
        hub["proc"].kill()


def _pending_tool(sup, tid, timeout=30):
    t0 = time.time()
    while time.time() - t0 < timeout:
        st, r = sup.call("/api/threads/" + tid)
        m = next((m for m in r["thread"]["messages"] if m.get("role") == "tool" and m.get("status") == "pending" and m.get("approval_sha")), None)
        if m:
            return m
        time.sleep(0.2)
    raise AssertionError("команда не дошла до подтверждения")


def test_only_super_admin_approves_and_only_this_command(env):
    sup, key, fake = env["super"], env["node"], env["fake"]
    st, r = sup.call("/api/settings")
    assert r["settings"]["tools"]["gui_approve"] == "auto" and r["settings"]["tools"]["approve"] == "confirm"
    fake.replies[:] = ["Выполню.\n```run:powershell@%s\nWrite-Output bound-cmd\n```" % key, "Готово."]
    st, r = sup.call("/api/threads/create", {"title": "M11"})
    tid = r["thread"]["id"]
    st, r = sup.call("/api/execute", {"thread_id": tid, "prompt": "проверь", "mode": "single", "target_node": key, "tools": True})
    assert st == 200, r
    m = _pending_tool(sup, tid)
    assert m["approval_sha"] == _sha(key, "Write-Output bound-cmd")
    st, r = env["admin"].call("/api/tools/approve", {"call_id": m["id"], "approve": True, "sha256": m["approval_sha"]})
    assert st == 403, r
    st, r = sup.call("/api/tools/approve", {"call_id": m["id"], "approve": True, "sha256": _sha(key, "Write-Output другая")})
    assert st == 409, r
    assert "shell" not in fake.actions()
    st, r = sup.call("/api/tools/approve", {"call_id": m["id"], "approve": True, "sha256": m["approval_sha"]})
    assert st == 200, r
    for _ in range(100):
        if "shell" in fake.actions():
            break
        time.sleep(0.1)
    assert ("shell", {"shell": "powershell", "command": "Write-Output bound-cmd", "timeout": 120}) in fake.calls
    assert any(e["event"] == "tool_approval_mismatch" for e in audit(env))


def _sha(node, command):
    import hashlib
    body = "%s\n%s\n%s" % (node, "powershell", hashlib.sha256(command.encode("utf-8")).hexdigest())
    return hashlib.sha256(body.encode("utf-8")).hexdigest()
