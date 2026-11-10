import resource_metrics as rm


def test_kv_formula_separates_dtype_from_weights():
    assert rm.estimate_attention_kv(1024, 32, 8, 128, 64, 2, 1) == 83886080
    assert rm.estimate_attention_kv(1024, 32, None, 128, 64) is None
    assert rm.estimate_attention_kv(0, 32, 8, 128, 64) == 0


def test_runtime_usage_and_unavailable_kv():
    r = rm.request_resources('node', 'model', [{'role': 'user', 'content': 'secret'}], {'max_tokens': 128},
                             {'prompt_tokens': 31, 'tokens': 10, 'completion_tokens_reported': True, 'cached_prompt_tokens': 20}, at=100)
    assert r['context']['prompt']['value'] == 31
    assert r['context']['prompt']['quality'] == 'measured'
    assert r['context']['cached_prefix']['value'] == 20
    assert all(v['value'] is None for v in r['kv'].values())
    assert 'secret' not in str(r)
    assert r['context']['limit']['value'] is None


def test_estimates_do_not_claim_image_tokens_or_invalid_cache():
    r = rm.request_resources('n', 'm', [{'content': [{'type': 'image_url', 'image_url': {}}]}], {},
                             {'prompt_tokens': True, 'cached_prompt_tokens': 9000})
    assert r['context']['prompt']['quality'] == 'unavailable'
    assert r['context']['cached_prefix']['value'] is None
    assert rm.metric(float('inf'))['value'] is None


def test_private_scope_staleness_and_model_change():
    clock = [100]
    store = rm.ResourceStore(ttl=10, clock=lambda: clock[0])
    first = rm.request_resources('node', 'a', [], {}, {'prompt_tokens': 2}, at=100)
    store.add('alice', first)
    store.add('alice', rm.request_resources('node', 'b', [], {}, {}, at=100))
    assert not store.snapshot('bob')['records']
    assert len(store.snapshot('alice')['records']) == 2
    clock[0] = 111
    rows = store.snapshot('alice')['records']
    assert rows[0]['stale'] and rows[0]['context']['prompt']['value'] is None
    assert first['context']['prompt']['value'] == 2


def test_metrics_endpoint_is_private(hub):
    for client in ('user', 'user2'):
        status, result = hub[client].call('/api/hub/context', {'action': 'resources'})
        assert status == 200
        assert result['schema'] == 1 and not result['kv_transfer']['supported']


def test_configured_limit_expires_and_does_not_follow_model_switch():
    now = [100]
    store = rm.ResourceStore(clock=lambda: now[0])
    store.set_context_limit('n', 'm', 'http://local:1', 8192)
    assert store.context_limit('n', 'm', 'http://local:1') == (8192, 100)
    assert store.context_limit('n', 'other', 'http://local:1') is None
    assert store.context_limit('n', 'm', 'http://local:2') is None
    now[0] = 161
    assert store.context_limit('n', 'm', 'http://local:1') is None
