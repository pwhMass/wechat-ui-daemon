#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Normalize sanitized timing events for request timelines."""

import argparse
import json
from pathlib import Path

from report import records


EVENT_FIELDS = {
    "queue": ("outcome", "wait_ms"),
    "stage": ("stage", "outcome", "elapsed_ms"),
    "capture_path": ("mode", "reason"),
    "dbus_call": ("control", "method", "outcome", "counted_node", "elapsed_ms", "object_id"),
    "send_click_press": (),
    "editor_delete": ("press_ms", "after_press_ms", "offset", "length", "expected_range"),
    "window_guard_rejected": ("stage", "captured_version", "current_version",
                              "events_healthy", "geometry_healthy", "bus_state", "cause",
                              "cause_version", "changed_window", "client_window", "top_window"),
    "x11_guard_rejected": ("stage", "active_window", "expected_window", "pointer_mask", "stopped"),
    "ui_complete": ("operation", "outcome", "queue_wait_ms", "ui_operation_ms",
                    "capture_count", "dbus_call_count", "node_dbus_call_count",
                    "region_refresh_count", "error_stage"),
    "http_complete": ("route", "method", "http_status", "http_handler_ms", "outcome"),
}


def event_position(event):
    return event["start_ms"] if "start_ms" in event else event["at_ms"]


def build_timelines(server, clients=(), *, run_id=None, request_ids=()):
    selected = set(request_ids)
    timelines = {}
    for record in server:
        if not isinstance(record, dict):
            continue
        fields = record.get("fields", record)
        if not isinstance(fields, dict):
            continue
        request_id = fields.get("request_id")
        event = fields.get("event")
        if (not request_id or event not in EVENT_FIELDS
                or run_id is not None and fields.get("run_id") != run_id
                or selected and request_id not in selected):
            continue
        if "at_ms" not in fields and "start_ms" not in fields:
            continue
        timeline = timelines.setdefault(request_id, {
            key: fields.get(key, "") for key in ("request_id", "run_id", "case_id", "client_request_id")
        })
        entry = {key: fields[key] for key in (
            "event", "start_ms", "end_ms", "at_ms", *EVENT_FIELDS[event]
        ) if key in fields}
        if (event == "queue" and fields.get("outcome") in ("started", "canceled_before_start")
                and "at_ms" in entry and "wait_ms" in entry):
            entry["start_ms"] = max(0.0, entry["at_ms"] - entry["wait_ms"])
            entry["end_ms"] = entry["at_ms"]
        timeline.setdefault("events", []).append(entry)

    for client in clients:
        timeline = timelines.get(client.get("request_id"))
        if (timeline is not None and client.get("event") == "client_result"
                and timeline["run_id"] == client.get("run_id")
                and "client_roundtrip_ms" in client):
            timeline["client_roundtrip_ms"] = client["client_roundtrip_ms"]
    for timeline in timelines.values():
        timeline["events"].sort(key=event_position)
    return list(timelines.values())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server_log", type=Path)
    parser.add_argument("--client-log", type=Path)
    parser.add_argument("--run-id")
    parser.add_argument("--request-id", action="append", default=[])
    args = parser.parse_args()
    clients = records(args.client_log) if args.client_log else ()
    timelines = build_timelines(records(args.server_log), clients,
                                run_id=args.run_id, request_ids=args.request_id)
    if not timelines:
        parser.error("no matching request events with relative timestamps")
    print(json.dumps({"requests": timelines}, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
