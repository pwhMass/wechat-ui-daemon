# SPDX-License-Identifier: MIT
from __future__ import annotations

from collections.abc import Callable, Iterator, Mapping
import json
from os import PathLike, fstat
from pathlib import Path
import ssl
from types import TracebackType
from typing import Any, Literal

import httpx

from .errors import APIError, ProtocolError, TransportError
from .login import LoginPrompt, _LoginFlow
from .target import Target

JSON = dict[str, Any]
Source = str | PathLike[str] | bytes
CHUNK_BYTES = 256 * 1024


class WeChatClient:
    """Reusable synchronous client. No automatic retries or redirects.

    JSON responses retain the daemon's fields. ``accepted_by_ui`` is UI
    acceptance, not delivery. Close this client, preferably with ``with``.
    A supplied custom transport is owned by this client and must not retry writes.
    """

    def __init__(
        self, base_url: str = "http://127.0.0.1:18700", *,
        timeout: float | httpx.Timeout | None = 120.0,
        headers: Mapping[str, str] | None = None,
        transport: httpx.BaseTransport | None = None,
    ) -> None:
        url = httpx.URL(base_url)
        if url.scheme not in ("http", "https") or not url.host or url.query or url.fragment:
            raise ValueError("base_url must be an HTTP(S) URL without query or fragment")
        self._http = httpx.Client(
            base_url=base_url.rstrip("/") + "/", timeout=timeout, headers=headers,
            transport=transport if transport is not None else httpx.HTTPTransport(retries=0, trust_env=False),
            follow_redirects=False, trust_env=False,
        )

    @classmethod
    def from_config(
        cls, path: str | PathLike[str], *, timeout: float | httpx.Timeout | None = 120.0,
    ) -> WeChatClient:
        """Load a connection file exported by the HTTPS setup script."""
        try:
            config = json.loads(Path(path).read_text(encoding="utf-8"))
        except (UnicodeError, ValueError):
            raise ValueError("invalid connection config JSON") from None
        if not isinstance(config, dict):
            raise ValueError("connection config must be a JSON object")
        base_url = config.get("base_url")
        root_ca = config.get("root_ca")
        api_key = config.get("api_key")
        if not isinstance(base_url, str) or not isinstance(root_ca, str):
            raise ValueError("connection config requires base_url and root_ca")
        if not isinstance(api_key, str) or len(api_key) != 64 or any(
            character not in "0123456789abcdefABCDEF" for character in api_key
        ):
            raise ValueError("connection config requires a 64-character hexadecimal API key")
        try:
            url = httpx.URL(base_url)
        except httpx.InvalidURL:
            raise ValueError("connection config requires an HTTPS origin") from None
        if (
            url.scheme != "https" or not url.host or url.userinfo
            or url.path != "/" or url.query or url.fragment
        ):
            raise ValueError("connection config requires an HTTPS origin")
        tls = ssl.create_default_context(cadata=root_ca)
        return cls(
            str(url), timeout=timeout,
            headers={"Authorization": f"Bearer {api_key}"},
            transport=httpx.HTTPTransport(verify=tls, retries=0, trust_env=False),
        )

    def __enter__(self) -> WeChatClient:
        self._http.__enter__()
        return self

    def __exit__(
        self, exc_type: type[BaseException] | None, exc: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        self._http.__exit__(exc_type, exc, traceback)

    def close(self) -> None:
        self._http.close()

    def health(self) -> JSON:
        return self._json("GET", "health")

    def runtime(self) -> JSON:
        """Only the managed Linux daemon mounts this endpoint."""
        return self._json("GET", "v1/runtime")

    def login(
        self, *, method: Literal["auto", "qr"] = "auto", timeout: float = 180.0,
        poll_interval: float = 1.0, on_prompt: Callable[[LoginPrompt], None] | None = None,
    ) -> JSON:
        """Return logged-in status, prompting for scanning or phone confirmation.

        With no callback, print Chinese prompts and a temporary QR PNG path.
        A callback receives PNG bytes instead; no QR file is then created.
        ``timeout`` bounds the login wait; HTTP timeouts are clipped to the
        remaining budget. Callbacks run synchronously and must return promptly.
        """
        return _LoginFlow(self, method, timeout, poll_interval, on_prompt).run()

    def _login_status(self, *, timeout: httpx.Timeout) -> JSON:
        return self._json("GET", "v1/wechat/login/status", timeout=timeout)

    def _start_login(self, method: str, *, timeout: httpx.Timeout) -> JSON:
        return self._json("POST", "v1/wechat/login/start", json={"method": method}, timeout=timeout)

    def _login_qr(self, *, timeout: httpx.Timeout) -> bytes:
        response = self._request("GET", "v1/wechat/login/qr", timeout=timeout)
        if (
            response.headers.get("content-type", "").split(";", 1)[0].strip().lower() != "image/png"
            or not response.content.startswith(b"\x89PNG\r\n\x1a\n")
        ):
            raise self._protocol_error(response, "expected a PNG QR image", False)
        return response.content

    def _login_timeout(self, remaining: float) -> httpx.Timeout:
        return httpx.Timeout(**{
            phase: remaining if value is None else min(value, remaining)
            for phase, value in self._http.timeout.as_dict().items()
        })

    def read_messages(self, target: Target, *, limit: int = 20) -> JSON:
        """Select the specified conversation and return its loaded message rows."""
        return self._json(
            "POST", "v1/messages/read", json={"target": target.to_dict(), "limit": limit},
        )

    def send_message(self, target: Target, text: str) -> JSON:
        return self._json(
            "POST", "v1/messages/send", json={"target": target.to_dict(), "text": text},
        )

    def send_image(self, target: Target, source: Source) -> JSON:
        """Upload PNG/JPEG bytes or a local file. Format checks belong to the daemon."""
        return self._upload("v1/messages/send-image", target.to_dict(), source)

    def send_file(self, target: Target, source: Source, *, filename: str | None = None) -> JSON:
        """Stream a local file, or upload bytes with an explicit filename."""
        if filename is None:
            if isinstance(source, bytes):
                raise ValueError("filename is required when uploading file bytes")
            filename = Path(source).name
        return self._upload(
            "v1/messages/send-file", {**target.to_dict(), "filename": filename}, source,
        )

    def _upload(self, path: str, params: dict[str, str], source: Source) -> JSON:
        headers = {"Content-Type": "application/octet-stream"}
        if isinstance(source, bytes):
            return self._json("POST", path, params=params, content=source, headers=headers)
        # Open inside this call and always close, including rejection or timeout.
        # Fixed-size reads avoid the unbounded line iteration of a raw file object.
        with Path(source).open("rb") as stream:
            headers["Content-Length"] = str(fstat(stream.fileno()).st_size)

            def chunks() -> Iterator[bytes]:
                while chunk := stream.read(CHUNK_BYTES):
                    yield chunk

            return self._json("POST", path, params=params, content=chunks(), headers=headers)

    def _json(self, method: str, path: str, **kwargs: Any) -> JSON:
        response = self._request(method, path, **kwargs)
        try:
            value = response.json()
        except ValueError as error:
            raise self._protocol_error(response, "expected a JSON object", method == "POST") from error
        if not isinstance(value, dict):
            raise self._protocol_error(response, "expected a JSON object", method == "POST")
        return value

    def _request(self, method: str, path: str, **kwargs: Any) -> httpx.Response:
        try:
            response = self._http.request(method, path, **kwargs)
        except httpx.RequestError as error:
            # A lost response does not establish whether a UI action happened.
            raise TransportError(outcome_unknown=method == "POST") from error
        if response.is_success:
            return response
        try:
            payload = response.json()
        except ValueError:
            payload = None
        detail = payload.get("error") if isinstance(payload, dict) else None
        structured = (
            isinstance(detail, dict) and isinstance(detail.get("code"), str)
            and isinstance(detail.get("message"), str)
        )
        code = detail["code"] if structured else "http_error"
        message = detail["message"] if structured else f"unexpected HTTP status {response.status_code}"
        raise APIError(
            response.status_code, code, message, response.headers.get("x-request-id"),
            outcome_unknown=code.endswith(("_outcome_unknown", "_prepare_unknown"))
            or (method == "POST" and (not structured or response.status_code >= 500)),
        )

    @staticmethod
    def _protocol_error(response: httpx.Response, message: str, unknown: bool) -> ProtocolError:
        return ProtocolError(
            message, status_code=response.status_code,
            request_id=response.headers.get("x-request-id"), outcome_unknown=unknown,
        )
