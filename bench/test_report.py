# SPDX-License-Identifier: MIT
import json
import tempfile
import unittest
from pathlib import Path
from report import summarize


class ReportTest(unittest.TestCase):
    def test_busy_is_separate_and_missing_server_events_are_not_silently_dropped(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            case = {'case_id': 'pilot', 'client_file': 'client.jsonl', 'summary_file': 'native.json', 'elapsed_s': 2}
            (root/'manifest.json').write_text(json.dumps({'run_id': 'r', 'cases': [case]}))
            clients = [{'event': 'client_result', 'run_id': 'r', 'case_id': 'pilot', 'request_id': str(i),
                        'client_request_id': str(i), 'outcome': outcome, 'http_status': status,
                        'error_code': code, 'client_roundtrip_ms': elapsed}
                       for i, (outcome, status, code, elapsed) in enumerate([
                           ('success', 200, '', 500), ('busy', 429, 'ui_busy', 1), ('unexpected', 0, '', 1000)])]
            (root/'client.jsonl').write_text('\n'.join(map(json.dumps, clients)))
            events = [dict(event='queue', outcome='admitted'), dict(event='ui_complete',
                       ui_operation_ms=450, queue_wait_ms=40, capture_count=1, node_dbus_call_count=8,
                       node_dbus_error_count=0, node_dbus_ms=400, dbus_call_count=10,
                       draft_write_attempted=False, send_click_attempted=False),
                      dict(event='capture_path', mode='full_capture', reason='first_discovery'),
                      dict(event='editor_delete', expected_range=True, after_press_ms=35),
                      dict(event='http_complete', http_handler_ms=499)]
            (root/'server-events.jsonl').write_text('\n'.join(json.dumps({'fields': {**e, 'run_id': 'r', 'request_id': '0'}}) for e in events))
            (root/'native.json').write_text(json.dumps({'metrics': {'http_reqs': {'values': {'count': 3}}}}))
            summary = summarize(root)['cases'][0]
            self.assertEqual(summary['success_roundtrip_ms']['p95'], 500)
            self.assertEqual(summary['busy_roundtrip_ms']['p95'], 1)
            self.assertEqual(summary['missing_server_http'], 2)
            self.assertEqual(summary['outcomes']['unexpected'], 1)
            self.assertEqual(summary['client_log_missing'], 0)
            self.assertEqual(summary['capture_path_reason_counts'], {'full_capture:first_discovery': 1})
            self.assertEqual(summary['dbus_calls'], 10)
            self.assertEqual(summary['node_dbus_calls'], 8)
            self.assertEqual(summary['editor_delete_after_press_ms']['p50'], 35)


if __name__ == '__main__':
    unittest.main()
