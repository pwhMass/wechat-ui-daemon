#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Join sanitized client results and server timing events; never read response bodies."""
import argparse
import json
import math
from collections import Counter, defaultdict
from pathlib import Path


def records(path):
    with path.open() as lines:
        for line in lines:
            # --console-output may retain a logger prefix depending on the k6 version.
            start = line.find('{')
            if start < 0:
                continue
            try:
                yield json.loads(line[start:])
            except json.JSONDecodeError:
                continue


def distribution(values):
    values = sorted(values)
    if not values:
        return None
    def p(q):
        return values[max(0, math.ceil(len(values) * q) - 1)]
    return {'n': len(values), 'mean': sum(values)/len(values), 'p50': p(.5),
            'p95': p(.95), 'p99': p(.99), 'max': values[-1], 'p99_exploratory': len(values) < 1000}


def summarize(root):
    manifest = json.loads((root / 'manifest.json').read_text())
    run_id = manifest['run_id']
    server = [r.get('fields', {}) for r in records(root/'server-events.jsonl')]
    server = [s for s in server if s.get('run_id') == run_id]
    by_id = defaultdict(list)
    for s in server:
        if s.get('request_id'):
            by_id[s['request_id']].append(s)
    output = []
    for case in manifest['cases']:
        clients = [r for r in records(root/case['client_file']) if r.get('event') == 'client_result']
        if any(c['case_id'] != case['case_id'] or c['run_id'] != run_id for c in clients):
            raise ValueError('client correlation mismatch')
        states = Counter(c['outcome'] for c in clients)
        successes = [c for c in clients if c['outcome'] == 'success']
        busy = [c for c in clients if c['outcome'] == 'busy']
        events = [e for c in clients for e in by_id[c.get('request_id', '')]]
        complete = [e for e in events if e.get('event') == 'ui_complete']
        stages = defaultdict(list)
        for e in events:
            if e.get('event') == 'stage':
                stages[e['stage']].append(e['elapsed_ms'])
        admitted_ids = {e['request_id'] for e in events if e.get('event') == 'queue' and e.get('outcome') == 'admitted'}
        done_ids = {e['request_id'] for e in complete}
        client_keys = Counter((c.get('request_id'), c.get('client_request_id')) for c in clients)
        if any(n != 1 for n in client_keys.values()):
            raise ValueError('duplicate client correlation')
        result = {**case, 'issued': len(clients), 'outcomes': dict(states),
            'http_status_counts': dict(Counter(str(c['http_status']) for c in clients)),
            'error_code_counts': dict(Counter(c['error_code'] for c in clients if c['error_code'])),
            'business_state_counts': dict(Counter(c.get('business_state') for c in clients if c.get('business_state'))),
            'success_qps_during_full_case': len(successes)/case['elapsed_s'],
            'success_roundtrip_ms': distribution([c['client_roundtrip_ms'] for c in successes]),
            'busy_roundtrip_ms': distribution([c['client_roundtrip_ms'] for c in busy]),
            'handler_ms': distribution([e['http_handler_ms'] for e in events if e.get('event') == 'http_complete']),
            'queue_wait_ms': distribution([e['queue_wait_ms'] for e in complete]),
            'ui_operation_ms': distribution([e['ui_operation_ms'] for e in complete]),
            'stages_inclusive_ms': {k: distribution(v) for k, v in sorted(stages.items())},
            'admitted': len(admitted_ids), 'completed': len(complete),
            'admitted_without_completion': len(admitted_ids-done_ids),
            'missing_server_http': sum(not any(e.get('event') == 'http_complete' for e in by_id[c.get('request_id','')]) for c in clients),
            'capture_count': sum(e['capture_count'] for e in complete),
            'capture_path_counts': dict(Counter(e['mode'] for e in events if e.get('event') == 'capture_path')),
            'capture_path_reason_counts': dict(Counter(
                f"{e['mode']}:{e['reason']}" for e in events if e.get('event') == 'capture_path')),
            'region_refresh_count': sum(e.get('region_refresh_count',0) for e in complete),
            'region_node_reads': sum(e.get('region_node_reads',0) for e in complete),
            'observation_modes': dict(Counter(c.get('observation_mode') for c in clients if c.get('observation_mode'))),
            'node_dbus_calls': sum(e['node_dbus_call_count'] for e in complete),
            'node_dbus_errors': sum(e['node_dbus_error_count'] for e in complete),
            'node_dbus_ms': distribution([e['node_dbus_ms'] for e in complete]),
            'dbus_calls': sum(e.get('dbus_call_count', e['node_dbus_call_count']) for e in complete),
            'editor_delete_after_press_ms': distribution([
                e['after_press_ms'] for e in events
                if e.get('event') == 'editor_delete' and e.get('expected_range')]),
            'write_attempts': sum(e['draft_write_attempted'] or e['send_click_attempted'] for e in complete)}
        # Native totals also reveal interrupted/unlogged iterations and generator drops.
        native = json.loads((root/case['summary_file']).read_text())['metrics']
        result['native_http_reqs'] = native.get('http_reqs', {}).get('values', {}).get('count', 0)
        result['dropped_iterations'] = native.get('dropped_iterations', {}).get('values', {}).get('count', 0)
        result['client_log_missing'] = result['native_http_reqs'] - len(clients)
        result['stage_outcome_counts'] = dict(Counter(
            f"{e['stage']}:{e['outcome']}" for e in events if e.get('event') == 'stage'))
        output.append(result)
    return {'run_id': run_id, 'cases': output}


def markdown(result):
    lines = ['# 只读 HTTP 性能初测', '', f"run_id: `{result['run_id']}`", '',
             '成功延迟与 429 拒绝延迟分别统计。QPS 包含 k6 启动和排空时间，仅作本轮观察；小样本 p99 不作稳定性结论。', '',
             '| 场景 | C | 发出 | 成功 | 429 | 异常 | 成功往返 p50 / p95 ms | 排队 p95 ms | worker p95 ms |',
             '| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |']
    def val(d, key):
        return '-' if d is None else f"{d[key]:.2f}"
    for c in result['cases']:
        rt = c['success_roundtrip_ms']
        lines.append(f"| {c['case_id']} | {c['concurrency']} | {c['issued']} | {c['outcomes'].get('success',0)} | {c['outcomes'].get('busy',0)} | {c['outcomes'].get('unexpected',0)} | {val(rt,'p50')} / {val(rt,'p95')} | {val(c['queue_wait_ms'],'p95')} | {val(c['ui_operation_ms'],'p95')} |")
    lines += ['', '阶段数据为包含子阶段的墙钟耗时，不能直接累加；详细分布及缺失事件计数见 summary.json。', '']
    return '\n'.join(lines)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('run_directory', type=Path)
    args = parser.parse_args()
    result = summarize(args.run_directory)
    (args.run_directory/'summary.json').write_text(json.dumps(result, indent=2)+'\n')
    (args.run_directory/'report.md').write_text(markdown(result))
    print(markdown(result))
