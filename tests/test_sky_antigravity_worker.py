"""Sky Desk worker: isolated hub and token, no live hub or real model."""
import json
import sys
import time
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from sky_antigravity_worker import Worker, parse_result
from sky_desk_mcp import DeskClient
from test_sky import fake, run  # reuse isolated OpenAI-compatible node fixture


def test_cli_result_requires_successful_tool_free_run():
    good = '\n'.join([
        json.dumps({'event': 'init', 'init': {'agent': 'blackfox-sky', 'permission_mode': 'request-review'}}),
        json.dumps({'event': 'result', 'result': {'status': 'SUCCESS', 'response': 'Ответ'}}),
    ])
    assert parse_result(good) == 'Ответ'
    with pytest.raises(RuntimeError, match='tool call'):
        parse_result(good.replace('"event": "result"',
               '"event": "step_update", "step_update": {"step_type": "tool", "tool_name": "run_command"}, "unused": "result"'))
    with pytest.raises(RuntimeError, match='restricted Sky profile'):
        parse_result(good.replace('blackfox-sky', 'default'))
    with pytest.raises(RuntimeError, match='complete successfully'):
        parse_result(good.replace('SUCCESS', 'ERROR'))


def test_worker_answers_full_sky_roundtrip(hub, fake, tmp_path):
    admin = hub['admin']
    st, r = admin.call('/api/node/add', {'name': 'Antigravity test node',
                        'endpoint': fake + '/v1/chat/completions', 'model': 'asker_antigravity'})
    assert st == 200, r
    node = r['key']
    st, r = admin.call('/api/settings')
    before = r['settings']['sky']
    conf = {'enabled': True, 'who': 'admin', 'approve': 'auto', 'fallback': False,
            'agents': [{'id': 'antigravity', 'name': 'Antigravity', 'provider': 'desk',
                        'enabled': True, 'desk': {'wait_min': 2}}]}
    try:
        st, r = admin.call('/api/settings', {'sky': conf})
        assert st == 200, r
        st, token = admin.call('/api/sky/desk/token', {'agent_id': 'antigravity'})
        assert st == 200
        client = DeskClient({'hub_url': hub['anon'].base, 'desk_token': token['token']})
        tid, _ = run(admin, 'single', node, {'sky': True},
                     until=lambda q: any(m['role'] == 'sky' and m.get('status') == 'waiting'
                                         for m in q['thread']['messages']))
        seen = {}

        def answer(task):
            seen.update(task)
            return 'Версия 1.2.3'

        worker = Worker(client, sys.executable, tmp_path / 'worker', runner=answer)
        assert worker.step() is True
        assert seen['kind'] == 'research' and seen['agent'] == 'antigravity'
        assert 'supersecret123' not in seen['task']
        for _ in range(50):
            st, result = admin.call('/api/threads/' + tid)
            if not result['busy']:
                break
            time.sleep(.2)
        assert not result['busy']
        assert [m for m in result['thread']['messages'] if m['role'] == 'assistant'][-1]['content'] == 'Итог: Версия 1.2.3'
        assert not worker.outbox.exists()
        admin.call('/api/sky/desk/token', {'agent_id': 'antigravity', 'action': 'revoke'})
        with pytest.raises(RuntimeError, match='401'):
            worker.open_requests()
    finally:
        admin.call('/api/settings', {'sky': before})
        admin.call('/api/node/delete', {'node_key': node})


def test_outbox_retries_without_rerunning_model(tmp_path):
    class Client:
        def __init__(self):
            self.fail = True
            self.answer = ''

        def call(self, name, args):
            if name == 'sky_list_tasks':
                return {'agent': 'antigravity', 'requests': [{'rid': 'sky-20261003-000000-abcdef', 'status': 'claimed'}]}
            if name == 'sky_answer':
                if self.fail:
                    raise RuntimeError('connection failed')
                self.answer = args['content']
                return {'status': 'ok'}
            return {'task': None}

    client = Client()
    calls = []
    worker = Worker(client, sys.executable, tmp_path / 'worker',
                    runner=lambda task: calls.append(task) or 'готово')
    worker.outbox.parent.mkdir(parents=True)
    from sky_antigravity_worker import atomic_json
    atomic_json(worker.outbox, {'rid': 'sky-20261003-000000-abcdef', 'answer': 'готово'})
    with pytest.raises(RuntimeError, match='connection failed'):
        worker.flush_outbox()
    assert worker.outbox.exists() and not calls
    client.fail = False
    worker.flush_outbox()
    assert client.answer == 'готово' and not worker.outbox.exists() and not calls
