#!/usr/bin/env python3
"""Manual browser smoke for the Lore GUI.

Starts `lore gui` on a temp project, opens it with Playwright Chromium, and
checks that the core UI renders. Not wired into lore-ci.sh because browser
binaries may be unavailable in some environments.
"""
from __future__ import annotations

import os, shutil, socket, subprocess, tempfile, time
from pathlib import Path

from playwright.sync_api import sync_playwright


def free_port() -> int:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def wait_health(port: int, proc: subprocess.Popen, timeout: float = 30.0) -> None:
    import urllib.request

    deadline = time.time() + timeout
    while time.time() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"gui exited early: {proc.returncode}")
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/health", timeout=2) as r:
                if r.status == 200:
                    return
        except Exception:
            pass
        time.sleep(0.2)
    raise RuntimeError("gui health not ready")


def main() -> int:
    root = Path(__file__).resolve().parents[1]
    lore = root / "target" / "debug" / ("lore.exe" if os.name == "nt" else "lore")
    if not lore.exists():
        raise SystemExit(f"missing binary: {lore}")

    tmp = Path(tempfile.mkdtemp(prefix="lore_gui_browser_"))
    try:
        (tmp / "src").mkdir()
        (tmp / "Cargo.toml").write_text(
            "[package]\nname='demo'\nversion='0.1.0'\nedition='2021'\n", encoding="utf-8"
        )
        (tmp / "src/lib.rs").write_text(
            "pub struct A;\nimpl A { pub fn run(&self) {} }\npub fn caller(a: A) { a.run(); }\n",
            encoding="utf-8",
        )
        port = free_port()
        proc = subprocess.Popen(
            [str(lore), "gui", str(tmp), "--port", str(port)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            wait_health(port, proc)
            with sync_playwright() as p:
                browser = p.chromium.launch(headless=True)
                page = browser.new_page()
                page.goto(f"http://127.0.0.1:{port}/", wait_until="domcontentloaded", timeout=15000)
                page.wait_for_timeout(1500)
                body = page.content()
                assert "LORE" in body or "PROJECT" in body
                casebar = page.locator("#casebar")
                casebar.wait_for(timeout=10000)
                text = casebar.inner_text()
                assert "PROJECT" in text
                assert "FRONTEND" in text
                browser.close()
            print("GUI_BROWSER_SMOKE_OK")
            return 0
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except Exception:
                proc.kill()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
