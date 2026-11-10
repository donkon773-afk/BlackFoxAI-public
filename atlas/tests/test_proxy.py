"""Reproducible boundary tests for the local TypeSafe proxy (stdlib only)."""

import http.client
import importlib.util
import os
from pathlib import Path
import threading
import unittest
from unittest.mock import patch


PROXY_PATH = Path(__file__).resolve().parents[1] / "typesafe" / "proxy.py"
SPEC = importlib.util.spec_from_file_location("typesafe_proxy_under_test", PROXY_PATH)
proxy = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(proxy)


class ProxyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.previous_port = proxy.PORT
        cls.server = proxy.ThreadingHTTPServer((proxy.HOST, 0), proxy.ProxyHandler)
        proxy.PORT = cls.server.server_address[1]
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()
        cls.thread.join(timeout=2)
        proxy.PORT = cls.previous_port

    def setUp(self):
        self.previous_key = os.environ.pop("TYPESAFE_API_KEY", None)
        self.token = "test-only-local-token"
        proxy.PROXY_TOKEN = self.token

    def tearDown(self):
        os.environ.pop("TYPESAFE_API_KEY", None)
        if self.previous_key is not None:
            os.environ["TYPESAFE_API_KEY"] = self.previous_key

    def request(self, method="POST", path="/v1/systemone", *, headers=None, body=None):
        connection = http.client.HTTPConnection(proxy.HOST, proxy.PORT, timeout=2)
        request_headers = {"Origin": "null", "X-TypeSafe-Proxy-Token": self.token}
        if body is not None:
            request_headers.update({"Content-Type": "application/json", "Content-Length": str(len(body))})
        request_headers.update(headers or {})
        connection.request(method, path, body=body, headers=request_headers)
        response = connection.getresponse()
        result = response.status, response.read()
        connection.close()
        return result

    def test_unknown_route_returns_404(self):
        self.assertEqual(self.request("GET", "/other")[0], 404)

    def test_disallowed_origin_host_and_missing_token_return_403(self):
        self.assertEqual(self.request(headers={"Origin": "https://example.invalid"})[0], 403)
        self.assertEqual(self.request(headers={"Host": "127.0.0.1:8765"})[0], 403)
        self.assertEqual(self.request(headers={"X-TypeSafe-Proxy-Token": ""})[0], 403)

    def test_oversized_body_returns_413(self):
        status, _ = self.request(headers={"Content-Length": str(proxy.MAX_BODY + 1)})
        self.assertEqual(status, 413)

    def test_non_json_content_type_returns_415(self):
        status, _ = self.request(headers={"Content-Type": "text/plain"}, body=b"{}")
        self.assertEqual(status, 415)

    def test_transfer_encoding_without_content_length_returns_400(self):
        connection = http.client.HTTPConnection(proxy.HOST, proxy.PORT, timeout=2)
        connection.putrequest("POST", "/v1/systemone")
        connection.putheader("Host", f"127.0.0.1:{proxy.PORT}")
        connection.putheader("Origin", "null")
        connection.putheader("X-TypeSafe-Proxy-Token", self.token)
        connection.putheader("Transfer-Encoding", "chunked")
        connection.endheaders()
        response = connection.getresponse()
        status = response.status
        response.read()
        connection.close()
        self.assertEqual(status, 400)

    def test_missing_api_key_returns_503(self):
        status, _ = self.request(body=b'{"state":{},"questions":{}}')
        self.assertEqual(status, 503)

    def test_stubbed_upstream_receives_fixed_route_and_returns_payload(self):
        os.environ["TYPESAFE_API_KEY"] = "unit-test-key"

        class FakeResponse:
            status = 200

            def read(self, _limit):
                return b'{"answers":{}}'

        class FakeConnection:
            def __init__(self, host, **kwargs):
                self.host = host
                self.calls = []

            def request(self, method, path, *, body, headers):
                self.calls.append((method, path, body, headers))

            def getresponse(self):
                return FakeResponse()

            def close(self):
                pass

        connections = []

        def make_connection(host, **kwargs):
            connection = FakeConnection(host, **kwargs)
            connections.append(connection)
            return connection

        body = b'{"state":{},"questions":{}}'
        with patch.object(proxy.http.client, "HTTPSConnection", side_effect=make_connection):
            status, payload = self.request(body=body)
        self.assertEqual((status, payload), (200, b'{"answers":{}}'))
        self.assertEqual(connections[0].host, "api.typesafe.ai")
        method, path, sent_body, headers = connections[0].calls[0]
        self.assertEqual((method, path, sent_body), ("POST", "/v1/systemone", body))
        self.assertEqual(headers["Authorization"], "Bearer unit-test-key")


if __name__ == "__main__":
    unittest.main()
