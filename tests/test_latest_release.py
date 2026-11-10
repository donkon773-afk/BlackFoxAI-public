"""Regressions in the newly integrated additions; synthetic data only."""
import threading
import time

from test_release_regressions import isolated_module
from test_role_tiers import fresh_hub, login, _split_roles, ADMIN_PW, SUPER_PW


def test_message_audit_requires_super_admin(fresh_hub):
    _split_roles(fresh_hub)
    root, status, info = login(fresh_hub['base'], SUPER_PW, 'super_admin', 'audit-root')
    assert status == 200 and info['role'] == 'super_admin'
    admin, status, info = login(fresh_hub['base'], ADMIN_PW, 'admin', 'audit-admin')
    assert status == 200 and info['role'] == 'admin'
    assert admin.call('/api/logs', {'after': 0})[0] == 403
    assert root.call('/api/logs', {'after': None})[0] == 200


def test_plain_single_generation_consumes_steering(isolated_module, monkeypatch):
    h = isolated_module
    entered, release = threading.Event(), threading.Event()
    prompts = []
    def fake_run(thread_id, task_id, node_key, messages, *args, **kwargs):
        prompts.append([dict(m) for m in messages])
        if len(prompts) == 1:
            entered.set()
            assert release.wait(5)
        return {'content': 'synthetic answer', 'node_key': node_key}
    monkeypatch.setattr(h.runner, '_run_one', fake_run)
    monkeypatch.setattr(h.config, 'nodes', {'qa': {'name': 'QA', 'enabled': True, 'system_prompt': ''}})
    thread = h.threads.create(owner_id='qa-steer')
    task, err = h.runner.start(thread['id'], 'single', 'qa', 'initial', {}, client={'id': 'qa-steer'})
    try:
        assert err is None and entered.wait(3)
        assert h.runner.add_steer(thread['id'], 'synthetic correction')
    finally:
        release.set()
    deadline = time.monotonic() + 5
    while task in h.runner.active and time.monotonic() < deadline:
        time.sleep(.01)
    assert task not in h.runner.active
    assert len(prompts) == 2
    assert any('synthetic correction' in m['content'] for m in prompts[-1])


def test_unsupported_worker_does_not_accept_steering(isolated_module):
    runner = isolated_module.TaskRunner()
    runner.active[1] = {'thread_id': 'synthetic', 'mode': 'council'}
    assert not runner.add_steer('synthetic', 'correction')
    assert not runner.steer
