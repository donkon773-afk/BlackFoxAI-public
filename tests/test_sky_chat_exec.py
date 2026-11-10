"""Ревью Э0: Sky из чата не запускает клиент CLI на машине хаба от имени admin (ADR §5.2).

Агент CLI — python-скрипт, который пишет файл-маркер (настоящий облачный клиент не вызывается).
* обход отвергнут: admin с галочкой Sky, модель отвечает блоком ```sky``` — маркера нет, в чате отказ по роли;
* super_admin без повторного пароля и с галочкой Sky — 403 stepup_required, задача не стартует;
* возможность сохранена: super_admin с паролем — клиент CLI запущен, ответ пришёл в чат.
"""
import sys
import time
import uuid

import pytest

from _bastion import FakeNode, add_agent_node, start_hub


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "sky_chat_hub")
    node = FakeNode()
    try:
        sup = hub["super"]
        hub["node"], hub["nk"] = node, add_agent_node(sup, node, "sky chat node")
        hub["tmp"] = tmp_path_factory.mktemp("sky_chat_tmp")
        st, r = sup.call("/api/settings")
        cli = next(a for a in r["settings"]["sky"]["agents"] if a.get("provider") == "cli")
        agents = [dict(a, enabled=a["id"] == cli["id"]) for a in r["settings"]["sky"]["agents"]]
        assert sup.call("/api/settings", {"sky": {"enabled": True, "who": "admin", "approve": "auto", "trigger": "toggle",
                                                  "agents": agents}})[0] == 200
        hub["cli"] = cli["id"]
        yield hub
    finally:
        node.close()
        hub["proc"].kill()


def set_marker_cli(env, marker):
    argv = [sys.executable, "-c", "import sys, pathlib; sys.stdin.read(); pathlib.Path(%r).write_text('x'); print('sky-cli-ok')" % str(marker)]
    st, r = env["super"].call("/api/sky/cli", {"agent_id": env["cli"], "cli": {"argv": argv, "cwd": str(env["tmp"])}})
    assert st == 200 and r["agent"]["cli"]["argv"] == argv, r


def wait_sky_msg(who, tid, timeout=60):
    t0 = time.time()
    while time.time() - t0 < timeout:
        st, r = who.call("/api/threads/" + tid)
        msg = next((m for m in r["thread"]["messages"] if m.get("role") == "sky" and m.get("status") == "done"), None)
        if msg:
            return msg
        time.sleep(0.2)
    raise AssertionError("нет ответа Sky в чате")


def chat(env, who, marker_name):
    env["node"].replies[:] = ["```sky@%s\nпосчитай %s\n```" % (env["cli"], marker_name), "Готово."]
    st, r = who.call("/api/threads/create", {"title": "sky " + marker_name})
    assert st == 200, r
    tid = r["thread"]["id"]
    st, r = who.call("/api/execute", {"thread_id": tid, "prompt": "спроси облако", "mode": "single", "target_node": env["nk"], "sky": True})
    return st, r, tid


def test_admin_sky_chat_does_not_run_cli(env):
    marker = env["tmp"] / ("admin-" + uuid.uuid4().hex[:6])
    set_marker_cli(env, marker)
    st, r, tid = chat(env, env["admin"], marker.name)
    assert st == 200, r                                   # чат у admin не пропал
    msg = wait_sky_msg(env["admin"], tid)
    assert not msg.get("ok") and "супер-админ" in (msg.get("error") or ""), msg
    time.sleep(0.5)
    assert not marker.exists(), "клиент CLI запущен от имени admin"


def test_super_admin_without_password_is_403(env):
    marker = env["tmp"] / ("raw-" + uuid.uuid4().hex[:6])
    set_marker_cli(env, marker)
    st, r, _ = chat(env, env["super_raw"], marker.name)
    assert st == 403 and r["error"] == "stepup_required", r
    assert not marker.exists()


def test_super_admin_sky_cli_kept(env):
    """Возможность сохранена: супер-админ с паролем зовёт клиента CLI из чата."""
    marker = env["tmp"] / ("sup-" + uuid.uuid4().hex[:6])
    set_marker_cli(env, marker)
    st, r, tid = chat(env, env["super"], marker.name)
    assert st == 200, r
    msg = wait_sky_msg(env["super"], tid)
    assert msg.get("ok") and "sky-cli-ok" in msg.get("content", ""), msg
    assert marker.exists()
