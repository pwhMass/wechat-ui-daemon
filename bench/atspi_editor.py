# SPDX-License-Identifier: MIT
"""Same-user diagnostic editor probe. No sends; clears only one exact owned value."""
import os
from pathlib import Path
from gi.repository import Gio, GLib


class EditorProbe:
    def __init__(self, pid, chat='文件传输助手'):
        self.pid, self.chat = pid, chat
        assert Path(f'/proc/{pid}').stat().st_uid == os.getuid(), 'run as the WeChat user'
        starttime = Path(f'/proc/{pid}/stat').read_text().rsplit(') ', 1)[1].split()[19]
        env = dict(v.split(b'=', 1) for v in Path(f'/proc/{pid}/environ').read_bytes().split(b'\0') if b'=' in v)
        flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
        def connect(address): return Gio.DBusConnection.new_for_address_sync(address, flags, None, None)
        def call(bus, dest, path, interface, method, value=None):
            return bus.call_sync(dest, path, interface, method, value, None, Gio.DBusCallFlags.NONE, 3000, None).unpack()
        def prop(bus, dest, path, interface, key):
            return call(bus, dest, path, 'org.freedesktop.DBus.Properties', 'Get', GLib.Variant('(ss)', (interface, key)))[0]
        session = connect(env[b'DBUS_SESSION_BUS_ADDRESS'].decode())
        bus = connect(call(session, 'org.a11y.Bus', '/org/a11y/bus', 'org.a11y.Bus', 'GetAddress')[0])
        ai = 'org.a11y.atspi.Accessible'; ti = 'org.a11y.atspi.Text'; ei = 'org.a11y.atspi.EditableText'
        roots = []
        for dest, path in call(bus, 'org.a11y.atspi.Registry', '/org/a11y/atspi/accessible/root', ai, 'GetChildren')[0]:
            owner = call(bus, 'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'GetConnectionUnixProcessID', GLib.Variant('(s)', (dest,)))[0]
            if owner == pid: roots.append((dest, path))
        assert len(roots) == 1
        stack = roots[:]; seen = set(); editors = []
        while stack:
            dest, path = stack.pop()
            if (dest, path) in seen or path.endswith('/null'): continue
            seen.add((dest, path)); assert len(seen) <= 1500
            role = call(bus, dest, path, ai, 'GetRoleName')[0]
            if role == 'list': continue
            if (role == 'text'
                and prop(bus, dest, path, ai, 'Name') == chat
                and ei in call(bus, dest, path, ai, 'GetInterfaces')[0]): editors.append((dest, path))
            stack.extend(call(bus, dest, path, ai, 'GetChildren')[0])
        assert len(editors) == 1
        dest, path = editors[0]
        self.starttime, self.prop, self.call = starttime, prop, call
        self.bus, self.dest, self.path, self.ai, self.ti, self.ei = bus, dest, path, ai, ti, ei

    def read(self):
        assert Path(f'/proc/{self.pid}/stat').read_text().rsplit(') ', 1)[1].split()[19] == self.starttime
        assert self.prop(self.bus, self.dest, self.path, self.ai, 'Name') == self.chat, 'chat changed; no cleanup'
        count = self.prop(self.bus, self.dest, self.path, self.ti, 'CharacterCount')
        assert 0 <= count <= 4096
        return self.call(self.bus, self.dest, self.path, self.ti, 'GetText', GLib.Variant('(ii)', (0, count)))[0] if count else ''

    def clear_exact(self, expected):
        assert expected and self.read() == expected, 'unrecognized draft preserved'
        accepted = self.call(self.bus, self.dest, self.path, self.ei, 'SetTextContents', GLib.Variant('(s)', ('',)))[0]
        assert accepted and self.read() == '', 'owned draft cleanup failed'
