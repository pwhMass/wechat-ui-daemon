# SPDX-License-Identifier: MIT
import json
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs
from unittest.mock import patch

import httpx

from wechat_ui_client import APIError, ProtocolError, Target, TransportError, WeChatClient
from wechat_ui_client.client import CHUNK_BYTES


class ClientTests(unittest.TestCase):
    def client(self, handler):
        client = WeChatClient(transport=httpx.MockTransport(handler))
        self.addCleanup(client.close)
        return client

    def test_connection_config_supplies_ca_and_bearer_key(self):
        key = "a" * 64

        def handler(request):
            self.assertEqual(str(request.url), "https://example.test/health")
            self.assertEqual(request.headers["authorization"], f"Bearer {key}")
            return httpx.Response(200, json={"status": "ok"})

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "connection.json"
            config = {"base_url": "https://example.test", "root_ca": "test-ca", "api_key": key}
            path.write_text(json.dumps(config), encoding="utf-8")
            transport = httpx.MockTransport(handler)
            with (
                patch("wechat_ui_client.client.ssl.create_default_context") as tls,
                patch("wechat_ui_client.client.httpx.HTTPTransport", return_value=transport) as create,
            ):
                with WeChatClient.from_config(path) as client:
                    self.assertEqual(client.health()["status"], "ok")
                tls.assert_called_once_with(cadata="test-ca")
                create.assert_called_once_with(verify=tls.return_value, retries=0, trust_env=False)

        for invalid in ["http://example.test", "https://secret@example.test", "https://example.test/path"]:
            with self.subTest(url=invalid), tempfile.TemporaryDirectory() as directory:
                path = Path(directory) / "connection.json"
                path.write_text(json.dumps({**config, "base_url": invalid}), encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "HTTPS origin"):
                    WeChatClient.from_config(path)

    def test_explicit_targets_preserve_chat_type_and_omit_absent_fields(self):
        for target, expected in [
            (Target.file_transfer(), {"kind": "file_transfer"}),
            (Target.named("同名目标"), {"kind": "name", "name": "同名目标"}),
            (Target.contact("同名目标"), {"kind": "name", "name": "同名目标", "chat_type": "contact"}),
            (Target.group("同名目标"), {"kind": "name", "name": "同名目标", "chat_type": "group"}),
        ]:
            with self.subTest(target=target):
                def handler(request):
                    self.assertEqual(request.url.path, "/v1/messages/read")
                    self.assertEqual(json.loads(request.content), {"target": expected, "limit": 7})
                    return httpx.Response(200, json={"items": [], "future_field": True})
                self.assertTrue(self.client(handler).read_messages(target, limit=7)["future_field"])

    def test_invalid_target_combinations_are_not_silently_downgraded(self):
        for args in [("file_transfer", "wrong"), ("name", None), ("name", "name", "friend"), ("other",)]:
            with self.subTest(args=args), self.assertRaises(ValueError):
                Target(*args)

    def test_all_public_json_endpoints_use_the_expected_method_and_body(self):
        seen = []
        def handler(request):
            seen.append((request.method, request.url.path, json.loads(request.content) if request.content else None))
            return httpx.Response(200, json={"state": "accepted_by_ui"})
        client = self.client(handler)
        for method in [client.health, client.runtime]:
            method()
        client.read_messages(Target.file_transfer())
        receipt = client.send_message(Target.group("群"), "中文\n🙂")
        self.assertEqual(seen, [
            ("GET", "/health", None), ("GET", "/v1/runtime", None),
            ("POST", "/v1/messages/read", {"target": {"kind": "file_transfer"}, "limit": 20}),
            ("POST", "/v1/messages/send", {"target": {"kind": "name", "name": "群", "chat_type": "group"}, "text": "中文\n🙂"}),
        ])
        self.assertEqual(receipt["state"], "accepted_by_ui")
        for name in ("login_status", "start_login", "login_qr"):
            self.assertFalse(hasattr(client, name))
        self.assertTrue(callable(client.login))
        self.assertFalse(hasattr(client, "ui_tree"))
        self.assertFalse(hasattr(client, "current_messages"))
        self.assertFalse(hasattr(client, "prepare_draft"))
        with self.assertRaises(TypeError):
            client.read_messages()

    def test_qr_returns_png_bytes_and_rejects_html_or_a_json_success(self):
        png = b"\x89PNG\r\n\x1a\nsynthetic"
        client = self.client(lambda request: httpx.Response(200, content=png, headers={"Content-Type": "image/png"}))
        self.assertEqual(client._login_qr(timeout=httpx.Timeout(10)), png)
        for content, media in [(b"<html>proxy</html>", "text/html"), (b"{}", "image/png")]:
            client = self.client(lambda request: httpx.Response(200, content=content, headers={"Content-Type": media}))
            with self.assertRaises(ProtocolError) as caught:
                client._login_qr(timeout=httpx.Timeout(10))
            self.assertFalse(caught.exception.outcome_unknown)

    def test_raw_media_uploads_encode_names_and_preserve_bytes(self):
        seen = []
        def handler(request):
            seen.append(request)
            self.assertEqual(request.headers["content-type"], "application/octet-stream")
            self.assertEqual(request.content, b"\x00\xff\nsynthetic")
            self.assertEqual(dict(request.url.params)["chat_type"], "contact")
            return httpx.Response(200, json={"state": "accepted_by_ui"})
        client = self.client(handler)
        target = Target.contact("中文 #?&")
        client.send_image(target, b"\x00\xff\nsynthetic")
        client.send_file(target, b"\x00\xff\nsynthetic", filename="文件 #?&.txt")
        self.assertEqual(seen[0].url.path, "/v1/messages/send-image")
        self.assertNotIn("filename", seen[0].url.params)
        self.assertEqual(seen[1].url.params["filename"], "文件 #?&.txt")
        self.assertEqual(seen[1].url.params["name"], "中文 #?&")

    def test_path_upload_streams_bounded_chunks_and_closes_the_file_on_failure(self):
        class Capture(httpx.BaseTransport):
            def handle_request(transport, request):
                chunks = list(request.stream)
                self.assertEqual([len(chunk) for chunk in chunks], [CHUNK_BYTES, CHUNK_BYTES, 9])
                self.assertEqual(int(request.headers["content-length"]), CHUNK_BYTES * 2 + 9)
                self.assertEqual(request.url.params["filename"], "合成 #?.bin")
                return httpx.Response(413, json={"error": {"code": "file_too_large", "message": "too large"}})
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "合成 #?.bin"
            path.write_bytes(b"x" * (CHUNK_BYTES * 2 + 9))
            stream = path.open("rb")
            with patch("wechat_ui_client.client.Path.open", return_value=stream):
                with WeChatClient(transport=Capture()) as client:
                    with self.assertRaises(APIError):
                        client.send_file(Target.file_transfer(), path)
            self.assertTrue(stream.closed)
            path.unlink()
            self.assertFalse(path.exists())

    def test_bytes_need_a_filename_and_missing_paths_never_make_an_http_request(self):
        calls = []
        client = self.client(lambda request: calls.append(request))
        with self.assertRaises(ValueError):
            client.send_file(Target.file_transfer(), b"text")
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaises(FileNotFoundError):
                client.send_image(Target.file_transfer(), Path(directory) / "missing.png")
        self.assertEqual(calls, [])

    def test_structured_errors_keep_code_id_and_uncertainty_without_retry(self):
        for code, unknown in [("send_outcome_unknown", True), ("file_prepare_unknown", True),
                              ("draft_not_empty", False), ("login_session_changed", False),
                              ("ui_busy", False), ("future_error_code", False)]:
            calls = []
            def handler(request):
                calls.append(request)
                return httpx.Response(409, headers={"X-Request-Id": "server-123"},
                                      json={"error": {"code": code, "message": "synthetic error"}})
            with self.subTest(code=code), self.assertRaises(APIError) as caught:
                self.client(handler).send_message(Target.file_transfer(), "text")
            error = caught.exception
            self.assertEqual((error.status_code, error.code, error.message, error.request_id),
                             (409, code, "synthetic error", "server-123"))
            self.assertEqual(error.outcome_unknown, unknown)
            self.assertEqual(len(calls), 1)

    def test_invalid_error_bodies_and_redirects_never_become_success_or_retries(self):
        for status, body in [(502, b"<html>gateway</html>"), (400, b"[]"), (307, b"")]:
            calls = []
            def handler(request):
                calls.append(request)
                return httpx.Response(status, content=body, headers={"Location": "/second"})
            with self.subTest(status=status), self.assertRaises(APIError) as caught:
                self.client(handler).send_message(Target.file_transfer(), "text")
            self.assertEqual(caught.exception.code, "http_error")
            self.assertTrue(caught.exception.outcome_unknown)
            self.assertEqual(len(calls), 1)

    def test_success_must_be_a_json_object(self):
        for body in [b"not-json", b"null", b"[]", b"42"]:
            client = self.client(lambda request: httpx.Response(200, content=body, headers={"X-Request-Id": "bad-success"}))
            with self.subTest(body=body), self.assertRaises(ProtocolError) as caught:
                client.send_message(Target.file_transfer(), "text")
            self.assertTrue(caught.exception.outcome_unknown)
            self.assertEqual(caught.exception.request_id, "bad-success")

    def test_timeout_and_disconnect_are_not_retried(self):
        for failure in [httpx.ReadTimeout, httpx.WriteError, httpx.RemoteProtocolError]:
            for write in [False, True]:
                calls = []
                def handler(request):
                    calls.append(request)
                    raise failure("synthetic connection failure", request=request)
                client = self.client(handler)
                with self.subTest(failure=failure, write=write), self.assertRaises(TransportError) as caught:
                    if write:
                        client.send_message(Target.file_transfer(), "text")
                    else:
                        client.health()
                self.assertIsInstance(caught.exception.__cause__, failure)
                self.assertEqual(caught.exception.outcome_unknown, write)
                self.assertEqual(len(calls), 1)

    def test_base_path_timeout_headers_and_context_manager(self):
        seen = []
        def handler(request):
            seen.append(request)
            return httpx.Response(200, json={"status": "ok"})
        with WeChatClient("http://example.test/api", timeout=37, headers={"X-Client-Request-Id": "test"},
                          transport=httpx.MockTransport(handler)) as client:
            client.health()
        self.assertEqual(seen[0].url.path, "/api/health")
        self.assertEqual(seen[0].extensions["timeout"]["read"], 37)
        self.assertEqual(seen[0].headers["x-client-request-id"], "test")
        with self.assertRaises(RuntimeError):
            client.health()
        for url in ["file:///tmp/socket", "http://", "http://localhost?key=value", "http://localhost/#fragment"]:
            with self.subTest(url=url), self.assertRaises(ValueError):
                WeChatClient(url)


class WireTests(unittest.TestCase):
    def test_real_http_reads_and_uploads_with_unicode_query_and_exact_binary_body(self):
        records = []
        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"
            def do_POST(self):
                body = self.rfile.read(int(self.headers["Content-Length"]))
                records.append((self.path, self.headers["Content-Type"], body))
                payload = b'{"state":"accepted_by_ui","items":[]}'
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)
            def log_message(self, *args):
                pass
        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory() as directory:
                path = Path(directory) / "中文 #?.bin"
                path.write_bytes(b"\x00\xff\n" * 100)
                with WeChatClient(f"http://127.0.0.1:{server.server_port}") as client:
                    client.read_messages(Target.group("群 #?"))
                    client.send_file(Target.file_transfer(), path)
            self.assertEqual(json.loads(records[0][2])["target"]["chat_type"], "group")
            query = parse_qs(records[1][0].split("?", 1)[1])
            self.assertEqual(query, {"kind": ["file_transfer"], "filename": ["中文 #?.bin"]})
            self.assertEqual(records[1][1], "application/octet-stream")
            self.assertEqual(records[1][2], b"\x00\xff\n" * 100)
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)


if __name__ == "__main__":
    unittest.main()
