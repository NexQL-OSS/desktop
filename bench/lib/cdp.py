"""Minimal stdlib-only Chrome DevTools Protocol client (HTTP /json + WebSocket).

Only request/response commands are used; no Runtime/DOM/Network event domain is
enabled.  Frames are masked client->server and support fragmented/large payloads.
"""
from __future__ import annotations

import base64
import hashlib
import http.client
import json
import os
import socket
import struct
import time
from urllib.parse import urlparse

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def free_port() -> int:
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def make_mask() -> bytes:
    return os.urandom(4)


def ws_encode_frame(opcode: int, payload: bytes, fin: bool = True,
                    mask_key: bytes | None = None, masked: bool = True) -> bytes:
    """Encode one WebSocket frame. Client frames are masked by default."""
    if isinstance(payload, str):
        payload = payload.encode("utf-8")
    b0 = (0x80 if fin else 0) | (opcode & 0x0F)
    n = len(payload)
    if n < 126:
        hdr = bytes([b0, (0x80 if masked else 0) | n])
    elif n < 65536:
        hdr = bytes([b0, (0x80 if masked else 0) | 126]) + struct.pack("!H", n)
    else:
        hdr = bytes([b0, (0x80 if masked else 0) | 127]) + struct.pack("!Q", n)
    if masked:
        key = mask_key if mask_key is not None else make_mask()
        body = bytes(b ^ key[i % 4] for i, b in enumerate(payload))
        return hdr + key + body
    return hdr + payload


def ws_decode_frames(data: bytes) -> tuple[list[dict], bytes]:
    """Decode as many complete raw frames as available.

    Returns (frames, remaining_buffer); each frame is {fin, opcode, payload}.
    Fragmented messages are reassembled by ``reassemble_messages``.
    """
    frames: list[dict] = []
    pos = 0
    total = len(data)
    while total - pos >= 2:
        frame_start = pos
        b0, b1 = data[pos], data[pos + 1]
        fin = bool(b0 & 0x80)
        opcode = b0 & 0x0F
        masked = bool(b1 & 0x80)
        ln = b1 & 0x7F
        pos += 2
        if ln == 126:
            if total - pos < 2:
                return frames, data[frame_start:]
            ln = struct.unpack("!H", data[pos:pos + 2])[0]
            pos += 2
        elif ln == 127:
            if total - pos < 8:
                return frames, data[frame_start:]
            ln = struct.unpack("!Q", data[pos:pos + 8])[0]
            pos += 8
        key = None
        if masked:
            if total - pos < 4:
                return frames, data[frame_start:]
            key = data[pos:pos + 4]
            pos += 4
        if total - pos < ln:
            return frames, data[frame_start:]
        payload = data[pos:pos + ln]
        pos += ln
        if masked and key is not None:
            payload = bytes(b ^ key[i % 4] for i, b in enumerate(payload))
        frames.append({"fin": fin, "opcode": opcode, "payload": payload})
    return frames, data[pos:]


def reassemble_messages(frames: list[dict]) -> list[dict]:
    """Reassemble fragmented data messages (continuation opcode 0)."""
    out: list[dict] = []
    current: dict | None = None
    for f in frames:
        op = f["opcode"]
        if op in (1, 2):
            if current is not None:
                out.append(current)
            current = {"opcode": op, "payload": f["payload"], "fin": f["fin"]}
            if f["fin"]:
                out.append(current)
                current = None
        elif op == 0:
            if current is None:
                current = {"opcode": 2, "payload": f["payload"], "fin": f["fin"]}
            else:
                current["payload"] += f["payload"]
                current["fin"] = f["fin"]
            if current is not None and current["fin"]:
                out.append(current)
                current = None
        else:
            out.append(f)
    if current is not None:
        out.append(current)
    return out


class WebSocket:
    def __init__(self, url: str, timeout: float = 10.0):
        u = urlparse(url)
        self.host = u.hostname or "127.0.0.1"
        self.port = u.port or (443 if u.scheme == "wss" else 80)
        self.path = (u.path or "/") + (("?" + u.query) if u.query else "")
        self.sock: socket.socket | None = None
        self.buf = b""
        self.timeout = timeout
        self._connect()

    def _connect(self) -> None:
        self.sock = socket.create_connection((self.host, self.port), timeout=self.timeout)
        self.sock.settimeout(self.timeout)
        key = base64.b64encode(os.urandom(16)).decode()
        req = (
            f"GET {self.path} HTTP/1.1\r\n"
            f"Host: {self.host}:{self.port}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        )
        self.sock.sendall(req.encode())
        resp = b""
        while b"\r\n\r\n" not in resp:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise RuntimeError("websocket handshake closed")
            resp += chunk
        head, rest = resp.split(b"\r\n\r\n", 1)
        self.buf = rest
        lines = head.decode("latin1").split("\r\n")
        if not lines or " 101 " not in lines[0] + " ":
            raise RuntimeError(f"websocket handshake failed: {lines[:1]}")
        accept = base64.b64encode(hashlib.sha1((key + WS_GUID).encode()).digest()).decode()
        for line in lines[1:]:
            if line.lower().startswith("sec-websocket-accept:"):
                if line.split(":", 1)[1].strip() != accept:
                    raise RuntimeError("websocket accept mismatch")

    def _send_raw(self, opcode: int, payload: bytes) -> None:
        assert self.sock is not None
        self.sock.sendall(ws_encode_frame(opcode, payload, masked=True))

    def send_text(self, text: str) -> None:
        self._send_raw(1, text.encode("utf-8"))

    def _read_frame(self) -> dict:
        assert self.sock is not None
        while True:
            frames, self.buf = ws_decode_frames(self.buf)
            if frames:
                # put back extra frames
                if len(frames) > 1:
                    # decode one at a time: retain rest by re-encoding is wrong;
                    # re-parse only first frame and keep remainder below
                    pass
                return frames[0]
            chunk = self.sock.recv(65536)
            if not chunk:
                raise RuntimeError("websocket closed")
            self.buf += chunk

    def recv_message(self) -> dict:
        """Read one complete data message or control frame."""
        parts: list[bytes] = []
        opcode: int | None = None
        while True:
            # parse one frame from buffer, retaining remaining bytes
            frames, rest = ws_decode_frames(self.buf)
            if not frames:
                assert self.sock is not None
                chunk = self.sock.recv(65536)
                if not chunk:
                    raise RuntimeError("websocket closed")
                self.buf += chunk
                continue
            # decode one frame exactly: recompute by taking first frame and
            # shrinking buffer by its wire size
            f = frames[0]
            consumed = frame_wire_size(self.buf)
            self.buf = self.buf[consumed:]
            op = f["opcode"]
            if op == 9:  # ping
                self._send_raw(10, f["payload"])
                continue
            if op == 10:  # pong
                continue
            if op == 8:
                raise RuntimeError("websocket server closed")
            if op in (1, 2):
                opcode = op
                parts = [f["payload"]]
            elif op == 0:
                parts.append(f["payload"])
            else:
                continue
            if f["fin"]:
                return {"opcode": opcode if opcode is not None else 2, "payload": b"".join(parts)}

    def close(self) -> None:
        if self.sock is not None:
            try:
                self._send_raw(8, b"")
            except Exception:
                pass
            try:
                self.sock.close()
            except Exception:
                pass
            self.sock = None


def frame_wire_size(data: bytes) -> int:
    """Length in bytes of the first frame in data."""
    if len(data) < 2:
        return 0
    b1 = data[1]
    ln = b1 & 0x7F
    pos = 2
    if ln == 126:
        pos += 2
    elif ln == 127:
        pos += 8
    if b1 & 0x80:
        pos += 4
    ln2 = ln
    if ln == 126 and len(data) >= 4:
        ln2 = struct.unpack("!H", data[2:4])[0]
    elif ln == 127 and len(data) >= 10:
        ln2 = struct.unpack("!Q", data[2:10])[0]
    return pos + ln2


def http_json(port: int, path: str = "/json/list", timeout: float = 2.0):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        conn.request("GET", path)
        resp = conn.getresponse()
        body = resp.read()
        if resp.status != 200:
            raise RuntimeError(f"HTTP {resp.status} for {path}")
        return json.loads(body.decode("utf-8", errors="replace"))
    finally:
        conn.close()


def list_targets(port: int) -> list[dict]:
    try:
        data = http_json(port, "/json/list")
    except Exception:
        data = http_json(port, "/json")
    return data if isinstance(data, list) else []


class CDP:
    def __init__(self, ws_url: str, timeout: float = 10.0):
        self.ws = WebSocket(ws_url, timeout=timeout)
        self.next_id = 1
        self.events: list[dict] = []

    def close(self) -> None:
        self.ws.close()

    def call(self, method: str, params: dict | None = None, timeout: float = 120.0):
        # A busy renderer can take long to answer; the socket's own short
        # read timeout must not end the wait before ``timeout`` does.
        rid = self.next_id
        self.next_id += 1
        msg = {"id": rid, "method": method}
        if params:
            msg["params"] = params
        self.ws.send_text(json.dumps(msg))
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                m = self.ws.recv_message()
            except (TimeoutError, OSError) as exc:
                if "timed out" in str(exc) and time.monotonic() < deadline:
                    continue
                raise
            if m["opcode"] != 1:
                continue
            try:
                resp = json.loads(m["payload"].decode("utf-8"))
            except Exception:
                continue
            if resp.get("id") == rid:
                if "error" in resp:
                    raise RuntimeError(f"CDP {method} failed: {resp['error']}")
                return resp.get("result", {})
            # events ignored (we never enable event domains)
            self.events.append(resp)
        raise TimeoutError(f"CDP {method} timed out")

    def evaluate(self, expression: str, await_promise: bool = True, return_by_value: bool = True):
        r = self.call("Runtime.evaluate", {
            "expression": expression,
            "awaitPromise": await_promise,
            "returnByValue": return_by_value,
            "userGesture": True,
        })
        if "exceptionDetails" in r:
            raise RuntimeError(f"JS exception: {r['exceptionDetails']}")
        return r.get("result", {}).get("value")

    def insert_text(self, text: str) -> None:
        self.call("Input.insertText", {"text": text})

    def dispatch_key_event(self, key: str, code: str = "", modifiers: int = 0,
                           text: str | None = None, event_type: str | None = None) -> None:
        if event_type is None:
            self.call("Input.dispatchKeyEvent", {
                "type": "keyDown", "key": key, "code": code or key,
                "modifiers": modifiers, "text": text if text is not None else "",
                "windowsVirtualKeyCode": ord(key.upper()[0]) if len(key) == 1 else 0,
                "nativeVirtualKeyCode": 0,
            })
            self.call("Input.dispatchKeyEvent", {
                "type": "keyUp", "key": key, "code": code or key,
                "modifiers": modifiers,
            })
        else:
            self.call("Input.dispatchKeyEvent", {"type": event_type, "key": key, "code": code or key, "modifiers": modifiers})

    def dispatch_mouse_event(self, x: float, y: float, click_count: int = 1) -> None:
        self.call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": x, "y": y})
        self.call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": click_count})
        self.call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": click_count})
