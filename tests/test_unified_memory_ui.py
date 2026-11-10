"""Render shared-memory and discrete-GPU telemetry without inventing VRAM."""
import re
import shutil
import subprocess
from pathlib import Path

import pytest


@pytest.mark.skipif(not shutil.which("node"), reason="Node required for frontend regression")
def test_shared_memory_telemetry_rendering():
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const elements = new Map(), cards = new Map();
const grid = {
  querySelectorAll: () => [...cards.values()],
  querySelector: selector => cards.get(selector.match(/data-node="(.*?)"/)[1]),
  appendChild: card => cards.set(card.dataset.node, card),
};
elements.set('telGrid', grid);
const ctx = vm.createContext({
  $: id => { if (!elements.has(id)) elements.set(id, {}); return elements.get(id); },
  document: {createElement: () => ({dataset:{}, style:{setProperty(){}}, querySelectorAll:()=>[], querySelector:()=>null})},
  esc: s => String(s ?? ''), fmtTime: s => s, spark(){},
  State: {nodes:{mac:{key:'mac', name:'MacBook', color:'#fff', endpoint:'http://example.invalid'}},
    nodeList(){return Object.values(this.nodes);}},
});
vm.runInContext(fs.readFileSync('web/views.js', 'utf8'), ctx);
const telemetry = vm.runInContext('Telemetry', ctx);
const mac = {online:true, platform:'Darwin', cpu:{name:'Apple M5 Pro', percent:4},
  ram:{used_gb:22, total_gb:24, percent:92},
  gpus:[{name:'Apple M5 Pro GPU', unified:true, util_percent:45,
    mem_used_mb:8000, mem_total_mb:24576, mem_percent:32.6}],
  history:{ram:[90,92], vram:[31,32.6]}};
ctx.State.telemetry = {host:mac, nodes:{mac}};
telemetry.render();
let html = cards.get('mac').innerHTML;
assert.match(html, /22 \/ 24 GiB/);
assert.match(html, /Общая память CPU \+ GPU/);
assert.match(html, /Подкачка/);
assert.match(html, /агент не передаёт измерение swap/);
assert.match(html, /Счётчик драйвера GPU: 8000 MiB/);
assert.doesNotMatch(html, /8000 \/ 24576|32\.6%|id="vram_mac"|class="bar err"/);
assert.doesNotMatch(elements.get('hostStats').innerHTML, /8000\/24576|0°C/);
assert.match(html, /давление: нет данных/);
assert.match(html, /class="bar neutral"/);
mac.ram.pressure = {status:'normal'};
telemetry.render();
assert.match(cards.get('mac').innerHTML, /class="bar ok"/); // even at 92% occupied
assert.match(cards.get('mac').innerHTML, /давление нормальное/);
mac.ram.percent = 20;
mac.ram.pressure = {status:'critical'};
telemetry.render();
assert.match(cards.get('mac').innerHTML, /class="bar err"/); // low occupancy cannot hide pressure
mac.ram.pressure = {status:'warning'};
telemetry.render();
assert.match(cards.get('mac').innerHTML, /class="bar warn"/);
mac.ram.pressure = null;
mac.ram.swap = {used_bytes:3 * 1024 ** 3, total_bytes:4 * 1024 ** 3};
telemetry.render();
html = cards.get('mac').innerHTML;
assert.match(html, /3\.00 GiB \/ 4\.00 GiB/);
assert.match(html, /занято \/ выделено системой/);
assert.match(html, /width:75%/);
mac.ram.swap = {used_bytes:0, total_bytes:0};
telemetry.render();
assert.match(cards.get('mac').innerHTML, /0 MiB \/ 0 MiB/);
assert.match(cards.get('mac').innerHTML, /подкачка не выделена/);
mac.ram.swap = null;
telemetry.render();
assert.match(cards.get('mac').innerHTML, /агент не передаёт измерение swap/);
mac.gpus[0].mem_used_mb = 0; // old agent: missing counter also becomes zero
telemetry.render();
assert.match(cards.get('mac').innerHTML, /Счётчик драйвера GPU: нет данных/);
mac.gpus = []; // ioreg unavailable: CPU identity still establishes shared memory
telemetry.render();
assert.match(cards.get('mac').innerHTML, /Общая память CPU \+ GPU/);
mac.platform = 'Windows'; mac.cpu.name = 'Intel CPU';
mac.gpus = [{name:'NVIDIA RTX 3060', util_percent:45, mem_used_mb:8000,
  mem_total_mb:12288, mem_percent:65.1}];
telemetry.render();
html = cards.get('mac').innerHTML;
assert.match(html, /ОЗУ/);
assert.match(html, /VRAM/);
assert.match(html, /8000 \/ 12288 MB/);
assert.match(html, /id="vram_mac"/);
assert.doesNotMatch(html, /Общая память CPU \+ GPU|Счётчик драйвера GPU/);
assert.match(html, /Подкачка/);
mac.ram.swap = {used_bytes:1024 ** 3, total_bytes:8 * 1024 ** 3};
telemetry.render();
assert.match(cards.get('mac').innerHTML, /1\.00 GiB \/ 8\.00 GiB/);
assert.match(cards.get('mac').innerHTML, /width:12\.5%/);
mac.platform = 'Linux';
telemetry.render();
assert.match(cards.get('mac').innerHTML, /1\.00 GiB \/ 8\.00 GiB/);
"""
    result = subprocess.run([shutil.which("node"), "-e", script],
                            cwd=Path(__file__).resolve().parent.parent,
                            capture_output=True, text=True, encoding="utf-8", timeout=15)
    assert result.returncode == 0, result.stderr


def test_isolated_hub_serves_unified_memory_ui(hub):
    client = hub["admin"]
    status, page = client.call("/", raw=True)
    assert status == 200
    assert re.search(rb'/views\.js\?v=\d+"', page)       # номер версии меняется при каждой правке views.js
    status, script = client.call("/views.js", raw=True)
    assert status == 200
    assert "Общая память CPU + GPU".encode() in script


def test_isolated_hub_preserves_remote_swap(hub):
    import http.server
    import json
    import threading
    import time

    swap = {"used_bytes": 1024 ** 3, "total_bytes": 4 * 1024 ** 3,
            "percent": 25, "source": "test swap"}

    class Agent(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_GET(self):
            payload = json.dumps({"platform": "Linux", "cpu": {"percent": 1},
                                  "ram": {"percent": 10, "total_gb": 32, "swap": swap}}).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Agent)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    client, key = hub["admin"], None
    try:
        status, result = client.call("/api/node/add", {"name": "Swap fixture", "endpoint": "http://127.0.0.1:1",
            "agent_url": f"http://127.0.0.1:{server.server_port}"})
        assert status == 200, result
        key = result["key"]
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            status, result = client.call("/api/telemetry")
            entry = result.get("nodes", {}).get(key, {})
            if (entry.get("ram") or {}).get("swap") == swap:
                break
            time.sleep(0.2)
        else:
            pytest.fail("remote ram.swap was lost by hub telemetry")
    finally:
        if key:
            client.call("/api/node/delete", {"node_key": key})
        server.shutdown()
        server.server_close()
