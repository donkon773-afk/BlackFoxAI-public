import threading
import time

import pytest

from hub_work import WorkError, WorkStore, WorkRunner


def task(store, owner='alice', key='create'):
    return store.create(owner, {'title': 'Task', 'prompt': 'Return a result', 'node': 'test'}, key)['task']


def test_idempotency_and_conflict_are_owner_scoped(tmp_path):
    store = WorkStore(tmp_path / 'work.db')
    a = task(store)
    assert task(store)['id'] == a['id']
    b = task(store, 'bob')
    assert a['id'] != b['id']
    with pytest.raises(WorkError) as err:
        store.create('alice', {'title': 'Different', 'prompt': 'x', 'node': 'test'}, 'create')
    assert err.value.status == 409
    with pytest.raises(WorkError) as err:
        store.enqueue('bob', a['id'], 1, 'run')
    assert err.value.status == 404


def test_revision_snapshots_replay_and_no_duplicate_attempts(tmp_path):
    store = WorkStore(tmp_path / 'work.db')
    a = task(store)
    run = store.enqueue('alice', a['id'], 1, 'run')['run']
    assert store.enqueue('alice', a['id'], 1, 'run')['run']['id'] == run['id']
    store.update('alice', a['id'], 1, {'prompt': 'new'})
    claim = store.claim()
    assert claim['snapshot']['task']['prompt'] == 'Return a result'
    assert store.claim() is None
    with pytest.raises(WorkError): store.enqueue('alice', a['id'], 1, 'next')
    store.finish(run['id'], claim['attempt_id'], {'content': 'result'}, 'completed')
    detail = store.detail('alice', run['id'])
    assert len(detail['attempts']) == len(detail['artifacts']) == 1
    assert detail['artifacts'][0]['content'] == 'result'
    assert not store.detail('alice', run['id'], detail['cursor'])['events']


def test_restart_interrupts_started_work_and_keeps_queued(tmp_path):
    path = tmp_path / 'work.db'
    store = WorkStore(path)
    a = task(store)
    first = store.enqueue('alice', a['id'], 1, 'run')['run']
    store.claim()
    b = task(store, key='two')
    second = store.enqueue('alice', b['id'], 1, 'second')['run']
    reopened = WorkStore(path)
    assert reopened.recover() == 1
    assert reopened.detail('alice', first['id'])['run']['state'] == 'interrupted'
    assert reopened.claim()['id'] == second['id']


def test_cancel_does_not_claim_stopped_until_executor_returns(tmp_path):
    store = WorkStore(tmp_path / 'work.db')
    started, finish = threading.Event(), threading.Event()
    def execute(job, cancel):
        started.set()
        finish.wait(3)
        return {'content': 'partial', 'cancelled': cancel.is_set()}
    runner = WorkRunner(store, execute)
    try:
        a = task(store)
        run = store.enqueue('alice', a['id'], 1, 'run')['run']
        runner.wakeup.set()
        assert started.wait(3)
        assert runner.cancel('alice', run['id'])['run']['state'] == 'cancelling'
        finish.set()
        for _ in range(100):
            if store.detail('alice', run['id'])['run']['state'] == 'cancelled': break
            time.sleep(.02)
        assert store.detail('alice', run['id'])['run']['state'] == 'cancelled'
    finally:
        finish.set()
        runner.close()
        runner.thread.join(3)


def test_work_api_ownership_and_history(hub):
    user, other = hub['user'], hub['user2']
    status, response = user.call('/api/work', {'action': 'create', 'title': 'Own task', 'prompt': 'hello', 'node': 'pc_primary', 'request_key': 'create-test'})
    assert status == 200, response
    tid = response['task']['id']
    status, response = other.call('/api/work', {'action': 'update', 'id': tid, 'revision': 1, 'patch': {'title': 'takeover'}})
    assert status == 404
    status, response = user.call('/api/work', {'action': 'update', 'id': tid, 'revision': 0, 'patch': {'title': 'old'}})
    assert status == 409


def test_migration_preserves_all_branches_links_and_owners_without_runs(tmp_path):
    store = WorkStore(tmp_path / 'work.db')
    payload = {'schema': 1, 'branches': [{'id': 'branch-blackfox', 'title': 'BlackFox'}, {'id': 'other', 'title': 'Other'}],
        'tasks': [{'id': 'B1', 'title': 'One', 'branch_id': 'branch-blackfox', 'assignee': 'claude', 'notes': 'history'},
                  {'id': 'X1', 'title': 'Two', 'branch_id': 'other', 'status': 'review'}],
        'runs': [{'id': 'R-1', 'task_id': 'B1', 'status': 'running', 'summary': 'legacy result'}]}
    assert store.import_neurolab('owner', payload)['tasks'] == 2
    assert not store.list('owner')['tasks']
    report = store.import_neurolab('owner', payload, dry_run=False)
    assert report['automatic_runs'] == 0
    assert len(store.list('owner')['branches']) == 2
    assert store.claim() is None
    assert store.import_neurolab('owner', payload, dry_run=False)['already_imported']
    a = next(t for t in store.list('owner')['tasks'] if t['source_id'] == 'B1')
    assert a['legacy']['assignee'] == 'claude' and a['legacy']['notes'] == 'history'
    assert store.legacy_history('owner', a['id'])['runs'][0]['summary'] == 'legacy result'
    assert not store.list('another_user')['tasks']
    payload['tasks'][0]['title'] = 'changed'
    store.import_neurolab('owner', payload, dry_run=False)
    history = store.legacy_history('owner', a['id'])
    assert history['task']['title'] == 'One'
    assert {x['data']['title'] for x in history['source_versions']} == {'One', 'changed'}


def test_import_unknown_status_keeps_source_and_can_be_edited(tmp_path):
    store = WorkStore(tmp_path / 'work.db')
    payload = {'schema': 1, 'branches': [], 'tasks': [{'id': 'X', 'title': 'Legacy', 'status': 'claude'}], 'runs': []}
    store.import_neurolab('alice', payload, False)
    a = store.list('alice')['tasks'][0]
    assert a['status'] == 'backlog' and a['legacy']['status'] == 'claude'
    updated = store.update('alice', a['id'], 1, {'node': 'test', 'prompt': 'new'})['task']
    assert store.enqueue('alice', a['id'], updated['revision'], 'run')['run']['state'] == 'queued'


def test_storage_failures_retry_persistence_without_reexecuting(tmp_path, monkeypatch):
    import sqlite3
    store = WorkStore(tmp_path / 'work.db')
    a = task(store)
    run = store.enqueue('alice', a['id'], 1, 'run')['run']
    original = store.finish
    writes, calls = [], []
    def flaky(*args):
        writes.append(1)
        if len(writes) == 1: raise sqlite3.OperationalError('injected failure')
        return original(*args)
    monkeypatch.setattr(store, 'finish', flaky)
    runner = WorkRunner(store, lambda job, cancel: calls.append(job['id']) or {'content': 'once'})
    try:
        for _ in range(150):
            if store.detail('alice', run['id'])['run']['state'] == 'completed': break
            time.sleep(.02)
        assert store.detail('alice', run['id'])['run']['state'] == 'completed'
        assert runner.thread.is_alive() and calls == [run['id']] and len(writes) == 2
    finally:
        runner.close(); runner.thread.join(3)


def test_cancel_arriving_after_result_does_not_claim_stopped(tmp_path):
    store = WorkStore(tmp_path / 'work.db')
    a = task(store)
    run = store.enqueue('alice', a['id'], 1, 'run')['run']
    claim = store.claim()
    store.cancel('alice', run['id'])
    store.finish(run['id'], claim['attempt_id'], {'content': 'already completed'}, 'completed')
    result = store.detail('alice', run['id'])['run']
    assert result['state'] == 'completed' and result['cancel_requested']


def test_external_pending_survives_restart_and_server_error(tmp_path):
    path = tmp_path / 'work.db'
    store = WorkStore(path)
    assert store.begin_external('alice', 'chat', 'key', {'prompt': 'x'}) is None
    store.end_external('alice', 'chat', 'key', 500, {'error': 'unknown'})
    reopened = WorkStore(path)
    with pytest.raises(WorkError) as exc:
        reopened.begin_external('alice', 'chat', 'key', {'prompt': 'x'})
    assert exc.value.status == 409
    assert reopened.begin_external('bob', 'chat', 'key', {'prompt': 'x'}) is None
    reopened.end_external('bob', 'chat', 'key', 403, {'stepup_required': True})
    assert reopened.begin_external('bob', 'chat', 'key', {'prompt': 'x'}) is None


def test_run_retry_uses_original_configuration_and_history_cursor(tmp_path):
    store = WorkStore(tmp_path / 'work.db')
    a = task(store)
    ids = []
    for i in range(53):
        run = store.enqueue('alice', a['id'], 1, str(i), {'temperature': .2})['run']
        assert store.enqueue('alice', a['id'], 1, str(i), {'temperature': .9})['run'] == run
        claimed = store.claim()
        store.finish(run['id'], claimed['attempt_id'], {}, 'completed')
        ids.append(run['id'])
    first = store.legacy_history('alice', a['id'])
    second = store.legacy_history('alice', a['id'], first['next_run_cursor'])
    actual = [r['id'] for r in first['native_runs'] + second['native_runs']]
    assert len(actual) == len(set(actual)) == 53 and set(actual) == set(ids)
    with pytest.raises(WorkError): store.legacy_history('bob', a['id'], first['next_run_cursor'])


def test_shutdown_is_interrupted_not_user_cancelled(tmp_path):
    store = WorkStore(tmp_path / 'work.db')
    started = threading.Event()
    def execute(job, cancel):
        started.set()
        cancel.wait(3)
        return {}
    runner = WorkRunner(store, execute)
    a = task(store)
    run = store.enqueue('alice', a['id'], 1, 'run')['run']
    runner.wakeup.set()
    try:
        assert started.wait(3)
    finally:
        runner.close()
        runner.thread.join(3)
    assert store.detail('alice', run['id'])['run']['state'] == 'interrupted'
