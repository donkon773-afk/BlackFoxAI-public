import shutil
import subprocess
from pathlib import Path

import pytest


@pytest.mark.skipif(not shutil.which('node'), reason='Node needed')
def test_swap_dynamics_use_distinct_timed_measurements():
    script = r"""
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const ctx = vm.createContext({esc:x=>x});
vm.runInContext(fs.readFileSync('web/views.js','utf8'),ctx);
const t = vm.runInContext('Telemetry',ctx), mb = 1024 ** 2;
const d = {platform:'Darwin', online:true, ts:100,
  ram:{swap:{used_bytes:100*mb,total_bytes:1000*mb}}};
let s = t.observeSwap('mac',d);
assert.equal(s.rate,null);
d.ts=103; d.ram.swap.used_bytes=106*mb;
s=t.observeSwap('mac',d);
assert.equal(s.rate,120); // six MiB in three seconds, not a fixed polling interval
assert.match(t.swapMetric(d.ram,'mac',d), /↑ \+120\.0 MiB\/мин/);
assert.match(t.swapMetric(d.ram,'mac',d), /id="swap_mac"/);
assert.equal(s.points.length,2); // repeated render is not another observation
d.ts=109; d.ram.swap.used_bytes=100*mb;
s=t.observeSwap('mac',d);
assert.equal(s.rate,-60);
assert.match(t.swapMetric(d.ram,'mac',d), /↓ −60\.0 MiB\/мин/);
d.ts=110;
assert.equal(t.observeSwap('mac',d).rate,0);
d.ts=140; // tab inactive / sampling gap
assert.equal(t.observeSwap('mac',d).rate,null);
assert.equal(t.swapHistory.get('mac').points.length,1);
d.ram.swap=null;
assert.equal(t.observeSwap('mac',d),null);
assert.equal(t.swapHistory.has('mac'),false);
d.ram.swap={used_bytes:0,total_bytes:0};
d.ts=141;
assert.equal(t.observeSwap('mac',d).rate,null);
d.ts=142;
assert.equal(t.observeSwap('mac',d).rate,0);
d.online=false;
assert.equal(t.observeSwap('mac',d),null);
d.online=true;
for (let i=0;i<130;i++) {d.ts=200+i;t.observeSwap('mac',d);}
assert.equal(t.swapHistory.get('mac').points.length,80);
d.agent_build='updated';
assert.equal(t.observeSwap('mac',d).rate,null);
assert.doesNotMatch(t.swapMetric(d.ram,'windows',{...d,platform:'Windows'}), /MiB\/мин/);
"""
    result = subprocess.run([shutil.which('node'), '-e', script], cwd=Path(__file__).resolve().parent.parent,
        capture_output=True, text=True, encoding='utf-8', timeout=15)
    assert result.returncode == 0, result.stderr
