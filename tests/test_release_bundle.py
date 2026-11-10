import io
import json
import zipfile

import pytest
import release_bundle as rb
from code_workspace import CodeError
from test_code_workspace import mgr, repo, sess


def artifact(sess):
    stamp = rb.fingerprint(rb.files(sess))
    result = rb.prepare(sess, {'passed': True, 'fingerprint': stamp, 'command': 'unit fixture'})
    return rb.load_artifact(sess, result['id'])


def test_bundle_binds_verified_contents_and_excludes_secrets(sess):
    with pytest.raises(CodeError): rb.prepare(sess, None)
    record, raw = artifact(sess)
    manifest, files = rb.verify(raw, record['sha256'])
    assert '.env' not in files and 'app.py' in files
    sess.write('app.py', 'changed')
    with pytest.raises(CodeError): rb.prepare(sess, record['verification'])
    with pytest.raises(CodeError): rb.verify(raw + b'x', record['sha256'])


def test_failed_health_rolls_back_sources_but_preserves_new_data(sess, tmp_path):
    record, raw = artifact(sess)
    target = rb.initialize_test_target(tmp_path / 'target')
    (target / 'app.py').write_bytes(b'old')
    (target / 'data').mkdir()
    (target / 'data' / 'user.json').write_text('before')
    def failing(target):
        (target / 'data' / 'user.json').write_text('new user data')
        return False
    with pytest.raises(CodeError): rb.apply_test_bundle(raw, record['sha256'], target, failing)
    assert (target / 'app.py').read_bytes() == b'old'
    assert (target / 'data' / 'user.json').read_text() == 'new user data'
    assert not (target / 'notes.md').exists()


def test_persistent_rollback_and_conflict_detection(sess, tmp_path):
    record, raw = artifact(sess)
    target = rb.initialize_test_target(tmp_path / 'target')
    (target / 'app.py').write_bytes(b'old')
    result = rb.apply_test_bundle(raw, record['sha256'], target, lambda _: True)
    assert rb.recover_test_target(target, result['id'])['state'] == 'rolled_back'
    assert (target / 'app.py').read_bytes() == b'old'
    result = rb.apply_test_bundle(raw, record['sha256'], target, lambda _: True)
    (target / 'app.py').write_bytes(b'changed after release')
    with pytest.raises(CodeError): rb.recover_test_target(target, result['id'])
    assert (target / 'app.py').read_bytes() == b'changed after release'


def test_artifact_path_cannot_escape(sess):
    with pytest.raises(CodeError): rb.load_artifact(sess, '../../other')
    with pytest.raises(CodeError): rb.safe_path('web/../../data/secrets.json')
    with pytest.raises(CodeError): rb.safe_path('web//file.js')
    with pytest.raises(CodeError): rb.safe_path('DATA/config.json')
    with pytest.raises(CodeError): rb.safe_path('Build/private.py')


def test_nonempty_target_cannot_be_registered(tmp_path):
    target = tmp_path / 'existing'
    target.mkdir(); (target / 'hub_server.py').write_text('live')
    with pytest.raises(CodeError): rb.initialize_test_target(target)
    assert not (target / '.blackfox-test-target.json').exists()


def test_next_activation_recovers_interrupted_controller(sess, tmp_path):
    record, raw = artifact(sess)
    target = rb.initialize_test_target(tmp_path / 'target')
    (target / 'app.py').write_bytes(b'original')
    def crash(_): raise KeyboardInterrupt()
    with pytest.raises(KeyboardInterrupt): rb.apply_test_bundle(raw, record['sha256'], target, crash)
    old = next((target / '.blackfox-releases').iterdir())
    rb.apply_test_bundle(raw, record['sha256'], target, lambda _: True)
    assert json.loads((old / 'journal.json').read_text())['state'] == 'rolled_back'


def test_controller_interruption_can_be_recovered_from_journal(sess, tmp_path):
    record, raw = artifact(sess)
    target = rb.initialize_test_target(tmp_path / 'target')
    (target / 'app.py').write_bytes(b'old')
    def interrupted(_):
        raise KeyboardInterrupt()
    with pytest.raises(KeyboardInterrupt): rb.apply_test_bundle(raw, record['sha256'], target, interrupted)
    folders = list((target / '.blackfox-releases').iterdir())
    assert len(folders) == 1
    rb.recover_test_target(target, folders[0].name)
    assert (target / 'app.py').read_bytes() == b'old'
