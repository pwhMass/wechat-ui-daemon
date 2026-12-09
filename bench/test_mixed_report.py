# SPDX-License-Identifier: MIT
import unittest
from mixed_report import summarize


class MixedReportTest(unittest.TestCase):
    def test_shared_control_label_does_not_make_distinct_objects_duplicates(self):
        client = dict(request_id="one", case_id="case", group="test", outcome="expected", http_status=200, client_roundtrip_ms=10)
        events = [dict(event="dbus_call", request_id="one", control="discovery_node", method="Accessible.Name", object_id=identity, start_ms=i) for i,identity in enumerate(["first", "second", "first"])]
        events += [dict(event="ui_complete", request_id="one", dbus_call_count=3), dict(event="http_complete", request_id="one", http_handler_ms=9)]
        result = summarize([client],events)["requests"][0]
        self.assertEqual(result["calls"],3)
        self.assertEqual(len(result["repeat_same_object_method"]),1)
        self.assertEqual(result["repeat_same_object_method"][0]["object_id"],"first")
        self.assertEqual(result["repeat_same_object_method"][0]["count"],2)


if __name__ == "__main__":
    unittest.main()
