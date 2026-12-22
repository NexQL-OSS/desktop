"""Minimal stdlib parser for the Debian ar container (used for .deb files)."""

from __future__ import annotations

AR_MAGIC = b"!<arch>\n"
HEADER_LEN = 60


def parse_ar(data: bytes) -> list[tuple[str, bytes]]:
    """Parse an ar archive into ``(member_name, member_bytes)`` pairs.

    Handles plain names, GNU long-name tables (``//``) and BSD ``#1/<len>``
    extended names. Enough for .deb files (``debian-binary``, ``control.tar.*``,
    ``data.tar.*``).
    """
    if not data.startswith(AR_MAGIC):
        raise ValueError("not an ar archive")
    pos = len(AR_MAGIC)
    members: list[tuple[str, bytes]] = []
    long_names: bytes | None = None
    while pos + HEADER_LEN <= len(data):
        header = data[pos : pos + HEADER_LEN]
        if header[58:60] != b"`\n":
            raise ValueError("bad ar member header")
        raw_name = header[0:16].decode("ascii", errors="replace").strip()
        size_field = header[48:58].decode("ascii", errors="replace").strip()
        if not size_field.isdigit():
            raise ValueError("bad ar member size")
        size = int(size_field)
        pos += HEADER_LEN
        body = data[pos : pos + size]
        if len(body) != size:
            raise ValueError("truncated ar member")
        pos += size
        if size % 2:
            pos += 1

        name = raw_name
        if raw_name.startswith("#1/"):
            try:
                name_len = int(raw_name[3:])
            except ValueError as exc:
                raise ValueError("bad BSD name length") from exc
            name = body[:name_len].decode("utf-8", errors="replace")
            body = body[name_len:]
        elif raw_name == "//":
            long_names = body
            continue
        elif raw_name.startswith("/") and raw_name[1:].isdigit():
            if long_names is not None:
                offset = int(raw_name[1:])
                end = long_names.find(b"/\n", offset)
                if end == -1:
                    end = len(long_names)
                name = long_names[offset:end].decode("utf-8", errors="replace")
        elif raw_name.endswith("/"):
            name = raw_name[:-1]
        if name in ("/", "//"):
            continue
        members.append((name, body))
    return members


def deb_member(members: list[tuple[str, bytes]], prefix: str) -> tuple[str, bytes]:
    """Return the first member whose name starts with ``prefix`` (e.g. data.tar)."""
    for name, body in members:
        if name.startswith(prefix):
            return name, body
    raise KeyError(f"no ar member starting with {prefix!r}")


def build_ar(members: list[tuple[str, bytes]]) -> bytes:
    """Build a tiny in-memory ar archive (used by selftest)."""
    out = bytearray(AR_MAGIC)
    for name, body in members:
        encoded = name.encode("ascii")
        if len(encoded) > 16:
            raise ValueError("name too long for simple ar builder")
        header = (
            encoded.ljust(16, b" ")
            + b"0".ljust(12, b" ")
            + b"0".ljust(6, b" ")
            + b"0".ljust(6, b" ")
            + b"100644".ljust(8, b" ")
            + str(len(body)).encode().ljust(10, b" ")
            + b"`\n"
        )
        assert len(header) == HEADER_LEN
        out += header
        out += body
        if len(body) % 2:
            out += b"\n"
    return bytes(out)
