"""Memory isolation/persistence, runtime planning and authenticated DevAdmin behavior."""
import json
import struct
import sys
import threading
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import hub_memory as hm
import node_agent as na
import code_agent as ca
from conftest import ADMIN_PW, USER_PW, Client
from test_code_workspace import mgr, repo, sess


def test_memory_is_private_until_explicit_publication(tmp_path):
    store = hm.MemoryStore(tmp_path / "memory.db")
    own = store.put("alice", "Private plan", "long")
    pub = store.put("alice", "Published architecture", "long", shared=True)
    assert {r['id'] for r in store.list("bob")} == {pub['id']}
    assert not store.delete("bob", own['id'])
    assert not store.delete("bob", pub['id'])
    assert "Private plan" not in store.recall("bob", "plan")
    assert "Private plan" in store.recall("alice", "plan")
    assert store.recall("alice", cloud=True) == ""
    reopened = hm.MemoryStore(tmp_path / "memory.db")
    assert {r['id'] for r in reopened.list("alice")} == {own['id'], pub['id']}


def test_short_memory_ttl_limits_and_promotion(tmp_path):
    now = [10000.0]
    store = hm.MemoryStore(tmp_path / 'memory.db', lambda: {'short_limit': 2, 'short_hours': 1}, clock=lambda: now[0])
    a = store.put('alice', 'First working note', 'short')
    store.promote('alice', a['id'])
    for i in range(4):
        now[0] += 1
        store.put('alice', 'Working item %d' % i, 'short')
    assert len(store.list('alice', tier='short')) == 2
    now[0] += 3601
    assert not store.list('alice', tier='short')
    assert store.list('alice', tier='long')[0]['text'] == 'First working note'


def test_memory_concurrent_capture_redaction_and_budget(tmp_path):
    store = hm.MemoryStore(tmp_path / 'm.db', lambda: {'context_chars': 700}, lambda s: s.replace('TOKEN', '[redacted]'))
    errors = []
    def save(i):
        try:
            store.capture('alice', 'question TOKEN %d' % i, 'result ' * 300)
        except Exception as exc:
            errors.append(exc)
    threads = [threading.Thread(target=save, args=(i,)) for i in range(12)]
    for t in threads: t.start()
    for t in threads: t.join()
    assert not errors
    assert len(store.list('alice')) == 12
    assert 'TOKEN' not in json.dumps(store.list('alice'))
    assert len(store.recall('alice')) < 900


@pytest.mark.parametrize('patch', [{'enabled': 'false'}, {'short_hours': -1}, {'context_chars': 1000000}, {'extra': True}])
def test_memory_settings_reject_invalid_input(patch):
    with pytest.raises(ValueError): hm.validate_settings('memory', patch)


def test_environment_omits_endpoints_keys_and_node_prompts():
    context = hm.environment({}, {'a': {'name': 'Worker', 'endpoint': 'SECRET_URL', 'system_prompt': 'SECRET_PROMPT', 'api_key': 'SECRET_KEY'}})
    assert 'BlackFox AI Workstation' in context and 'terminal/development' in context
    assert 'SECRET_' not in context and 'Only tools actually supplied' in context


def make_gguf(path, size=4*1024*1024, moe=False):
    values = {'general.architecture': 'llama', 'llama.block_count': 32, 'llama.embedding_length': 4096,
              'llama.attention.head_count': 32, 'llama.attention.head_count_kv': 8}
    if moe: values['llama.expert_count'] = 8
    def string(s):
        raw=s.encode(); return struct.pack('<Q', len(raw)) + raw
    with path.open('wb') as f:
        f.write(b'GGUF' + struct.pack('<IQQ',3,0,len(values)))
        for key,value in values.items():
            f.write(string(key) + struct.pack('<I',8 if isinstance(value,str) else 4))
            f.write(string(value) if isinstance(value,str) else struct.pack('<I',value))
        f.truncate(size)
    return path


@pytest.fixture
def runtime_files(tmp_path, monkeypatch):
    exe=tmp_path/'llama-server.exe'; exe.touch()
    model=make_gguf(tmp_path/'model.gguf')
    monkeypatch.setattr(na,'MODELS_DIR',tmp_path)
    monkeypatch.setattr(na,'find_llama_server',lambda: str(exe))
    monkeypatch.setattr(na,'no_shell',lambda: False)
    return {'model_path':str(model),'exe':str(exe),'gpu_gib':0,'ram_gib':0,'disk_offload':True}


def test_disk_plan_is_mmap_with_cpu_and_no_strata(runtime_files):
    plan=na.tiered_plan(runtime_files)
    assert plan['gpu_layers']==0 and plan['mmap'] is True
    assert plan['placement']['disk_gib']>=0
    assert '--no-mmap' not in plan['command']
    assert plan['command'][plan['command'].index('--host')+1]=='127.0.0.1'
    assert 'strata' not in json.dumps(plan).lower()


def test_insufficient_resident_budget_rejected(runtime_files):
    with pytest.raises(ValueError,match='ОЗУ'):
        na.tiered_plan(dict(runtime_files,disk_offload=False))


def test_moe_requires_moe_metadata(runtime_files):
    with pytest.raises(ValueError,match='MoE'):
        na.tiered_plan(dict(runtime_files,cpu_experts=True))
    make_gguf(Path(runtime_files['model_path']),moe=True)
    assert '--cpu-moe' in na.tiered_plan(dict(runtime_files,cpu_experts=True))['command']


def test_missing_shard_rejected(runtime_files):
    path=Path(runtime_files['model_path']).with_name('model-00001-of-00002.gguf')
    make_gguf(path)
    with pytest.raises(ValueError,match='шардов'):
        na.tiered_plan(dict(runtime_files,model_path=str(path)))


@pytest.mark.parametrize('patch',[{'port':True},{'context':0},{'ram_gib':float('nan')},{'disk_offload':'yes'},{'alias':'--host evil'},{'unknown':1}])
def test_invalid_runtime_profile_rejected(patch):
    with pytest.raises(ValueError): na.tiered_profile(patch)


def test_corrupt_gguf_and_unowned_process_are_rejected(tmp_path):
    p=tmp_path/'bad.gguf';p.write_bytes(b'GGUF\x03')
    with pytest.raises(ValueError): na.gguf_metadata(p)
    with pytest.raises(ValueError,match='не запускался'): na.tiered_stop(64999)


def test_devadmin_code_runs_without_wait_but_keeps_execution_gate(sess, monkeypatch):
    calls=[]
    monkeypatch.setattr(sess,'run',lambda command,timeout,cancel: calls.append(command) or {'exit_code':0,'timed_out':False,'duration_ms':1,'output':'ok'})
    agent=ca.CodeAgent(sess,None,auto_approve=True)
    text,ok,meta=agent.call('run_command',{'command':'python -V'})
    assert ok and calls==['python -V'] and not sess.pending
    assert any(e.get('authorized_by')=='dev_admin' for e in sess.events_after(0,500)[0])


def test_memory_http_ownership_context_and_shared_permissions(hub):
    user, other, admin=hub['user'],hub['user2'],hub['admin']
    st,r=user.call('/api/memory',{'action':'save','text':'ALICE-PRIVATE-REMEMBER','tier':'long','owner':'dev-user2'})
    assert st==200,r
    mid=r['item']['id']
    try:
        assert 'ALICE-PRIVATE-REMEMBER' in user.call('/api/hub/context',{})[1]['context']
        assert 'ALICE-PRIVATE-REMEMBER' not in other.call('/api/hub/context',{})[1]['context']
        assert other.call('/api/memory',{'action':'delete','id':mid})[0]==404
        assert user.call('/api/memory',{'action':'save','text':'shared','shared':True})[0]==403
        assert user.call('/api/settings',{'memory':{'enabled':False}})[0]==403
        st,r=admin.call('/api/memory',{'action':'save','text':'PUBLIC-HUB-FACT','shared':True})
        assert st==200,r
        shared_id=r['item']['id']
        assert 'PUBLIC-HUB-FACT' in other.call('/api/hub/context',{})[1]['context']
        admin.call('/api/memory',{'action':'delete','id':shared_id})
    finally:
        user.call('/api/memory',{'action':'delete','id':mid})


def test_devadmin_auth_stepup_bypass_halt_and_revocation(hub):
    admin=hub['admin']
    pw='DevAdminForTests!'
    st,r=admin.call('/api/auth/password',{'which':'dev_admin','new_password':pw,'current_password':ADMIN_PW})
    assert st==200,r
    dev=Client(hub['anon'].base,cid='workspace-devadmin')
    st,r=dev.call('/api/auth/login',{'password':pw,'role':'dev_admin'})
    assert st==200 and r['role']=='dev_admin',r
    dev.token=r['token']
    try:
        st,r=dev.call('/api/state')
        assert st==200 and r['you']['is_admin'] and r['you']['is_super_admin']
        st,r=dev.call('/api/code',{'action':'workspace_add','path':'not-a-repository'})
        assert st==400 and r.get('error')!='stepup_required',r
        assert hub['user'].call('/api/models/runtime',{'action':'status','node_key':'pc_primary'})[0]==403
        st,r=dev.call('/api/security/halt',{})
        assert st==200,r
        st,r=dev.call('/api/terminal/exec',{'node_key':'pc_primary','command':'echo no','shell':'cmd'})
        assert st==423 and r['error']=='halted',r
        assert dev.call('/api/models/runtime',{'action':'start','node_key':'pc_primary'})[0]==423
        assert dev.call('/api/security/resume',{})[0]==200
        st,r=admin.call('/api/auth/password',{'which':'dev_admin','new_password':'','current_password':ADMIN_PW})
        assert st==200,r
        assert dev.call('/api/memory',{})[0]==401
    finally:
        admin.call('/api/security/resume',{})
        admin.call('/api/auth/password',{'which':'dev_admin','new_password':'','current_password':ADMIN_PW})


def test_local_query_receives_private_memory_and_hub_context(hub, nodes, stub):
    from test_console_api import ask, wait_jobs, finished
    admin=hub['admin']
    st,r=admin.call('/api/memory',{'action':'save','text':'MODEL-CROSS-SESSION-FACT','tier':'long'})
    assert st==200
    mid=r['item']['id']
    try:
        st,r=ask(admin,['node:'+nodes['stub']],prompt='Cross model memory check')
        assert st==200,r
        wait_jobs(admin,[r['jobs'][0]['id']],finished)
        text=json.dumps(stub.payloads[-1],ensure_ascii=False)
        assert 'MODEL-CROSS-SESSION-FACT' in text and 'BlackFox AI Workstation' in text
    finally:
        admin.call('/api/memory',{'action':'delete','id':mid})


# Reuse actual HTTP inference fixture, so this checks the final serialized request.
from test_console_api import nodes, stub


def test_capture_completed_conversation_and_console_only(hub, nodes):
    import time
    from test_console_api import ask, wait_jobs, finished
    from test_sky import run
    admin = hub['admin']
    old = admin.call('/api/memory', {})[1]['settings']
    marker = 'CAPTURE-LIFECYCLE-UNIQUE'
    try:
        assert admin.call('/api/settings', {'memory': {'capture_short': True}})[0] == 200
        st, r = ask(admin, ['node:' + nodes['stub']], prompt=marker + ' console')
        assert st == 200
        wait_jobs(admin, [r['jobs'][0]['id']], finished)
        run(admin, 'single', nodes['stub'], {'prompt': marker + ' chat'})
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            items = admin.call('/api/memory', {'query': marker})[1]['items']
            if len(items) == 2:
                break
            time.sleep(.05)
        assert len(items) == 2
        assert all(x['tier'] == 'short' and not x['shared'] for x in items)
        assert {x['source'].split(':')[0] for x in items} == {'console', 'chat'}
        assert not hub['user2'].call('/api/memory', {'query': marker})[1]['items']
    finally:
        admin.call('/api/settings', {'memory': old})
        for item in admin.call('/api/memory', {'query': marker})[1]['items']:
            admin.call('/api/memory', {'action': 'delete', 'id': item['id']})


def test_promote_old_record_beyond_list_page(tmp_path):
    store = hm.MemoryStore(tmp_path / 'memory.db', lambda: {'long_limit': 1000, 'short_limit': 1000})
    old = store.put('alice', 'earliest record', 'short')
    for i in range(501):
        store.put('alice', 'newer record ' + str(i), 'long')
    assert store.promote('alice', old['id'])['tier'] == 'long'


def test_code_session_context_and_final_memory(hub, nodes, stub, repo):
    import time
    admin = hub['admin']
    old = admin.call('/api/memory', {})[1]['settings']
    marker = 'CODE-FINAL-MEMORY-LIFECYCLE'
    wsid = sid = None
    try:
        assert admin.call('/api/settings', {'memory': {'capture_short': True}})[0] == 200
        st, r = admin.call('/api/code', {'action': 'workspace_add', 'path': str(repo)})
        assert st == 200, r
        wsid = r['workspace']['id']
        st, r = admin.call('/api/code', {'action': 'session_create', 'ws_id': wsid})
        assert st == 200, r
        sid = r['session']['id']
        assert admin.call('/api/code', {'action': 'agent', 'id': sid, 'node_key': nodes['stub'], 'prompt': marker})[0] == 200
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            items = admin.call('/api/memory', {'query': marker})[1]['items']
            if items:
                break
            time.sleep(.1)
        assert len(items) == 1 and items[0]['source'] == 'code:' + sid
        request = json.dumps(stub.payloads[-1])
        assert 'BlackFox AI Workstation' in request and sid in request and 'terminal/development' in request
    finally:
        admin.call('/api/settings', {'memory': old})
        for item in admin.call('/api/memory', {'query': marker})[1]['items']:
            admin.call('/api/memory', {'action': 'delete', 'id': item['id']})
        if sid:
            admin.call('/api/code', {'action': 'discard', 'id': sid})
        if wsid:
            admin.call('/api/code', {'action': 'workspace_remove', 'ws_id': wsid})


def test_embedded_board_confirmation_tracks_current_role():
    import shutil
    import subprocess
    from pathlib import Path
    node = shutil.which('node')
    if not node:
        pytest.skip('Node is required for the embedded board policy check')
    script = r"""
const vm = require('node:vm'), fs = require('node:fs'), assert = require('node:assert/strict');
const state = {you: {role: 'super_admin'}};
const ctx = vm.createContext({State: state, window: {}});
vm.runInContext(fs.readFileSync('web/neurolab.js','utf8') + ';window.lab = NeuroLab;', ctx);
let prompts = 0;
const frame = {fetch: async () => ({status: 200}), confirm: () => {prompts++; return false;}};
ctx.window.lab.guard(frame);
assert.equal(frame.confirm('test'), false);
state.you.role = 'dev_admin';
assert.equal(frame.confirm('test'), true);
assert.equal(prompts, 1);
state.you.role = 'user';
assert.equal(frame.confirm('test'), false);
assert.equal(prompts, 2);
"""
    result = subprocess.run([node, '-e', script], cwd=Path(__file__).resolve().parents[1],
                            capture_output=True, text=True, timeout=20)
    assert result.returncode == 0, result.stderr
