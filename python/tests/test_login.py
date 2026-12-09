# SPDX-License-Identifier: MIT
from collections import deque
import json
from pathlib import Path
import unittest
from unittest.mock import patch

import httpx

from wechat_ui_client import APIError, LoginError, LoginTimeoutError, TransportError, WeChatClient

STATUS = "/v1/wechat/login/status"
START = "/v1/wechat/login/start"
QR = "/v1/wechat/login/qr"
PNG = b"\x89PNG\r\n\x1a\nsynthetic"


def status(state):
    return {"state": state, "source": "ui", "can_start": state in ("login_required", "qr_expired"),
            "qr_available": state == "waiting_for_scan"}


def started(state):
    return {"action": "synthetic_action", "status": status(state)}


class Clock:
    now = 0.0

    def monotonic(self):
        return self.now

    def sleep(self, duration):
        self.now += duration


class LoginTests(unittest.TestCase):
    def setUp(self):
        self.clock = Clock()
        for name, value in [("monotonic", self.clock.monotonic), ("sleep", self.clock.sleep)]:
            replacement = patch(f"wechat_ui_client.login.{name}", value)
            replacement.start()
            self.addCleanup(replacement.stop)

    def client(self, steps, *, timeout=120):
        pending = deque(steps)
        self.requests = []

        def handler(request):
            self.requests.append(request)
            self.assertTrue(pending, f"unexpected request: {request.method} {request.url.path}")
            method, path, response = pending.popleft()
            self.assertEqual((request.method, request.url.path), (method, path))
            if isinstance(response, Exception):
                raise response
            if isinstance(response, httpx.Response):
                return response
            if isinstance(response, bytes):
                return httpx.Response(200, content=response, headers={"Content-Type": "image/png"})
            return httpx.Response(200, json=response)

        client = WeChatClient(transport=httpx.MockTransport(handler), timeout=timeout)
        self.addCleanup(client.close)
        self.addCleanup(lambda: self.assertFalse(pending, f"unconsumed expected requests: {len(pending)}"))
        return client

    def test_already_logged_in_returns_without_prompt_post_qr_or_file(self):
        client = self.client([("GET", STATUS, status("logged_in"))])
        prompts = []
        with patch("wechat_ui_client.login.TemporaryDirectory", side_effect=AssertionError("unexpected QR file")):
            result = client.login(method="qr", on_prompt=prompts.append)
        self.assertEqual(result["state"], "logged_in")
        self.assertEqual(prompts, [])
        self.assertEqual(len(self.requests), 1)

    def test_remembered_account_starts_once_and_prompts_for_phone_once(self):
        client = self.client([
            ("GET", STATUS, status("login_required")), ("POST", START, started("waiting_for_confirmation")),
            ("GET", STATUS, status("waiting_for_confirmation")), ("GET", STATUS, status("logged_in")),
        ])
        prompts = []
        self.assertEqual(client.login(on_prompt=prompts.append)["state"], "logged_in")
        self.assertEqual(json.loads(self.requests[1].content), {"method": "auto"})
        self.assertEqual([p.state for p in prompts], ["waiting_for_confirmation"])
        self.assertIsNone(prompts[0].qr_png)

    def test_qr_flow_delivers_bytes_then_phone_prompt_without_polling_the_image(self):
        client = self.client([
            ("GET", STATUS, status("login_required")), ("POST", START, started("waiting_for_scan")),
            ("GET", QR, PNG), ("GET", STATUS, status("waiting_for_scan")),
            ("GET", STATUS, status("waiting_for_confirmation")), ("GET", STATUS, status("logged_in")),
        ])
        prompts = []
        with patch("wechat_ui_client.login.TemporaryDirectory", side_effect=AssertionError("callback must own display")):
            client.login(method="qr", on_prompt=prompts.append)
        self.assertEqual(json.loads(self.requests[1].content), {"method": "qr"})
        self.assertEqual([p.state for p in prompts], ["waiting_for_scan", "waiting_for_confirmation"])
        self.assertEqual(prompts[0].qr_png, PNG)
        self.assertEqual(sum(r.url.path == QR for r in self.requests), 1)

    def test_existing_phone_confirmation_is_observed_without_starting_again(self):
        client = self.client([("GET", STATUS, status("waiting_for_confirmation")), ("GET", STATUS, status("logged_in"))])
        prompts = []
        client.login(method="qr", on_prompt=prompts.append)
        self.assertEqual([p.state for p in prompts], ["waiting_for_confirmation"])
        self.assertTrue(all(r.method == "GET" for r in self.requests))

    def test_expiry_is_refreshed_once_per_episode_and_new_image_is_prompted(self):
        client = self.client([
            ("GET", STATUS, status("waiting_for_scan")), ("GET", QR, PNG),
            ("GET", STATUS, status("qr_expired")), ("POST", START, started("qr_expired")),
            ("GET", STATUS, status("waiting_for_scan")), ("GET", QR, PNG + b"new"),
            ("GET", STATUS, status("logged_in")),
        ])
        prompts = []
        client.login(on_prompt=prompts.append)
        self.assertEqual([p.state for p in prompts], ["waiting_for_scan", "qr_expired", "waiting_for_scan"])
        self.assertEqual(prompts[-1].qr_png, PNG + b"new")
        self.assertEqual(sum(r.method == "POST" for r in self.requests), 1)

    def test_qr_scan_racing_the_screenshot_moves_to_phone_confirmation(self):
        unavailable = httpx.Response(409, json={"error": {"code": "login_qr_unavailable", "message": "page changed"}})
        client = self.client([
            ("GET", STATUS, status("waiting_for_scan")), ("GET", QR, unavailable),
            ("GET", STATUS, status("waiting_for_confirmation")), ("GET", STATUS, status("logged_in")),
        ])
        prompts = []
        client.login(on_prompt=prompts.append)
        self.assertEqual([p.state for p in prompts], ["waiting_for_confirmation"])

    def test_unknown_click_is_only_observed_never_submitted_twice(self):
        unknown = httpx.Response(409, json={"error": {"code": "login_action_outcome_unknown", "message": "uncertain click"}})
        client = self.client([
            ("GET", STATUS, status("login_required")), ("POST", START, unknown),
            ("GET", STATUS, status("waiting_for_confirmation")), ("GET", STATUS, status("logged_in")),
        ])
        client.login(on_prompt=lambda prompt: None)
        self.assertEqual(sum(r.method == "POST" for r in self.requests), 1)

    def test_loading_and_popup_prompt_changes_are_not_reported_as_logout(self):
        client = self.client([
            ("GET", STATUS, status("unknown")), ("GET", STATUS, status("unknown")),
            ("GET", STATUS, status("blocked_by_popup")), ("GET", STATUS, status("logged_in")),
        ])
        prompts = []
        client.login(on_prompt=prompts.append)
        self.assertEqual([p.state for p in prompts], ["unknown", "blocked_by_popup"])
        self.assertTrue(all(r.method == "GET" for r in self.requests))

    def test_returning_to_login_page_stops_instead_of_fighting_a_new_login(self):
        client = self.client([("GET", STATUS, status("waiting_for_confirmation")), ("GET", STATUS, status("login_required"))])
        with self.assertRaises(LoginError) as caught:
            client.login(on_prompt=lambda prompt: None)
        self.assertEqual(caught.exception.state, "login_required")
        self.assertTrue(all(r.method == "GET" for r in self.requests))

    def test_timeout_keeps_last_state_and_clips_each_http_timeout(self):
        client = self.client([("GET", STATUS, status("waiting_for_confirmation"))] * 3,
                             timeout=httpx.Timeout(20, connect=1))
        prompts = []
        with self.assertRaises(LoginTimeoutError) as caught:
            client.login(timeout=3, poll_interval=1, on_prompt=prompts.append)
        self.assertEqual(caught.exception.state, "waiting_for_confirmation")
        self.assertTrue(caught.exception.outcome_unknown)
        self.assertEqual(self.clock.now, 3)
        self.assertEqual([r.extensions["timeout"]["read"] for r in self.requests], [3, 2, 1])
        self.assertEqual([r.extensions["timeout"]["connect"] for r in self.requests], [1, 1, 1])
        self.assertEqual(len(prompts), 1)

    def test_a_slow_callback_consumes_the_budget_and_stops_before_another_request(self):
        client = self.client([("GET", STATUS, status("waiting_for_confirmation"))])
        with self.assertRaises(LoginTimeoutError):
            client.login(timeout=2, on_prompt=lambda prompt: self.clock.sleep(5))
        self.assertEqual(len(self.requests), 1)

    def test_default_console_qr_is_private_and_cleaned_up_after_return_or_timeout(self):
        for success in (True, False):
            self.clock.now = 0
            steps = [("GET", STATUS, status("waiting_for_scan")), ("GET", QR, PNG)]
            if success:
                steps.append(("GET", STATUS, status("logged_in")))
            client = self.client(steps)
            paths = []

            def printed(message, **kwargs):
                path = Path(message.split("二维码：", 1)[1])
                self.assertEqual(path.read_bytes(), PNG)
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)
                paths.append(path)

            with self.subTest(success=success), patch("builtins.print", printed):
                if success:
                    client.login(timeout=2)
                else:
                    with self.assertRaises(LoginTimeoutError):
                        client.login(timeout=0.5)
            self.assertEqual(len(paths), 1)
            self.assertFalse(paths[0].exists())

    def test_bad_states_and_invalid_options_fail_without_extra_requests(self):
        for value in ({}, {"state": "future_state"}):
            client = self.client([("GET", STATUS, value)])
            with self.assertRaises(LoginError):
                client.login(on_prompt=lambda prompt: None)
        for kwargs in ({"timeout": 0}, {"timeout": float("inf")}, {"poll_interval": 0}, {"method": "other"}):
            client = self.client([])
            with self.assertRaises(ValueError):
                client.login(**kwargs)

    def test_network_failure_and_unrelated_api_errors_are_not_retried(self):
        for response, expected in [
            (httpx.ReadTimeout("synthetic timeout"), TransportError),
            (httpx.Response(409, json={"error": {"code": "wechat_popup_blocked", "message": "blocked"}}), APIError),
        ]:
            client = self.client([("GET", STATUS, status("login_required")), ("POST", START, response)])
            with self.assertRaises(expected):
                client.login(on_prompt=lambda prompt: None)
            self.assertEqual(sum(r.method == "POST" for r in self.requests), 1)


if __name__ == "__main__":
    unittest.main()
