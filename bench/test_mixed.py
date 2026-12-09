# SPDX-License-Identifier: MIT
import json
import unittest
from mixed import FILE_NAMES, plan, sanitize, validate_targets


class MixedTest(unittest.TestCase):
    def test_manifest_has_bounded_writes_and_known_read_targets(self):
        data = plan("synthetic")
        cases = data["cases"]
        self.assertEqual(data["read_targets"], {})
        self.assertEqual(len({c["id"] for c in cases}), len(cases))
        writes = [c for c in cases if c["operation"] in ("send", "image", "file")]
        self.assertEqual(sum(c["status"] == 200 for c in writes), 7)
        self.assertEqual(sum(c["error"] == "draft_not_empty" for c in writes), 3)
        for case in cases:
            if case["operation"] == "read":
                self.assertEqual(json.loads(bytes(case["body"]))["target"], {"kind": "file_transfer"})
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
        value = {"chat": next(iter(FILE_NAMES)), "scope": "loaded", "items": [{"text": "private-synthetic-message"}], "nodes": [{"name": "private-synthetic-name"}]}
        row = sanitize(case, 200, value, "request", 10, 1, "synthetic")
        self.assertEqual(row["outcome"], "expected")
        self.assertNotIn("private-synthetic", json.dumps(row))
        self.assertEqual(sanitize(case, 429, {"error": {"code": "ui_busy"}}, "r", 1, 2, "synthetic", True)["outcome"], "busy")

    def test_explicit_read_targets_never_change_write_destinations_or_log_names(self):
        targets = {"friend": {"kind": "name", "name": "synthetic-private-contact", "chat_type": "contact"},
                   "group": {"kind": "name", "name": "synthetic-private-group", "chat_type": "group"}}
        data = plan("synthetic", targets)
        self.assertEqual(data["read_targets"], targets)
        reads = [c for c in data["cases"] if c["operation"] == "read"]
        self.assertEqual({c["chat"] for c in reads}, {"file", "friend", "group"})
        for case in data["cases"]:
            if case["operation"] in ("send", "draft") and case["body"] != list(b"{}"):
                self.assertEqual(json.loads(bytes(case["body"]))["target"], {"kind": "file_transfer"})
        friend = next(c for c in reads if c["chat"] == "friend")
        row = sanitize(friend, 200, {"chat": targets["friend"]["name"], "scope": "loaded", "items": []},
                       "r", 1, 1, "synthetic", read_targets=targets)
        self.assertEqual((row["outcome"], row["chat_alias"]), ("expected", "friend"))
        self.assertNotIn("synthetic-private", json.dumps(row))
        current = next(c for c in data["cases"] if c["chat"] == "either")
        for alias, expected in [("friend", "expected"), ("group", "unexpected")]:
            row = sanitize(current, 200, {"chat": targets[alias]["name"], "scope": "loaded", "items": []},
                           "r", 1, 1, "synthetic", read_targets=targets)
            self.assertEqual(row["outcome"], expected)

    def test_configuration_rejects_unknown_aliases_invalid_types_and_bad_targets(self):
        for value in [[], {"file": {"kind": "file_transfer"}}, {"friend": {"kind": "file_transfer"}},
                      {"friend": {"kind": "name", "name": ""}},
                      {"friend": {"kind": "name", "name": "x", "chat_type": "friend"}},
                      {"friend": {"kind": "name", "name": "x", "extra": True}},
                      {"friend": {"kind": "name", "name": "bad\nname"}}]:
            with self.subTest(value=value), self.assertRaises(ValueError):
                validate_targets(value)


if __name__ == "__main__":
    unittest.main()
