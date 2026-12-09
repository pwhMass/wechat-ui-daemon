# SPDX-License-Identifier: MIT
import unittest

from timeline import build_timelines


class TimelineTest(unittest.TestCase):
    def test_repeated_stages_and_late_event_share_the_request_clock(self):
        def event(kind, **fields):
            return {"fields": {
                "event": kind, "request_id": "one", "run_id": "mixed", **fields,
            }}

        server = [
            event("queue", outcome="started", at_ms=5.0, wait_ms=4.0),
            event("stage", stage="navigation_click", start_ms=7.0, end_ms=30.0),
            event("stage", stage="navigation_click", start_ms=35.0, end_ms=58.0),
            event("capture_path", mode="regional_capture", reason="cache_invalidated", at_ms=60.0),
            event("dbus_call", control="messages", method="Accessible.GetChildren",
                  start_ms=61.0, end_ms=64.0, message_text="discard"),
            event("stage", stage="send_delete_event", outcome="readback", start_ms=72.0, end_ms=102.0),
            event("editor_delete", press_ms=70.0, at_ms=109.0, after_press_ms=39.0,
                  offset=0, length=12, expected_range=True),
            event("send_click_press", at_ms=70.0),
            event("window_guard_rejected", request_id="guard", at_ms=10.0,
                  cause="x11.map", cause_version=2, current_version=2,
                  events_healthy=True, geometry_healthy=True, bus_state="open"),
            event("http_complete", request_id="different", http_status=200, at_ms=120.0),
        ]
        clients = [{
            "event": "client_result", "request_id": "one", "run_id": "mixed",
            "client_roundtrip_ms": 125.0,
        }]

        [timeline] = build_timelines(server, clients, request_ids=["one"])
        self.assertEqual(timeline["client_roundtrip_ms"], 125.0)
        events = timeline["events"]
        self.assertEqual(events[0]["start_ms"], 1.0)
        self.assertEqual([e["start_ms"] for e in events if e.get("stage") == "navigation_click"],
                         [7.0, 35.0])
        self.assertEqual([e["event"] for e in events[-3:]],
                         ["send_click_press", "stage", "editor_delete"])
        self.assertEqual(events[-1]["after_press_ms"], 39.0)
        self.assertFalse(any("message_text" in e for e in events))
        [guard] = build_timelines(server, request_ids=["guard"])
        self.assertEqual(guard["events"][0]["cause"], "x11.map")
        self.assertEqual(guard["events"][0]["bus_state"], "open")


if __name__ == "__main__":
    unittest.main()
