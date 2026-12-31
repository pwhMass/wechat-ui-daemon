"""Synthetic desktop checks. Never connects to WeChat."""

import importlib.util
from pathlib import Path
import unittest
import tempfile
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location(
    "trusted", Path(__file__).resolve().parents[1] / "scripts/wechat-trusted.py"
)
trusted = importlib.util.module_from_spec(spec)
spec.loader.exec_module(trusted)


class TrustedTests(unittest.TestCase):
    def test_titles(self):
        rows = [
            ("联系人", 32),
            ("Example", 64),
            ("群聊", 32),
            ("Team", 64),
            ("聊天记录", 32),
            ("Example", 64),
        ]
        self.assertEqual(trusted.title_match(rows, "Team"), (3, "群聊"))
        self.assertEqual(trusted.title_match(rows, "Example"), (1, "联系人"))
        self.assertRaises(trusted.Refused, trusted.title_match, rows, "Exam")
        self.assertRaises(
            trusted.Refused,
            trusted.title_match,
            rows[:3] + [("Example", 64)],
            "Example",
        )

    @patch.object(trusted, "xdo")
    def test_reader_select_and_list(self, xdo):
        ui = Mock(name="reader")
        ui.name = "Team"
        ui.search_results.return_value = ("search", "results")
        ui.children.return_value = ["head", "row"]
        ui.label.side_effect = {"head": "群聊", "row": "Team"}.__getitem__
        ui.rect.side_effect = lambda k: (0, 0, 100, 32 if k == "head" else 64)
        ui.control.return_value = "search"
        ui.text.side_effect = ["", "Team", "Team", ""]
        ui.children.side_effect = [["head", "row"], ["head", "row"], [ui.main]]
        self.assertEqual(
            trusted.TitleReader.search_titles(ui, list_only=True),
            [{"name": "Team", "section": "群聊"}],
        )
        xdo.assert_called_once_with("key", "Escape")
        ui.click.assert_not_called()
        ui.text.side_effect = ["", "Team", ""]
        ui.children.side_effect = None
        trusted.TitleReader.search_titles(ui)
        ui.click.assert_called_once_with("row", True)
        ui.click.reset_mock()
        ui.text.side_effect = ["", "Team", ""]
        ui.children.side_effect = [["head", "row"], ["head", "other"]]
        self.assertRaises(trusted.Refused, trusted.TitleReader.search_titles, ui)
        ui.click.assert_not_called()

    def test_incomplete_results(self):
        for row in [
            ("更多联系人", 32),
            ("联系人", 32),
            ("team", 64),
            ("Team\nalias", 64),
            ("Team", 68),
        ]:
            with self.assertRaises(trusted.Refused):
                trusted.title_match([("联系人", 32), ("Team", 64), row], "Team")

    @patch.object(trusted.time, "sleep")
    @patch.object(trusted, "xdo")
    def test_avatar_menu_read_only(self, xdo, sleep):
        ui = Mock()
        ui.popup.return_value = "menu"
        ui.children.side_effect = [
            [ui.main],
            [ui.main],
            [ui.main, "menu"],
            [1, 2],
            [ui.main, "menu"],
            [ui.main],
        ]
        xdo.return_value = ui.window
        ui.rect.side_effect = [(0, 0, 880, 640), (100, 122, 160, 78)]
        ui.acc.side_effect = lambda k: Mock(
            GetRoleName=Mock(return_value="popup menu" if k == "menu" else "menu item")
        )
        ui.label.side_effect = ["@  Example", "拍一拍"]
        self.assertEqual(trusted.TitleReader.avatar_sender(ui, (100, 200)), "Example")
        self.assertEqual(len(xdo.call_args_list), 3)
        self.assertEqual(xdo.call_args_list[1].args, ("getactivewindow",))
        self.assertEqual(xdo.call_args_list[0].args[-2:], ("click", "3"))
        self.assertEqual(xdo.call_args_list[2].args, ("key", "Escape"))
        ui.click.assert_not_called()
        ui.send.assert_not_called()

    @patch.object(trusted.time, "sleep")
    @patch.object(trusted, "xdo")
    def test_no_avatar(self, xdo, sleep):
        ui = Mock()
        ui.children.return_value = [ui.main]
        ui.rect.return_value = (0, 0, 880, 640)
        self.assertIsNone(trusted.TitleReader.avatar_sender(ui, (100, 200)))
        self.assertEqual(xdo.call_count, 1)
        self.assertRaises(
            trusted.Refused, trusted.TitleReader.avatar_sender, ui, (900, 200)
        )
        self.assertEqual(xdo.call_count, 1)
        for row in [
            (0, -27, 500, 80),
            (0, 270, 500, 80),
            (0, 50, 500, 32),
            (0, 40, 499, 80),
        ]:
            self.assertIsNone(trusted.avatar_point((0, 0, 500, 300), row))

    @patch.object(trusted.time, "sleep")
    @patch.object(trusted, "xdo")
    def test_menu_cleanup_on_interruption(self, xdo, sleep):
        ui = Mock()
        ui.popup.return_value = "menu"
        ui.children.side_effect = [[ui.main], [ui.main, "menu"], [ui.main]]
        ui.rect.return_value = (0, 0, 880, 640)
        ui.acc.return_value.GetRoleName.return_value = "popup menu"
        xdo.side_effect = [trusted.Refused("interrupted"), ui.window, None]
        with self.assertRaisesRegex(trusted.Refused, "interrupted"):
            trusted.TitleReader.avatar_sender(ui, (100, 200))
        self.assertEqual(xdo.call_args.args, ("key", "Escape"))

    def test_sender_budget(self):
        ui = Mock()
        ui.children.return_value = list(range(120))
        ui.editor.return_value = "editor"
        ui.rect.side_effect = lambda k: (
            (0, 0, 500, 900) if k == "view" else (0, (119 - k) * 60, 500, 60)
        )
        ui.label.side_effect = str
        ui.avatar_sender.return_value = "Example"
        items = [{"text": str(i)} for i in range(20, 120)]
        trusted.TitleReader.add_senders(ui, "editor", "view", list(range(120)), items)
        self.assertEqual(ui.avatar_sender.call_count, 10)
        self.assertIsNone(items[-11]["sender"])
        self.assertEqual(items[-1]["sender"], "Example")

    def test_group_sender(self):
        menu = [("menu item", "@  Example"), ("menu item", "拍一拍")]
        self.assertEqual(trusted.menu_sender(menu), "Example")
        for bad in (
            menu[::-1],
            menu[:1],
            menu + menu,
            [("label", "@  Example"), menu[1]],
        ):
            self.assertIsNone(trusted.menu_sender(bad))
        ui = Mock()
        ui.children.return_value = [1, 2]
        ui.rect.side_effect = {
            "view": (0, 20, 500, 300),
            1: (0, -60, 500, 80),
            2: (0, 20, 500, 80),
        }.__getitem__
        ui.editor.return_value = "editor"
        ui.label.return_value = "hello"
        ui.avatar_sender.return_value = "Example"
        items = [{"text": "old"}, {"text": "hello"}]
        trusted.TitleReader.add_senders(ui, "editor", "view", [1, 2], items)
        self.assertIsNone(items[0]["sender"])
        self.assertEqual(items[1]["sender"], "Example")
        ui.avatar_sender.assert_called_once_with((35, 47))
        ui.label.side_effect = ["hello", "new"]
        with self.assertRaises(trusted.Refused):
            trusted.TitleReader.add_senders(ui, "editor", "view", [1, 2], items)

    def test_reader_grant(self):
        with patch.object(trusted, "config", side_effect=["one", "two"]):
            self.assertRaises(
                trusted.Refused, trusted.TitleReader.authorization, "Team"
            )
        self.assertRaises(trusted.Refused, trusted.TitleReader.send, None, None, "x")
        self.assertRaises(
            trusted.Refused,
            trusted.read_only,
            dict(operation="read_title", contact="Team", body="x"),
        )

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

    def test_group_rule_expiry_and_target(self):
        sender, name, members, body = map(
            trusted.digest, ("sender", "team", "members", "text")
        )
        rule = " ".join([sender, name, members, body, "3", "1234"])
        with (
            patch.object(
                trusted,
                "config",
                side_effect=lambda k: sender if k == "trial-account" else rule,
            ),
            patch("time.time", return_value=1200) as now,
        ):
            self.assertEqual(trusted.group_rule("team")[3], body)
            self.assertRaises(trusted.Refused, trusted.group_rule, "Team")
            now.return_value = 1234
            self.assertRaises(trusted.Refused, trusted.group_rule, "team")

    def test_group_attempt_consumed_even_if_uncertain(self):
        ui = trusted.GroupDesktop.__new__(trusted.GroupDesktop)
        ui.pins = ["", "", "", trusted.digest("text")]
        ui.check = Mock()
        ui.editor = Mock(return_value="editor")
        ui.text = Mock(return_value="")
        ui.history = Mock(return_value={"items": []})
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(
                trusted.Desktop, "send", side_effect=trusted.Refused("unknown")
            ) as send,
        ):
            ui.marker = Mock(return_value=Path(directory) / "used")
            self.assertRaises(trusted.Refused, ui.send, "editor", "wrong")
            self.assertFalse(ui.marker().exists())
            ui.history.return_value = {"items": [{"text": "text"}]}
            self.assertRaises(trusted.Refused, ui.send, "editor", "text")
            self.assertFalse(ui.marker().exists())
            ui.history.return_value = {"items": []}
            self.assertRaises(trusted.Refused, ui.send, "editor", "text")
            self.assertTrue(ui.marker().exists())
            self.assertRaises(trusted.Refused, ui.send, "editor", "text")
            send.assert_called_once()

    def test_deadline_change_keeps_marker(self):
        ui = trusted.GroupDesktop.__new__(trusted.GroupDesktop)
        ui.pins = ["sender", "name", "members", "body", "4", "123"]
        with patch.object(
            Path,
            "lstat",
            return_value=Mock(st_uid=trusted.os.geteuid(), st_mode=0o40700),
        ):
            before = ui.marker()
            ui.pins[-1] = "456"
            self.assertEqual(before, ui.marker())

    @patch.object(trusted.signal, "alarm")
    @patch.object(trusted.signal, "signal")
    def test_refuse_same_named_direct_chat(self, *_):
        name = trusted.digest("example")
        with (
            patch.object(
                trusted,
                "config",
                return_value=" ".join(["sender", name, "a", "b", "4", "123"]),
            ),
            patch.object(trusted.sys, "argv", ["helper", "--trusted"]),
            patch.object(trusted.sys, "stdin") as stream,
            patch.object(trusted, "Desktop") as desktop,
        ):
            stream.buffer.read.return_value = b'["check","example",""]'
            self.assertRaises(trusted.Refused, trusted.main)
            desktop.assert_not_called()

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
