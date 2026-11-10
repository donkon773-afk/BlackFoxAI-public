import pytest
import settings_registry as sr


def test_registry_hides_secrets_and_keeps_sensitive_routes_separate():
    settings = {'llm': {'max_tokens': 100}, 'security': {'password': 'secret', 'enabled': True}}
    result = sr.describe(settings, {'llm': {'max_tokens': 100}, 'security': {'enabled': True}}, ('security',), True)
    password = next(f for f in result['fields'] if f['path'] == 'security.password')
    assert password['secret'] and 'value' not in password and not password['editable']
    with pytest.raises(ValueError): sr.validate_patch({'security.enabled': False}, result['fields'])
    assert sr.validate_patch({'llm.max_tokens': 1024}, result['fields']) == {'llm': {'max_tokens': 1024}}
    with pytest.raises(ValueError): sr.validate_patch({'llm.max_tokens': True}, result['fields'])


def test_decimal_setting_keeps_type_when_current_value_is_whole():
    settings = {'llm': {'top_p': 1}}
    fields = sr.describe(settings, settings, (), True)['fields']
    assert sr.validate_patch({'llm.top_p': .9}, fields) == {'llm': {'top_p': .9}}


def test_registry_atomic_validation_and_revision_conflict(hub):
    admin = hub['admin']
    status, before = admin.call('/api/settings/registry', {})
    assert status == 200
    fields = {v['path']: v for v in before['fields']}
    original = fields['llm.temperature']['value']
    status, _ = admin.call('/api/settings/registry', {'action': 'patch', 'revision': before['revision'],
        'patch': {'llm.temperature': .55, 'llm.max_tokens': -1}})
    assert status == 400
    _, current = admin.call('/api/settings/registry', {})
    assert current['revision'] == before['revision']
    status, changed = admin.call('/api/settings/registry', {'action': 'patch', 'revision': before['revision'], 'patch': {'llm.temperature': .55}})
    assert status == 200
    status, _ = admin.call('/api/settings/registry', {'action': 'patch', 'revision': before['revision'], 'patch': {'llm.temperature': .6}})
    assert status == 409
    assert admin.call('/api/settings/registry', {'action': 'patch', 'revision': changed['revision'], 'patch': {'llm.temperature': original}})[0] == 200
    assert hub['user'].call('/api/settings/registry', {})[0] == 403
