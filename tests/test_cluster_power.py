import shutil
import subprocess
from pathlib import Path

import pytest


@pytest.mark.skipif(not shutil.which('node'), reason='Node needed')
def test_cluster_power_deduplicates_devices_and_reports_missing_data():
    script = r"""
const fs=require('node:fs'),vm=require('node:vm'),assert=require('node:assert/strict');
const ctx=vm.createContext({URL});vm.runInContext(fs.readFileSync('web/power.js','utf8'),ctx);
const c=vm.runInContext('ClusterPower',ctx), now=1000;
const device=(power,gpus=[],source='agent',url='http://mac:8766')=>({online:true,source,net:{agent_url:url},
  sensors:{ts:now,power,gpus}});
const pc={cpu_w:50,cpu_measured:true,ram_w_est:10,platform_w_est:20,gpu_w:140,total_w_est:220};
const host=device(pc,[{index:0,power_w:100},{index:1,power_w:40}],'local');
const scoped=g=>device({...pc,gpu_w:g.power_w,total_w_est:80+g.power_w,shared_host:true},[g],'local');
const mac=device({cpu_w:5,cpu_measured:true,gpu_w:3,ram_w_est:4,platform_w_est:10,total_w_est:22,ane_w:2,soc_w:10});
let nodes={pc:{name:'PC'},otherGpu:{name:'Other GPU'},mac:{name:'Mac'},macAlias:{name:'Mac alias'}};
let T={host,nodes:{pc:scoped(host.sensors.gpus[0]),otherGpu:scoped(host.sensors.gpus[1]),mac,macAlias:mac}};
let r=c.aggregate(T,nodes,now);
assert.equal(r.total,244); // 220 PC + 24 Mac, not PC CPU twice or Mac twice
assert.equal(r.measured,200); // PC 50+140, Mac SoC10
assert.equal(r.included,2);assert.equal(r.devices,2);
T.host={};r=c.aggregate(T,nodes,now);assert.equal(r.total,244); // merge GPU-scoped views
T.nodes.pc=scoped(host.sensors.gpus[0]);T.nodes.otherGpu=scoped(host.sensors.gpus[0]);
r=c.aggregate(T,nodes,now);assert.equal(r.total,204); // overlapping GPU counted once
T.nodes.mac={...mac,online:false};T.nodes.macAlias={...mac,online:false};
r=c.aggregate(T,nodes,now);assert.equal(r.total,180);assert.equal(r.missing.length,1);
T.nodes.pc.sensors.ts=now-31;T.nodes.otherGpu.sensors.ts=now-31;
r=c.aggregate(T,nodes,now);assert.equal(r.total,null);assert.equal(r.included,0);
const zero=device({cpu_w:0,cpu_measured:true,gpu_w:0,ram_w_est:0,platform_w_est:0,total_w_est:0});
r=c.aggregate({nodes:{mac:zero}},{mac:{}},now);assert.equal(r.total,0);
r=c.aggregate({host,nodes:{}},{mac:{}},now);assert.equal(r.total,null); // unconfigured hub not added
const invalid=device({...pc,total_w_est:null});
r=c.aggregate({nodes:{mac:invalid}},{mac:{}},now);assert.equal(r.total,null);
const incomplete=device({...pc,total_w_est:100,gpu_w:null,cpu_measured:false},[{index:0,power_w:null}]);
r=c.aggregate({nodes:{mac:incomplete}},{mac:{}},now);assert.equal(r.partial.length,1);assert.equal(r.measured,0);
assert.equal(r.measuredDevices,0); // no sensor readings are not a measured zero
const noGpuSensor=device({...pc,total_w_est:80,gpu_w:null},[]);
r=c.aggregate({nodes:{mac:noGpuSensor}},{mac:{}},now);assert.equal(r.partial.length,1);assert.equal(r.measured,50);
"""
    result=subprocess.run([shutil.which('node'),'-e',script],cwd=Path(__file__).resolve().parent.parent,
        capture_output=True,text=True,encoding='utf-8',timeout=15)
    assert result.returncode==0,result.stderr


def test_isolated_hub_serves_cluster_power(hub):
    status,page=hub['admin'].call('/',raw=True)
    assert status==200 and b'id="clusterPower"' in page and b'/power.js?v=1' in page
    status,script=hub['admin'].call('/power.js',raw=True)
    assert status==200 and b'const ClusterPower' in script
