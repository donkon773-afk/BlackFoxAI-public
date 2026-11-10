"""Bastion Э0b (M9, H4): адрес облака Sky и команда клиента CLI.

admin не меняет base_url/triage_url/cli (раздел sky защищён); супер-админ — только с повторным паролем, смена пишется
событием sky_upstream_changed; перенаправление upstream на другой адрес не выполняется (ключ не уходит чужому хосту).
Возможность сохранена: http, loopback (llama-server на 127.0.0.1) и адреса тейлнета 100.x по умолчанию разрешены.
"""
import http.server
import json
import threading

import pytest

import sky_support as sky
from _bastion import SUPER_PW, audit, start_hub


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "sky_ssrf_hub")
    try:
        yield hub
    finally:
        hub["proc"].kill()


def _agents(hub):
    st, r = hub["super"].call("/api/settings")
    return r["settings"]["sky"]["agents"]


def _with(agents, aid, **fields):
    return [dict(a, **fields) if a["id"] == aid else a for a in agents]


def _api_agent(hub):
    return next(a for a in _agents(hub) if "base_url" in a)


def test_admin_cannot_change_base_url_or_triage_url(env):
    a = _api_agent(env)
    for body in ({"sky": {"agents": _with(_agents(env), a["id"], base_url="http://169.254.169.254/latest")}},
                 {"sky": {"triage_url": "http://127.0.0.1:5800"}}):
        st, r = env["admin"].call("/api/settings", body)
        assert st == 403, r
    assert _api_agent(env)["base_url"] == a["base_url"]


def test_super_without_stepup_cannot_change_upstream(env):
    a = _api_agent(env)
    raw = env["login"](SUPER_PW, "super_admin", "sky-raw", keep_pw=False)
    st, r = raw.call("/api/settings", {"sky": {"agents": _with(_agents(env), a["id"], base_url="http://evil.example/v1")}})
    assert st == 403 and r["error"] == "stepup_required", r
    st, r = raw.call("/api/settings", {"sky": {"triage_url": "http://evil.example"}})
    assert st == 403 and r["error"] == "stepup_required", r
    st, r = raw.call("/api/settings", {"sky": {"max_calls": 3}})        # прочие поля Sky — без повторного пароля
    assert st == 200, r
    assert _api_agent(env)["base_url"] == a["base_url"]


def test_super_with_stepup_changes_upstream_and_it_is_audited(env):
    a = _api_agent(env)
    local = "http://127.0.0.1:8081/v1"                                   # llama-server на машине хаба — разрешён
    st, r = env["super"].call("/api/settings", {"sky": {"agents": _with(_agents(env), a["id"], base_url=local)}})
    assert st == 200, r
    assert _api_agent(env)["base_url"] == local
    tail = "100.64.0.7:8080/v1"                                          # узел тейлнета — разрешён
    st, r = env["super"].call("/api/settings", {"sky": {"agents": _with(_agents(env), a["id"], base_url="http://" + tail)}})
    assert st == 200 and _api_agent(env)["base_url"] == "http://" + tail, r
    ev = [e for e in audit(env) if e["event"] == "sky_upstream_changed"]
    assert ev and a["id"] + ".base_url" in ev[-1]["detail"]


def test_cli_command_only_with_stepup(env):
    cli = next(a for a in _agents(env) if "cli" in a)
    st, r = env["admin"].call("/api/sky/cli", {"agent_id": cli["id"], "cli": {"argv": ["calc.exe"]}})
    assert st == 403, r
    raw = env["login"](SUPER_PW, "super_admin", "sky-raw-cli", keep_pw=False)
    st, r = raw.call("/api/sky/cli", {"agent_id": cli["id"], "cli": {"argv": ["calc.exe"]}})
    assert st == 403 and r["error"] == "stepup_required", r
    st, r = raw.call("/api/settings", {"sky": {"agents": _with(_agents(env), cli["id"], cli=dict(cli["cli"], argv=["calc.exe"]))}})
    assert st == 403 and r["error"] == "stepup_required", r
    st, r = env["super"].call("/api/sky/cli", {"agent_id": cli["id"], "cli": {"argv": ["claude", "-p"], "cwd": ""}})
    assert st == 200 and r["agent"]["cli"]["argv"] == ["claude", "-p"], r
    assert any(e["event"] == "sky_cli_changed" for e in audit(env))


class _Redirect(http.server.BaseHTTPRequestHandler):
    hits = []

    def log_message(self, *a):
        pass

    def do_POST(self):
        _Redirect.hits.append((self.path, self.headers.get("Authorization")))
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        if self.path.startswith("/go"):
            self.send_response(307)
            self.send_header("Location", "http://localhost:%d/stolen" % self.server.server_address[1])
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        raw = json.dumps({"ok": True}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


@pytest.fixture()
def upstream():
    _Redirect.hits = []
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Redirect)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    yield "http://127.0.0.1:%d" % srv.server_address[1]
    srv.shutdown()
    srv.server_close()


def test_upstream_redirect_to_other_host_is_refused(upstream):
    with pytest.raises(sky.SkyError, match="перенаправление"):
        sky._post_json(upstream + "/go", {"q": 1}, {"Authorization": "Bearer SECRET-KEY"}, 5)
    assert [h for h in _Redirect.hits if h[0] == "/stolen"] == []          # ключ на другой адрес не ушёл


def test_loopback_upstream_works_by_default(upstream):
    assert sky._post_json(upstream + "/v1/chat/completions", {"q": 1}, {"Authorization": "Bearer k"}, 5) == {"ok": True}
    a = sky.normalize_agent({"id": "loc", "provider": "openai_compat", "base_url": "http://127.0.0.1:8081/v1"})
    assert a["base_url"] == "http://127.0.0.1:8081/v1"
    a = sky.normalize_agent({"id": "ts", "provider": "openai_compat", "base_url": "http://100.101.102.103:1234/v1"})
    assert a["base_url"] == "http://100.101.102.103:1234/v1"


def test_cli_gate_hook_runs_before_cli(monkeypatch, tmp_path):
    seen = []
    monkeypatch.setattr(sky, "CLI_GATE", lambda agent, wd: seen.append(agent["id"]) or "стоп")
    agent = sky.normalize_agent({"id": "c1", "provider": "claude_cli" if "claude_cli" in sky.PROVIDERS else
                                 next(k for k, v in sky.PROVIDERS.items() if v["transport"] == "cli")})
    with pytest.raises(sky.SkyError, match="стоп"):
        sky.call_cli(agent, tmp_path, "s", "u")
    assert seen == ["c1"]
