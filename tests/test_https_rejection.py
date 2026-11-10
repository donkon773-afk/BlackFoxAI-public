"""Rejected TLS POST must retain its HTTP status, even with separate TLS records."""
import http.server
import http.client
import ssl
import subprocess
import threading
import time
import urllib.error
import urllib.request

import shield
from test_release_regressions import isolated_module


def test_unauthenticated_https_post_receives_401(isolated_module, tmp_path):
    cert, key = tmp_path / 'test.crt', tmp_path / 'test.key'
    subprocess.run([shield.find_openssl(), 'req', '-x509', '-newkey', 'rsa:2048', '-nodes',
                    '-keyout', str(key), '-out', str(cert), '-days', '1', '-subj', '/CN=localhost',
                    '-addext', 'subjectAltName=DNS:localhost'], check=True, capture_output=True)
    class Handler(isolated_module.RequestHandler):
        def _gate(self, path):
            self._json({'auth_required': True}, 401)
            return None, True
    server = isolated_module.HubServer(('127.0.0.1', 0), Handler)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert, key)
    server.tls_ctx = ctx
    threading.Thread(target=server.serve_forever, daemon=True).start()
    client = ssl.create_default_context(cafile=str(cert))
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), urllib.request.HTTPSHandler(context=client))
    try:
        delayed = http.client.HTTPSConnection('localhost', server.server_port, context=client, timeout=3)
        try:
            delayed.putrequest('POST', '/api/state')
            # Bastion Э0b (H2): изменяющий /api/* без application/json получает 415 раньше входа — шлём JSON
            delayed.putheader('Content-Type', 'application/json')
            delayed.putheader('Content-Length', '2')
            delayed.endheaders()
            time.sleep(.05)
            delayed.send(b'{}')
            response = delayed.getresponse()
            assert response.status == 401
            assert b'auth_required' in response.read()
        finally:
            delayed.close()
        for _ in range(10):
            req = urllib.request.Request(f'https://localhost:{server.server_port}/api/state', data=b'{}',
                                         headers={'Content-Type': 'application/json'})
            try:
                opener.open(req, timeout=3)
                raise AssertionError('Denied endpoint returned success')
            except urllib.error.HTTPError as exc:
                assert exc.code == 401
                assert b'auth_required' in exc.read()
                exc.close()
    finally:
        server.shutdown()
        server.server_close()
