"""Synthetic desktop checks. Never connects to WeChat."""

import importlib.util
from pathlib import Path
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location(
    "trusted", Path(__file__).resolve().parents[1] / "scripts/wechat-trusted.py"
)
trusted = importlib.util.module_from_spec(spec)
spec.loader.exec_module(trusted)


class TrustedTests(unittest.TestCase):
    def test_exact_pins(self):
        sender, recipient, profile = map(
            trusted.digest, ("sender", "recipient", "profile")
        )
        with patch.object(
            trusted,
            "config",
            side_effect=lambda key: (
                sender
                if key == "trial-account"
                else " ".join([sender, recipient, profile])
            ),
        ):
            self.assertEqual(trusted.pinned("recipient"), [sender, recipient, profile])
            self.assertRaises(trusted.Refused, trusted.pinned, "Recipient")

    def test_changed_sender(self):
        with patch.object(
            trusted,
            "config",
            side_effect=[
                " ".join(map(trusted.digest, ("old", "recipient", "profile"))),
                trusted.digest("new"),
            ],
        ):
            self.assertRaises(trusted.Refused, trusted.pinned, "recipient")

    def test_ambiguous_controls(self):
        for values in [[], [1, 2]]:
            self.assertRaises(trusted.Refused, trusted.one, values)

    @patch.object(trusted, "Desktop")
    def test_read_only_requests(self, desktop):
        for request in (
            ["send", "person", "text"],
            {"operation": "send", "contact": "person"},
            {"operation": "messages", "contact": "person", "body": "text"},
        ):
            self.assertRaises(trusted.Refused, trusted.read_only, request)
        desktop.assert_not_called()
        for operation in ("status", "sessions", "messages"):
            trusted.read_only(dict(operation=operation, contact="person"))
        desktop.return_value.send.assert_not_called()
        desktop.return_value.history.assert_called_once()

    def test_existing_draft(self):
        ui = Mock()
        ui.text.return_value = "unfinished"
        self.assertRaises(trusted.Refused, trusted.Desktop.send, ui, "editor", "body")
        ui.obj.assert_not_called()
        ui.click.assert_not_called()

    @patch("time.sleep")
    def test_changed_editor_or_text(self, _):
        for editor, text in [("other", "body"), ("editor", "changed")]:
            ui = Mock()
            ui.text.side_effect = ["", text]
            ui.editor.return_value = editor
            self.assertRaises(
                trusted.Refused, trusted.Desktop.send, ui, "editor", "body"
            )
            ui.click.assert_not_called()

    @patch("time.sleep")
    def test_uncertain_send_never_retries(self, _):
        ui = Mock()
        ui.text.side_effect = ["", "body", "body"]
        ui.editor.return_value = "editor"
        ui.label.return_value = "发送"
        ui.rect.return_value = (100, 100, 48, 29)
        self.assertRaises(trusted.Refused, trusted.Desktop.send, ui, "editor", "body")
        ui.click.assert_called_once()


if __name__ == "__main__":
    unittest.main()
