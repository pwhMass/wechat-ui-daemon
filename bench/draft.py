#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Finite draft-only HTTP acceptance and timings. Linux/Gio, same user as WeChat.

Cleanup only clears an exact known test value after every HTTP caller has completed.
There is no send request, keyboard action, retry, or overwrite of an existing draft.
"""
import argparse
import concurrent.futures
import hashlib
import json
import os
import re
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path
from gi.repository import Gio, GLib


def loopback(value):
    if not re.fullmatch(r'http://(127\.0\.0\.1|localhost):[0-9]+', value):
        raise argparse.ArgumentTypeError('URL must be loopback with an explicit port')
    return value


def main(args):
    root = args.output.resolve(); root.mkdir(parents=True, exist_ok=False)
    rows = []; allowed = set(); next_id = 0; lock = threading.Lock()
    def request(base, path, body=None, case=None, chars=None):
        nonlocal next_id
        with lock:
            next_id += 1; client_id = str(next_id)
        headers = {'Content-Type': 'application/json'}
        if case:
            headers.update({'X-Bench-Run-Id': args.run_id, 'X-Bench-Case-Id': case,
                            'X-Client-Request-Id': client_id})
        req = urllib.request.Request(base+path, data=None if body is None else json.dumps(body).encode(), headers=headers)
        started = time.monotonic()
        try:
            response = urllib.request.urlopen(req, timeout=90)
        except urllib.error.HTTPError as error:
            response = error
        with response:
            status = response.code; raw = response.read(); body = json.loads(raw) if raw else {}; request_id = response.headers.get('X-Request-Id')
        elapsed = (time.monotonic()-started)*1000
        if case:
            assert request_id, 'missing internal correlation id'
            record = {'case_id': case, 'request_id': request_id, 'client_request_id': client_id,
                      'http_status': status, 'error_code': body.get('error', {}).get('code', ''),
                      'state': body.get('state', ''), 'text_chars': chars, 'roundtrip_ms': elapsed}
            with lock: rows.append(record)
        return status, body
    def api(path, body=None, case=None, chars=None):
        return request(args.base_url, path, body, case, chars)
    def original(path, body=None):
        status, value = request(args.runtime_url, path, body); assert status == 200
        return value

    original('/v1/messages/read', {'target': {'kind': 'file_transfer'}, 'limit': 100})
    before = original('/v1/messages/current?limit=100')
    assert before['chat'] == '文件传输助手'
    pid = original('/v1/runtime')['wechat_pid']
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
        if (call(bus, dest, path, ai, 'GetRoleName')[0] == 'text'
            and prop(bus, dest, path, ai, 'Name') == '文件传输助手'
            and ei in call(bus, dest, path, ai, 'GetInterfaces')[0]): editors.append((dest, path))
        stack.extend(call(bus, dest, path, ai, 'GetChildren')[0])
    assert len(editors) == 1
    dest, path = editors[0]
    def read_editor():
        assert Path(f'/proc/{pid}/stat').read_text().rsplit(') ', 1)[1].split()[19] == starttime
        assert prop(bus, dest, path, ai, 'Name') == '文件传输助手', 'chat changed; no cleanup'
        count = prop(bus, dest, path, ti, 'CharacterCount'); assert 0 <= count <= 4096
        return call(bus, dest, path, ti, 'GetText', GLib.Variant('(ii)', (0, count)))[0] if count else ''
    def cleanup():
        current = read_editor()
        if current:
            assert current in allowed, 'unrecognized text preserved; cleanup skipped'
            accepted = call(bus, dest, path, ei, 'SetTextContents', GLib.Variant('(s)', ('',)))[0]
            assert accepted and read_editor() == '', 'owned draft cleanup failed'
    def draft(text, case):
        with lock: allowed.add(text)
        return api('/v1/messages/draft', {'target': {'kind': 'file_transfer'}, 'text': text}, case, len(text))
    def single(text, case):
        assert read_editor() == '', 'existing draft preserved'
        try:
            status, result = draft(text, case)
            assert status == 200 and result.get('state') == 'draft_ready', 'draft not confirmed'
            assert result['text_chars'] == len(text) and read_editor() == text, 'full readback mismatch'
        finally: cleanup()
    assert read_editor() == '', 'existing draft preserved; abort'
    # Guard against accidentally exercising the general router.
    assert api('/v1/messages/send', {})[0] == 404, 'send endpoint must be absent'
    assert api('/v1/wechat/login/start', {})[0] == 404, 'login endpoint must be absent'
    assert api('/v1/wechat/login/status')[1]['state'] == 'logged_in'
    try:
        for i in range(args.samples): single(f'草稿性能测试 {i} 🙂', 'draft-sequential')
        for case, text in [('unicode', '中文草稿\n第二行🙂👨‍👩‍👧‍👦'), ('whitespace', ' \n\t '), ('boundary', '🙂'*2000)]: single(text, 'draft-'+case)
        seed = '已有的测试草稿🙂'
        try:
            assert draft(seed, 'draft-conflict-seed')[0] == 200
            for value in [seed, '不应覆盖已有草稿']:
                status, result = draft(value, 'draft-conflict')
                assert status == 409 and result.get('error', {}).get('code') == 'draft_not_empty'
                assert read_editor() == seed, 'existing draft overwritten'
        finally: cleanup()
        for count in [4, 16]:
            barrier = threading.Barrier(count)
            values = [f'并发草稿 {count}-{i} 🙂' for i in range(count)]
            def compete(i):
                barrier.wait(timeout=10); return i, draft(values[i], f'draft-burst-{count}')
            try:
                with concurrent.futures.ThreadPoolExecutor(max_workers=count) as pool:
                    results = list(pool.map(compete, range(count)))
                winners = [i for i, (status, _) in results if status == 200]
                assert len(winners) == 1, 'expected exactly one draft writer'
                assert all(status == 200 or (status == 409 and body.get('error', {}).get('code') == 'draft_not_empty') or (status == 429 and body.get('error', {}).get('code') == 'ui_busy') for _, (status, body) in results)
                assert read_editor() == values[winners[0]], 'concurrent draft overwritten'
            finally: cleanup()
        count = 8; barrier = threading.Barrier(count); mixed_text = '混合读写测试🙂'
        def mixed(i):
            barrier.wait(timeout=10)
            return draft(mixed_text, 'mixed-write') if i == 0 else api('/v1/messages/current?limit=100', case='mixed-read')
        try:
            with concurrent.futures.ThreadPoolExecutor(max_workers=count) as pool: results = list(pool.map(mixed, range(count)))
            assert all(status == 200 for status, _ in results), 'mixed command failed'
            assert read_editor() == mixed_text
        finally: cleanup()
        time.sleep(5.1)
        single('过期后写入🙂', 'draft-expired')
        original('/v1/messages/read', {'target': {'kind': 'name', 'name': '微信团队'}})
        # The same editor ref may change its meaning; let the HTTP command reopen File Transfer.
        try:
            status, result = draft('切换后写入🙂', 'draft-switch')
            assert status == 200 and result.get('state') == 'draft_ready'
            assert read_editor() == '切换后写入🙂'
        finally: cleanup()
        after = original('/v1/messages/current?limit=100')
        assert [i['text'] for i in before['items']] == [i['text'] for i in after['items']], 'history changed; contents omitted'
        assert read_editor() == ''
        passed = True
    finally:
        (root/'client.jsonl').write_text(''.join(json.dumps(r)+'\n' for r in rows))
        (root/'acceptance.json').write_text(json.dumps({'run_id': args.run_id, 'passed': locals().get('passed', False), 'requests': len(rows), 'samples': args.samples, 'send_requests': 0, 'final_editor_empty': read_editor() == '', 'script_sha256': hashlib.sha256(Path(__file__).read_bytes()).hexdigest()}, indent=2)+'\n')
    print(json.dumps({'run_id': args.run_id, 'passed': True, 'requests': len(rows), 'send_requests': 0}), flush=True)


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--base-url', type=loopback, default='http://127.0.0.1:18701')
    p.add_argument('--runtime-url', type=loopback, default='http://127.0.0.1:18700')
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--run-id', required=True)
    p.add_argument('--samples', type=int, default=20)
    a = p.parse_args()
    if not 1 <= a.samples <= 50 or not re.fullmatch(r'[A-Za-z0-9._-]{1,64}', a.run_id): p.error('invalid samples or run id')
    main(a)
