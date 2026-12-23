"""The steps of scripts/test-screen-reader.sh. Presses keys, and decides what
to press only from what the app says over AT-SPI."""

import subprocess
import sys
import time
from urllib.parse import urlparse

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

LONG = 40


def key(*names):
    subprocess.run(["xdotool", "key", "--clearmodifiers", *names], check=True)
    time.sleep(0.25)


def write(text):
    subprocess.run(["xdotool", "type", "--delay", "12", text], check=True)
    time.sleep(0.3)


def desktop_app():
    desktop = Atspi.get_desktop(0)
    # Ask each time: the window changes while it is read.
    desktop.set_cache_mask(Atspi.Cache.NONE)
    for i in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(i)
        if app and "nexql" in (app.get_name() or "").lower():
            return app
    return None


def walk(node, depth=0):
    if node is None or depth > 60:
        return
    yield node
    try:
        count = node.get_child_count()
    except Exception:  # The window was drawn again meanwhile.
        return
    for i in range(min(count, 600)):
        try:
            child = node.get_child_at_index(i)
        except Exception:
            continue
        yield from walk(child, depth + 1)


def said(node):
    """What a reader would say for an element."""
    try:
        name = node.get_name() or ""
        role = node.get_role_name() or ""
        about = node.get_description() or ""
        return f"{name} ({role})" + (f": {about}" if about else "")
    except Exception:
        return ""


def focused():
    app = desktop_app()
    # The innermost: a cell is inside the grid that has the focus.
    found = None
    for node in walk(app):
        try:
            if node.get_state_set().contains(Atspi.StateType.FOCUSED):
                found = node
        except Exception:
            continue
    return found


def hear(what, seconds=LONG):
    """Waits until something on the window says `what`."""
    end = time.time() + seconds
    while time.time() < end:
        for node in walk(desktop_app()):
            text = said(node)
            if what in text:
                return text
        time.sleep(0.4)
    everything = "\n".join(filter(None, (said(n) for n in walk(desktop_app()))))
    sys.exit(f"error: nothing said {what!r}. The window says:\n{everything}")


def go_to(what, press="Tab", most=80):
    """Presses a key until the focus is on `what`."""
    heard = []
    for _ in range(most):
        node = focused()
        text = said(node) if node else ""
        heard.append(text)
        if what in text:
            print(f"  focus: {text}")
            return node
        key(press)
    sys.exit(f"error: {press} never reached {what!r}, only:\n" + "\n".join(heard))


def field(what, value):
    go_to(what)
    key("ctrl+a")
    write(value)
    print(f"  wrote: {value}")


def main():
    server = urlparse(sys.argv[1])
    end = time.time() + LONG
    while desktop_app() is None:
        if time.time() > end:
            sys.exit("error: the app is not on the accessibility bus")
        time.sleep(0.5)
    hear("Explorer")
    # There is no window manager here to do it.
    window = subprocess.run(
        ["xdotool", "search", "--onlyvisible", "--name", "NexQL"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.split()[0]
    subprocess.run(["xdotool", "windowfocus", "--sync", window], check=True)
    print("the window is there")

    key("ctrl+k")
    hear("Command palette")
    write("New connection")
    key("Return")
    print(hear("New connection (dialog)"))
    field("Name", "people")
    field("Host", server.hostname)
    field("Port", str(server.port or 5432))
    field("Database", server.path.strip("/") or "postgres")
    field("User", server.username or "postgres")
    go_to("Save and connect")
    key("Return")
    print(hear("Connected"))

    key("ctrl+t")
    go_to("SQL editor", press="F6", most=8)
    write("SELECT id, name, country FROM sr_test.people ORDER BY id")
    key("ctrl+Return")
    print(hear("3 rows"))

    # The part "Results" first says its first cell.
    go_to("1 (table cell)", press="F6", most=8)
    go_to("Ada", press="Right", most=6)

    # READ refuses; the mode is a command.
    key("ctrl+shift+m")
    print(hear("WRITE"))
    key("F2")
    go_to("Value of name", press="Tab", most=3)
    key("ctrl+a")
    write("Ada Lovelace")
    key("ctrl+Return")
    print(hear("1 change to commit"))
    key("ctrl+shift+s")
    print(hear("Committed changes"))


main()
