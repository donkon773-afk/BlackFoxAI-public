"""Isolated Shield pairing smoke for the PyInstaller sidecar (B24)."""

import json
import os
import socket
import subprocess
import time
import urllib.request
from pathlib import Path

import pytest

from conftest import ADMIN_PW, USER_PW, Client, TreeProc, _spawn, free_port, wait_port


ROOT = Path(__file__).resolve().parent.parent
# build/core.spec кладёт onefile в build/dist/; build/dist/core/ — прежнее место. Берём самую свежую сборку:
# старая сборка в core/ проверялась вместо новой, и исправление в исходнике казалось нерабочим (B22, 02.10)
EXE = max((p for p in (ROOT / "build" / "dist" / "blackfox-core.exe", ROOT / "build" / "dist" / "core" / "blackfox-core.exe") if p.exists()),
          key=lambda p: p.stat().st_mtime, default=ROOT / "build" / "dist" / "blackfox-core.exe")
CONTROL = {"X-Control-Token": "test-sidecar-control"}


def _second_loopback_ok():
    try:
        with socket.socket() as s:
            s.bind(("127.0.0.2", 0))
        return True
    except OSError:
        return False


def _stop_sidecar(node, control_port):
    """Ask a restarted frozen process to exit before stopping its launcher."""
    try:
        req = urllib.request.Request(
            f"http://127.0.0.1:{control_port}/control/shutdown",
            data=b"{}", headers=CONTROL, method="POST",
        )
        with urllib.request.urlopen(req, timeout=2):
            pass
    except OSError:
        pass
    try:
        node.wait(timeout=5)
    except subprocess.TimeoutExpired:
        node.kill()
        try:
            node.wait(timeout=5)
        except subprocess.TimeoutExpired:
            subprocess.Popen.kill(node)
            node.wait(timeout=5)


@pytest.mark.skipif(os.name != "nt" or not EXE.is_file(), reason="Windows sidecar not built")
def test_built_sidecar_pairs_over_shield(tmp_path):
    hub_data = tmp_path / "hub"
    node_data = tmp_path / "node"
    hub_data.mkdir()
    node_data.mkdir()
    hub_port, shield_port, agent_port, node_shield_port, control_port = (free_port() for _ in range(5))
    hub_env = {"BLACKFOX_DATA": str(hub_data)}
    if os.name == "nt":
        hub_env["USERNAME"] = "not-this-account"     # ACL ключей — по SID токена, а не по USERNAME (B22, critic 02.10)
    hub = _spawn(["hub_server.py", str(hub_port)], hub_env, hub_data / "hub.log")
    node = None
    try:
        assert wait_port(hub_port)
        base = f"http://127.0.0.1:{hub_port}"
        anon = Client(base)
        assert anon.call("/api/auth/setup", {"admin_password": ADMIN_PW, "user_password": USER_PW})[0] == 200
        admin = Client(base, cid="sidecar-admin")
        status, login = admin.call("/api/auth/login", {"password": ADMIN_PW, "role": "admin"})
        assert status == 200
        admin.token = login["token"]
        status, enabled = admin.call("/api/security/shield", {"action": "enable", "port": shield_port,
                                                                "node_port": node_shield_port})
        assert status == 200, enabled
        assert enabled["shield"]["running"], enabled
        pin = enabled["shield"]["pin"]
        env = dict(os.environ, BLACKFOX_DATA=str(node_data))
        if os.name == "nt":
            env["USERNAME"] = hub_env["USERNAME"]
        node = TreeProc(
            [str(EXE), "--mode", "node", "--hub", base, "--agent-port", str(agent_port),
             "--shield-port", str(node_shield_port), "--control", str(control_port),
             "--control-token", CONTROL["X-Control-Token"], "--data", str(node_data)],
            cwd=str(ROOT), env=env, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        assert wait_port(control_port), (node_data / "core.log").read_text(encoding="utf-8", errors="replace")
        control = Client(f"http://127.0.0.1:{control_port}")
        status, code = admin.call("/api/security/pair_code", {"minutes": 5})
        assert status == 200
        status, mismatch = control.call("/control/pair", {"hub_url": base, "code": code["code"],
                                                         "ca_pin": "0" * 24}, headers=CONTROL)
        assert status == 409 and mismatch.get("mitm_suspected")
        status, paired = control.call("/control/pair", {"hub_url": base, "code": code["code"],
                                                       "ca_pin": pin}, headers=CONTROL)
        assert status == 200 and paired.get("shield") and paired.get("restart")
        deadline = time.monotonic() + 25
        while time.monotonic() < deadline:
            try:
                status, state = control.call("/control/status", headers=CONTROL)
                if status == 200 and state.get("shield", {}).get("running"):
                    break
                if status == 200 and state.get("shield", {}).get("paired") and state["shield"].get("error"):
                    pytest.fail("sidecar restarted without Shield: " + state["shield"]["error"])
            except (OSError, json.JSONDecodeError):
                pass
            time.sleep(0.25)
        else:
            log = (node_data / "core.log").read_text(encoding="utf-8", errors="replace")
            pytest.fail("sidecar did not restart with Shield; recent log: " + log[-1000:])
        assert state["shield"]["paired"] and not state["shield"]["tofu"]
        assert state["hub_url"] == f"https://127.0.0.1:{shield_port}"
        assert wait_port(node_shield_port)
        assert control.call("/control/login", {"role": "admin", "password": ADMIN_PW}, headers=CONTROL)[0] == 200
    finally:
        if node is not None:
            _stop_sidecar(node, control_port)
        hub.kill()
        try:
            hub.wait(timeout=8)
        except subprocess.TimeoutExpired:
            subprocess.Popen.kill(hub)
            hub.wait(timeout=8)


@pytest.mark.skipif(os.name != "nt" or not EXE.is_file() or not _second_loopback_ok(),
                    reason="Windows sidecar or second loopback unavailable")
@pytest.mark.parametrize("credentials", ["corrupt", "missing"])
def test_paired_sidecar_does_not_expose_legacy_agent_if_shield_fails(tmp_path, credentials):
    """Bad or lost Shield certificates must not reopen the network agent."""
    data = tmp_path / "node"
    creds = data / "shield"
    creds.mkdir(parents=True)
    if credentials == "corrupt":
        for name in ("ca.crt", "node.crt", "node.key"):
            (creds / name).write_text("invalid test certificate", encoding="ascii")
    (creds / "node.json").write_text(json.dumps({"hub_url": "https://127.0.0.1:1",
                                                  "identity": "node:test"}), encoding="utf-8")
    (data / "node.json").write_text(json.dumps({"hub_url": "http://127.0.0.1:1",
                                                 "shield_url": "https://127.0.0.1:1",
                                                 "secret": "test-secret", "node_key": "test"}), encoding="utf-8")
    agent_port, shield_port, control_port = (free_port() for _ in range(3))
    node = TreeProc(
        [str(EXE), "--mode", "node", "--hub", "http://127.0.0.1:1",
         "--agent-port", str(agent_port), "--shield-port", str(shield_port),
         "--control", str(control_port), "--control-token", CONTROL["X-Control-Token"],
         "--data", str(data)],
        cwd=str(ROOT), creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    try:
        assert wait_port(control_port)
        control = Client(f"http://127.0.0.1:{control_port}")
        status, state = control.call("/control/status", headers=CONTROL)
        assert status == 200 and not state["shield"]["running"]
        if credentials == "corrupt":
            assert state["shield"]["paired"]
        with pytest.raises(OSError):
            socket.create_connection(("127.0.0.2", agent_port), timeout=1).close()
    finally:
        _stop_sidecar(node, control_port)
