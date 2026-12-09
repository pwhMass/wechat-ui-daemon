# SPDX-License-Identifier: MIT
"""Errors preserve server codes without making retries or delivery claims."""
from typing import Any


class WeChatError(Exception):
    """Base class for HTTP, transport and response-format failures."""


class APIError(WeChatError):
    def __init__(
        self, status_code: int, code: str, message: str,
        request_id: str | None, *, outcome_unknown: bool,
    ) -> None:
        self.status_code = status_code
        self.code = code
        self.message = message
        self.request_id = request_id
        self.outcome_unknown = outcome_unknown
        super().__init__(f"{code} (HTTP {status_code}): {message}")


class TransportError(WeChatError):
    def __init__(self, *, outcome_unknown: bool) -> None:
        self.outcome_unknown = outcome_unknown
        super().__init__("HTTP transport failed; the request was not retried")


class ProtocolError(WeChatError):
    def __init__(
        self, message: str, *, status_code: int, request_id: str | None,
        outcome_unknown: bool,
    ) -> None:
        self.status_code = status_code
        self.request_id = request_id
        self.outcome_unknown = outcome_unknown
        super().__init__(message)


class LoginError(WeChatError):
    """The login workflow could not complete; the last UI status is retained."""

    def __init__(self, message: str, status: dict[str, Any]) -> None:
        self.status = dict(status)
        self.state = status.get("state")
        # Ending the client-side wait does not cancel an already started login.
        self.outcome_unknown = True
        super().__init__(message)


class LoginTimeoutError(LoginError):
    """The login waiting budget expired; the phone request may still be active."""
