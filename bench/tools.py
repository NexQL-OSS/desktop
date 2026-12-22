"""One adapter per PostgreSQL GUI client for the NexQL benchmark (stdlib only).

Each adapter knows where the app lives, how to launch it on an isolated
profile, how to preseed one connection in the app's native format, the
window-title regex used to detect its first window, and the tool's default
result fetch limit (with the source it came from).

Isolation contract: ``preseed(home, mode)`` and ``env_extra(home, mode)`` only
ever touch paths under ``home``.  ``mode`` is ``"first"`` (fresh profile,
first-run dialogs left intact) or ``"warm"`` (a copy of the profile left by
the first run, with first-run blockers cleared the way a user who clicked
through them once would have them).
"""

from __future__ import annotations

import json
import os
import re
import shutil
import sqlite3
import subprocess
import time
from pathlib import Path

BENCH_DIR = Path(__file__).resolve().parent
APPS_DIR = BENCH_DIR / "apps"

NEXQL_BIN_DEFAULT = str(APPS_DIR / "nexql" / "nexql-desktop")
PG_HOST = "127.0.0.1"
PG_PORT = 55432
PG_DB = "bench"
PG_USER = "postgres"
PG_PASSWORD = "bench"
PG_CONTAINER = "nexql-bench-pg"

# DBeaver's workspace driver descriptor marks the PostgreSQL JDBC driver and
# its pinned Maven jar graph as installed (paths use DBeaver's ${home} token).
DBEAVER_DRIVERS_XML = """<?xml version="1.0" encoding="UTF-8"?>
<drivers>
\t<provider id="postgresql">
\t\t<driver id="postgres-jdbc" categories="sql" name="PostgreSQL" class="org.postgresql.Driver" url="jdbc:postgresql://{host}[:{port}]/[{database}]" port="5432" defaultDatabase="postgres" defaultUser="postgres" description="PostgreSQL JDBC driver for PostgreSQL relational databases." custom="false">
\t\t\t<library type="jar" path="maven:/org.postgresql:postgresql:RELEASE" custom="false" version="42.7.15">
\t\t\t\t<file id="org.postgresql:postgresql:RELEASE" version="42.7.15" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/org.postgresql/postgresql-42.7.15.jar"/>
\t\t\t\t<file id="org.checkerframework:checker-qual:3.55.1" version="3.55.1" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/org.checkerframework/checker-qual-3.55.1.jar" crc="20b697f3"/>
\t\t\t</library>
\t\t\t<library type="jar" path="maven:/net.postgis:postgis-jdbc:RELEASE" custom="false" version="2.5.0" ignore-dependencies="true">
\t\t\t\t<file id="net.postgis:postgis-jdbc:RELEASE" version="2.5.0" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/net.postgis/postgis-jdbc-2.5.0.jar" crc="5b9fcd22"/>
\t\t\t</library>
\t\t\t<library type="jar" path="maven:/net.postgis:postgis-geometry:RELEASE" custom="false" version="2.5.0" ignore-dependencies="true">
\t\t\t\t<file id="net.postgis:postgis-geometry:RELEASE" version="2.5.0" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/net.postgis/postgis-geometry-2.5.0.jar" crc="1bff06b6"/>
\t\t\t</library>
\t\t\t<library type="jar" path="maven:/com.github.waffle:waffle-jna:RELEASE" custom="false" version="3.5.1">
\t\t\t\t<file id="com.github.waffle:waffle-jna:RELEASE" version="3.5.1" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/com.github.waffle/waffle-jna-3.5.1.jar" crc="dd82070a"/>
\t\t\t\t<file id="net.java.dev.jna:jna:5.16.0" version="5.16.0" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/net.java.dev.jna/jna-5.16.0.jar" crc="13cf3a68"/>
\t\t\t\t<file id="net.java.dev.jna:jna-platform:5.16.0" version="5.16.0" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/net.java.dev.jna/jna-platform-5.16.0.jar" crc="9d3cb008"/>
\t\t\t\t<file id="org.slf4j:jcl-over-slf4j:2.0.16" version="2.0.16" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/org.slf4j/jcl-over-slf4j-2.0.16.jar" crc="cbce2835"/>
\t\t\t\t<file id="org.slf4j:slf4j-api:2.0.16" version="2.0.16" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/org.slf4j/slf4j-api-2.0.16.jar" crc="330926e2"/>
\t\t\t\t<file id="com.github.ben-manes.caffeine:caffeine:3.1.8" version="3.1.8" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/com.github.ben-manes.caffeine/caffeine-3.1.8.jar" crc="aef1cb4b"/>
\t\t\t\t<file id="org.checkerframework:checker-qual:3.37.0" version="3.37.0" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/org.checkerframework/checker-qual-3.37.0.jar" crc="cf825034"/>
\t\t\t\t<file id="com.google.errorprone:error_prone_annotations:2.21.1" version="2.21.1" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/com.google.errorprone/error_prone_annotations-2.21.1.jar" crc="e8977a70"/>
\t\t\t\t<file id="org.checkerframework:checker-qual:3.48.3" version="3.48.3" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/org.checkerframework/checker-qual-3.48.3.jar" crc="4041fe72"/>
\t\t\t\t<file id="net.bytebuddy:byte-buddy:1.15.11" version="1.15.11" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/net.bytebuddy/byte-buddy-1.15.11.jar" crc="ba31bab2"/>
\t\t\t\t<file id="net.bytebuddy:byte-buddy-agent:1.15.11" version="1.15.11" path="${home}/.local/share/DBeaverData/drivers/maven/maven-central/net.bytebuddy/byte-buddy-agent-1.15.11.jar" crc="3f7e90f"/>
\t\t\t</library>
\t\t\t<library type="license" path="licenses/external/pg.txt" custom="false"/>
\t\t</driver>
\t</provider>
</drivers>
"""


def _mkdir(path: Path) -> None:
    path.mkdir(parents=True, exist_ok=True)


def _write(path: Path, text: str, mode: int = 0o644) -> None:
    _mkdir(path.parent)
    path.write_text(text, encoding="utf-8")
    os.chmod(path, mode)


class Tool:
    key = ""
    name = ""
    version = ""
    autoconnect = False
    window_title_regex = ""
    # Regexes used to classify the settled top-level window. A run is ok only
    # when it is the app's main window (or, in first mode only, the tool's
    # expected first-run dialog) and never a blocking dialog/error.
    main_title_regex = ""
    blocking_title_regex = ""
    first_title_regex = ""
    # Some apps (pgAdmin) show a smaller splash window with the same title;
    # wait for a window at least this large before calling the screen settled.
    min_window_width = 0
    min_window_height = 0
    # Documented default result fetch limit of the tool's own query UI.
    default_result_fetch_limit = ""

    def install_dir(self) -> Path | None:
        raise NotImplementedError

    def launch_argv(self, home: Path, mode: str) -> list[str]:
        raise NotImplementedError

    def env_extra(self, home: Path, mode: str) -> dict[str, str]:
        return {}

    def preseed(self, home: Path, mode: str) -> None:
        raise NotImplementedError

    def preflight(self) -> str | None:
        """Return a skip reason, or None when the tool can be launched."""
        exe = self.launch_argv(Path("/tmp"), "first")
        if not exe:
            return "no launch command"
        if not Path(exe[0]).exists():
            return f"missing launcher {exe[0]}"
        return None


    # Phase 2 UI driving (implemented per adapter). ``ui`` is lib.stress.Ui.
    editor_probe_xy: tuple[float, float] | None = None
    uses_cdp = False
    settle_region: tuple[int, int, int, int] | None = None
    cdp_target_hint = ""
    scroll_focus_fraction = (0.55, 0.78)

    def configure_limits(self, home: Path, uncapped: bool) -> None:
        """Adjust the tool's result-row limit in its preseeded profile."""
        return None

    def connect(self, ui) -> None:
        raise NotImplementedError

    def open_editor(self, ui) -> None:
        raise NotImplementedError

    def prepare_sql(self, ui, sql: str) -> None:
        """Put exactly this one statement in the editor (outside measured time)."""
        raise NotImplementedError

    def execute(self, ui) -> None:
        """One real click/key that runs the statement (the measured action)."""
        raise NotImplementedError

    def run_sql(self, ui, sql: str) -> None:
        self.prepare_sql(ui, sql)
        self.execute(ui)

    def _ensure_cdp(self, ui):
        import sys
        sys.path.insert(0, str(BENCH_DIR))
        from lib import cdp
        if getattr(ui, "cdp", None) is not None:
            return ui.cdp
        port = getattr(ui, "cdp_port", None)
        if not port:
            raise RuntimeError("no CDP port assigned")
        deadline = time.monotonic() + 10.0
        last_error = ""
        while time.monotonic() < deadline:
            try:
                targets = cdp.list_targets(port)
            except Exception as exc:
                last_error = str(exc)
                targets = []
            pages = [t for t in targets if t.get("type") == "page" and t.get("webSocketDebuggerUrl")]
            hint = self.cdp_target_hint.lower()
            if hint:
                preferred = [t for t in pages if hint in (t.get("url", "") + " " + t.get("title", "")).lower()]
                if preferred:
                    pages = preferred
            if pages:
                url = pages[-1]["webSocketDebuggerUrl"]
                try:
                    client = cdp.CDP(url)
                    ui.cdp = client
                    ui.cdp_url = url
                    return client
                except Exception as exc:
                    last_error = str(exc)
            time.sleep(0.1)
        raise RuntimeError(f"CDP connect failed: {last_error or 'no page target'}")

    def close_cdp(self, ui) -> None:
        client = getattr(ui, "cdp", None)
        if client is not None:
            try:
                client.close()
            except Exception:
                pass
            ui.cdp = None

    def reconnect_cdp(self, ui) -> None:
        if self.uses_cdp:
            self._ensure_cdp(ui)

    def cdp_eval(self, ui, expression: str, await_promise: bool = True):
        return self._ensure_cdp(ui).evaluate(expression, await_promise=await_promise)

    def wait_ready(self, ui, expected_rows: int, remaining_s: float):
        """Optional per-tool post-settle readiness check (default: none)."""
        return None

    def cdp_replace_editor(self, ui, sql: str, selector: str = ".cm-content[contenteditable='true']") -> None:
        """Replace SQL in the visible editor of the active tab and read it back."""
        client = self._ensure_cdp(ui)
        js = (
            "(() => {"
            f"let els=[...document.querySelectorAll({json.dumps(selector)})];"
            "const visible=e=>{"
            "  if(e.checkVisibility && !e.checkVisibility({checkOpacity:true,checkVisibilityCSS:true})) return false;"
            "  const r=e.getBoundingClientRect(); const s=getComputedStyle(e);"
            "  return r.width>80 && r.height>40 && r.right>0 && r.bottom>0 && r.left<innerWidth && r.top<innerHeight"
            "    && s.visibility!=='hidden' && s.display!=='none' && parseFloat(s.opacity||'1')>0 && e.offsetParent!==null;"
            "};"
            "els=els.filter(visible);"
            "if(!els.length) return {ok:false,reason:'no visible editor'};"
            "const focused=els.filter(e=>e.closest('.cm-editor.cm-focused'));"
            "let el=focused.length?focused[focused.length-1]:els.sort((a,b)=>{const ra=a.getBoundingClientRect(),rb=b.getBoundingClientRect();return rb.width*rb.height-ra.width*ra.height;})[0];"
            "if(el.closest('.bks-partial-read-only, .cm-readonly, [readonly]')) return {ok:false,reason:'readonly editor'};"
            "window.__benchPreparedEditor=el; el.focus(); const r=el.getBoundingClientRect();"
            "el.dispatchEvent(new MouseEvent('mousedown',{bubbles:true,clientX:r.left+20,clientY:r.top+15}));"
            "el.dispatchEvent(new MouseEvent('mouseup',{bubbles:true,clientX:r.left+20,clientY:r.top+15}));"
            "const ed=el.closest('.cm-editor');"
            "return {ok:true, focused:!!(ed&&ed.classList.contains('cm-focused')), rect:[r.left,r.top,r.width,r.height], count:els.length};})()"
        )
        info = self.cdp_eval(ui, js)
        if not isinstance(info, dict) or not info.get("ok"):
            reason = info.get("reason") if isinstance(info, dict) else "not found"
            raise RuntimeError(f"prepare failed: editor ({selector}): {reason}")
        time.sleep(0.15)
        client.dispatch_key_event("a", code="KeyA", modifiers=2)
        time.sleep(0.05)
        client.insert_text(sql)
        time.sleep(0.25)
        got = self.cdp_eval(ui, """(() => {
          const el=window.__benchPreparedEditor; if(!el) return {ok:false,reason:'editor handle lost'};
          const r=el.getBoundingClientRect();
          const visible=!!(r.width>80 && r.height>40) && (!el.checkVisibility || el.checkVisibility({checkOpacity:true,checkVisibilityCSS:true}));
          const text=(el.innerText||'').replace(/\\u00a0/g,' ').replace(/\\r/g,'').trim();
          return {ok:true, text:text, visible:visible};
        })()""")
        if not isinstance(got, dict) or not got.get("ok"):
            raise RuntimeError(f"prepare failed: {got!r}")
        actual = (got.get("text") or "").strip()
        expected = sql.strip()
        if actual != expected:
            raise RuntimeError(
                f"prepare failed: active editor mismatch (expected {expected[:70]!r}, got {actual[:70]!r})"
            )

    def probe_responsive(self, ui) -> float:
        return ui.probe_typing(self.editor_probe_xy)


class NexqlTool(Tool):
    key = "nexql"
    name = "NexQL Desktop"
    version = "0.2.3"
    autoconnect = True
    window_title_regex = "NexQL Desktop"
    main_title_regex = "NexQL Desktop"
    blocking_title_regex = "Fatal Error|Crash|Failed|Error"
    default_result_fetch_limit = (
        "unlimited by default (optional profile max_rows; blank = unlimited) "
        "- crates/nexql-desktop/src/app/connection_form.rs and "
        "crates/nexql-desktop-engine/src/session.rs"
    )

    def binary(self) -> Path:
        return Path(os.environ.get("NEXQL_BIN", NEXQL_BIN_DEFAULT))

    def install_dir(self) -> Path | None:
        return None  # single binary; install_bytes is its file size

    def preflight(self) -> str | None:
        b = self.binary()
        if not b.exists():
            return f"NEXQL_BIN missing: {b}"
        if not os.access(b, os.X_OK):
            return f"NEXQL_BIN is not executable: {b}"
        return None

    def launch_argv(self, home: Path, mode: str, cdp_port: int | None = None) -> list[str]:
        return [str(self.binary())]

    def preseed(self, home: Path, mode: str) -> None:
        cfg_dir = home / ".config" / "nexql"
        pw_file = cfg_dir / "bench.pw"
        _write(pw_file, PG_PASSWORD + "\n", 0o600)
        _write(
            cfg_dir / "config.toml",
            f'default_profile = "bench"\n\n'
            "[profiles.bench]\n"
            f'host = "{PG_HOST}"\n'
            f"port = {PG_PORT}\n"
            f'dbname = "{PG_DB}"\n'
            f'user = "{PG_USER}"\n'
            f'password_file = "{pw_file}"\n'
            'access_mode = "admin"\n',
        )
        if mode == "warm":
            # The onboarding screen is the first-run experience; a warm
            # profile is one where the user already finished it.
            settings_path = cfg_dir / "settings.json"
            settings: dict = {}
            if settings_path.exists():
                try:
                    settings = json.loads(settings_path.read_text())
                except Exception:
                    settings = {}
            settings["onboarding_done"] = True
            _write(settings_path, json.dumps(settings, indent=2) + "\n")
            # The first run (onboarding) saves its UI rail as Settings; a user
            # who finished onboarding is on the default workspace. Drop only
            # that encrypted UI state so the warm profile starts normally.
            for name in ("state.db", "state.db-wal", "state.db-shm"):
                state = home / ".local" / "share" / "nexql" / name
                if state.exists():
                    state.unlink()


    # --- Phase 2 UI driving ------------------------------------------------
    def connect(self, ui) -> None:
        # connect_at_startup now defaults off: click the Explorer Connect button.
        ui.click(278, 183)
        time.sleep(0.5)

    def open_editor(self, ui) -> None:
        # Warm profile opens the default workspace with query1.sql active.
        ui.click(600, 150)
        time.sleep(0.25)

    def prepare_sql(self, ui, sql: str) -> None:
        ui.click(600, 150)
        ui.key("End")
        ui.key_repeat("Down", 200)
        ui.key("End")
        ui.key_repeat("BackSpace", 900)
        ui.type_text(sql)
        time.sleep(0.25)

    def execute(self, ui) -> None:
        ui.click(1383, 98)  # top-right Run button, one click

    def probe_responsive(self, ui) -> float:
        return ui.probe_typing((600, 150))


class DbeaverTool(Tool):
    key = "dbeaver"
    name = "DBeaver CE"
    version = "26.3.1"
    autoconnect = False
    window_title_regex = "[Dd]beaver"
    main_title_regex = "DBeaver"
    blocking_title_regex = "Driver settings|Authentication|Download driver|Fatal Error|Error"
    first_title_regex = "Product Configuration"
    default_result_fetch_limit = (
        "200 rows per result segment / default JDBC fetch size 200 "
        "(preferences resultset.maxrows and resultset.fetch.size; "
        "https://dbeaver.com/docs/dbeaver/Data-Editor-preferences/ and "
        "https://github.com/dbeaver/dbeaver/wiki/Admin-Manage-Preferences)"
    )
    CONN_ID = "postgres-jdbc-bench-1"
    settle_region = (300, 390, 850, 370)
    editor_probe_xy = (520, 138)
    # A data cell inside the result grid of the default window layout.
    scroll_focus_fraction = (0.42, 0.82)
    # The Execute button drops presses made while the previous result is still
    # being laid out; at 0.25 s the retries themselves disturb it.
    burst_grace_s = 1.0

    def install_dir(self) -> Path | None:
        return APPS_DIR / "dbeaver" / "app" / "dbeaver"

    def launch_argv(self, home: Path, mode: str, cdp_port: int | None = None) -> list[str]:
        ws = home / ".local" / "share" / "DBeaverData" / "workspace6"
        # No -con / connect-on-startup: `bench` stays as a saved connection
        # (with no connect-on-startup flag in data-sources.json).
        return [
            str(self.install_dir() / "dbeaver"),
            "-nosplash",
            "-reuseWorkspace",
            "-data",
            str(ws),
        ]

    def env_extra(self, home: Path, mode: str) -> dict[str, str]:
        # The JVM takes user.home from passwd, not $HOME; force it so the
        # workspace, keyring and caches stay inside the isolated home.
        opts = f"-Duser.home={home} -Djava.io.tmpdir={home}/tmp"
        _mkdir(home / "tmp")
        return {"JAVA_TOOL_OPTIONS": opts}

    def _workspace(self, home: Path) -> Path:
        return home / ".local" / "share" / "DBeaverData" / "workspace6"

    def _write_datasources(self, home: Path) -> None:
        path = self._workspace(home) / "General" / ".dbeaver" / "data-sources.json"
        _mkdir(path.parent)
        doc = {
            "folders": {},
            "connections": {
                self.CONN_ID: {
                    "provider": "postgresql",
                    "driver": "postgres-jdbc",
                    "name": "bench",
                    "save-password": True,
                    "read-only": False,
                    "configuration": {
                        "host": PG_HOST,
                        "port": str(PG_PORT),
                        "database": PG_DB,
                        "url": f"jdbc:postgresql://{PG_HOST}:{PG_PORT}/{PG_DB}",
                        "user": PG_USER,
                        "password": PG_PASSWORD,
                        "configurationType": "MANUAL",
                        "type": "dev",
                        "auth-model": "native",
                        "properties": {"connectTimeout": "10"},
                    },
                }
            },
        }
        _write(path, json.dumps(doc, indent=2) + "\n")

    def preseed(self, home: Path, mode: str) -> None:
        self._write_datasources(home)
        drivers_xml = (
            self._workspace(home) / ".metadata" / ".config" / "drivers.xml"
        )
        _write(drivers_xml, DBEAVER_DRIVERS_XML)
        # DBeaver prompts with a "Download driver files" dialog until every jar
        # and POM in the driver's resolved Maven graph exists. Prestage the
        # pinned cache tree (apps.lock.json extra_artifacts) so the preseeded
        # connection opens with no GUI interaction or network access.
        maven_src = APPS_DIR / "dbeaver" / "download" / "maven"
        if maven_src.is_dir():
            # DBeaver's cache flattens group/artifact/version into
            # <groupId>/<artifact>-<version>.{jar,pom} under maven-central.
            maven_dst = (
                home / ".local" / "share" / "DBeaverData" / "drivers" / "maven"
                / "maven-central"
            )
            _mkdir(maven_dst)
            shutil.copytree(maven_src, maven_dst, dirs_exist_ok=True)
        if mode == "warm":
            # Do not restore a previously open connection/editor session.
            for rel in (
                ".metadata/.plugins/org.eclipse.e4.workbench/workbench.xmi",
                ".metadata/.plugins/org.eclipse.ui.workbench/workbench.xml",
            ):
                stale = self._workspace(home) / rel
                if stale.exists():
                    stale.unlink()
            # A user who finished the one-time Product Configuration wizard
            # has product-config.json in the global settings folder.
            cfg = home / ".local" / "share" / "DBeaverData" / "settings" / "product-config.json"
            if not cfg.exists():
                _write(
                    cfg,
                    json.dumps(
                        {
                            "features": {
                                "ai": {"enabled": True},
                                "dashboards": {"enabled": True},
                                "datadam": {"enabled": True},
                                "commercial-drivers": {"enabled": True},
                            }
                        }
                    )
                    + "\n",
                )


    # --- Phase 2 UI driving ------------------------------------------------
    def configure_limits(self, home: Path, uncapped: bool) -> None:
        prefs = (
            self._workspace(home) / ".metadata" / ".plugins"
            / "org.eclipse.core.runtime" / ".settings"
            / "org.jkiss.dbeaver.core.prefs"
        )
        maxrows = "0" if uncapped else "200"
        fetch = "10000" if uncapped else "200"
        _write(
            prefs,
            f"resultset.maxrows={maxrows}\n"
            f"resultset.fetch.size={fetch}\n"
            "resultset.maxrows.sql=false\n"
            "SQLEditor.resultSet.replaceCurrentTab=true\n"
            "SQLEditor.resultSet.multipleResultsPerTab=false\n",
        )

    def connect(self, ui) -> None:
        # Double-click the saved `bench` connection in Database Navigator.
        ui.click(45, 175, double=True)
        time.sleep(0.3)

    def open_editor(self, ui) -> None:
        # The top-toolbar SQL button opens a new SQL script for the active
        # connection (modifier shortcuts do not reach GPUI/SWT here).
        ui.click(235, 38)
        time.sleep(2.2)
        ui.click(700, 250)

    def prepare_sql(self, ui, sql: str) -> None:
        ui.click(700, 250)
        ui.key("End")
        ui.key_repeat("Down", 200)
        ui.key("End")
        ui.key_repeat("BackSpace", 900)
        ui.type_text(sql)
        # Put the caret inside the statement (before the trailing ';') so
        # repeated Execute clicks keep finding the same statement.
        if sql.rstrip().endswith(";"):
            ui.key("Left")
        time.sleep(0.2)

    def execute(self, ui) -> None:
        # SWT's script toolbar ignores Execute while the result grid owns
        # focus, so refocus the editor inside the same execute action and
        # then click the real Execute SQL Statement button.
        ui.click(700, 250)
        ui.click(381, 117)

    def probe_responsive(self, ui) -> float:
        return ui.probe_typing(self.editor_probe_xy)

    def wait_ready(self, ui, expected_rows: int, remaining_s: float):
        """DBeaver: done when the row count shows, the fetch popup is gone and
        the process is idle.

        After fetching, DBeaver measures every cell on its UI thread to size
        the columns. The screen is frozen (so it looks settled, with the final
        count already drawn) while a core stays busy, so CPU idle is required.
        """
        deadline = time.monotonic() + max(1.0, remaining_s)
        expected = str(expected_rows)
        last = ""
        while time.monotonic() < deadline:
            idle_from = None
            prev = ui.scope.read_state(with_pss=False)
            prev_t = time.monotonic()
            while time.monotonic() < deadline:
                if not ui.scope.alive():
                    return {"ok": False, "error": "crash"}
                time.sleep(0.1)
                cur = ui.scope.read_state(with_pss=False)
                now = time.monotonic()
                used = max(0, cur.get("usage_usec", 0) - prev.get("usage_usec", 0))
                if used / 1e6 / max(1e-6, now - prev_t) < 0.10:
                    if idle_from is None:
                        idle_from = prev_t
                    if now - idle_from >= 1.0:
                        break
                else:
                    idle_from = None
                prev, prev_t = cur, now
            else:
                break
            text, _ = ui.ocr_text(region=(330, 400, 1100, 380), scale=2)
            norm = re.sub(r"[,\s\u00a0]", "", text).lower()
            last = norm[-220:]
            popup = any(k in norm for k in (
                "rowsfetched", "setdata", "detectunique", "analyzing", "fetching", "fetchedrows"
            ))
            if not popup and re.search(r"(?<!\d)" + re.escape(expected) + r"(?!\d)", norm):
                return {"ok": True, "settled_mono": idle_from, "ocr_tail": last}
            time.sleep(0.3)
        return {"ok": False, "error": "timeout", "ocr_tail": last}


class BeekeeperTool(Tool):
    key = "beekeeper"
    name = "Beekeeper Studio CE"
    version = "6.3.5"
    autoconnect = False  # no startup auto-connect; user double-clicks a saved connection
    window_title_regex = "[Bb]eekeeper"
    main_title_regex = "Beekeeper Studio"
    blocking_title_regex = "Fatal Error|Crash|Update Available|Error"
    default_result_fetch_limit = (
        "50000 rows ([ui.queryEditor] maxResults in bundled default.config.ini; "
        "https://github.com/beekeeper-studio/beekeeper-studio)"
    )

    SAVED_CONNECTION_DDL = (
        'CREATE TABLE IF NOT EXISTS "saved_connection" ('
        '"id" integer PRIMARY KEY AUTOINCREMENT NOT NULL, '
        '"createdAt" datetime NOT NULL DEFAULT (datetime(\'now\')), '
        '"updatedAt" datetime NOT NULL DEFAULT (datetime(\'now\')), '
        '"version" integer NOT NULL, "connectionType" varchar NOT NULL, '
        '"host" varchar, "port" integer, "username" varchar, '
        '"defaultDatabase" varchar, "path" varchar, "uri" varchar, '
        '"uniqueHash" varchar(500) NOT NULL, "name" varchar NOT NULL, '
        '"password" varchar, "sshEnabled" boolean NOT NULL DEFAULT (0), '
        '"sshHost" varchar, "sshPort" integer, '
        '"sshMode" varchar(8) NOT NULL DEFAULT (\'keyfile\'), '
        '"sshKeyfile" varchar, "sshUsername" varchar, '
        '"rememberPassword" boolean NOT NULL DEFAULT (1), '
        '"rememberSshPassword" boolean NOT NULL DEFAULT (1), '
        '"rememberSshKeyfilePassword" boolean NOT NULL DEFAULT (1), '
        '"sshKeyfilePassword" varchar, "sshPassword" varchar);'
    )

    def install_dir(self) -> Path | None:
        return APPS_DIR / "beekeeper" / "app" / "squashfs-root"

    uses_cdp = True
    cdp_target_hint = "beekeeper"
    editor_probe_xy = (700, 180)

    def launch_argv(self, home: Path, mode: str, cdp_port: int | None = None) -> list[str]:
        argv = [str(self.install_dir() / "AppRun"), "--no-sandbox"]
        if cdp_port:
            argv += [f"--remote-debugging-port={cdp_port}", "--ozone-platform=x11"]
        return argv

    def _user_dir(self, home: Path) -> Path:
        return home / ".config" / "beekeeper-studio"

    def preseed(self, home: Path, mode: str) -> None:
        user_dir = self._user_dir(home)
        _mkdir(user_dir)
        # Disable the background update check (documented user config key).
        _write(
            user_dir / "user.config.ini",
            "[general]\ncheckForUpdatesDisabled = true\n",
        )
        db_path = user_dir / "app.db"
        con = sqlite3.connect(db_path)
        try:
            con.execute(self.SAVED_CONNECTION_DDL)
            row = con.execute(
                "SELECT id FROM saved_connection WHERE name = ? OR uniqueHash = ?",
                ("bench", "bench"),
            ).fetchone()
            if not row:
                con.execute(
                    'INSERT INTO saved_connection '
                    '(version, connectionType, host, port, username, defaultDatabase, '
                    'uniqueHash, name, password, rememberPassword) '
                    'VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)',
                    (1, "postgresql", PG_HOST, PG_PORT, PG_USER, PG_DB,
                     "bench", "bench", PG_PASSWORD, 1),
                )
            if mode == "warm":
                has_used = con.execute(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='used_connection'"
                ).fetchone()
                if has_used:
                    con.execute("DELETE FROM used_connection")
                has_settings_table = con.execute(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='user_setting'"
                ).fetchone()
                if has_settings_table:
                    cur = con.execute(
                        "UPDATE user_setting SET userValue = ? WHERE key = ?",
                        ("2026-12-21 00:00:00", "onboardingNotyShown"),
                    )
                    if cur.rowcount == 0:
                        con.execute(
                            "INSERT OR IGNORE INTO user_setting "
                            "(key, userValue, defaultValue, linuxDefault, macDefault, "
                            "windowsDefault, valueType) VALUES (?, ?, '', '', '', '', 0)",
                            ("onboardingNotyShown", "2026-12-21 00:00:00"),
                        )
            con.commit()
        finally:
            con.close()

    def configure_limits(self, home: Path, uncapped: bool) -> None:
        # Bundled resources/default.config.ini: [ui.queryEditor] maxResults = 50000.
        path = self._user_dir(home) / "user.config.ini"
        text = "[general]\ncheckForUpdatesDisabled = true\n"
        if uncapped:
            text += "\n[ui.queryEditor]\nmaxResults = 10000000\n"
        _write(path, text)

    def connect(self, ui) -> None:
        c = self._ensure_cdp(ui)
        js = """(() => {
          const rows=[...document.querySelectorAll('div.list-item, a.list-item-btn')];
          const el=rows.find(e=>(e.innerText||'').includes('bench'));
          if(!el) return null; const r=el.getBoundingClientRect();
          return {x:r.left+r.width/2, y:r.top+r.height/2};})()"""
        pos = self.cdp_eval(ui, js)
        if not pos:
            raise RuntimeError("Beekeeper connection row not found")
        c.dispatch_mouse_event(pos["x"], pos["y"], click_count=1)
        time.sleep(0.03)
        c.dispatch_mouse_event(pos["x"], pos["y"], click_count=2)
        time.sleep(0.03)
        time.sleep(0.5)

    def open_editor(self, ui) -> None:
        c = self._ensure_cdp(ui)
        c.dispatch_key_event("t", code="KeyT", modifiers=2)
        time.sleep(0.8)

    def prepare_sql(self, ui, sql: str) -> None:
        self.cdp_replace_editor(ui, sql, ".cm-content[contenteditable='true']")

    def execute(self, ui) -> None:
        ui.key("F5")  # primaryQueryAction = f5 in resources/default.config.ini

    def wait_ready(self, ui, expected_rows: int, remaining_s: float):
        """Beekeeper: wait until the 'Running everything' popup is gone and the grid shows rows."""
        deadline = time.monotonic() + max(1.0, remaining_s)
        expected = str(expected_rows)
        last = ""
        while time.monotonic() < deadline:
            if not ui.scope.alive():
                return {"ok": False, "error": "crash"}
            text, mono = ui.ocr_text(region=(0, 300, 1200, 500), scale=2)
            norm = re.sub(r"[,\s\u00a0]", "", text).lower()
            last = norm[-220:]
            popup = "runningeverything" in norm or "everything(1query)" in norm
            has_count = bool(re.search(r"(?<!\d)" + re.escape(expected) + r"(?!\d)", norm))
            if not popup and has_count:
                ready_mono = mono
                idle_deadline = time.monotonic() + min(10.0, max(0.0, deadline - time.monotonic()))
                prev = ui.scope.read_state(with_pss=False)
                prev_t = time.monotonic()
                stable = 0.0
                while time.monotonic() < idle_deadline:
                    time.sleep(0.1)
                    cur = ui.scope.read_state(with_pss=False)
                    now = time.monotonic()
                    pct = 100.0 * max(0, cur.get("usage_usec", 0) - prev.get("usage_usec", 0)) / 1_000_000.0 / max(1e-6, now - prev_t)
                    prev, prev_t = cur, now
                    if pct < 5.0:
                        stable += 0.1
                    else:
                        stable = 0.0
                    if stable >= 1.0:
                        break
                return {"ok": True, "settled_mono": ready_mono, "ocr_tail": last}
            time.sleep(0.3)
        return {"ok": False, "error": "timeout", "ocr_tail": last}


class DbgateTool(Tool):
    key = "dbgate"
    name = "DbGate CE"
    version = "7.4.0"
    autoconnect = False  # no auto-connect on startup; connections are listed in the UI
    window_title_regex = "DbGate"
    main_title_regex = "DbGate"
    blocking_title_regex = "Fatal Error|Crash|Update Available|Error"
    default_result_fetch_limit = (
        "unlimited by default (sqlEditor.limitRows empty = no rows limit; "
        "https://github.com/dbgate/dbgate/blob/master/packages/web/src/settings/"
        "SQLEditorSettings.svelte)"
    )

    def install_dir(self) -> Path | None:
        return APPS_DIR / "dbgate" / "app" / "squashfs-root"

    uses_cdp = True
    cdp_target_hint = "dbgate"
    editor_probe_xy = (700, 150)

    def launch_argv(self, home: Path, mode: str, cdp_port: int | None = None) -> list[str]:
        argv = [str(self.install_dir() / "AppRun"), "--no-sandbox"]
        if cdp_port:
            argv += [f"--remote-debugging-port={cdp_port}", "--ozone-platform=x11"]
        return argv

    def env_extra(self, home: Path, mode: str) -> dict[str, str]:
        # The first run shows the analytics consent modal (part of `first`).
        # For `warm`, the documented override env var answers it as declined.
        if mode == "warm":
            return {"USAGE_ANALYTICS": "false"}
        return {}

    def preseed(self, home: Path, mode: str) -> None:
        # The extracted AppImage's AppRun wrapper gates first launch on a GPL
        # EULA marker in $XDG_CONFIG_HOME/DbGate/eulaAccepted (packaging, not
        # the app's UI). Mark it accepted so the app itself starts.
        _write(home / ".config" / "DbGate" / "eulaAccepted", "")
        data_dir = home / ".dbgate"
        _mkdir(data_dir)
        settings_path = data_dir / "settings.json"
        settings: dict = {}
        if settings_path.exists():
            try:
                settings = json.loads(settings_path.read_text())
            except Exception:
                settings = {}
        settings.setdefault("app.autoUpdateMode", "skip")
        _write(settings_path, json.dumps(settings, indent=2) + "\n")
        conn_file = data_dir / "connections.jsonl"
        conn = {
            "_id": "bench-conn-1",
            "engine": "postgres@dbgate-plugin-postgres",
            "displayName": "bench",
            "server": PG_HOST,
            "port": PG_PORT,
            "user": PG_USER,
            "password": PG_PASSWORD,  # plaintext is accepted; no "crypt:" prefix
            "defaultDatabase": PG_DB,
            "passwordMode": "savePassword",
            "isReadOnly": False,
            "useSshTunnel": False,
            "useDatabaseUrl": False,
            "ssl": False,
            "unsaved": False,
        }
        if conn_file.exists():
            lines = [ln for ln in conn_file.read_text().splitlines() if ln.strip()]
            if not any('"_id":"bench-conn-1"' in ln.replace(" ", "") or
                       "bench-conn-1" in ln for ln in lines):
                _write(conn_file, "\n".join(lines + [json.dumps(conn)]) + "\n")
        else:
            _write(conn_file, json.dumps(conn) + "\n")
        if mode == "warm":
            # Drop any restored open-tab/session state from the previous run.
            for rel in ("Local Storage", "Session Storage"):
                stale = home / ".config" / "dbgate" / rel
                if stale.exists():
                    shutil.rmtree(stale, ignore_errors=True)

    def configure_limits(self, home: Path, uncapped: bool) -> None:
        # settings key sqlEditor.limitRows: empty = no limit (app bundle).
        path = home / ".dbgate" / "settings.json"
        settings: dict = {}
        if path.exists():
            try:
                settings = json.loads(path.read_text())
            except Exception:
                settings = {}
        if uncapped:
            settings["sqlEditor.limitRows"] = ""
        else:
            settings.pop("sqlEditor.limitRows", None)
        _write(path, json.dumps(settings, indent=2) + "\n")

    def connect(self, ui) -> None:
        c = self._ensure_cdp(ui)
        js = """(() => {
          const rows=[...document.querySelectorAll('[data-testid="ConnectionList_container"] .wrapper, [data-testid="ConnectionList_container"] .main')];
          const el=rows.find(e=>(e.innerText||'').includes('bench'));
          if(!el) return null; const r=el.getBoundingClientRect();
          return {x:r.left+r.width/2, y:r.top+r.height/2};})()"""
        pos = self.cdp_eval(ui, js)
        if not pos:
            raise RuntimeError("DbGate connection row not found")
        c.dispatch_mouse_event(pos["x"], pos["y"], click_count=1)
        time.sleep(0.03)
        c.dispatch_mouse_event(pos["x"], pos["y"], click_count=2)
        time.sleep(0.03)
        time.sleep(0.8)

    def open_editor(self, ui) -> None:
        c = self._ensure_cdp(ui)
        js = """(() => {
          const b=document.querySelector('[data-testid="TabsPanel_buttonNewObject"]');
          if(b) b.click();
          return !!b;})()"""
        if not self.cdp_eval(ui, js):
            raise RuntimeError("DbGate New query button not found")
        time.sleep(0.5)
        js2 = """(() => {
          const b=document.querySelector('[data-testid="NewObjectModal_query"]');
          if(b) b.click();
          return !!b;})()"""
        if not self.cdp_eval(ui, js2):
            raise RuntimeError("DbGate Query menu item not found")
        time.sleep(0.7)

    def prepare_sql(self, ui, sql: str) -> None:
        # Target the visible editor of the active tab (restored/hidden tabs may exist).
        js = """(sql => {
          if(!window.ace) return {ok:false,reason:'no ace'};
          const visible=el=>{
            if(el.checkVisibility && !el.checkVisibility({checkOpacity:true,checkVisibilityCSS:true})) return false;
            const r=el.getBoundingClientRect();
            return r.width>120 && r.height>80 && r.right>0 && r.bottom>0 && r.left<innerWidth && r.top<innerHeight && el.offsetParent!==null;
          };
          const els=[...document.querySelectorAll('.ace_editor')].filter(visible);
          if(!els.length) return {ok:false,reason:'no visible ace editor'};
          const el=els.sort((a,b)=>{const ra=a.getBoundingClientRect(),rb=b.getBoundingClientRect();return rb.width*rb.height-ra.width*ra.height;})[0];
          const ed=window.ace.edit(el);
          ed.setValue(sql, -1); ed.clearSelection();
          window.__dbgatePreparedEditor=el;
          const txt=ed.getValue();
          return {ok:true,text:txt};})(""" + json.dumps(sql) + ")"
        info = self.cdp_eval(ui, js)
        if not isinstance(info, dict) or not info.get("ok"):
            raise RuntimeError(f"prepare failed: DbGate editor: {info!r}")
        if (info.get("text") or "").strip() != sql.strip():
            raise RuntimeError(f"prepare failed: DbGate active editor mismatch (got {str(info.get('text'))[:70]!r})")
        pos = self.cdp_eval(ui, """(() => {
          const visible=b=>{const r=b.getBoundingClientRect(); return r.width>0&&r.height>0 && (!b.checkVisibility || b.checkVisibility({checkOpacity:true,checkVisibilityCSS:true}));};
          const bs=[...document.querySelectorAll('[data-testid="QueryTab_executeButton"]')].filter(visible);
          const b=bs[bs.length-1]; if(!b) return null; const r=b.getBoundingClientRect();
          return [r.left+r.width/2, r.top+r.height/2];})()""")
        ui.exec_coords = tuple(pos) if pos else None
        time.sleep(0.15)

    def execute(self, ui) -> None:
        if getattr(ui, "exec_coords", None):
            ui.click(*ui.exec_coords, button=1)
        else:
            ui.key("F5")


class AntaresTool(Tool):
    key = "antares"
    name = "Antares SQL"
    version = "1.0.0"
    autoconnect = False  # no startup auto-connect; user opens the connection from the UI
    window_title_regex = "Antares"
    main_title_regex = "Antares SQL|Antares"
    blocking_title_regex = "Fatal Error|Crash|Update Available|Error"
    default_result_fetch_limit = (
        "100000 rows (settings default query_results_limit = 1e5; "
        "https://github.com/antares-sql/antares)"
    )

    def install_dir(self) -> Path | None:
        return APPS_DIR / "antares" / "app" / "squashfs-root"

    uses_cdp = True
    cdp_target_hint = "antares"
    editor_probe_xy = (700, 180)

    def launch_argv(self, home: Path, mode: str, cdp_port: int | None = None) -> list[str]:
        argv = [str(self.install_dir() / "AppRun"), "--no-sandbox"]
        if cdp_port:
            argv += [f"--remote-debugging-port={cdp_port}", "--ozone-platform=x11"]
        return argv

    def _user_dir(self, home: Path) -> Path:
        return home / ".config" / "Antares"

    def _connection(self) -> dict:
        return {
            "name": "bench",
            "client": "pg",
            "host": PG_HOST,
            "database": PG_DB,
            "databasePath": "",
            "port": PG_PORT,
            "user": PG_USER,
            "password": PG_PASSWORD,
            "ask": False,
            "readonly": False,
            "showTableSize": False,
            "uid": "Cbench0001",
            "ssl": False,
            "cert": "",
            "key": "",
            "ca": "",
            "ciphers": "",
            "untrustedConnection": False,
            "ssh": False,
            "sshHost": "",
            "sshUser": "",
            "sshPass": "",
            "sshPassphrase": None,
            "sshKey": "",
            "sshPort": 22,
            "sshKeepAliveInterval": 1800,
            "connString": "",
        }

    def preseed(self, home: Path, mode: str) -> None:
        # AppImage AppRun wrapper EULA marker (packaging, not the app UI).
        user_dir = self._user_dir(home)
        _mkdir(user_dir)
        _write(user_dir / "eulaAccepted", "")
        session_path = user_dir / "session"
        if not session_path.exists():
            _write(session_path, json.dumps({"key": "nexql-bench-antares-key"}) + "\n")
        conn_path = user_dir / "connections.json"
        # Rewrite the saved connection every run, with no lastConnections
        # reopen list (conf/electron-store reads plaintext JSON even when an
        # encryptionKey is configured, aes-256-cbc backward compatibility).
        _write(
            conn_path,
            json.dumps(
                {
                    "connections": [self._connection()],
                    "connectionsOrder": [
                        {
                            "isFolder": False,
                            "uid": "Cbench0001",
                            "client": "pg",
                            "icon": None,
                            "name": None,
                        }
                    ],
                    "custom_icons": [],
                    "lastConnections": [],
                },
                indent=1,
            )
            + "\n",
        )
        if mode == "warm":
            for rel in ("Local Storage", "Session Storage"):
                stale = user_dir / rel
                if stale.exists():
                    shutil.rmtree(stale, ignore_errors=True)
            # The changelog modal only shows when cached_version != appVersion.
            settings_path = user_dir / "settings.json"
            settings: dict = {}
            if settings_path.exists():
                try:
                    settings = json.loads(settings_path.read_text())
                except Exception:
                    settings = {}
            settings.setdefault("cached_version", self.version)
            _write(settings_path, json.dumps(settings, indent=1) + "\n")

    def configure_limits(self, home: Path, uncapped: bool) -> None:
        # Electron-store settings: query_results_limit (renderer default 1e5);
        # 0 is the "no limit" value accepted by changeQueryResultsLimit(+value).
        path = self._user_dir(home) / "settings.json"
        settings: dict = {}
        if path.exists():
            try:
                settings = json.loads(path.read_text())
            except Exception:
                settings = {}
        if uncapped:
            settings["query_results_limit"] = 0
        else:
            settings.pop("query_results_limit", None)
        _write(path, json.dumps(settings, indent=1) + "\n")

    def connect(self, ui) -> None:
        self.cdp_eval(ui, """(() => {const b=document.querySelector('#connection-connect')||[...document.querySelectorAll('button')].find(e=>(e.innerText||'').trim()==='Connect'); if(!b) return false; b.click(); return true;})()""")
        time.sleep(0.8)

    def open_editor(self, ui) -> None:
        self.cdp_eval(ui, """(() => {const a=document.querySelector('a.tab-add')||document.querySelector('button[title="Open a new tab"]'); if(!a) return false; a.click(); return true;})()""")
        time.sleep(0.8)

    def prepare_sql(self, ui, sql: str) -> None:
        self.cdp_replace_editor(ui, sql, ".cm-content")

    def execute(self, ui) -> None:
        ui.key("F5")  # Run or reload (F5) shortcut shown in the query pane


class PgadminTool(Tool):
    key = "pgadmin4"
    name = "pgAdmin 4 Desktop"
    version = "9.20"
    autoconnect = False  # no startup auto-connect; servers need GUI import
    window_title_regex = "pgAdmin"
    main_title_regex = "pgAdmin"
    blocking_title_regex = "Fatal Error|Setup|Error"
    min_window_width = 900
    default_result_fetch_limit = (
        "1000 rows per batch (DATA_RESULT_ROWS_PER_PAGE = 1000 in "
        "web/config.py; https://github.com/pgadmin-org/pgadmin4)"
    )

    def install_dir(self) -> Path | None:
        return APPS_DIR / "pgadmin4" / "app"

    def launcher(self) -> Path:
        return self.install_dir() / "usr" / "pgadmin4" / "bin" / "pgadmin4"

    uses_cdp = True
    cdp_target_hint = "pgadmin"
    editor_probe_xy = (500, 230)
    scroll_focus_fraction = (0.586, 0.846)
    # The Query Tool is a same-origin iframe inside the main page.
    QT_FRAME = "[...document.querySelectorAll('iframe[id*=query-tool]')].pop()"

    def launch_argv(self, home: Path, mode: str, cdp_port: int | None = None) -> list[str]:
        argv = [str(self.launcher()), "--no-sandbox"]
        if cdp_port:
            argv += [f"--remote-debugging-port={cdp_port}", "--ozone-platform=x11"]
        return argv

    def env_extra(self, home: Path, mode: str) -> dict[str, str]:
        # libpq5 is extracted from the pgdg deb into the app tree (this host
        # does not install it globally); make the bundled loader path visible
        # to Electron and its Python server child.
        lib_dir = self.install_dir() / "usr" / "lib" / "x86_64-linux-gnu"
        env = {"LD_LIBRARY_PATH": str(lib_dir)}
        if mode == "warm":
            # No master-password modal (or OS keyring call) in warm runs.
            env["CONFIG_DISTRO_FILE_PATH"] = str(
                home / ".config" / "pgadmin4" / "config_distro.py"
            )
        return env

    def preflight(self) -> str | None:
        exe = self.launcher()
        if not exe.exists():
            return f"missing launcher {exe}"
        venv_py = (
            self.install_dir() / "usr" / "pgadmin4" / "venv" / "bin" / "python3"
        )
        resolved = Path(os.path.realpath(venv_py))
        if not resolved.exists():
            return (
                "bundled Python missing: venv/bin/python3 -> "
                f"{resolved}; run `python3 bench/fetch_apps.py pgadmin4` "
                "to install the standalone CPython 3.12"
            )
        libpq = (
            self.install_dir() / "usr" / "lib" / "x86_64-linux-gnu" / "libpq.so.5"
        )
        if not libpq.exists():
            return (
                "bundled libpq missing: "
                f"{libpq}; run `python3 bench/fetch_apps.py pgadmin4`"
            )
        return None

    def preseed(self, home: Path, mode: str) -> None:
        # pgAdmin desktop data dir is ~/.pgadmin (built from HOME). servers.json
        # is its documented import format; passwords cannot be imported, so a
        # .pgpass file is also placed in the isolated home.
        data_dir = home / ".pgadmin"
        _mkdir(data_dir)
        servers = {
            "Servers": {
                "1": {
                    "Name": "bench",
                    "Group": "Servers",
                    "Host": PG_HOST,
                    "Port": PG_PORT,
                    "MaintenanceDB": PG_DB,
                    "Username": PG_USER,
                    "SSLMode": "prefer",
                    "ConnectionParameters": {"sslmode": "prefer", "connect_timeout": 10},
                }
            }
        }
        _write(data_dir / "servers.json", json.dumps(servers, indent=2) + "\n")
        _write(
            home / ".pgpass",
            f"{PG_HOST}:{PG_PORT}:*:{PG_USER}:{PG_PASSWORD}\n",
            0o600,
        )
        if mode == "warm":
            config_distro = home / ".config" / "pgadmin4" / "config_distro.py"
            _write(
                config_distro,
                f"DATA_DIR = {json.dumps(str((home / '.pgadmin').resolve()))}\n"
                "MASTER_PASSWORD_REQUIRED = False\n"
                "USE_OS_SECRET_STORAGE = False\n",
            )
            # Desktop pgAdmin does not auto-import servers.json; use its own
            # CLI importer when the profile DB already exists (from a first run).
            db_path = data_dir / "pgadmin4.db"
            env = {
                "HOME": str(home),
                "XDG_CONFIG_HOME": str(home / ".config"),
                "XDG_DATA_HOME": str(home / ".local" / "share"),
                "XDG_CACHE_HOME": str(home / ".cache"),
                "XDG_STATE_HOME": str(home / ".local" / "state"),
                "XDG_RUNTIME_DIR": str(home / "run"),
                "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                "LANG": "C.UTF-8",
                "PYTHONDONTWRITEBYTECODE": "1",
                "LD_LIBRARY_PATH": str(
                    self.install_dir() / "usr" / "lib" / "x86_64-linux-gnu"
                ),
                "CONFIG_DISTRO_FILE_PATH": str(config_distro),
            }
            py = self.install_dir() / "usr" / "pgadmin4" / "venv" / "bin" / "python3"
            setup_py = self.install_dir() / "usr" / "pgadmin4" / "web" / "setup.py"
            try:
                if not db_path.exists():
                    # Synthetic warm-only profile (no first run): create the
                    # desktop profile DB/user before importing servers.
                    init_env = dict(env)
                    init_env["PGADMIN_SETUP_EMAIL"] = "pgadmin4@pgadmin.org"
                    init_env["PGADMIN_SETUP_PASSWORD"] = "benchpass123"
                    subprocess.run(
                        [str(py), "-s", str(setup_py), "setup-db"],
                        env=init_env,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.STDOUT,
                        text=True,
                        timeout=60,
                        check=False,
                    )
                subprocess.run(
                    [
                        str(py),
                        "-s",
                        str(setup_py),
                        "load-servers",
                        str(data_dir / "servers.json"),
                        "--replace",
                    ],
                    env=env,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    text=True,
                    timeout=30,
                    check=False,
                )
            except Exception:
                pass

    def connect(self, ui) -> None:
        c = self._ensure_cdp(ui)
        for _ in range(80):
            if self.cdp_eval(ui, "document.querySelectorAll('.file-entry').length > 0"):
                break
            time.sleep(0.25)
        # Expand Servers, select bench, click Connect & Open Query Tool, fill password.
        self.cdp_eval(ui, """(()=>{const e=[...document.querySelectorAll('.file-entry')].find(e=>/Servers/.test(e.innerText||'')); if(!e) return false; (e.querySelector('.directory-toggle')||e).click(); return true;})()""")
        time.sleep(0.8)
        self.cdp_eval(ui, """(()=>{const e=[...document.querySelectorAll('.file-entry')].find(e=>/bench/.test(e.innerText||'')); if(!e) return false; (e.querySelector('.file-label')||e).click(); return true;})()""")
        time.sleep(0.8)
        self.cdp_eval(ui, """(()=>{const b=[...document.querySelectorAll('button')].find(e=>/Connect & Open Query Tool/i.test(e.innerText||'')); if(!b) return false; b.click(); return true;})()""")
        filled = None
        for _ in range(30):
            time.sleep(0.2)
            filled = self.cdp_eval(ui, """(()=>{const inp=document.querySelector('input[type=password]'); if(!inp) return 'no-input';
              const set=Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set;
              set.call(inp,'bench'); inp.dispatchEvent(new Event('input',{bubbles:true})); inp.dispatchEvent(new Event('change',{bubbles:true}));
              const cb=document.querySelector('input[type=checkbox]'); if(cb && !cb.checked) cb.click();
              const ok=[...document.querySelectorAll('button')].find(e=>(e.innerText||'').trim()==='OK'); if(ok) ok.click(); return 'ok';})()""")
            if filled == "ok":
                break
        time.sleep(2.0)

    def _switch_pgadmin_target(self, ui) -> None:
        import sys
        sys.path.insert(0, str(BENCH_DIR))
        from lib import cdp
        port = getattr(ui, "cdp_port", None)
        if not port:
            return
        try:
            targets = cdp.list_targets(port)
        except Exception:
            return
        pages = [t for t in targets if t.get("type") == "page" and t.get("webSocketDebuggerUrl")]
        preferred = [t for t in pages if any(k in (t.get("url", "") + " " + t.get("title", "")).lower()
                                                for k in ("sqleditor", "query tool"))]
        current = getattr(ui, "cdp_url", None)
        pick = None
        for t in preferred:
            if t["webSocketDebuggerUrl"] != current:
                pick = t
                break
        if pick is None and preferred and current not in [t["webSocketDebuggerUrl"] for t in pages]:
            pick = preferred[0]
        if pick is not None:
            try:
                if getattr(ui, "cdp", None) is not None:
                    ui.cdp.close()
            except Exception:
                pass
            ui.cdp = cdp.CDP(pick["webSocketDebuggerUrl"])
            ui.cdp_url = pick["webSocketDebuggerUrl"]

    def open_editor(self, ui) -> None:
        # Use pgAdmin's own tree API to select the database node, then call
        # SQLEditor.showQueryTool (the same path as Tools > Query Tool).
        js = """(async () => {
          const pgBrowser=window.pgAdmin && window.pgAdmin.Browser;
          if(!pgBrowser) return {ok:false,err:'no pgAdmin.Browser'};
          const tree=pgBrowser.tree;
          if(!tree) return {ok:false,err:'no tree'};
          const seen=new Set(); let db=null;
          async function kidsOf(node){
            let kids=(node.children||[]).slice();
            if(!kids.length){
              try { await tree.open(node); } catch(e) {}
              if(!node.children || !node.children.length){ try { await node.ensureLoaded(); } catch(e) {} }
              await new Promise(r=>setTimeout(r,350));
              kids=(node.children||[]).slice();
            }
            return kids;
          }
          async function walk(node, depth){
            if(!node || depth>6 || seen.has(node) || db) return;
            seen.add(node);
            let data={}; try { data=(node.getData && node.getData()) || tree.itemData(node) || {}; } catch(e){}
            const label=String(data.label||data._label||'').toLowerCase();
            if(data && data._type==='database' && (label==='bench' || String(data._id)==='bench')){ db=node; return; }
            for(const ch of await kidsOf(node)){ await walk(ch, depth+1); if(db) return; }
          }
          const root=tree.rootNode;
          if(root){
            for(const ch of (root.children||[]).slice()){ await walk(ch,0); if(db) break; }
          }
          if(!db){
            // Fallback: drive the rendered Object Explorer toggles/labels directly.
            const entries=()=>[...document.querySelectorAll('.file-entry')];
            const findEntry=(re,last)=>entries().filter(e=>re.test((e.innerText||'').trim())).slice(last?-1:0)[0];
            let dbEntry=findEntry(/^Databases\\b/);
            if(dbEntry){
              const t=dbEntry.querySelector('.directory-toggle')||dbEntry.querySelector('button')||dbEntry;
              t.click();
              await new Promise(r=>setTimeout(r,800));
            }
            let files=entries().map(e=>(e.innerText||'').trim());
            dbEntry=entries().filter(e=>/^bench\\b/.test((e.innerText||'').trim())).pop();
            if(dbEntry){
              const lbl=dbEntry.querySelector('.file-label')||dbEntry.querySelector('.file-name')||dbEntry;
              lbl.click();
              await new Promise(r=>setTimeout(r,500));
            }
            const sel=tree.selected();
            const selData=sel ? (()=>{ try { return (sel.getData && sel.getData()) || tree.itemData(sel) || {}; } catch(e){ return {}; } })() : {};
            if(sel && selData && selData._type==='database') db=sel;
            if(!db) return {ok:false,err:'database node not found', files:files, selected:selData && {type:selData._type,label:selData.label}};
          }
          try { await tree.select(db); } catch(e) {}
          await new Promise(r=>setTimeout(r,250));
          const sqlEditor=(window.pgAdmin.Tools && window.pgAdmin.Tools.SQLEditor) || (pgBrowser.Tools && pgBrowser.Tools.SQLEditor);
          if(!sqlEditor || !sqlEditor.launch) return {ok:false,err:'SQLEditor.launch missing', keys:Object.keys(window.pgAdmin.Tools||{})};
          const hierarchy=tree.getTreeNodeHierarchy(db);
          if(!hierarchy || !hierarchy.database || !hierarchy.server) return {ok:false,err:'incomplete tree hierarchy', keys:Object.keys(hierarchy||{})};
          const transId=Math.floor(Math.random()*9999999);
          const sgid=(hierarchy.server_group && hierarchy.server_group._id) || 0;
          const sid=hierarchy.server._id;
          const did=hierarchy.database._id;
          const dbLabel=hierarchy.database.label || hierarchy.database._label || 'bench';
          const userName=(hierarchy.user && hierarchy.user.name) || 'postgres';
          const serverLabel=hierarchy.server.label || hierarchy.server._label || 'bench';
          let url=`/sqleditor/panel/${transId}?is_query_tool=true&sgid=${sgid}&sid=${sid}&did=${did}&database_name=${encodeURIComponent(dbLabel)}&user=${encodeURIComponent(userName)}`;
          const title=`${dbLabel}/${userName}@${serverLabel}`;
          sqlEditor.launch(transId, url, true, title, {});
          return {ok:true,label:title,url:url,transId:transId};
        })()"""
        res = self.cdp_eval(ui, js)
        if not isinstance(res, dict) or not res.get("ok"):
            raise RuntimeError(f"pgAdmin Query Tool open failed: {res!r}")
        time.sleep(1.5)
        self._switch_pgadmin_target(ui)
        # Activate the dock tab that pgAdmin just created for the Query Tool.
        title = str(res.get("label") or "")
        self.cdp_eval(ui, """(title => {
          const tabs=[...document.querySelectorAll('.dock-tab')];
          const pick = tabs.find(e=>/icon-query_tool/.test(e.innerHTML) || /query tool/i.test(e.getAttribute('title')||'') || /query tool/i.test(e.innerText||''))
            || tabs.filter(e=>(e.innerText||'').trim()===title).pop();
          const el = pick || tabs[0];
          if(el){ el.click(); return {ok:true,text:(el.innerText||'').trim()}; }
          return {ok:false,tabs:tabs.map(e=>(e.innerText||'').trim())};
        })(""" + json.dumps(title) + ")")
        time.sleep(1.0)
        # Wait for the CodeMirror editor inside the Query Tool iframe.
        for _ in range(80):
            if self.cdp_eval(ui, "(() => { const f=" + self.QT_FRAME + "; const e=f && f.contentDocument"
                                 " && f.contentDocument.querySelector('.cm-content');"
                                 " return !!e && e.getBoundingClientRect().width > 100; })()"):
                return
            time.sleep(0.25)
        raise RuntimeError("prepare failed: pgAdmin Query Tool editor did not appear")

    def _qt_point(self, ui, selector: str) -> tuple[float, float]:
        """Window coordinates of the centre of an element in the Query Tool."""
        pt = self.cdp_eval(ui, "(() => { const f=" + self.QT_FRAME + "; const e=f.contentDocument.querySelector("
                           + json.dumps(selector) + "); if(!e) return null; const a=f.getBoundingClientRect(),"
                           " b=e.getBoundingClientRect(); return [a.x+b.x+b.width/2, a.y+b.y+b.height/2, innerHeight]; })()")
        if not pt:
            raise RuntimeError(f"prepare failed: {selector} not found in the Query Tool")
        # The native menu bar sits above the page inside the same window.
        return pt[0], pt[1] + ui.target_window()["h"] - pt[2]

    def prepare_sql(self, ui, sql: str) -> None:
        ui.click(*self._qt_point(ui, ".cm-content"))
        time.sleep(0.3)
        client = self._ensure_cdp(ui)
        client.dispatch_key_event("a", code="KeyA", modifiers=2)
        time.sleep(0.1)
        client.insert_text(sql)
        time.sleep(0.3)
        got = self.cdp_eval(ui, "(" + self.QT_FRAME + ").contentDocument.querySelector('.cm-content').innerText")
        if (got or "").strip() != sql.strip():
            raise RuntimeError(f"prepare failed: active editor mismatch (got {str(got)[:70]!r})")
        # Log status bar changes: the grid can stand still while a query is
        # still loading, so the settled frame alone is not proof of completion.
        self.cdp_eval(ui, "(() => { const w=(" + self.QT_FRAME + ").contentWindow, d=w.document;"
                      " const leaf=[...d.querySelectorAll('*')].filter(e=>/^\\s*Total rows:/.test(e.textContent) && e.textContent.length<200).pop();"
                      " if(w.__benchTimer) clearInterval(w.__benchTimer);"
                      " w.__benchLog=[]; const bar=leaf.parentElement; let last='';"
                      " w.__benchTimer=setInterval(()=>{ const t=bar.textContent; if(t!==last){ last=t;"
                      " w.__benchLog.push([Date.now(), t]); } }, 50); return true; })()")
        # "Execute script" is pgAdmin's normal Run button (F5).
        ui.exec_coords = self._qt_point(ui, 'button[aria-label="Execute script"]')

    def execute(self, ui) -> None:
        ui.click(*ui.exec_coords)

    def wait_ready(self, ui, expected_rows: int, remaining_s: float):
        deadline = time.monotonic() + max(1.0, remaining_s)
        while time.monotonic() < deadline:
            if not ui.scope.alive():
                return {"ok": False, "error": "crash"}
            log = self.cdp_eval(ui, "(" + self.QT_FRAME + ").contentWindow.__benchLog") or []
            hits = [t for t, text in log
                    if re.search(rf"Total rows: {expected_rows}(?!\d)", text) and "Query complete" in text]
            if hits:
                done = time.monotonic() - (time.time() - hits[0] / 1000.0)
                settle = ui.wait_settled(timeout=max(1.0, deadline - time.monotonic()))
                if not settle.get("ok"):
                    return settle
                # If the frame was already still when we looked, completion is
                # the later of the two; the re-check only proves it stayed so.
                return {"ok": True, "status_done_mono": done, "restable_mono": settle["settled_mono"]}
            time.sleep(0.25)
        return {"ok": False, "error": "timeout"}

    def configure_limits(self, home: Path, uncapped: bool) -> None:
        # web/pgadmin/tools/sqleditor/utils/query_tool_preferences.py registers
        # data_result_rows_per_page (min_val=10, no max_val); config_distro.py
        # overrides its default config.py value DATA_RESULT_ROWS_PER_PAGE=1000.
        config_distro = home / ".config" / "pgadmin4" / "config_distro.py"
        text = config_distro.read_text() if config_distro.exists() else ""
        text = re.sub(r"(?m)^DATA_RESULT_ROWS_PER_PAGE\s*=.*$\n?", "", text)
        if uncapped:
            text += "DATA_RESULT_ROWS_PER_PAGE = 1000000\n"
        _write(config_distro, text)


TOOLS: dict[str, Tool] = {
    t.key: t
    for t in (
        NexqlTool(),
        PgadminTool(),
        DbeaverTool(),
        BeekeeperTool(),
        DbgateTool(),
        AntaresTool(),
    )
}


def load_lock() -> dict:
    import json as _json

    return _json.loads((BENCH_DIR / "apps.lock.json").read_text())


def download_bytes(tool_key: str) -> int:
    lock = load_lock()
    spec = lock.get(tool_key)
    if not spec:
        return 0
    if spec.get("kind") == "local-binary":
        return 0  # local build, nothing downloaded
    total = int(spec.get("size_bytes", 0))
    extras = spec.get("extra_artifacts", {})
    values = extras.values() if isinstance(extras, dict) else extras
    for extra in values:
        total += int(extra.get("size_bytes", 0))
    return total


def disk_bytes(path: Path | None) -> int:
    if path is None:
        return 0
    if path.is_file():
        return path.stat().st_size
    rc = subprocess_du(path)
    return rc


def subprocess_du(path: Path) -> int:
    res = subprocess.run(
        ["du", "-sb", str(path)], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        text=True, check=False, timeout=120,
    )
    if res.returncode != 0 or not res.stdout.strip():
        return 0
    return int(res.stdout.split()[0])


def tool_install_bytes(tool: Tool) -> int:
    if tool.key == "nexql":
        b = tool.binary()  # type: ignore[attr-defined]
        return b.stat().st_size if b.exists() else 0
    total = disk_bytes(tool.install_dir())
    if tool.key == "pgadmin4":
        # The standalone CPython 3.12 installed by fetch_apps.py into
        # bench/apps/pgadmin4/python (a distro normally supplies it).
        total += disk_bytes(APPS_DIR / "pgadmin4" / "python")
    return total


def classify_settled(
    tool: Tool,
    mode: str,
    settled_title: str | None,
    pg_backends: int | None,
) -> tuple[bool, str | None]:
    """Decide whether a settled window is a healthy run of ``tool``."""
    title = (settled_title or "").strip()
    if tool.blocking_title_regex and re.search(tool.blocking_title_regex, title, re.I):
        return False, f"blocked by dialog: {title or '(untitled)'}"
    is_main = bool(tool.main_title_regex) and bool(
        re.search(tool.main_title_regex, title, re.I)
    )
    is_first_dialog = (
        mode == "first"
        and bool(tool.first_title_regex)
        and bool(re.search(tool.first_title_regex, title, re.I))
    )
    if not (is_main or is_first_dialog):
        return False, f"blocked by dialog: {title or '(untitled)'}"
    if (pg_backends or 0) > 0:
        return False, "connected at startup"
    return True, None
