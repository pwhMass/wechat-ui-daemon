# SPDX-License-Identifier: MIT
"""Synchronous client for the public WeChat UI Daemon HTTP API."""
from .client import WeChatClient
from .errors import APIError, LoginError, LoginTimeoutError, ProtocolError, TransportError, WeChatError
from .login import LoginPrompt
from .target import Target

__all__ = [
    "APIError", "LoginError", "LoginPrompt", "LoginTimeoutError", "ProtocolError",
    "Target", "TransportError", "WeChatClient", "WeChatError",
]
