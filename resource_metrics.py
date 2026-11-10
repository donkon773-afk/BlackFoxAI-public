"""Request-scoped context/KV observations. Stdlib; never stores prompt text."""
import collections
import copy
import math
import threading
import time
import uuid


def number(value):
    return value if type(value) in (int, float) and math.isfinite(value) and value >= 0 else None


def cached_tokens(usage, previous=None):
    details = usage.get('prompt_tokens_details') if isinstance(usage, dict) else None
    return number(details.get('cached_tokens')) if isinstance(details, dict) else previous


def metric(value=None, quality='unavailable', source='', unit='bytes', scope='request', at=None):
    value = number(value)
    return {'value': value, 'quality': quality if value is not None else 'unavailable',
            'source': source, 'unit': unit, 'scope': scope, 'observed_at': at if at is not None else time.time()}


def estimate_attention_kv(tokens, layers, kv_heads, k_dim, v_dim, k_bytes=2, v_bytes=2):
    """Ordinary full attention only; weight quantization does not specify KV dtype."""
    values = (tokens, layers, kv_heads, k_dim, v_dim, k_bytes, v_bytes)
    if any(number(v) is None for v in values) or any(v <= 0 for v in values[1:]):
        return None
    return math.ceil(tokens * layers * kv_heads * (k_dim * k_bytes + v_dim * v_bytes))


def request_resources(node, model, messages, options, result, at=None):
    at = time.time() if at is None else at
    chars = 0
    has_images = False
    for message in messages:
        value = message.get('content', '')
        if isinstance(value, str):
            chars += len(value)
        elif isinstance(value, list):
            for part in value:
                if isinstance(part, dict):
                    chars += len(part.get('text', '')) if isinstance(part.get('text'), str) else 0
                    has_images |= part.get('type') in ('image', 'image_url', 'input_image')
    prompt = number(result.get('prompt_tokens'))
    completion = number(result.get('tokens')) if result.get('completion_tokens_reported') else None
    cached = number(result.get('cached_prompt_tokens'))
    if cached is not None and (prompt is None or cached > prompt):
        cached = None
    tok = lambda v=None, q='unavailable', s='': metric(v, q, s, 'tokens', at=at)
    prompt_metric = tok(prompt, 'measured', 'runtime.usage.prompt_tokens') if prompt is not None else tok(
        None if has_images else math.ceil(chars / 3), 'estimated', 'text characters / 3; excludes template overhead')
    output_metric = tok(completion, 'measured', 'runtime.usage.completion_tokens')
    if completion is None:
        text = (result.get('content') or '') + (result.get('reasoning') or '')
        output_metric = tok(math.ceil(len(text) / 3), 'estimated', 'output characters / 3')
    # A requested output budget is a configured bound, not a measured allocation.
    reserve = tok(number(options.get('max_tokens')), 'estimated', 'request.max_tokens')
    limit = tok(number(options.get('_context_limit')), 'estimated', 'configured runtime context')
    if limit['value'] is not None and options.get('_context_limit_at') is not None:
        limit['observed_at'] = options['_context_limit_at']
        limit['source'] = 'activated llama.cpp plan context; configured, not allocator telemetry'
    kv = {name: metric(at=at) for name in ('used', 'reserved', 'capacity', 'peak')}
    return {'schema': 1, 'request_id': uuid.uuid4().hex, 'node': node, 'model': model,
            'observed_at': at, 'scope': 'request', 'context': {
                'prompt': prompt_metric, 'completion': output_metric, 'response_reserve': reserve,
                'limit': limit, 'cached_prefix': tok(cached, 'measured', 'runtime.usage.prompt_tokens_details.cached_tokens'),
                'sent_chars': metric(chars, 'measured', 'serialized message content', 'characters', at=at)},
            'kv': kv, 'ttft_ms': number(result.get('first_token_ms')),
            'latency_ms': number(result.get('latency_ms')),
            'note': 'KV allocation is unavailable unless the runtime reports it; total VRAM is not KV.'}


class ResourceStore:
    """Bounded private observations, segregated by owner, node and model."""
    def __init__(self, limit=1000, ttl=3600, clock=time.time):
        self.limit, self.ttl, self.clock = limit, ttl, clock
        self.lock = threading.RLock()
        self.records = collections.OrderedDict()
        self.context_limits = collections.OrderedDict()

    def set_context_limit(self, node, model, endpoint, tokens):
        if number(tokens) is None or tokens < 1:
            return
        with self.lock:
            key = (node, model, endpoint)
            self.context_limits[key] = (tokens, self.clock())
            self.context_limits.move_to_end(key)
            while len(self.context_limits) > self.limit:
                self.context_limits.popitem(last=False)

    def context_limit(self, node, model, endpoint):
        with self.lock:
            item = self.context_limits.get((node, model, endpoint))
        return item if item and self.clock() - item[1] <= 60 else None

    def add(self, owner, record):
        if not owner:
            return
        with self.lock:
            key = (str(owner), record['node'], record['model'])
            self.records[key] = copy.deepcopy(record)
            self.records.move_to_end(key)
            while len(self.records) > self.limit:
                self.records.popitem(last=False)

    def snapshot(self, owner):
        now = self.clock()
        with self.lock:
            records = [copy.deepcopy(v) for (who, _, _), v in self.records.items() if who == str(owner)]
        for row in records:
            age = max(0, now - row['observed_at'])
            row.update(age_s=round(age, 1), stale=age > self.ttl)
            if row['stale']:
                for group in ('context', 'kv'):
                    for item in row[group].values():
                        item.update(value=None, quality='unavailable', stale=True)
        return {'schema': 1, 'observed_at': now, 'ttl_s': self.ttl, 'records': records,
                'kv_transfer': {'supported': False, 'reason': 'No verified KV export/import capability in registered runtime adapters.'}}
