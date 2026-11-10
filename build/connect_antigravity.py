"""Connect the local Antigravity MCP client to this hub's scoped Sky mailbox.

Requires the super-admin password (Bastion E0b: /api/sky/desk/token is super-admin only, step-up 5 min).
Bastion E1: the hub stores sessions as sha256 only, so the script can no longer borrow a browser session
from secrets.json — it asks for the password, logs in, confirms step-up, takes the token and logs out.
The script always logs in, also while login is still optional (the §6.1 transition window): it reaches the hub by its
tailnet name, and since E1 the hub machine's own non-loopback addresses get no role without a session.
No administrator credential is created or written into the MCP client configuration.
"""
import argparse
from datetime import datetime
import getpass
import json
import os
from pathlib import Path
import shutil
import ssl
import sys
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from security_store import _restrict_permissions
from sky_desk_mcp import DeskClient, NoRedirect


STEPUP_HINT = ('Нужен повторный пароль супер-админа: в интерфейсе хаба нажмите «🔐 Подтвердить пароль» (шапка или раздел '
               '«Безопасность») и запустите скрипт ещё раз в течение 5 минут.')


def hub_error(e):
    """Поле error из тела отказа хаба ('' — тело не JSON)."""
    try:
        return str((json.loads(e.read() or b'{}') or {}).get('error') or '')
    except (ValueError, AttributeError, OSError):
        return ''


class SetupError(ValueError):
    """Понятная причина для человека — печатается целиком (секретов в ней нет)."""


def ask_password():
    """Пароль супер-админа — с клавиатуры, без эха; в аргументы, окружение и журналы он не попадает."""
    return getpass.getpass('Пароль супер-админа хаба: ')


def hub_post(opener, base, path, body, headers):
    req = urllib.request.Request(base + path, data=json.dumps(body).encode('utf-8'), headers=headers)
    with opener.open(req, timeout=15) as response:
        return json.loads(response.read() or b'{}')


def super_session(opener, base, headers):
    """Bastion Э1: вход супер-админа и повторный пароль (step-up) тем же паролем -> токен сессии.
    Сессию из secrets.json больше не взять: на диске только sha256 токена (ADR L6)."""
    password = ask_password()
    if not password:
        raise SetupError('Нужен пароль супер-админа хаба.')
    try:
        token = hub_post(opener, base, '/api/auth/login', {'password': password, 'role': 'super_admin', 'name': 'connect_antigravity'},
                         headers).get('token') or ''
    except urllib.error.HTTPError as e:
        if e.code == 429:
            raise SetupError('Хаб временно заблокировал вход с этого адреса после неудачных попыток — повторите позже.')
        raise SetupError('Хаб не принял пароль супер-админа (ответ %d).' % e.code)
    if not token:
        raise SetupError('Хаб не выдал сессию супер-админа.')
    try:
        hub_post(opener, base, '/api/auth/stepup', {'password': password}, dict(headers, **{'X-BF-Auth': token}))
    except urllib.error.HTTPError as e:
        raise SetupError('Хаб не подтвердил повторный пароль (ответ %d).' % e.code)
    return token


def atomic_json(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix('.sky.tmp')
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding='utf-8')
    _restrict_permissions(tmp)
    os.replace(tmp, path)
    _restrict_permissions(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--data', type=Path, default=Path(os.environ.get('BLACKFOX_DATA') or ROOT / 'data'))     # как DATA_DIR хаба
    parser.add_argument('--mcp-config', type=Path, default=Path.home() / '.gemini/config/mcp_config.json')
    args = parser.parse_args()
    data = args.data.resolve()
    target = args.mcp_config.resolve()
    # Parse before issuing credentials: never replace a nonempty invalid config.
    raw = target.read_text(encoding='utf-8-sig') if target.exists() else ''
    config = json.loads(raw) if raw.strip() else {}
    if not isinstance(config, dict) or not isinstance(config.get('mcpServers', {}), dict):
        raise ValueError('Invalid MCP server configuration; existing file preserved')
    hub = json.loads((data / 'config.json').read_text(encoding='utf-8-sig'))
    agent = next(a for a in hub['settings']['sky']['agents'] if a['id'] == 'antigravity')
    if agent['provider'] != 'desk':
        raise ValueError('Select the desk provider for Antigravity first')
    host = hub['settings']['connection']['tunnel_host']
    if not hub['settings']['security']['tls']['enabled']:
        raise ValueError('This setup requires the existing HTTPS hub')
    base = 'https://' + host + ':8765'
    bridge_file = data / 'sky/antigravity-mcp.json'
    bridge = None
    if bridge_file.exists():
        previous = json.loads(bridge_file.read_text(encoding='utf-8-sig'))
        if previous.get('hub_url') == base:
            try:
                DeskClient(previous).request('')
                bridge = previous
            except RuntimeError:
                pass
    stamp = datetime.now().strftime('%Y%m%d-%H%M%S')
    backup = data / 'backups' / ('antigravity-mcp-' + stamp)
    backup.mkdir(parents=True, exist_ok=False)
    _restrict_permissions(backup)
    if target.exists():
        shutil.copy2(target, backup / 'mcp_config.before.json')
        _restrict_permissions(backup / 'mcp_config.before.json')
    if bridge_file.exists():
        shutil.copy2(bridge_file, backup / 'bridge.before.json')
        _restrict_permissions(backup / 'bridge.before.json')
    if bridge is None:
        headers = {'Content-Type': 'application/json'}
        # Э0b: токен ящика выпускает только супер-админ с недавним повторным паролем (step-up, 5 минут).
        # Э1: входим всегда, и при выключенном входе (окно §6.1): скрипт идёт на имя тейлнета, а не на loopback, и
        # собственный адрес машины хаба без сессии роли больше не даёт; сессия и step-up в окне перехода работают
        opener = urllib.request.build_opener(NoRedirect(), urllib.request.HTTPSHandler(context=ssl.create_default_context()))
        session = super_session(opener, base, headers)
        if session:
            headers['X-BF-Auth'] = session
        req = urllib.request.Request(base + '/api/sky/desk/token', data=b'{"agent_id":"antigravity"}', headers=headers)
        try:
            with opener.open(req, timeout=15) as response:
                token = json.loads(response.read())['token']
        except urllib.error.HTTPError as e:
            # повторный пароль — по error (хаб Э0 отвечал 401, после ревью C7 — 403), а не по коду
            if e.code in (401, 403):
                if hub_error(e) == 'stepup_required':
                    raise SetupError(STEPUP_HINT)
                if e.code == 401:
                    raise SetupError('Хаб ответил 401: сессия супер-админа истекла — войдите в хаб и повторите.')
                raise SetupError('Хаб ответил 403: токен ящика Sky выпускает только супер-админ.')
            raise
        finally:
            if session:                  # сессия скрипта не должна жить дольше настройки
                try:
                    hub_post(opener, base, '/api/auth/logout', {}, headers)
                except (OSError, ValueError):
                    pass
        bridge = {'hub_url': base, 'desk_token': token}
        atomic_json(bridge_file, bridge)
    assert DeskClient(bridge).request('')['agent'] == 'antigravity'
    config.setdefault('mcpServers', {})['blackfox-sky'] = {
        'command': sys.executable,
        'args': [str(ROOT / 'sky_desk_mcp.py'), '--config', str(bridge_file)],
        'env': {'PYTHONUTF8': '1'},
    }
    atomic_json(target, config)
    print(json.dumps({'configured': True, 'server': 'blackfox-sky', 'mailbox_verified': 'antigravity',
                      'mcp_config': str(target), 'backup': str(backup),
                      'next_step': 'Refresh MCP servers in Antigravity; mailbox routing remains disabled until a real agent replies'}))


if __name__ == '__main__':
    try:
        main()
    except SetupError as e:
        print('Antigravity setup failed: ' + str(e), file=sys.stderr)
        raise SystemExit(1)
    except (OSError, ValueError, KeyError, StopIteration, RuntimeError):
        print('Antigravity setup failed; check local configuration, session and HTTPS connection. Secrets were not displayed.', file=sys.stderr)
        raise SystemExit(1)
