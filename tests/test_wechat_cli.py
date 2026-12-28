"""Offline CLI tests with synthetic chat data only."""

from io import BytesIO
import json
from pathlib import Path
import runpy
from types import SimpleNamespace
import unittest
from unittest.mock import patch

cli = runpy.run_path(str(Path(__file__).resolve().parents[1] / "scripts/wechat"))


class CliTests(unittest.TestCase):
    def test_crlf_and_limits(self):
        self.assertEqual(cli["read_body"](BytesIO(b"a\r\nb")), "a\nb")
        for body in (b"a\0", b" ", b"a\r\n" * 2049, b"\r\n" * 8193, b"z" * 4097):
            with self.assertRaises(SystemExit):
                cli["read_body"](BytesIO(body))

    # Page slicing now belongs to chat-reader. Its original regression
    # test moved with it, and this checks the compatibility command.
    @patch("subprocess.run")
    def test_linux_forwarding(self, run):
        self.args.source = "linux"
        payload = dict(
            ok=True,
            account="sender",
            source="linux",
            scope="loaded_ui_rows",
            complete=False,
            conversation=dict(name="example", id="peer"),
            messages=[{"text": "two"}],
            next_offset=2,
        )
        run.return_value = SimpleNamespace(returncode=0, stdout=json.dumps(payload))
        self.assertEqual(cli["history"](self.args, self.settings), payload)
        self.assertIn("--linux", run.call_args.args[0])
        run.assert_called_once()
        payload["source"] = "windows"
        run.return_value.stdout = json.dumps(payload)
        with self.assertRaises(SystemExit):
            cli["history"](self.args, self.settings)

    def setUp(self):
        self.args = SimpleNamespace(
            name="example",
            source="chat-reader",
            limit=3,
            offset=1,
            since=None,
            until=None,
        )
        self.settings = dict(
            reader_script=__file__,
            reader_account="sender",
            contact="example",
            contact_id="peer",
        )

    @patch("subprocess.run")
    def test_unlisted(self, run):
        self.args.name = "unlisted"
        with self.assertRaises(SystemExit):
            cli["reader"](self.args, self.settings)
        run.assert_not_called()

    @patch("subprocess.run")
    def test_wrong_identity(self, run):
        for account, contact in [("other", "peer"), ("sender", "other")]:
            run.return_value = SimpleNamespace(
                returncode=0,
                stdout=json.dumps(
                    dict(
                        ok=True,
                        account=account,
                        conversation=dict(name="example", id=contact),
                    )
                ),
            )
            with self.assertRaises(SystemExit):
                cli["reader"](self.args, self.settings)
        self.args.name = cli["FT"]
        run.return_value = SimpleNamespace(
            returncode=0,
            stdout=json.dumps(
                dict(
                    ok=True,
                    account="sender",
                    conversation=dict(name=cli["FT"], id="other"),
                )
            ),
        )
        with self.assertRaises(SystemExit):
            cli["reader"](self.args, self.settings)

    @patch("subprocess.run")
    def test_read_only_adapter(self, run):
        run.return_value = SimpleNamespace(
            returncode=0,
            stdout=json.dumps(
                dict(
                    ok=True,
                    account="sender",
                    conversation=dict(name="example", id="peer"),
                    messages=[],
                    count=0,
                )
            ),
        )
        out = cli["history"](self.args, self.settings)
        self.assertEqual(out["source"], "chat-reader")
        self.assertEqual(out["count"], 0)
        self.assertEqual(
            run.call_args.args[0][-6:],
            ["messages", "example", "-n", "3", "--offset", "1"],
        )
        run.assert_called_once()

    @patch("subprocess.run")
    def test_no_fallback(self, run):
        run.return_value = SimpleNamespace(returncode=1)
        with self.assertRaises(SystemExit):
            cli["history"](self.args, self.settings)
        run.assert_called_once()


if __name__ == "__main__":
    unittest.main()
