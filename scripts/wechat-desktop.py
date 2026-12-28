"""Local stdio desktop. No clipboard, TCP listener, or screenshot files."""

import base64
import io
import os
import re
import select
import signal
import subprocess
import time
from PIL import ImageGrab

held = set()


def restore():
    # Only restore the managed client's main window. Never click inside it.
    try:
        windows = subprocess.run(
            [
                "/usr/bin/xdotool",
                "search",
                "--all",
                "--pid",
                os.environ["CLIENT_PID"],
                "--name",
                "^(微信|WeChat|Weixin)$",
            ],
            capture_output=True,
            timeout=2,
        ).stdout.split()
        if len(windows) != 1 or not windows[0].isdigit():
            return
        win = windows[0].decode()
        props = subprocess.check_output(
            ["/usr/bin/xprop", "-id", win, "WM_STATE", "WM_TRANSIENT_FOR"], timeout=2
        )
        if b"WM_STATE(WM_STATE)" not in props or b"WM_TRANSIENT_FOR(WINDOW)" in props:
            return
        subprocess.run(
            ["/usr/bin/xdotool", "windowmap", win, "windowactivate", win],
            stdout=subprocess.DEVNULL,
            timeout=3,
        )
    except (OSError, subprocess.SubprocessError):
        return


def release():
    for button in list(held):
        try:
            subprocess.run(
                ["/usr/bin/xdotool", "mouseup", button],
                timeout=1,
                stdout=subprocess.DEVNULL,
                check=True,
            )
            held.discard(button)
        except (OSError, subprocess.SubprocessError):
            continue


def stop(*_):
    raise SystemExit


def handle(line):
    data = None
    if line == "restore":
        return restore()
    if line == "release":
        return release()
    args = line.split()
    if not args:
        return
    if args[0] in ("click", "down", "up", "move") and len(args) == 4:
        kind, x, y, button = args
        if not (
            0 <= int(x) < 1280
            and 0 <= int(y) < 800
            and button in {"1", "2", "3", "4", "5"}
        ):
            return
        if kind == "down":
            held.add(button)
        cmd = ["mousemove", str(int(x)), str(int(y))]
        if kind != "move":
            cmd += [
                {"click": "click", "down": "mousedown", "up": "mouseup"}[kind],
                button,
            ]
    elif (
        args[0] == "key"
        and len(args) == 2
        and re.fullmatch(
            r"(ctrl\+a|shift\+Return|Return|BackSpace|Tab|Escape|Up|Down|Left|Right|Delete|Home|End)",
            args[1],
        )
    ):
        cmd = ["key", args[1]]
    elif args[0] == "text" and len(args) == 2:
        text = base64.b64decode(args[1], validate=True).decode()
        if not text or len(text) > 256 or not text.isprintable():
            return
        data = text.encode()
        cmd = ["type", "--delay", "12", "--file", "-"]
    else:
        return
    subprocess.run(
        ["/usr/bin/xdotool", *cmd],
        input=data,
        stdout=subprocess.DEVNULL,
        timeout=5,
        check=True,
    )
    if args[0] == "up":
        held.discard(button)


def main():
    last = None
    pending = b""
    next_frame = 0
    while True:
        if select.select([0], [], [], max(0, next_frame - time.monotonic()))[0]:
            buf = os.read(0, 8192)
            if not buf:
                return
            pending += buf
            if len(pending) > 65536:
                return
            while b"\n" in pending:
                line, pending = pending.split(b"\n", 1)
                try:
                    handle(line.decode("ascii").strip())
                except (ValueError, OSError, subprocess.SubprocessError):
                    release()
        if time.monotonic() >= next_frame:
            image = ImageGrab.grab(xdisplay=os.environ["DISPLAY"])
            if image.size != (1280, 800):
                return
            raw = image.tobytes()
            if raw != last:
                out = io.BytesIO()
                image.save(out, "JPEG", quality=92, subsampling=0)
                print(base64.b64encode(out.getvalue()).decode(), flush=True)
                last = raw
            next_frame = time.monotonic() + 0.12


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGHUP, stop)
    try:
        restore()
        main()
    finally:
        release()
