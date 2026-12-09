# SPDX-License-Identifier: MIT
import json
import unittest
from mixed import CHATS, plan, sanitize


class MixedTest(unittest.TestCase):
    def test_manifest_has_bounded_writes_and_known_read_targets(self):
        data = plan("synthetic")
        cases = data["cases"]
        self.assertEqual(len({c["id"] for c in cases}), len(cases))
        writes = [c for c in cases if c["operation"] in ("send", "image", "file")]
        self.assertEqual(sum(c["status"] == 200 for c in writes), 7)
        self.assertEqual(sum(c["error"] == "draft_not_empty" for c in writes), 3)
        for case in cases:
            if case["operation"] in ("send", "draft") and case["body"] != list(b"{}"):
                self.assertEqual(json.loads(bytes(case["body"]))["target"], {"kind": "file_transfer"})
            if case["operation"] in ("image", "file"):
                self.assertIn("kind=file_transfer", case["path"])
                self.assertLess(len(case["body"]), 16384)
        flattened = [key for phase in data["phases"] for key in phase["cases"]]
        self.assertEqual(set(flattened), {c["id"] for c in cases})
        self.assertEqual(len(flattened), len(cases))

    def test_logs_never_keep_message_text_or_snapshot_names(self):
        case = next(c for c in plan("synthetic")["cases"] if c["id"] == "cold")
        value = {"chat": next(k for k, v in CHATS.items() if v == "file"), "scope": "loaded", "items": [{"text": "private-synthetic-message"}], "nodes": [{"name": "private-synthetic-name"}]}
        row = sanitize(case, 200, value, "request", 10, 1, "synthetic")
        self.assertEqual(row["outcome"], "expected")
        self.assertNotIn("private-synthetic", json.dumps(row))
        self.assertEqual(sanitize(case, 429, {"error": {"code": "ui_busy"}}, "r", 1, 2, "synthetic", True)["outcome"], "busy")


if __name__ == "__main__":
    unittest.main()
