#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Join finite mixed-run requests with IPC traces; repetitions are candidates, not a verdict."""
import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import re
from report import records
from timeline import build_timelines


def summarize(clients, server):
    by_id = defaultdict(list)
    for record in server:
        fields = record.get("fields", record)
        if fields.get("request_id"):
            by_id[fields["request_id"]].append(fields)
    output = []
    for client in clients:
        events = by_id[client["request_id"]]
        complete = next((e for e in events if e.get("event") == "ui_complete"), {})
        http = next((e for e in events if e.get("event") == "http_complete"), {})
        calls = [e for e in events if e.get("event") == "dbus_call"]
        identities = defaultdict(list)
        for call in calls:
            if call.get("object_id"):
                identities[call["object_id"], call["method"]].append(call)
        repeated = [dict(object_id=key[0], method=key[1], count=len(values),
                         controls=sorted({v["control"] for v in values}),
                         starts_ms=[v["start_ms"] for v in values])
                    for key, values in identities.items() if len(values) > 1]
        repeated.sort(key=lambda r: (-r["count"], r["object_id"], r["method"]))
        output.append({**client, "http_ms": http.get("http_handler_ms"),
                       "queue_ms": complete.get("queue_wait_ms"), "ui_ms": complete.get("ui_operation_ms"),
                       "calls": complete.get("dbus_call_count", len(calls)),
                       "dbus_errors": complete.get("dbus_error_count", 0),
                       "scans": complete.get("capture_count", 0),
                       "regional_nodes": complete.get("region_node_reads", 0),
                       "controls": dict(Counter(e["control"] for e in calls)),
                       "methods": dict(Counter(e["method"] for e in calls)),
                       "paths": [{k: e[k] for k in ("mode", "reason") if k in e}
                                 for e in events if e.get("event") == "capture_path"],
                       "repeat_same_object_method": repeated,
                       "send_click": complete.get("send_click_attempted", False)})
    return {"requests": output, "outcomes": dict(Counter(c["outcome"] for c in clients)),
            "actual_clicks": sum(r["send_click"] for r in output),
            "missing_http_events": sum(r["http_ms"] is None for r in output)}


def write_html(template, destination, clients, server, summary):
    timelines = {r["request_id"]: r for r in build_timelines(server, clients)}
    samples = []
    for row in summary["requests"]:
        samples.append(dict(id=row["case_id"], case=row["group"], operation=row["operation"],
                            rtt=row["client_roundtrip_ms"], http=row["http_ms"] or 0,
                            result=f"{row['http_status']} · {row['outcome']}",
                            calls=row["calls"], full=row["scans"],
                            events=timelines.get(row["request_id"], {}).get("events", [])))
    html = template.read_text()
    html = re.sub(r'(<script type="application/json" id="wechat-mixed-mx01-data">).*?(</script>)',
                  lambda m: m[1] + json.dumps(samples, ensure_ascii=False).replace("</", "<\\/") + m[2], html, flags=re.S)
    groups = list(dict.fromkeys(r["group"] for r in clients))
    labels = {"regions":"区域优化验证", "baseline":"读与同目标读取", "alternating":"文字图片文件交替", "draft-conflict":"草稿与冲突拒绝", "after-cleanup":"草稿清理后读取", "navigation":"切换好友群聊", "idle-write":"空闲后图片发送", "concurrent":"并发跨会话读写", "restore":"返回文件传输助手", "burst":"16 路读取突发", "idle-read":"消息缓存期限后读取", "status-snapshot":"登录状态与快照交错", "invalid":"参数拒绝"}
    html = re.sub(r'const groups = \[.*?\];', 'const groups = '+json.dumps([[g,labels.get(g,g)] for g in groups], ensure_ascii=False)+';', html, flags=re.S)
    extra = {"image_prepare":"准备图片", "image_clipboard_transfer":"等待图片消费", "image_insert_event":"等待图片插入事件", "image_send_controls":"复核图片发送控件", "file_upload":"上传暂存文件", "file_prepare":"准备文件", "file_clipboard_transfer":"等待 URI 消费", "file_insert_event":"等待文件插入事件", "file_send_controls":"复核文件发送控件"}
    html = html.replace('const stageLabels = {', 'const stageLabels = {'+','.join(json.dumps(k)+':'+json.dumps(v,ensure_ascii=False) for k,v in extra.items())+',')
    stages = ''.join(f'[{json.dumps(k)},{json.dumps(v,ensure_ascii=False)},"ui"],' for k,v in extra.items())
    html = html.replace('["x11_focus","聚焦发送窗口","x11"],', stages+'["x11_focus","聚焦发送窗口","x11"],')
    html = html.replace('send:"发送", current:', 'draft:"准备草稿", image:"发送图片", file:"发送文件", status:"登录状态", snapshot:"全量快照", read:"按目标读取", send:"发送文字", current:')
    html = html.replace('全树采集', '控件扫描').replace('整理可见消息', '整理已加载消息')
    html = html.replace('读取可见消息文字', '读取已加载消息文字')
    html = html.replace('select.value = "s10";', 'select.value = samples[0]?.id ?? "";')
    html = html.replace('["HTTP RTT", ms(sample.rtt)],', '["结果", sample.result], ["HTTP RTT", ms(sample.rtt)],')
    html = html.replace('element("span", callPurpose(event), "call-purpose text-small")', 'element("span", (event.object_id ? "#" + event.object_id + " · " : "") + callPurpose(event), "call-purpose text-small")')
    html = html.replace('wechat-mixed-mx01', 'wechat-mixed-mx02')
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_text(html)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--template", type=Path, default=Path(__file__).with_name("templates") / "mixed-timeline.html")
    parser.add_argument("--html", type=Path)
    args = parser.parse_args()
    clients = list(records(args.directory / "client.jsonl"))
    server = list(records(args.directory / "server.jsonl"))
    summary = summarize(clients, server)
    (args.directory / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2))
    rows = ["| 场景 | 结果 | RTT ms | 排队 ms | worker ms | D-Bus | 扫描 |", "| --- | --- | ---: | ---: | ---: | ---: | ---: |"]
    for r in summary["requests"]:
        ms = lambda v: "-" if v is None else f"{v:.2f}"
        rows.append(f"| {r['case_id']} | {r['outcome']} {r['http_status']} | {ms(r['client_roundtrip_ms'])} | {ms(r['queue_ms'])} | {ms(r['ui_ms'])} | {r['calls']} | {r['scans']} |")
    (args.directory / "requests.md").write_text("\n".join(rows)+"\n")
    if args.html:
        write_html(args.template, args.html, clients, server, summary)
    print(json.dumps({k:v for k,v in summary.items() if k!='requests'},ensure_ascii=False))


if __name__ == "__main__":
    main()
