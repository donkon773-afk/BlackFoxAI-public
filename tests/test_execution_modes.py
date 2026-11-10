"""Exercise routing and stage context over real HTTP, using two synthetic models."""
import copy
import http.server
import json
import threading
import time

import pytest
from test_release_regressions import isolated_module


@pytest.mark.parametrize('mode,expected_calls', [('single', 1), ('all', 2), ('pipeline', 2), ('hybrid', 3)])
def test_execution_modes_complete_with_stage_context(isolated_module, monkeypatch, mode, expected_calls):
    hs = isolated_module
    calls = []

    class Model(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            payload = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            calls.append(payload)
            answer = 'answer-from-' + payload['model']
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.end_headers()
            self.wfile.write(('data: ' + json.dumps({'choices': [{'delta': {'content': answer}}]}) + '\n\ndata: [DONE]\n\n').encode())

    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    nodes = {k: {**copy.deepcopy(hs.DEFAULT_NODES['pc_primary']), 'name': k, 'model': k, 'enabled': True,
                 'endpoint': f'http://127.0.0.1:{server.server_port}/v1/chat/completions'} for k in ('qa-a', 'qa-b')}
    settings = copy.deepcopy(hs.config.settings)
    settings['pipeline'] = [{'node': 'qa-a', 'label': 'draft'}, {'node': 'qa-b', 'label': 'review'}]
    monkeypatch.setattr(hs.config, 'nodes', nodes)
    monkeypatch.setattr(hs.config, 'settings', settings)
    thread = hs.threads.create(owner_id='qa')
    if mode == 'hybrid':
        hs.threads.set_meta(thread['id'], plan={'stages': [
            {'nodes': [{'key': 'qa-a'}, {'key': 'qa-b'}], 'context': 'none'},
            {'nodes': [{'key': 'qa-a'}], 'context': 'all'}]})
    try:
        task, error = hs.runner.start(thread['id'], mode, 'qa-a', 'synthetic routing check',
                                     {'stream': True, 'timeout_s': 5}, client={'id': 'qa'})
        assert error is None
        deadline = time.monotonic() + 10
        while task in hs.runner.active and time.monotonic() < deadline:
            time.sleep(.02)
        assert task not in hs.runner.active
        messages = [m for m in hs.threads.get(thread['id'])['messages'] if m['role'] == 'assistant']
        assert len(messages) == expected_calls
        assert all(m['status'] == 'done' and 'answer-from-' in m['content'] and not m.get('error') for m in messages)
        assert len(calls) == expected_calls
        if mode in ('pipeline', 'hybrid'):
            last_context = '\n'.join(m['content'] for m in calls[-1]['messages'])
            assert 'answer-from-qa-a' in last_context
        if mode == 'hybrid':
            assert 'answer-from-qa-b' in last_context
    finally:
        hs.runner.cancel(task) if 'task' in locals() and task in hs.runner.active else None
        server.shutdown()
        server.server_close()
