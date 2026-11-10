"""External release controller for explicitly initialized isolated copies."""
import argparse
import json
import os
import socket
import sys
import threading
import time
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import process_tree
import release_bundle as release
from code_workspace import SECRET_ENV_RE


def healthcheck(target, timeout=25):
    if not (target / 'hub_server.py').is_file():
        raise ValueError('В пакете нет hub_server.py')
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0)); port = sock.getsockname()[1]
    data = target / '.blackfox-preview-data'
    data.mkdir(exist_ok=True)
    # Fresh validation credentials and local-only disabled endpoints; never copy production data.
    cfg = {'nodes': {key: {'endpoint': 'http://127.0.0.1:1/v1/chat/completions', 'enabled': False,
        'telemetry': {'type': 'none'}} for key in ('pc_primary', 'macbook', 'laptop_3070', 'gtx_1060')},
        'settings': {'connection': {'tunnel_host': '127.0.0.1'}, 'security': {'bind': '127.0.0.1'}, 'telemetry': {'speedtest_interval_s': 0}}}
    if not (data / 'config.json').exists():
        (data / 'config.json').write_text(json.dumps(cfg), encoding='utf-8')
    env = {k: v for k, v in os.environ.items() if not SECRET_ENV_RE.search(k) and not k.startswith('BLACKFOX_')}
    env.update(BLACKFOX_DATA=str(data), BLACKFOX_WEB=str(target / 'web'), BLACKFOX_NO_TELEMETRY='1', BLACKFOX_NO_SENSORS='1', PYTHONIOENCODING='utf-8')
    cancel, result = threading.Event(), []
    def serve():
        try:
            result.append(process_tree.run([sys.executable, '-u', str(target / 'hub_server.py'), str(port)], target, env, timeout + 5, cancel))
        except Exception as exc:
            result.append({'error': type(exc).__name__})
    thread = threading.Thread(target=serve, daemon=True)
    thread.start()
    deadline, healthy = time.monotonic() + timeout, False
    try:
        while thread.is_alive() and time.monotonic() < deadline:
            try:
                with urllib.request.urlopen('http://127.0.0.1:%d/api/auth/status' % port, timeout=1) as response:
                    body = json.loads(response.read(65536))
                    if response.status == 200 and isinstance(body, dict) and type(body.get('enabled')) is bool and type(body.get('needs_setup')) is bool:
                        healthy = True
                        break
            except (OSError, ValueError):
                time.sleep(.1)
    finally:
        cancel.set(); thread.join(12)
    return healthy and not thread.is_alive()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['init-test', 'verify', 'apply-test', 'rollback-test'])
    parser.add_argument('--target', type=Path)
    parser.add_argument('--archive', type=Path)
    parser.add_argument('--sha256')
    parser.add_argument('--release-id')
    args = parser.parse_args()
    if args.action == 'init-test':
        print(json.dumps({'target': str(release.initialize_test_target(args.target))}))
    elif args.action == 'verify':
        manifest, files = release.verify(args.archive.read_bytes(), args.sha256)
        print(json.dumps({'id': manifest['id'], 'files': len(files), 'fingerprint': manifest['fingerprint']}))
    elif args.action == 'apply-test':
        print(json.dumps(release.apply_test_bundle(args.archive.read_bytes(), args.sha256, args.target, healthcheck)))
    else:
        print(json.dumps(release.recover_test_target(args.target, args.release_id)))


if __name__ == '__main__':
    main()
