"""Ревью Э0: прокси /lab/ — те же контуры, что у /api/* (H2, L7), без настоящей NeuroLaB.

На месте площадки — заглушка: записывает, какие запросы до неё дошли. Обходы отвергнуты:
* «простой» запрос чужой страницы (Origin чужой, text/plain) на /lab/api/runs — 403/415, до площадки не доходит;
* при kill-switch прогон на площадке — 423;
* super_admin без повторного пароля — 403 stepup_required.
Возможность сохранена: супер-админ с паролем запускает прогон, admin читает доску.
"""
import http.client
import http.server
import json
import threading

import pytest

from _bastion import SUPER_PW, audit, start_hub


class FakeLab:
    def __init__(self):
        self.calls = []
        fake = self

        class H(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def _send(self, obj, code=200):
                raw = json.dumps(obj).encode()
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def do_GET(self):
                fake.calls.append(("GET", self.path, self.headers.get("X-Synapse-Role")))
                return self._send([{"id": "T-1"}] if self.path.startswith("/api/tasks") else {"ok": True})

            def do_POST(self):
                n = int(self.headers.get("Content-Length") or 0)
                self.rfile.read(n)
                fake.calls.append(("POST", self.path, self.headers.get("X-Synapse-Role")))
                return self._send({"run": {"status": "started"}}, 201)

        self.srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.url = "http://127.0.0.1:%d" % self.srv.server_address[1]

    def runs(self):
        return [c for c in self.calls if c[0] == "POST" and c[1].startswith("/api/runs")]

    def close(self):
        self.srv.shutdown()
        self.srv.server_close()


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    hub = start_hub(tmp_path_factory, "lab_gate_hub")
    lab = FakeLab()
    kdir = tmp_path_factory.mktemp("labkey")
    try:
        sup = hub["super"]
        st, r = sup.call("/api/security/synapse", {"action": "configure", "upstream": lab.url, "key_file": str(kdir / "synapse.key")})
        assert st == 200, r
        st, r = sup.call("/api/security/synapse", {"action": "enable"})
        assert st == 200, r
        hub["lab"] = lab
        yield hub
    finally:
        lab.close()
        hub["proc"].kill()


def raw(env, method, path, body=None, headers=None):
    c = http.client.HTTPConnection("127.0.0.1", env["port"], timeout=15)
    try:
        c.request(method, path, body=body, headers=headers or {})
        r = c.getresponse()
        return r.status, r.read()
    finally:
        c.close()


RUN = {"agent": "claude", "task_id": "T-1"}


def test_lab_csrf_simple_request_is_rejected(env):
    lab, tok = env["lab"], env["super"].token
    before = len(lab.runs())
    body = json.dumps(RUN).encode()
    st, data = raw(env, "POST", "/lab/api/runs", body, {"Origin": "http://evil.example", "Content-Type": "text/plain", "X-BF-Auth": tok})
    assert st == 403, data
    st, data = raw(env, "POST", "/lab/api/runs", body, {"Content-Type": "text/plain", "X-BF-Auth": tok})
    assert st == 415, data
    st, data = raw(env, "POST", "/lab/api/runs", body, {"Content-Type": "application/x-www-form-urlencoded", "X-BF-Auth": tok})
    assert st == 415, data
    assert len(lab.runs()) == before, "до площадки не дошло"
    assert any(e["event"] == "origin_denied" for e in audit(env))


def test_lab_exec_needs_stepup(env):
    lab = env["lab"]
    before = len(lab.runs())
    st, r = env["super_raw"].call("/lab/api/runs", RUN)
    assert st == 403 and r["error"] == "stepup_required", r
    assert "хабе" in r["message"]
    assert "🔐 Подтвердить пароль" in r["message"] and "повторите" in r["message"], r     # площадка окна пароля не открывает (C8)
    assert len(lab.runs()) == before
    # пароль подтверждён заранее (кнопка в хабе) — тот же запрос проходит гейт
    assert env["super_raw"].call("/api/auth/stepup", {"password": SUPER_PW})[0] == 200
    st, r = env["super_raw"].call("/lab/api/runs", RUN)
    assert st == 201 and r.get("error") != "stepup_required", (st, r)


def test_lab_exec_halted_is_423(env):
    lab, sup = env["lab"], env["super"]
    st, r = env["super_raw"].call("/api/security/halt", {"reason": "тест лаборатории"})
    assert st == 200, r
    try:
        before = len(lab.runs())
        st, r = sup.call("/lab/api/runs", RUN)
        assert st == 423 and r["error"] == "halted", r
        assert len(lab.runs()) == before
        # чтение доски kill-switch не останавливает
        assert env["admin"].call("/lab/api/tasks")[0] == 200
    finally:
        assert sup.call("/api/security/resume", {})[0] == 200
    assert any(e["event"] == "danger_exec" and "synapse_lab" in e.get("detail", "") and "423" in e.get("detail", "") for e in audit(env))


def test_lab_exec_kept_for_super_admin_with_password(env):
    """Возможность сохранена: супер-админ со step-up запускает прогон на площадке, событие danger_exec пишется."""
    lab = env["lab"]
    before = len(lab.runs())
    st, r = env["super"].call("/lab/api/runs", RUN)
    assert st == 201, r
    assert len(lab.runs()) == before + 1 and lab.runs()[-1][2] == "super_admin"
    assert any(e["event"] == "danger_exec" and "synapse_lab" in e.get("detail", "") and "запущено" in e.get("detail", "") for e in audit(env))
    # admin исполнять на площадке не может (матрица ролей), читать — может
    assert env["admin"].call("/lab/api/runs", RUN)[0] == 403
    assert env["admin"].call("/lab/api/tasks")[0] == 200
