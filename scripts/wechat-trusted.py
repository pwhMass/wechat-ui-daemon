"""Pinned direct chat or a single authorized group delivery. Run under the managed desktop's exclusive lock."""

import hashlib
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
import time

import dbus

CONFIG = Path("/etc/wechat-ui-daemon")
API = "org.a11y.atspi."


class Refused(Exception):
    pass


def require(condition, reason):
    if not condition:
        raise Refused(reason)


def one(items):
    rows = list(items)
    require(len(rows) == 1, "missing or ambiguous control")
    return rows[0]


def digest(value):
    return hashlib.sha256(value.encode()).hexdigest()


def config(file):
    parent = CONFIG.lstat()
    require(
        stat.S_ISDIR(parent.st_mode)
        and parent.st_uid == 0
        and parent.st_mode & 0o022 == 0,
        "unsafe configuration",
    )
    with os.fdopen(
        os.open(CONFIG / file, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    ) as stream:
        meta = os.fstat(stream.fileno())
        require(
            stat.S_ISREG(meta.st_mode)
            and meta.st_size <= 512
            and meta.st_uid == 0
            and meta.st_mode & 0o7777 == 0o640
            and meta.st_nlink == 1,
            "unsafe pin permissions",
        )
        return stream.read(512).strip()


def pinned(name):
    pins = config("trusted-contact").split()
    require(
        len(pins) == 3 and all(re.fullmatch("[a-f0-9]{64}", p) for p in pins),
        "invalid pins",
    )
    require(pins[:2] == [config("trial-account"), digest(name)], "contact not allowed")
    return pins


def check_account(pid, pins):
    session = False
    for fd in Path("/proc", pid, "fd").iterdir():
        try:
            path = fd.readlink()
        except FileNotFoundError:
            continue
        for base in path.parents:
            if base.name != "db_storage":
                continue
            account, _, suffix = base.parent.name.rpartition("_")
            require(
                re.fullmatch("[a-fA-F0-9]{4}", suffix) and digest(account) == pins[0],
                "account mismatch",
            )
            session |= path == base / "session/session.db"
    require(session, "missing session")


def xdo(*args):
    return subprocess.check_output(
        ["/usr/bin/xdotool", *args], timeout=3, text=True
    ).strip()


class Desktop:
    heading = "联系人"
    authorization = staticmethod(pinned)

    def __init__(self, name):
        self.name = name
        self.pid = os.environ["CLIENT_PID"]
        self.proc = Path("/proc", self.pid)
        self.start = self.started()
        self.pins = self.authorization(name)
        self.check()
        env = dict(
            e.split(b"=", 1)
            for e in (self.proc / "environ").read_bytes().split(b"\0")
            if b"=" in e
        )
        session = dbus.bus.BusConnection(env[b"DBUS_SESSION_BUS_ADDRESS"].decode())
        address = session.get_object("org.a11y.Bus", "/org/a11y/bus").GetAddress(
            dbus_interface="org.a11y.Bus"
        )
        self.bus = dbus.bus.BusConnection(address)
        registry = self.bus.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus")
        self.app = one(
            k
            for k in self.children(
                ("org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root")
            )
            if str(
                registry.GetConnectionUnixProcessID(
                    k[0], dbus_interface="org.freedesktop.DBus"
                )
            )
            == self.pid
        )
        (self.main,) = self.children(self.app)
        self.window = xdo("getactivewindow")
        self.geometry = xdo("getwindowgeometry", "--shell", self.window)
        require(
            "WIDTH=917\nHEIGHT=667" in self.geometry
            and self.rect(self.main)[2:] == (880, 640),
            "unsupported window size",
        )

    def started(self):
        return (self.proc / "stat").read_text().split()[21]

    def check(self):
        require(
            self.started() == self.start and self.authorization(self.name) == self.pins,
            "client or authorization changed",
        )
        check_account(self.pid, self.pins)

    def obj(self, k):
        return self.bus.get_object(*k, introspect=False)

    def acc(self, k):
        return dbus.Interface(self.obj(k), API + "Accessible")

    def children(self, k):
        return self.acc(k).GetChildren()

    def label(self, k):
        return str(
            self.obj(k).Get(
                API + "Accessible",
                "Name",
                dbus_interface="org.freedesktop.DBus.Properties",
            )
        )

    def text(self, k):
        return str(self.obj(k).GetText(0, -1, dbus_interface=API + "Text"))

    def rect(self, k):
        return tuple(
            map(int, self.obj(k).GetExtents(0, dbus_interface=API + "Component"))
        )

    def find(self, k, role, label=None, depth=0):
        require(depth < 36, "unexpected layout")
        r = str(self.acc(k).GetRoleName())
        if (
            r == role
            and (label is None or self.label(k) == label)
            and self.rect(k)[2] > 0
        ):
            yield k
        if r not in (
            "list",
            "list item",
            "text",
            "push button",
            "table",
            "tree",
            "document text",
        ):
            for child in self.children(k):
                yield from self.find(child, role, label, depth + 1)

    def control(self, role, label):
        return one(self.find(self.main, role, label))

    def foreground(self):
        require(
            xdo("getactivewindow") == self.window
            and xdo("getwindowpid", self.window) == self.pid
            and xdo("getwindowgeometry", "--shell", self.window) == self.geometry,
            "window changed",
        )

    def click(self, k, popup=False):
        x, y, w, h = self.rect(k)
        require(0 < x < x + w <= 1229 and 0 < y < y + h <= 768, "outside desktop")
        self.check()
        if popup:
            bounds = self.rect(self.popup())
            px, py, pw, ph = bounds
            require(
                px <= x and py <= y and x + w <= px + pw and y + h <= py + ph,
                "control outside popup",
            )
            active = xdo("getactivewindow")
            if active == self.window:
                self.foreground()
            else:
                geometry = dict(
                    line.split("=", 1)
                    for line in xdo("getwindowgeometry", "--shell", active).splitlines()
                )
                require(
                    xdo("getwindowpid", active) == self.pid
                    and all(
                        abs(int(geometry[key]) - v * 25 / 24) <= 2
                        for key, v in zip(("X", "Y", "WIDTH", "HEIGHT"), bounds)
                    ),
                    "foreign popup",
                )
        else:
            self.foreground()
            require(list(self.children(self.app)) == [self.main], "unexpected popup")
        require(self.rect(k) == (x, y, w, h), "control moved")
        xdo(
            "mousemove",
            str(round((x + w / 2) * 917 / 880)),
            str(round((y + h / 2) * 667 / 640)),
            "click",
            "1",
        )
        time.sleep(0.4)

    def popup(self):
        windows = self.children(self.app)
        require(len(windows) == 2 and windows[0] == self.main, "unexpected popup")
        return windows[1]

    def editor(self):
        self.foreground()
        require(list(self.children(self.app)) == [self.main], "unexpected window")
        return self.control("text", self.name)

    def search_results(self):
        search = self.control("text", "搜索")
        require(not self.text(search), "search not empty")
        self.foreground()
        xdo("key", "ctrl+f")
        time.sleep(0.2)
        require(
            int(self.acc(search).GetState()[0]) & 4096 and not self.text(search),
            "no search focus",
        )
        require(
            self.obj(search).SetTextContents(
                self.name, dbus_interface=API + "EditableText"
            ),
            "search failed",
        )
        time.sleep(0.6)
        results = one(self.find(self.popup(), "list"))
        return search, results

    def open_search(self):
        search, results = self.search_results()
        rows = self.children(results)
        require(
            len(rows) >= 2
            and self.label(rows[0]) == self.heading
            and self.rect(rows[0])[3] == 32
            and self.rect(rows[1])[3] == 64,
            "unexpected chat type",
        )
        if self.heading == "群聊":
            require(
                len(rows) == 2 or self.rect(rows[2])[3] == 32, "ambiguous group results"
            )
            require(
                sum(
                    self.label(row) == "群聊" and self.rect(row)[3] == 32
                    for row in rows
                )
                == 1,
                "duplicate group section",
            )
        for row in rows[2:]:
            if self.rect(row)[3] == 32:
                if self.heading == "群聊":
                    break
                require(
                    self.label(row)
                    in ("群聊", "聊天记录", "公众号", "小程序", "搜索网络结果", "功能"),
                    "unknown section",
                )
                break
            require(
                self.label(row).casefold() != self.name.casefold(), "duplicate contact"
            )
        require(
            self.text(search) == self.name
            and self.label(rows[1]) == self.name
            and self.children(results) == rows,
            "results changed",
        )
        self.click(rows[1], True)

    def select(self):
        self.open_search()
        self.editor()
        if not list(self.find(self.main, "push button", "添加")):
            self.click(self.control("push button", "聊天信息"))
        member = self.control("push button", self.name)
        add = self.control("push button", "添加")
        mx, my, mw, mh = self.rect(member)
        require(
            (mw, mh) == (36, 59) and self.rect(add) == (mx + 44, my, 45, 59),
            "unexpected member layout",
        )
        members = [
            k
            for k in self.find(self.main, "push button")
            if self.rect(k)[2:] == (36, 59)
        ]
        require(
            members == [member] and mx == self.rect(self.main)[0] + 647,
            "not a single-member panel",
        )
        self.click(member)
        popup = self.popup()
        labels = list(self.find(popup, "label"))
        heading = one(k for k in labels if self.label(k) == "微信号：")
        x, y, w, h = self.rect(heading)
        alias = one(k for k in labels if self.rect(k)[:2] == (x + w, y))
        require(digest(self.label(alias)) == self.pins[2], "profile mismatch")
        self.click(one(self.find(popup, "push button", "发消息")), True)
        require(
            not list(self.find(self.main, "push button", "添加")),
            "profile drawer still open",
        )
        return self.editor()

    def sessions(self, *, all_titles=False):
        # Sidebar labels include message previews. Export only matching titles.
        left, top, _, _ = self.rect(self.main)
        sidebar = one(
            k
            for k in self.find(self.main, "list")
            if self.label(k) == "会话"
            and self.rect(k)[:3] == (left + 61, top + 81, 240)
        )
        rows = self.children(sidebar)
        names = [self.label(row).partition("\n")[0] for row in rows]
        self.check()
        require(rows == self.children(sidebar), "sidebar changed")
        return [
            name
            for name in names
            if name
            and (all_titles or name in (self.name, "文件传输助手"))
            and names.count(name) == 1
        ]

    def history(self, editor, *, enrich=None):
        # The main window has a separate conversation sidebar and chat list.
        def messages():
            left, top, width, _ = self.rect(self.main)
            return one(
                k
                for k in self.find(self.main, "list")
                if self.rect(k)[:3] == (left + 301, top + 81, width - 302)
            )

        view = messages()
        rows = self.children(view)
        items = [dict(kind="list_item", text=self.label(k)) for k in rows[-100:]]
        if enrich is not None:
            enrich(editor, view, rows, items)
        require(
            self.editor() == editor
            and view == messages()
            and rows == self.children(view),
            "chat changed while reading",
        )
        self.check()
        return dict(
            items=items,
            limited=len(rows) > 100,
            captured_at_unix_ms=time.time_ns() // 1_000_000,
        )

    def send(self, editor, body):
        require(not self.text(editor), "existing draft")
        self.check()
        require(
            self.obj(editor).SetTextContents(body, dbus_interface=API + "EditableText"),
            "draft failed",
        )
        time.sleep(0.25)
        button = self.control("push button", "发送")
        require(self.editor() == editor and self.text(editor) == body, "draft changed")
        require(
            self.label(button) == "发送" and self.rect(button)[2:] == (48, 29),
            "send control changed",
        )
        self.click(button)
        require(self.editor() == editor and self.text(editor) == "", "outcome unknown")
        print("editor cleared; delivery unconfirmed")


def group_rule(name):
    fields = config("group-once").split()
    require(
        len(fields) == 6
        and all(re.fullmatch("[0-9a-f]{64}", v) for v in fields[:4])
        and fields[:2] == [config("trial-account"), digest(name)]
        and fields[4].isdigit()
        and 2 <= int(fields[4]) <= 500
        and fields[5].isdigit()
        and time.time() < int(fields[5]),
        "group grant missing, mismatched or expired",
    )
    return fields


class GroupDesktop(Desktop):
    heading = "群聊"
    authorization = staticmethod(group_rule)

    def editor(self):
        editor = super().editor()
        title = self.name + "(" + self.pins[4] + ")"
        label = self.control("label", title)
        x, y, _, _ = self.rect(self.main)
        require(self.rect(label)[:2] == (x + 317, y + 46), "group title changed")
        return editor

    def select(self):
        self.open_search()
        editor = self.editor()
        self.click(self.control("push button", "聊天信息"))
        x, y, _, _ = self.rect(self.main)
        panel = one(
            k
            for k in self.find(self.main, "list")
            if self.rect(k) == (x + 629, y + 129, 250, 510)
        )
        rows = self.children(panel)
        require(
            len(rows) == int(self.pins[4]) + 1 and self.label(rows[-1]) == "添加",
            "group size changed",
        )
        members = sorted(self.label(k) for k in rows[:-1])
        require(
            all(members)
            and digest(json.dumps(members, ensure_ascii=True)) == self.pins[2]
            and self.children(panel) == rows,
            "group members changed",
        )
        self.click(self.control("push button", "聊天信息"))
        require(
            self.editor() == editor and not self.text(editor),
            "group draft or editor changed",
        )
        return editor

    def marker(self):
        directory = Path("/var/lib/wechat-ui-daemon")
        meta = directory.lstat()
        require(
            stat.S_ISDIR(meta.st_mode)
            and meta.st_uid == os.geteuid()
            and not meta.st_mode & 0o077,
            "unsafe group marker directory",
        )
        # Renewing the deadline must not authorize a second attempt.
        return directory / (".group-used-" + digest(" ".join(self.pins[:-1])))

    def send(self, editor, body):
        self.check()
        require(digest(body) == self.pins[3], "message not authorized")
        require(
            not any(r["text"] == body for r in self.history(editor)["items"]),
            "already visible",
        )
        require(
            self.editor() == editor and not self.text(editor), "existing group draft"
        )
        # Consume before drafting. Never retry automatically, even after a crash.
        try:
            fd = os.open(
                self.marker(),
                os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
                0o600,
            )
        except FileExistsError:
            raise Refused("group attempt already consumed") from None
        os.close(fd)
        super().send(editor, body)
        time.sleep(0.6)
        count = sum(r["text"] == body for r in self.history(editor)["items"])
        require(count == 1, "group outcome unknown; never resend")
        print("exact group UI readback: 1")


def title_candidates(rows):
    section = None
    for index, (label, height) in enumerate(rows):
        if height == 32:
            section = label
        elif height == 64 and section in ("联系人", "群聊") and label:
            yield index, section, label


def title_match(rows, name):
    sections = set()
    section = None
    for label, height in rows:
        if height == 32:
            require(
                label
                in (
                    "联系人",
                    "群聊",
                    "聊天记录",
                    "公众号",
                    "小程序",
                    "搜索网络结果",
                    "功能",
                )
                and label not in sections,
                "ambiguous title",
            )
            section = label
            sections.add(section)
        elif section in ("联系人", "群聊"):
            require(
                height == 64
                and not label.startswith(
                    ("显示全部", "查看更多", "更多联系人", "更多群聊")
                ),
                "ambiguous title",
            )
        elif section is None:
            raise Refused("title not found")
    matches = [
        (i, kind)
        for i, kind, title in title_candidates(rows)
        if title.partition("\n")[0].casefold() == name.casefold()
    ]
    require(matches, "title not found")
    require(len(matches) == 1, "ambiguous title")
    require(rows[matches[0][0]][0] == name, "title not found")
    return matches[0]


def avatar_point(bounds, row):
    left, top, width, height = bounds
    x, y, w, h = row
    if (
        (x, w) == (left, width)
        and width > 50
        and h >= 48
        and top + 6 <= y + 27 <= top + height - 6
    ):
        return x + 35, y + 27
    return None


def menu_sender(entries):
    if len(entries) != 2 or entries[1] != ("menu item", "拍一拍"):
        return None
    role, label = entries[0]
    if role == "menu item" and label.startswith("@  "):
        return label[3:].strip() or None
    return None


class TitleReader(Desktop):
    @staticmethod
    def authorization(name):
        account = config("trial-account")
        require(
            re.fullmatch("[a-f0-9]{64}", account) and config("reader-all") == account,
            "reader account mismatch",
        )
        return [account]

    def search_titles(self, *, list_only=False):
        search = self.control("text", "搜索")
        require(not self.text(search), "search not empty")
        try:
            search, results = self.search_results()
            rows = self.children(results)

            def snapshot():
                return [(self.label(k), self.rect(k)[3]) for k in rows]

            labels = snapshot()
            if not list_only:
                index, self.section = title_match(labels, self.name)
            require(
                self.text(search) == self.name
                and labels == snapshot()
                and self.children(results) == rows,
                "results changed",
            )
            if list_only:
                return [
                    dict(name=title, section=kind)
                    for _, kind, title in title_candidates(labels)
                ]
            self.click(rows[index], True)
            return self.editor()
        finally:
            if self.text(search) == self.name:
                self.check()
                self.foreground()
                self.popup()
                xdo("key", "Escape")
                for _ in range(15):
                    time.sleep(0.05)
                    if not self.text(search) and list(self.children(self.app)) == [
                        self.main
                    ]:
                        break
                else:
                    raise Refused("search still open")

    def avatar_sender(self, point):
        # Read the native menu label. Never activate a menu action.
        x, y = point
        self.check()
        self.foreground()
        require(list(self.children(self.app)) == [self.main], "unexpected popup")
        left, top, width, height = self.rect(self.main)
        require(
            0 < x < 1229
            and 0 < y < 768
            and left < x < left + width
            and top < y < top + height,
            "outside desktop",
        )
        menu = None
        try:
            xdo(
                "mousemove",
                str(round(x * 917 / 880)),
                str(round(y * 667 / 640)),
                "click",
                "3",
            )
            for _ in range(12):
                time.sleep(0.05)
                if list(self.children(self.app)) != [self.main]:
                    break
            else:
                return None
            menu = self.popup()
            require(
                str(self.acc(menu).GetRoleName()) == "popup menu", "unexpected popup"
            )
            mx, my, _, mh = self.rect(menu)
            if abs(mx - x) > 2 or min(abs(my - y), abs(my + mh - y)) > 2:
                return None
            return menu_sender(
                [
                    (str(self.acc(k).GetRoleName()), self.label(k))
                    for k in self.children(menu)
                ]
            )
        finally:
            if list(self.children(self.app)) != [self.main]:
                current = self.popup()
                require(
                    (menu is None or current == menu)
                    and str(self.acc(current).GetRoleName()) == "popup menu",
                    "menu changed",
                )
                active = xdo("getactivewindow")
                if active == self.window:
                    self.foreground()
                else:
                    require(xdo("getwindowpid", active) == self.pid, "foreign popup")
                    geometry = dict(
                        line.split("=", 1)
                        for line in xdo(
                            "getwindowgeometry", "--shell", active
                        ).splitlines()
                    )
                    require(
                        all(
                            abs(int(geometry[key]) - v * 25 / 24) <= 2
                            for key, v in zip(
                                ("X", "Y", "WIDTH", "HEIGHT"), self.rect(current)
                            )
                        ),
                        "foreign popup",
                    )
                require(self.popup() == current, "menu changed")
                xdo("key", "Escape")
                for _ in range(12):
                    time.sleep(0.05)
                    if list(self.children(self.app)) == [self.main]:
                        break
                else:
                    raise Refused("menu still open")

    def add_senders(self, editor, view, rows, items):
        bounds = self.rect(view)
        deadline = time.monotonic() + 15
        for item in items:
            item.update(sender=None, sender_source=None)
        probes = 0
        for k, item in zip(reversed(rows), reversed(items)):
            remaining = signal.getitimer(signal.ITIMER_REAL)[0]
            if probes >= 10 or time.monotonic() >= deadline or 0 < remaining < 5:
                break
            rect = self.rect(k)
            point = avatar_point(bounds, rect)
            if not point:
                continue
            probes += 1
            for after in (False, True):
                require(
                    self.editor() == editor
                    and self.rect(view) == bounds
                    and self.children(view) == rows
                    and self.rect(k) == rect
                    and self.label(k) == item["text"],
                    "message moved",
                )
                if not after:
                    sender = self.avatar_sender(point)
            if sender:
                item.update(sender=sender, sender_source="wechat_group_avatar_menu")

    def send(self, editor, body):
        raise Refused("read only")


def read_only(request):
    # Fixed operations only. Never pass reader input through the send dispatcher.
    require(
        isinstance(request, dict) and set(request) == {"operation", "contact"},
        "invalid reader request",
    )
    operation, name = request["operation"], request["contact"]
    require(
        operation
        in ("status", "sessions", "messages", "titles", "read_title", "find_titles")
        and isinstance(name, str)
        and name.isprintable()
        and name.strip(),
        "invalid reader request",
    )
    if operation in ("titles", "read_title", "find_titles"):
        ui = TitleReader(name)
        if operation == "titles":
            return {"names": ui.sessions(all_titles=True)}
        if operation == "find_titles":
            return {"matches": ui.search_titles(list_only=True)}
        editor = ui.search_titles()
        data = ui.history(
            editor, enrich=ui.add_senders if ui.section == "群聊" else None
        )
        return dict(data, section=ui.section)
    ui = Desktop(name)
    if operation == "status":
        return {"state": "verified"}
    if operation == "sessions":
        return {"names": ui.sessions()}
    return ui.history(ui.select())


def main():
    def timeout(*_):
        raise Refused("timeout; inspect desktop and history before retrying")

    signal.signal(signal.SIGALRM, timeout)
    signal.alarm(24 if sys.argv[1:] == ["--reader"] else 35)
    request = json.loads(sys.stdin.buffer.read(65536))
    if sys.argv[1:] == ["--reader"]:
        print(json.dumps(read_only(request)))
        return
    require(sys.argv[1:] == ["--trusted"], "missing mode")
    action, name, body = request
    require(
        action in ("check", "send", "history")
        and isinstance(name, str)
        and name
        and name.isprintable(),
        "invalid request",
    )
    require(
        isinstance(body, str)
        and (
            action in ("check", "history")
            and not body
            or action == "send"
            and body.strip()
            and len(body) <= 4096
            and all(ord(c) >= 32 or c in "\n\t" for c in body)
        ),
        "invalid body",
    )
    if digest(name) == config("trusted-contact").split()[1]:
        try:
            grant = config("group-once").split()
        except FileNotFoundError:
            grant = []
        require(
            not grant or (len(grant) == 6 and grant[1] != digest(name)),
            "ambiguous contact and group",
        )
        desktop = Desktop(name)
    else:
        require(action in ("check", "send"), "group history not allowed")
        desktop = GroupDesktop(name)
        require(not desktop.marker().exists(), "group attempt already consumed")
        if action == "send":
            require(digest(body) == desktop.pins[3], "message not authorized")
    editor = desktop.select()
    if action == "history":
        print(json.dumps(desktop.history(editor)))
    elif action == "check":
        print("verified sender and recipient")
    else:
        desktop.send(editor, body)


if __name__ == "__main__":
    try:
        main()
    except Refused as exc:
        sys.exit(str(exc))
    except Exception:
        sys.exit("desktop unavailable or changed; inspect before retrying")
