# SPDX-License-Identifier: MIT
from __future__ import annotations

from collections.abc import Callable
from contextlib import ExitStack
from dataclasses import dataclass
import math
from pathlib import Path
from tempfile import TemporaryDirectory
from time import monotonic, sleep
from typing import TYPE_CHECKING, Any

from .errors import APIError, LoginError, LoginTimeoutError, TransportError

if TYPE_CHECKING:
    from .client import WeChatClient


@dataclass(frozen=True)
class LoginPrompt:
    state: str
    message: str
    qr_png: bytes | None = None


class _LoginFlow:
    def __init__(
        self, client: WeChatClient, method: str, timeout: float, poll_interval: float,
        on_prompt: Callable[[LoginPrompt], None] | None,
    ) -> None:
        if method not in ("auto", "qr"):
            raise ValueError("method must be auto or qr")
        if not math.isfinite(timeout) or timeout <= 0:
            raise ValueError("timeout must be finite and positive")
        if not math.isfinite(poll_interval) or poll_interval <= 0:
            raise ValueError("poll_interval must be finite and positive")
        self.client = client
        self.method = method
        self.deadline = monotonic() + timeout
        self.interval = poll_interval
        self.on_prompt = on_prompt
        self.status: dict[str, Any] = {}
        self.last_prompt: LoginPrompt | None = None
        self.qr_path: Path | None = None

    def _remaining(self) -> float:
        remaining = self.deadline - monotonic()
        if remaining <= 0:
            raise LoginTimeoutError("等待微信登录超时，请检查手机和客户端状态", self.status)
        return remaining

    def _call(self, method: Callable[..., Any], *args: Any) -> Any:
        timeout = self.client._login_timeout(self._remaining())
        try:
            return method(*args, timeout=timeout)
        except TransportError:
            # If the request consumed the remaining wait, report the workflow
            # timeout. Otherwise keep the original network failure and cause.
            self._remaining()
            raise

    def _start(self, method: str) -> dict[str, Any]:
        try:
            result = self._call(self.client._start_login, method)
        except APIError as error:
            if error.code != "login_action_outcome_unknown":
                raise
            # A click may already have happened. Observe; never submit it again.
            return self._call(self.client._login_status)
        status = result.get("status")
        if not isinstance(status, dict):
            raise LoginError("登录动作没有返回有效的状态", self.status)
        return status

    def _notify(self, stack: ExitStack, prompt: LoginPrompt) -> None:
        if prompt == self.last_prompt:
            return
        self.last_prompt = prompt
        if self.on_prompt is not None:
            self.on_prompt(prompt)
        elif prompt.qr_png is not None:
            if self.qr_path is None:
                directory = stack.enter_context(TemporaryDirectory(prefix="wechat-login-"))
                self.qr_path = Path(directory) / "qr.png"
            self.qr_path.write_bytes(prompt.qr_png)
            self.qr_path.chmod(0o600)
            print(f"{prompt.message} 二维码：{self.qr_path}", flush=True)
        else:
            print(prompt.message, flush=True)

    def run(self) -> dict[str, Any]:
        self.status = self._call(self.client._login_status)
        started = False
        refreshed_expiry = False
        user_step = False
        have_qr = False
        with ExitStack() as stack:
            while True:
                self._remaining()
                state = self.status.get("state")
                if state == "logged_in":
                    return self.status
                if state != "waiting_for_scan":
                    have_qr = False
                if state == "login_required":
                    if user_step:
                        raise LoginError("登录流程已返回登录页，请检查后重新调用 login()", self.status)
                    if not started and self.status.get("can_start") is True:
                        started = True
                        self.status = self._start(self.method)
                        continue
                    self._notify(stack, LoginPrompt(state, "正在等待微信登录页面就绪"))
                elif state == "waiting_for_scan":
                    user_step = True
                    refreshed_expiry = False
                    if not have_qr:
                        try:
                            png = self._call(self.client._login_qr)
                        except APIError as error:
                            # The phone may scan between status and screenshot.
                            if error.code != "login_qr_unavailable":
                                raise
                        else:
                            have_qr = True
                            self._notify(stack, LoginPrompt(state, "请使用手机微信扫描二维码", png))
                elif state == "waiting_for_confirmation":
                    user_step = True
                    refreshed_expiry = False
                    self._notify(stack, LoginPrompt(state, "请在手机微信上确认登录"))
                elif state == "qr_expired":
                    self._notify(stack, LoginPrompt(state, "二维码已过期，正在等待刷新"))
                    if not refreshed_expiry and self.status.get("can_start") is True:
                        refreshed_expiry = True
                        self.status = self._start("qr")
                        continue
                elif state == "blocked_by_popup":
                    self._notify(stack, LoginPrompt(state, "微信界面有弹窗，请处理弹窗后继续"))
                elif state == "unknown":
                    self._notify(stack, LoginPrompt(state, "正在等待微信界面就绪"))
                else:
                    raise LoginError("无法识别微信登录状态", self.status)
                sleep(min(self.interval, self._remaining()))
                self.status = self._call(self.client._login_status)
