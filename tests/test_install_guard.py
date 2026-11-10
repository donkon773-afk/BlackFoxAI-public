"""Защита от установки агента не на ту машину (инцидент 25.09.2026).

Модель в чате («Агент ПК») выполнила команду установщика с ключом, выпущенным для
ноутбука, на машине самого хаба: ключ сгорел, на хабе встал второй агент на тот же
порт, в хабе появился узел-дубликат. Теперь:
  * установщик, запрошенный с машины хаба по её сетевому адресу, отдаёт отказ и ключ не тратит;
  * хаб не регистрирует сам себя узлом (парный код не тратится);
  * «Агент ПК» не выполняет команды установки агента даже с подтверждением.
Сетевой адрес этой машины — её собственный LAN/Tailscale IP; изолированный хаб фикстуры слушает 0.0.0.0.
"""
import os
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from conftest import Client  # noqa: E402
import node_agent  # noqa: E402

SELF_IPS = [ip for ip in node_agent.local_ips() if not ip.startswith("127.") and ":" not in ip]


@pytest.fixture()
def via_self_ip(hub):
    if not SELF_IPS:
        pytest.skip("у машины нет сетевого IPv4-адреса")
    return Client(f"http://{SELF_IPS[0]}:{hub['port']}", cid="self-ip")


def test_installer_on_hub_machine_refused_and_key_kept(hub, via_self_ip):
    st, r = hub["admin"].call("/api/security/install_token", {"action": "issue"})
    tok = r["token"]
    st, body = via_self_ip.call("/install-agent.ps1", headers={"X-Install-Token": tok}, raw=True)
    assert st == 409, body
    assert "машине самого хаба" in body.decode("utf-8-sig") and "НЕ израсходован" in body.decode("utf-8-sig")
    st, body = hub["anon"].call("/install-agent.ps1", headers={"X-Install-Token": tok}, raw=True)
    assert st == 200 and b"node_agent" in body, "ключ остался действующим для настоящего узла"


def test_hub_does_not_pair_with_itself(hub, via_self_ip):
    st, r = hub["admin"].call("/api/security/pair_code", {})
    code = r["code"]
    st, p = via_self_ip.call("/api/node/pair", {"code": code, "hostname": "HUB-ITSELF", "agent_port": 8766})
    assert st == 409 and "машина самого хаба" in p["error"]
    st, s = hub["admin"].call("/api/state")
    assert not any(n["name"] == "HUB-ITSELF" for n in s["nodes"].values())
    st, p = hub["anon"].call("/api/node/pair", {"code": code, "hostname": "real-node", "agent_port": 8766})
    assert st == 200, "код не израсходован отказом"
    hub["admin"].call("/api/node/delete", {"node_key": p["key"]})


def test_pc_agent_refuses_agent_install_commands():
    os.environ.setdefault("BLACKFOX_DATA", str(ROOT / "tests" / "_tmpdata"))
    import hub_server as hs
    for cmd in ('$h=@{\'X-Install-Token\'=\'abc\'}; irm -Headers $h "https://hub:8765/install-agent.ps1?port=8766" | iex',
                'curl -fsSL -H "X-Install-Token: x" https://hub:8765/install-agent.sh | sh',
                'Copy-Item new.py "$env:LOCALAPPDATA\\BlackFoxAgent\\node_agent.py"'):
        assert hs.tool_block_reason(cmd), cmd
    for cmd in ("Get-CimInstance Win32_LogicalDisk", "nvidia-smi", "Get-Content install-notes.txt"):
        assert hs.tool_block_reason(cmd) == "", cmd
    assert "Установить агент" in hs.tools_system_prompt()


@pytest.mark.skipif(os.name != "nt", reason="нужен Windows PowerShell")
def test_installer_failure_hint_hides_secret():
    """B26 critic 02.10: при неудачном запуске агента установщик печатал команду с --secret кластера."""
    import re
    import subprocess

    import hub_server
    [line] = [l.strip() for l in hub_server.INSTALL_PS1.splitlines() if "Команда агента" in l]
    line = line.replace("; return", "")
    for flag in ("--secret", "--token"):
        ps = f'$py = "C:\py\python.exe"; $agentArgs = "`"C:\a\node_agent.py`" 8765 {flag} S3CR3T-VALUE"; {line}'
        out = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command", ps],
                             capture_output=True, timeout=60).stdout.decode("utf-8", "replace")
        assert "S3CR3T-VALUE" not in out and re.search(flag + r" \*\*\*", out), out
