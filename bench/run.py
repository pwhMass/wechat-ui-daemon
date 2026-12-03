#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Run a finite, query-only pilot against an already running loopback diagnostic server."""
import argparse
import hashlib
import json
import os
import platform
import subprocess
import threading
import time
import urllib.request
from pathlib import Path


def request(base, path, body=None):
    req = urllib.request.Request(base+path, data=None if body is None else json.dumps(body).encode(),
                                 headers={'Content-Type': 'application/json'})
    with urllib.request.urlopen(req, timeout=120) as response:
        return json.load(response)


def sample_resources(destination, stopped):
    # No command lines or environment data. Cumulative ticks let the report compute CPU deltas.
    names = {'wechat', 'WeChatAppEx', 'Xvfb', 'openbox', 'dbus-daemon', 'bench_server', 'k6', 'wechat-ui-daemo'}
    with destination.open('w') as out:
        while not stopped.is_set():
            processes = []
            for p in Path('/proc').iterdir():
                if not p.name.isdigit():
                    continue
                try:
                    name = (p/'comm').read_text().strip()
                    if name not in names:
                        continue
                    fields = (p/'stat').read_text().rsplit(') ', 1)[1].split()
                    processes.append({'pid': int(p.name), 'comm': name, 'cpu_ticks': int(fields[11])+int(fields[12]),
                                      'start_ticks': int(fields[19]), 'rss_pages': int(fields[21])})
                except (OSError, ValueError, IndexError):
                    continue
            out.write(json.dumps({'monotonic_s': time.monotonic(), 'processes': processes,
                'cpu_stat': Path('/proc/stat').read_text().splitlines()[0],
                'meminfo': {l.split(':')[0]: l.split(':')[1].strip() for l in Path('/proc/meminfo').read_text().splitlines()
                            if l.split(':')[0] in {'MemAvailable','SwapTotal','SwapFree'}}})+'\n')
            out.flush()
            stopped.wait(1)


def run(args):
    import re
    if not re.fullmatch(r'http://(127\.0\.0\.1|localhost):[0-9]+', args.base_url):
        raise ValueError('base URL must be loopback with port')
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    script = Path(__file__).with_name('http.js').resolve()
    login = request(args.base_url, '/v1/wechat/login/status')
    if login['state'] != 'logged_in':
        raise RuntimeError('WeChat must already be logged in')
    before = request(args.base_url, '/v1/messages/read', {'target': {'kind': 'file_transfer'}})
    if before['chat'] != '文件传输助手':
        raise RuntimeError('this pilot requires the Chinese File Transfer UI')
    manifest = {'run_id': args.run_id, 'source_base_commit': args.commit, 'binary_sha256': args.binary_sha256,
                'source_archive_sha256': args.source_archive_sha256,
                'source_includes_working_tree_changes': True,
                'profile': 'release', 'os': platform.platform(), 'machine': platform.machine(),
                'logical_cpus': os.cpu_count(), 'clock_ticks': os.sysconf('SC_CLK_TCK'), 'page_size': os.sysconf('SC_PAGE_SIZE'),
                'k6_version': subprocess.check_output([args.k6, 'version'], text=True).strip(),
                'scenario_sha256': hashlib.sha256(script.read_bytes()).hexdigest(),
                'base_url': args.base_url, 'language': 'Chinese observed via File Transfer title',
                'theme': 'unchanged; separate pixel preflight required', 'think_ms': 20, 'timeout': '120s',
                'duration_per_steady_case_s': args.duration, 'repetitions': 1,
                'suite': args.suite,
                'initial_visible_items': len(before['items']), 'cases': []}
    manifest_path = root/'manifest.json'
    def save():
        manifest_path.write_text(json.dumps(manifest, indent=2)+'\n')
    save()
    # Warmup requests are outside k6 metrics and use no benchmark correlation headers.
    for _ in range(5):
        current = request(args.base_url, '/v1/messages/current')
        if current['chat'] != before['chat']:
            raise RuntimeError('unexpected current conversation')
    stopped = threading.Event()
    sampler = threading.Thread(target=sample_resources, args=(root/'resources.jsonl', stopped), daemon=True)
    sampler.start()
    try:
        matrix = [('health', 'steady', 1, 2)]
        matrix += [(kind, 'steady', c, args.duration) for kind in ['current','read_same'] for c in [1,4,16]]
        matrix += [('current', 'burst', 16, args.duration)]
        # Arrival rates deliberately low for the first pilot; expand from measured service time later.
        matrix += [('current', 'arrival', 16, args.duration)]
        if args.suite == 'current':
            matrix = [('current', 'steady', c, args.duration) for c in [1,4,16]]
        for kind, mode, concurrency, duration in matrix:
            case_id = f'{kind}-{mode}-{concurrency}'
            client = f'{case_id}-client.jsonl'
            summary = f'{case_id}-native.json'
            env = dict(os.environ, BASE_URL=args.base_url, CASE=kind, MODE=mode, CONCURRENCY=str(concurrency),
                       RUN_ID=args.run_id, CASE_ID=case_id, DURATION=f'{duration}s', TIMEOUT='120s', THINK_MS='20',
                       RATE='1', TIME_UNIT='1s', SUMMARY_PATH=str(root/summary))
            started = time.monotonic()
            with (root/f'{case_id}-k6.log').open('w') as output:
                result = subprocess.run([args.k6, 'run', '--quiet', '--log-format', 'raw',
                    '--console-output', str(root/client), '--out', f'json={root}/{case_id}-metrics.json.gz', str(script)],
                    env=env, stdout=output, stderr=subprocess.STDOUT, timeout=duration+240)
            case = {'case_id': case_id, 'case': kind, 'mode': mode, 'concurrency': concurrency,
                    'duration_s': duration, 'elapsed_s': time.monotonic()-started, 'exit_code': result.returncode,
                    'client_file': client, 'summary_file': summary}
            manifest['cases'].append(case); save()
            print(json.dumps(case), flush=True)
            if result.returncode:
                raise RuntimeError('k6 case failed; inspect sanitized logs, no automatic rerun')
            # k6 gracefulStop waits for active requests; this barrier then proves worker is responsive.
            if request(args.base_url, '/v1/wechat/login/status')['state'] != 'logged_in':
                raise RuntimeError('login changed')
        after = request(args.base_url, '/v1/messages/current')
        manifest['final_visible_items'] = len(after['items'])
        manifest['message_items_unchanged'] = before['items'] == after['items']
        manifest['finished'] = True
        save()
        if not manifest['message_items_unchanged']:
            raise RuntimeError('UI history changed during query-only benchmark')
    finally:
        stopped.set(); sampler.join(timeout=3)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--k6', required=True)
    parser.add_argument('--base-url', default='http://127.0.0.1:18701')
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--run-id', required=True)
    parser.add_argument('--duration', type=int, default=20)
    parser.add_argument('--suite', choices=['pilot','current'], default='pilot')
    parser.add_argument('--commit', required=True, help='base commit; working tree is recorded separately')
    parser.add_argument('--binary-sha256', required=True)
    parser.add_argument('--source-archive-sha256', required=True)
    arguments = parser.parse_args()
    if not 1 <= arguments.duration <= 300:
        parser.error('duration must be 1..300 seconds')
    run(arguments)
