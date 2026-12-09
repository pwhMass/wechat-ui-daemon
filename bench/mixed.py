#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Finite mixed UI acceptance. --plan is offline; --execute requires explicit consent."""
import argparse
import concurrent.futures
import json
import struct
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import unicodedata
import zlib
from pathlib import Path

TARGET = {"kind": "file_transfer"}
FILE_NAMES = {"文件传输助手", "File Transfer"}
READ_ALIASES = ("team", "friend", "group")
DRAFT = "混合场景 MX02-草稿（不发送）"


def png():
    def chunk(kind, data):
        return struct.pack("!I", len(data)) + kind + data + struct.pack("!I", zlib.crc32(kind + data))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack("!IIBBBBB", 16, 12, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress((b"\0" + b"\x20\x8c\xd2" * 16) * 12)) + chunk(b"IEND", b"")


def validate_targets(targets):
    if not isinstance(targets, dict) or set(targets) - set(READ_ALIASES):
        raise ValueError("read targets must be an object with optional team, friend and group keys")
    for target in targets.values():
        if not isinstance(target, dict) or set(target) - {"kind", "name", "chat_type"}:
            raise ValueError("each read target must contain kind, name and optional chat_type")
        name = target.get("name")
        if (target.get("kind") != "name" or not isinstance(name, str) or not name.strip()
                or len(name) > 256 or any(unicodedata.category(c) == "Cc" for c in name)
                or target.get("chat_type") not in (None, "contact", "group")):
            raise ValueError("read targets must be valid named contact/group targets")
    return targets


def concurrent_target(targets):
    return next((alias for alias in READ_ALIASES if alias in targets), "file")


def plan(run_id, read_targets=None):
    read_targets = validate_targets({} if read_targets is None else read_targets)
    cases, phases = [], []

    def add(key, operation, group, body=None, path=None, chat="file", status=200, error="", optional=False):
        paths = {"current": "/v1/messages/current?limit=2", "read": "/v1/messages/read", "draft": "/v1/messages/draft", "send": "/v1/messages/send", "status": "/v1/wechat/login/status", "snapshot": "/v1/wechat/ui-tree"}
        content_type = "application/json"
        if isinstance(body, dict):
            body = json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode()
        elif isinstance(body, bytes):
            content_type = "application/octet-stream"
        case = dict(id=key, operation=operation, group=group, path=path or paths[operation],
                    method="POST" if body is not None else "GET", body=list(body or b""),
                    content_type=content_type, chat=chat, status=status, error=error, optional=optional)
        cases.append(case)
        return key

    def current(key, group, chat="file"):
        return add(key, "current", group, chat=chat)

    def read(key, group, label="file"):
        target = TARGET if label == "file" else read_targets.get(label)
        if target is None:
            return None
        return add(key, "read", group, {"target": target, "limit": 2}, chat=label, optional=label in ("friend", "group"))

    def text(key, group, conflict=False):
        return add(key, "send", group, {"target": TARGET, "text": f"混合场景 MX02-{key}"},
                   status=409 if conflict else 200, error="draft_not_empty" if conflict else "")

    def image(key, group, jpeg=False, conflict=False):
        data = Path(__file__).with_name("samples").joinpath("solid.jpg").read_bytes() if jpeg else png()
        return add(key, "image", group, data, "/v1/messages/send-image?kind=file_transfer",
                   status=409 if conflict else 200, error="draft_not_empty" if conflict else "")

    def file(key, group, conflict=False):
        data = (f"synthetic mixed file {key}\n" * 64).encode()[:1024]
        return add(key, "file", group, data, "/v1/messages/send-file?" + urllib.parse.urlencode({"kind": "file_transfer", "filename": f"MX02-{key}.txt"}),
                   status=409 if conflict else 200, error="draft_not_empty" if conflict else "")

    def phase(group, ids, **options):
        phases.append(dict(group=group, cases=[key for key in ids if key is not None], **options))

    phase("baseline", [current("cold", "baseline"), current("warm1", "baseline"), current("warm2", "baseline"), read("same", "baseline"), current("after-same", "baseline")])
    ids = []
    for key, make in [("text-a", text), ("png-a", image), ("file-a", file)]:
        ids.extend([make(key, "alternating"), current(key + "-read1", "alternating"), current(key + "-read2", "alternating")])
    phase("alternating", ids)
    phase("draft-conflict", [add("draft-a", "draft", "draft-conflict", {"target": TARGET, "text": DRAFT}),
          current("draft-read", "draft-conflict"), text("text-b", "draft-conflict", True),
          image("png-b", "draft-conflict", conflict=True), file("file-b", "draft-conflict", True)], cleanup=True)
    phase("after-cleanup", [current("after-cleanup", "after-cleanup")])
    phase("navigation", [read("team", "navigation", "team"), text("text-c", "navigation"),
          read("friend", "navigation", "friend"), read("group", "navigation", "group"),
          read("return-file", "navigation"), current("after-return", "navigation")])
    phase("idle-write", [image("jpeg-c", "idle-write", jpeg=True), current("jpeg-read1", "idle-write"), current("jpeg-read2", "idle-write")], delay=6.2)
    phase("concurrent", [read("concurrent-target", "concurrent", concurrent_target(read_targets)), file("file-c", "concurrent"),
          current("concurrent-read1", "concurrent", "either"), current("concurrent-read2", "concurrent", "either")], parallel=True)
    phase("restore", [read("restore-file", "restore"), current("restored-current", "restore")])
    phase("burst", [current(f"burst-{i:02}", "burst") for i in range(16)], parallel=True, busy=True)
    phase("idle-read", [current("idle-read", "idle-read")], delay=6.2)
    phase("status-snapshot", [add("status", "status", "status-snapshot", chat=None),
          current("after-status", "status-snapshot"), text("text-d", "status-snapshot"),
          add("snapshot", "snapshot", "status-snapshot", chat=None), current("after-snapshot", "status-snapshot")])
    phase("invalid", [add("invalid-text", "send", "invalid", {}, status=400, error="invalid_send_request"),
          add("invalid-image", "image", "invalid", b"GIF89a........", "/v1/messages/send-image?kind=file_transfer", status=415, error="unsupported_image"),
          add("invalid-file", "file", "invalid", b"invalid", "/v1/messages/send-file?kind=file_transfer&filename=..", status=400, error="invalid_file")])
    return {"run_id": run_id, "read_targets": read_targets, "cases": cases, "phases": phases}


def sanitize(case, status, value, request_id, elapsed, client_id, run_id, busy=False, read_targets=None):
    read_targets = {} if read_targets is None else read_targets
    names = {"file": FILE_NAMES, **{alias: {target["name"]} for alias, target in read_targets.items()}}
    title = value.get("chat")
    aliases = [alias for alias, titles in names.items() if isinstance(title, str) and title in titles]
    code = value.get("error", {}).get("code", "")
    alias = case["chat"] if case["chat"] in aliases else aliases[0] if len(aliases) == 1 else "unknown"
    matched = status == case["status"] and (not case["error"] or code == case["error"])
    if status == 200:
        if case["operation"] in ("current", "read"):
            matched &= value.get("scope") == "loaded" and isinstance(value.get("items"), list)
        elif case["operation"] in ("send", "image", "file"):
            matched &= value.get("state") == "accepted_by_ui"
        elif case["operation"] == "draft":
            matched &= value.get("state") == "draft_ready"
        elif case["operation"] == "status":
            matched &= value.get("state") == "logged_in"
        elif case["operation"] == "snapshot":
            matched &= not value.get("truncated") and not value.get("issues")
        if case["chat"]:
            matched &= bool(set(aliases) & {"file", concurrent_target(read_targets)}) if case["chat"] == "either" else case["chat"] in aliases
    outcome = "expected" if matched else "unexpected"
    if busy and status == 429 and code == "ui_busy":
        outcome = "busy"
    if case["optional"] and code in ("conversation_not_found", "conversation_not_fully_visible"):
        outcome = "unavailable"
    return dict(event="client_result", run_id=run_id, case_id=case["id"], group=case["group"],
                operation=case["operation"], request_id=request_id, client_request_id=str(client_id),
                http_status=status, error_code=code, chat_alias=alias, outcome=outcome,
                client_roundtrip_ms=elapsed, item_count=len(value.get("items", [])),
                snapshot_nodes=len(value.get("nodes", [])), observation=value.get("observation"),
                state=value.get("state", ""), confirmation_source=value.get("confirmation_source", ""))


def execute(args, manifest):
    from atspi_editor import EditorProbe
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    (output / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2))
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def original(path, body=None):
        req = urllib.request.Request(args.runtime_url + path, data=None if body is None else json.dumps(body).encode(), headers={"Content-Type": "application/json"})
        return json.load(opener.open(req, timeout=90))

    original("/v1/messages/read", {"target": TARGET, "limit": 1})
    pid = original("/v1/runtime")["wechat_pid"]
    editor = EditorProbe(pid)
    assert editor.read() == "", "existing draft preserved; abort"
    cases = {c["id"]: c for c in manifest["cases"]}
    lock, rows = threading.Lock(), []

    def request(case, busy=False):
        marker = output / (case["id"] + ".attempt")
        with marker.open("x"):
            pass
        headers = {"Content-Type": case["content_type"], "X-Bench-Run-Id": manifest["run_id"], "X-Bench-Case-Id": case["id"], "X-Client-Request-Id": case["id"]}
        req = urllib.request.Request(args.base_url + case["path"], data=bytes(case["body"]) if case["method"] == "POST" else None, headers=headers, method=case["method"])
        started = time.perf_counter()
        try:
            response = opener.open(req, timeout=90)
        except urllib.error.HTTPError as error:
            response = error
        raw = response.read()
        try:
            value = json.loads(raw) if raw else {}
        except (ValueError, UnicodeDecodeError):
            value = {}
        row = sanitize(case, response.code, value, response.headers.get("X-Request-Id"), (time.perf_counter() - started) * 1000, case["id"], manifest["run_id"], busy, manifest["read_targets"])
        if not row["request_id"]:
            row["outcome"] = "unexpected"
            row["missing_request_id"] = True
        with lock:
            rows.append(row)
            with (output / "client.jsonl").open("a") as log:
                log.write(json.dumps(row, ensure_ascii=False) + "\n")
            print(json.dumps({k: row[k] for k in ("case_id", "http_status", "error_code", "outcome", "client_roundtrip_ms")}), flush=True)
        return row

    try:
        for phase in manifest["phases"]:
            if phase.get("delay"):
                time.sleep(phase["delay"])
            selected = [cases[key] for key in phase["cases"]]
            if phase.get("parallel"):
                barrier = threading.Barrier(len(selected))
                def run(case):
                    barrier.wait()
                    return request(case, phase.get("busy", False))
                with concurrent.futures.ThreadPoolExecutor(max_workers=len(selected)) as pool:
                    results = list(pool.map(run, selected))
            else:
                results = []
                for case in selected:
                    row = request(case)
                    results.append(row)
                    if row["outcome"] == "unexpected":
                        raise RuntimeError(f"unexpected response in {row['case_id']}; stopped without retry")
            if any(r["outcome"] == "unexpected" for r in results):
                raise RuntimeError("unexpected concurrent response; all callers drained, no retry")
            if phase.get("cleanup"):
                editor.clear_exact(DRAFT)
                (output / "draft-cleanup.json").write_text(json.dumps({"owned_draft_cleared": True, "outside_http_timings": True}))
    finally:
        # No blind clear on failure: only this suite's exact text is eligible.
        current = editor.read()
        if current == DRAFT:
            editor.clear_exact(DRAFT)
        elif current:
            (output / "preserved-draft.json").write_text('{"unknown_draft_preserved":true}')
    (output / "complete.json").write_text(json.dumps({"requests": len(rows), "complete": True}))


def loopback(value):
    uri = urllib.parse.urlsplit(value)
    if uri.scheme != "http" or uri.hostname not in ("127.0.0.1", "localhost") or not uri.port or uri.path or uri.query or uri.username is not None:
        raise argparse.ArgumentTypeError("loopback HTTP URL with explicit port required")
    return value


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run-id", required=True)
    parser.add_argument("--targets", type=Path, help="optional private JSON file of named read-only targets")
    parser.add_argument("--plan", type=Path)
    parser.add_argument("--execute", action="store_true")
    parser.add_argument("--allow-send", action="store_true")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--base-url", type=loopback, default="http://127.0.0.1:18708")
    parser.add_argument("--runtime-url", type=loopback, default="http://127.0.0.1:18700")
    args = parser.parse_args()
    try:
        targets = json.loads(args.targets.read_text()) if args.targets else {}
        manifest = plan(args.run_id, targets)
    except (ValueError, OSError) as error:
        parser.error(str(error))
    if args.plan:
        args.plan.write_text(json.dumps(manifest, ensure_ascii=False, indent=2))
    if args.execute:
        if not args.allow_send or not args.output:
            parser.error("--execute requires --allow-send and a new --output directory")
        execute(args, manifest)
    elif not args.plan:
        parser.error("choose --plan (offline) or --execute")
