"""Mac fixtures are simulated; no claim of a live Mac hardware test."""
import importlib.util
import os
import shutil
import subprocess
from pathlib import Path
from unittest.mock import patch

import pytest


@pytest.fixture
def agent():
    path = Path(__file__).resolve().parents[1] / "node_agent.py"
    spec = importlib.util.spec_from_file_location("mac_sensor_test_agent", path)
    module = importlib.util.module_from_spec(spec)
    with patch.dict(os.environ, {"BLACKFOX_NO_TELEMETRY": "1"}):
        spec.loader.exec_module(module)
    return module


SAMPLE = """CPU Power: 1234 mW
GPU Power: 250 mW
ANE Power: 0 mW
Combined Power (CPU + GPU + ANE): 1484 mW
E-Cluster HW active frequency: 972 MHz
P-Cluster 0 HW active frequency: 2400 MHz
GPU HW active frequency: 600 MHz
GPU HW active residency: 23.5% (600 MHz: 23.5%)
CPU die temperature: 48.5 C
GPU die temperature: 45 C
Fan 0: 1200 rpm
Current Thermal pressure: Nominal
"""


def test_parse_units_clusters_and_missing_sensors(agent):
    pm = agent.parse_mac_powermetrics(SAMPLE)
    assert pm["cpu"]["power_w"] == 1.234
    assert pm["cpu"]["temp_c"] == 48.5
    assert pm["cpu"]["clock_mhz"] == 2400
    assert len(pm["cpu"]["core_clocks"]) == 2
    assert pm["gpu"]["clock_mhz"] == 600
    assert pm["gpu"]["util_percent"] == 23.5
    assert agent.parse_mac_powermetrics("P0-Cluster HW active frequency: 3000 MHz")["cpu"]["clock_mhz"] == 3000
    assert pm["power"] == {"ane_w": 0, "soc_w": 1.484}
    assert pm["fans"] == [{"name": "Fan 0", "rpm": 1200}]
    assert pm["thermal_pressure"] == "Nominal"
    assert agent.parse_mac_powermetrics("CPU Power: 2.5 W")["cpu"] == {"power_w": 2.5}
    assert agent.parse_mac_powermetrics("CPU Power: -5 mW\nGPU Power: nan W\nCPU die temperature: 999 C")["cpu"] == {}
    assert agent.parse_mac_powermetrics("")["gpu"] == {}


@pytest.mark.parametrize("rc,status", [(0, "ok"), (1, "unavailable"), (124, "timeout"), (127, "unavailable")])
def test_sample_rights_failure_and_no_stale_values(agent, monkeypatch, rc, status):
    monkeypatch.setattr(agent, "SYSTEM", "Darwin")
    monkeypatch.setattr(agent, "IS_WIN", False)
    monkeypatch.setattr(agent, "cpu_brand", lambda: "Apple M5 Pro")
    monkeypatch.setattr(agent, "sample_ram", lambda: {"total_gb": 24})
    monkeypatch.setattr(agent, "nvidia_gpus_detailed", lambda: [])
    monkeypatch.setattr(agent, "apple_gpu", lambda: [{"name": "Apple GPU", "unified": True, "temp_c": 0, "power_w": 0}])
    calls = []

    def run(cmd, **kw):
        calls.append((cmd, kw))
        return (rc, SAMPLE if rc == 0 else "", "") if "powermetrics" in " ".join(cmd) else (1, "", "")

    monkeypatch.setattr(agent, "_run", run)
    sensor = agent.Sensors(start=False)
    result = sensor.sample()
    assert result["powermetrics_status"] == status
    cmd, kw = calls[-1]
    assert cmd == ["/usr/bin/sudo", "-k", "-n", "--"] + agent.MAC_POWER_COMMAND
    assert kw["timeout"] == 8 and kw["env"]["LC_ALL"] == "C"
    if rc == 0:
        assert result["cpu"]["power_measured"] is True
        assert result["power"]["gpu_w"] == .25
        assert result["power"]["estimated"] is True  # system total still an estimate
        assert result["gpus"][0]["temp_c"] == 45
        monkeypatch.setattr(agent, "_run", lambda *a, **kw: (1, "", ""))
        result = sensor.sample()
    assert result["cpu"]["power_measured"] is False
    assert "temp_c" not in result["cpu"]
    assert result["gpus"] == []
    assert "--enable-mac-telemetry" in " ".join(result["notes"])


def test_no_temperature_is_not_a_permissions_error(agent, monkeypatch):
    monkeypatch.setattr(agent, "SYSTEM", "Darwin")
    monkeypatch.setattr(agent, "IS_WIN", False)
    monkeypatch.setattr(agent, "nvidia_gpus_detailed", lambda: [])
    monkeypatch.setattr(agent, "cpu_brand", lambda: "Apple M5 Pro")
    monkeypatch.setattr(agent, "sample_ram", lambda: {"total_gb": 24})
    monkeypatch.setattr(agent.Sensors, "_mac_raw", lambda _: {"powermetrics_status": "ok", "powermetrics": agent.parse_mac_powermetrics("CPU Power: 0 mW")})
    result = agent.Sensors(start=False).sample()
    assert result["cpu"]["power_w"] == 0
    assert result["cpu"]["power_measured"] is True
    assert "не предоставила температуру" in result["notes"][0]
    assert "--enable-mac-telemetry" not in " ".join(result["notes"])


def test_setup_fixed_policy_and_revocation(agent, monkeypatch):
    monkeypatch.setattr(agent, "SYSTEM", "Darwin")
    monkeypatch.setattr(agent.os, "getuid", lambda: 501, raising=False)
    calls, rules = [], []

    def run(cmd, **kw):
        calls.append(cmd)
        if "visudo" in " ".join(cmd):
            rules.append(Path(cmd[-1]).read_text())

    monkeypatch.setattr(agent.subprocess, "run", run)
    monkeypatch.setattr(agent, "_run", lambda *a, **kw: (0, "", ""))
    agent.configure_mac_telemetry()
    assert rules == ["#501 ALL=(root) NOPASSWD: /usr/bin/powermetrics -n 1 -i 1000 -s all\n"]
    assert any(cmd[:3] == ["/usr/bin/sudo", "/usr/bin/install", "-o"] for cmd in calls)
    assert calls[-1][-1] == "/etc/sudoers.d/blackfox-powermetrics-501"
    agent.configure_mac_telemetry(False)
    assert calls[-1] == ["/usr/bin/sudo", "/bin/rm", "-f", "/etc/sudoers.d/blackfox-powermetrics-501"]
    monkeypatch.setattr(agent, "_run", lambda *a, **kw: (1, "", ""))
    with pytest.raises(RuntimeError, match="правило удалено"):
        agent.configure_mac_telemetry()
    assert calls[-1][1] == "/bin/rm"
    monkeypatch.setattr(agent.os, "getuid", lambda: 0)
    with pytest.raises(RuntimeError, match="без sudo"):
        agent.configure_mac_telemetry()


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for sensor UI check")
def test_mac_sensor_ui():
    script = r'''
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const ctx = vm.createContext({Telemetry:{}, esc:s=>String(s ?? '').replaceAll('<','&lt;')});
vm.runInContext(fs.readFileSync('web/sensors_view.js','utf8'), ctx);
const html = ctx.Telemetry.sensorsHtml({ts:1,source:'macos+powermetrics',
cpu:{power_w:1.234,power_measured:true,clock_source:'powermetrics',clock_mhz:2400,
core_clocks:[{name:'P0-Cluster',mhz:2400}]},
gpus:[{name:'Apple GPU',unified:true,clock_mhz:600,power_w:.25,mem_used_mb:8000,mem_total_mb:24576}],
power:{cpu_w:1.234,cpu_measured:true,gpu_w:.25,ane_w:0,soc_w:1.484,estimated:true,total_w_est:40},
thermal_pressure:'<Nominal>',fans:[]},'mac');
assert.match(html,/макс. кластер/);
assert.match(html,/частоты активных кластеров/);
assert.match(html,/600/);
assert.match(html,/единый пул/);
assert.match(html,/ANE/);
assert.match(html,/оценка/);
assert.match(html,/&lt;Nominal>/);
assert.doesNotMatch(html,/мощность CPU оценочная|нужен LibreHardwareMonitor|8000 \/ 24576/);
'''
    subprocess.run([shutil.which("node"), "-e", script], cwd=Path(__file__).resolve().parents[1], check=True)
