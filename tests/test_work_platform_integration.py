import base64
import hashlib
import time

import release_bundle
from test_code_workspace import repo
from test_console_api import stub, add_node


def wait_run(client, rid):
    for _ in range(100):
        status, result = client.call('/api/work', {'action': 'run_detail', 'run_id': rid})
        assert status == 200, result
        if result['run']['state'] in ('completed', 'failed', 'cancelled'):
            return result
        time.sleep(.05)
    raise AssertionError('Run did not finish')


def test_native_run_executes_without_neurolab_and_survives_replay(hub, stub):
    admin, user, other = hub['admin'], hub['user'], hub['user2']
    node = add_node(admin, 'Native queue integration', stub.endpoint())
    try:
        status, created = user.call('/api/work', {'action': 'create', 'title': 'Native task', 'node': node, 'prompt': 'hello', 'request_key': 'native-integration-create'})
        assert status == 200, created
        body = {'action': 'run', 'id': created['task']['id'], 'revision': 1, 'request_key': 'native-integration-run'}
        status, started = user.call('/api/work', body)
        assert status == 200, started
        rid = started['run']['id']
        result = wait_run(user, rid)
        assert result['run']['state'] == 'completed', result
        assert result['artifacts'] and len(result['attempts']) == 1
        assert user.call('/api/work', body)[1]['run']['id'] == rid
        assert other.call('/api/work', {'action': 'run_detail', 'run_id': rid})[0] == 404
        status, metrics = user.call('/api/hub/context', {'action': 'resources'})
        assert status == 200 and any(r['node'] == node for r in metrics['records'])
    finally:
        admin.call('/api/node/delete', {'node_key': node})


def test_chat_retry_keeps_one_task(hub, stub):
    admin, user = hub['admin'], hub['user']
    node = add_node(admin, 'Chat replay integration', stub.endpoint())
    try:
        _, thread = user.call('/api/threads/create', {'title': 'Replay'})
        tid = thread.get('thread', thread).get('id') or thread.get('thread_id')
        assert tid, thread
        body = {'thread_id': tid, 'mode': 'single', 'target_node': node, 'prompt': 'hello', 'request_key': 'chat-integration-replay'}
        status, result = user.call('/api/execute', body, headers={'X-BF-Client-Id': hub['user2'].cid})
        assert status == 200, result
        assert user.call('/api/execute', body) == (status, result)
        status, _ = user.call('/api/execute', dict(body, prompt='different'))
        assert status == 409
        for _ in range(100):
            _, history = user.call('/api/threads/' + tid)
            messages = history.get('thread', history).get('messages', [])
            measured = [m for m in messages if m.get('role') == 'assistant' and m.get('resources')]
            if measured: break
            time.sleep(.05)
        assert measured and measured[-1]['resources']['scope'] == 'request'
        assert any(r['node'] == node for r in user.call('/api/hub/context', {'action': 'resources'})[1]['records'])
        assert not any(r['node'] == node for r in hub['user2'].call('/api/hub/context', {'action': 'resources'})[1]['records'])
    finally:
        admin.call('/api/node/delete', {'node_key': node})


def test_editor_to_verified_artifact_with_conflict_guard(hub, repo):
    admin = hub['admin']
    status, ws = admin.call('/api/code', {'action': 'workspace_add', 'path': str(repo)})
    assert status == 200, ws
    status, session = admin.call('/api/code', {'action': 'session_create', 'ws_id': ws['workspace']['id'], 'title': 'Release integration'})
    assert status == 200, session
    sid = session['session']['id']
    try:
        status, opened = admin.call('/api/code', {'action': 'open', 'id': sid, 'path': 'app.py'})
        assert status == 200, opened
        patch = {'action': 'save_file', 'id': sid, 'path': 'app.py', 'sha256': opened['sha256'], 'content': "def hello():\n    return 'changed'\n"}
        assert admin.call('/api/code', patch)[0] == 200
        assert admin.call('/api/code', patch)[0] == 409
        status, started = admin.call('/api/code', {'action': 'verify', 'id': sid, 'confirmed': True,
            'command': 'python -c "import app; assert app.hello() == \'changed\'"'})
        assert status == 200, started
        for _ in range(120):
            _, events = admin.call('/api/code', {'action': 'events', 'id': sid})
            if not events['manual_running']: break
            time.sleep(.05)
        assert events['verification']['passed'], events
        status, prepared = admin.call('/api/code', {'action': 'release', 'id': sid})
        assert status == 200, prepared
        status, downloaded = admin.call('/api/code', {'action': 'release_download', 'id': sid, 'release_id': prepared['release']['id']})
        assert status == 200, downloaded
        manifest, files = release_bundle.verify(base64.b64decode(downloaded['base64']), prepared['release']['sha256'])
        assert files['app.py'] == patch['content'].encode() and '.env' not in files
        assert (repo / 'app.py').read_bytes() != files['app.py']
    finally:
        admin.call('/api/code', {'action': 'stop', 'id': sid})
        admin.call('/api/code', {'action': 'discard', 'id': sid})
        admin.call('/api/code', {'action': 'workspace_remove', 'ws_id': ws['workspace']['id']})


def test_kill_switch_stops_native_queue(hub, stub):
    admin, user = hub['admin'], hub['user']
    node = add_node(admin, 'Kill switch queue', stub.endpoint())
    requests_before = len(stub.payloads)
    try:
        _, response = user.call('/api/work', {'action': 'create', 'title': 'Slow', 'node': node, 'prompt': 'SLOW', 'request_key': 'halt-create'})
        task = response['task']
        _, response = user.call('/api/work', {'action': 'run', 'id': task['id'], 'revision': 1, 'request_key': 'halt-run'})
        rid = response['run']['id']
        for _ in range(100):
            _, detail = user.call('/api/work', {'action': 'run_detail', 'run_id': rid})
            if len(stub.payloads) > requests_before: break
            time.sleep(.02)
        assert len(stub.payloads) > requests_before, detail
        assert admin.call('/api/security/halt', {'reason': 'isolated queue test'})[0] == 200
        assert wait_run(user, rid)['run']['state'] == 'cancelled'
        assert user.call('/api/work', {'action': 'run', 'id': task['id'], 'revision': 1, 'request_key': 'blocked-run'})[0] != 200
    finally:
        admin.call('/api/security/resume', {})
        admin.call('/api/node/delete', {'node_key': node})
