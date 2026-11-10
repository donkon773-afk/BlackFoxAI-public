"""Metadata and optimistic concurrency for existing settings; no new privilege paths."""
import hashlib
import json
import math
import re

BOUNDS = {
    'llm.temperature': (0, 2), 'llm.top_p': (0, 1), 'llm.max_tokens': (1, 131072),
    'llm.timeout_s': (1, 3600), 'llm.history_turns': (0, 1000),
    'tools.max_steps': (1, 100), 'tools.timeout_s': (1, 600),
    'memory.short_hours': (1, 720), 'memory.short_limit': (1, 1000),
    'memory.long_limit': (1, 5000), 'memory.context_chars': (0, 16000),
    'llm.pipeline_context_chars': (0, 100000),
    'telemetry.interval_s': (.2, 3600), 'telemetry.agent_port': (1, 65535),
    'telemetry.llm_ping_interval_s': (1, 3600), 'telemetry.speedtest_interval_s': (0, 86400),
    'telemetry.speedtest_bytes': (0, 100000000), 'telemetry.history_len': (1, 10000),
    'telemetry.agent_auto_update_interval_s': (30, 86400),
    'tools.max_fail_streak': (1, 100), 'tools.max_output_chars': (100, 1000000), 'tools.history_chars': (0, 100000),
    'council.rounds': (0, 20), 'council.draft_chars': (1, 100000), 'council.critique_chars': (1, 100000),
    'council.critique_max_tokens': (1, 131072),
    'files.max_mb': (1, 100), 'files.per_file_chars': (1, 1000000),
    'files.total_chars': (1, 2000000), 'files.history_chars': (0, 1000000),
    'chat_limits.chats_per_owner': (0, 1000000), 'chat_limits.chats_total': (0, 10000000),
    'chat_limits.chat_mb': (0, 1000000), 'chat_limits.owner_mb': (0, 1000000), 'chat_limits.total_mb': (0, 10000000),
    'chat_limits.chats_per_min': (0, 1000000), 'chat_limits.messages_per_min': (0, 1000000),
    'chat_limits.list_size': (1, 100000),
}
ENUMS = {'tools.approve': ['confirm', 'auto'], 'tools.gui_approve': ['confirm', 'auto'],
         'llm.reasoning_effort': ['none', 'low', 'medium', 'high', 'off']}
SECRET = re.compile(r'password|passwd|secret|credential|private_key|api_key|(^|[._])token$', re.I)
NUMBER_FIELDS = {'llm.temperature', 'llm.top_p', 'telemetry.interval_s'}
SPECIAL = {'security': '/api/settings', 'synapse': '/api/security/synapse', 'mcp': '/api/mcp/admin',
           'runtime': '/api/models/runtime', 'devai_templates': '/api/devai/template',
           'sky': '/api/settings', 'cognitive': '/api/settings', 'skills': '/api/settings', 'pipeline': '/api/settings',
           'connection': '/api/settings', 'admin': '/api/settings'}


def application(path):
    section = path.split('.')[0]
    if path == 'connection.port' or path in ('security.bind', 'security.tls.enabled', 'security.shield.port', 'security.shield.enabled'):
        return 'restart_required'
    if section == 'telemetry':
        return 'next_poll'
    if section in SPECIAL:
        return 'dedicated_workflow'
    return 'next_request'


def revision(settings):
    raw = json.dumps(settings, sort_keys=True, ensure_ascii=False, separators=(',', ':'), allow_nan=False)
    return hashlib.sha256(raw.encode()).hexdigest()


def flatten(value, prefix=''):
    for key, item in value.items():
        path = prefix + '.' + key if prefix else key
        if isinstance(item, dict) and item:
            yield from flatten(item, path)
        else:
            yield path, item


def describe(settings, visible, protected, is_super):
    out = []
    allowed = dict(flatten(visible))
    for path, value in flatten(settings):
        section = path.split('.')[0]
        secret = bool(SECRET.search(path)) or path not in allowed
        kind = 'boolean' if type(value) is bool else 'integer' if type(value) is int else 'number' if type(value) is float else 'string' if isinstance(value, str) else 'json'
        if path in NUMBER_FIELDS:
            kind = 'number'
        item = {'path': path, 'type': kind, 'scope': 'hub', 'role': 'super_admin' if section in protected else 'admin',
                'secret': secret, 'apply': application(path), 'route': SPECIAL.get(section, '/api/settings/registry'),
                'editable': not secret and section not in SPECIAL and (is_super or section not in protected)}
        if not secret:
            item['value'] = allowed[path]
        if path in BOUNDS:
            item['minimum'], item['maximum'] = BOUNDS[path]
        if path in ENUMS:
            item['enum'] = ENUMS[path]
        out.append(item)
    return {'revision': revision(settings), 'fields': out, 'bastion': {'state': 'paused', 'policy_activation': False}}


def validate_patch(patch, entries):
    if not isinstance(patch, dict) or not patch or len(patch) > 100:
        raise ValueError('patch: от 1 до 100 полей')
    schema = {v['path']: v for v in entries}
    result = {}
    for path, value in patch.items():
        field = schema.get(path)
        if not field or not field['editable']:
            raise ValueError('Поле недоступно в этом редакторе: ' + str(path)[:100])
        kind = field['type']
        valid = (kind == 'boolean' and type(value) is bool or kind == 'integer' and type(value) is int or
                 kind == 'number' and type(value) in (int, float) and math.isfinite(value) or
                 kind == 'string' and isinstance(value, str) and len(value) <= 16000 or
                 kind == 'json' and isinstance(value, (list, dict)) and len(json.dumps(value)) <= 64000)
        if not valid:
            raise ValueError(path + ': неверный тип или размер')
        if 'minimum' in field and not field['minimum'] <= value <= field['maximum']:
            raise ValueError(path + ': значение вне диапазона')
        if 'enum' in field and value not in field['enum']:
            raise ValueError(path + ': неизвестный вариант')
        target = result
        parts = path.split('.')
        for part in parts[:-1]:
            target = target.setdefault(part, {})
        target[parts[-1]] = value
    return result
