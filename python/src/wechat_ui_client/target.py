# SPDX-License-Identifier: MIT
from __future__ import annotations

from dataclasses import dataclass
from typing import Literal

ChatType = Literal["contact", "group"]


@dataclass(frozen=True)
class Target:
    """An explicit conversation target; names are exact local-search names."""

    kind: Literal["file_transfer", "name"]
    name: str | None = None
    chat_type: ChatType | None = None

    def __post_init__(self) -> None:
        if self.kind == "file_transfer":
            if self.name is not None or self.chat_type is not None:
                raise ValueError("file_transfer does not accept a name or chat_type")
        elif self.kind == "name":
            if not isinstance(self.name, str):
                raise ValueError("a named target requires a string name")
            if self.chat_type not in (None, "contact", "group"):
                raise ValueError("chat_type must be contact or group")
        else:
            raise ValueError("unsupported target kind")

    @classmethod
    def file_transfer(cls) -> Target:
        return cls("file_transfer")

    @classmethod
    def named(cls, name: str) -> Target:
        """Search both contacts and groups; duplicate names remain an API error."""
        return cls("name", name)

    @classmethod
    def contact(cls, name: str) -> Target:
        return cls("name", name, "contact")

    @classmethod
    def group(cls, name: str) -> Target:
        return cls("name", name, "group")

    def to_dict(self) -> dict[str, str]:
        result: dict[str, str] = {"kind": self.kind}
        if self.name is not None:
            result["name"] = self.name
        if self.chat_type is not None:
            result["chat_type"] = self.chat_type
        return result
