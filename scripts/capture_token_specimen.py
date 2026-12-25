#!/usr/bin/env python3
"""采集令牌样张的真实运行截图。

渲染的是项目里真实的 ``design-system/specimen/index.html``（只引用
``tokens.css``），用真实浏览器渲染后存到 ``docs/screenshots/``。
这不是设计稿 —— 是浏览器实际渲染出来的画面。

用法::

    python3 scripts/capture_token_specimen.py

产物::

    docs/screenshots/token-specimen-1440.png
    docs/screenshots/token-specimen-1024.png
"""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPECIMEN = ROOT / "design-system" / "specimen" / "index.html"
OUT_DIR = ROOT / "docs" / "screenshots"
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"

VIEWPORTS = [(1440, "token-specimen-1440.png"), (1024, "token-specimen-1024.png")]


def capture_with_playwright() -> list[Path]:
    from playwright.sync_api import sync_playwright

    written: list[Path] = []
    with sync_playwright() as p:
        browser = p.chromium.launch(channel="chrome")
        for width, name in VIEWPORTS:
            page = browser.new_page(viewport={"width": width, "height": 1200}, device_scale_factor=2)
            page.goto(SPECIMEN.as_uri())
            page.wait_for_timeout(250)
            out = OUT_DIR / name
            page.screenshot(path=str(out), full_page=True)
            page.close()
            written.append(out)
        browser.close()
    return written


def capture_with_chrome_cli() -> list[Path]:
    written: list[Path] = []
    for width, name in VIEWPORTS:
        out = OUT_DIR / name
        subprocess.run(
            [
                CHROME, "--headless", "--disable-gpu", "--no-sandbox", "--hide-scrollbars",
                f"--screenshot={out}", f"--window-size={width},1200", SPECIMEN.as_uri(),
            ],
            check=True,
            capture_output=True,
        )
        written.append(out)
    return written


def main() -> int:
    if not SPECIMEN.is_file():
        print(f"样张页不存在：{SPECIMEN}", file=sys.stderr)
        return 1
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    try:
        written = capture_with_playwright()
        engine = "Playwright + Chrome"
    except Exception as exc:  # noqa: BLE001 —— 退到 Chrome 命令行，不因环境差异空转
        print(f"Playwright 不可用（{exc}），改用 Chrome 命令行渲染", file=sys.stderr)
        written = capture_with_chrome_cli()
        engine = "Chrome headless"

    for path in written:
        size = path.stat().st_size
        print(f"已采集 {path.relative_to(ROOT)}（{size} 字节，{engine}）")
        if size < 5000:
            print("截图体积异常，可能渲染失败", file=sys.stderr)
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
