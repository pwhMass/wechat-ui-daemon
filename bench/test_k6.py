# SPDX-License-Identifier: MIT
"""Run with K6_BIN=/absolute/path/k6; all requests target a synthetic loopback server."""
import http.server
import json
import os
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path


@unittest.skipUnless(os.environ.get('K6_BIN'), 'set K6_BIN for synthetic HTTP driver checks')
class DriverTest(unittest.TestCase):
    def test_business_unknown_and_wrong_target_fail_even_when_http_is_200(self):
        for name, kind, status, body, outcome, expected_exit in [
            ('health', 'health', 200, {'status': 'ok'}, 'success', 0),
            ('unknown', 'login_status', 200, {'state': 'unknown'}, 'unexpected', 99),
            ('wrong-target', 'current', 200, {'chat': 'synthetic wrong target', 'scope': 'visible', 'items': []}, 'unexpected', 99),
            ('busy', 'current', 429, {'error': {'code': 'ui_busy'}}, 'busy', 0),
        ]:
            with self.subTest(name=name), tempfile.TemporaryDirectory() as directory:
                class Handler(http.server.BaseHTTPRequestHandler):
                    def do_GET(self):
                        raw = json.dumps(body).encode()
                        self.send_response(status)
                        self.send_header('Content-Type', 'application/json')
                        self.send_header('Content-Length', str(len(raw)))
                        self.send_header('X-Request-Id', 'mock-1')
                        self.end_headers(); self.wfile.write(raw)
                    def log_message(self, *_):
                        pass
                server = http.server.HTTPServer(('127.0.0.1', 0), Handler)
                thread = threading.Thread(target=server.serve_forever, daemon=True); thread.start()
                try:
                    log = Path(directory)/'client.jsonl'
                    env = dict(os.environ, CASE=kind, MODE='burst', CONCURRENCY='1', RUN_ID='synthetic',
                               BASE_URL=f'http://127.0.0.1:{server.server_port}')
                    result = subprocess.run([os.environ['K6_BIN'], 'run', '--quiet', '--log-format', 'raw',
                        '--console-output', str(log), str(Path(__file__).with_name('http.js'))],
                        env=env, capture_output=True, timeout=30)
                    self.assertEqual(result.returncode, expected_exit)
                    row = json.loads(next(l[l.index('{'):] for l in log.read_text().splitlines() if 'client_result' in l))
                    self.assertEqual(row['outcome'], outcome)
                    self.assertNotIn('synthetic wrong target', log.read_text())
                finally:
                    server.shutdown(); server.server_close(); thread.join(timeout=2)


if __name__ == '__main__':
    unittest.main()
