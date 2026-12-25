#!/usr/bin/env python3
"""采集主屏骨架的真实运行截图。

渲染的是项目里真实的 ``crates/costreview-app/ui/index.html``（原生 HTML/CSS/JS，
零运行时框架），用真实浏览器渲染后存到 ``docs/screenshots/``。
这不是设计稿 —— 是浏览器实际渲染出来的画面。

产物::

    docs/screenshots/skeleton-1440.png          四区灰度骨架（表格满数据）
    docs/screenshots/skeleton-drawer-1440.png   点开证据抽屉
    docs/screenshots/skeleton-empty-1440.png     空态
    docs/screenshots/skeleton-error-1440.png     错态
    docs/screenshots/skeleton-loading-1440.png   加载态
    docs/screenshots/skeleton-1024.png          1024 宽度不塌

用法::

    python3 scripts/capture_skeleton.py
"""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAGE = ROOT / "crates" / "costreview-app" / "ui" / "index.html"
OUT_DIR = ROOT / "docs" / "screenshots"
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"

# (文件名, 视口宽, 视口高, 查询串, 截图前的额外动作)
SHOTS = [
    ("skeleton-1440.png", 1440, 900, "", None),
    ("skeleton-drawer-1440.png", 1440, 900, "", "drawer"),
    ("skeleton-empty-1440.png", 1440, 900, "?state=empty", None),
    ("skeleton-error-1440.png", 1440, 900, "?state=error", None),
    ("skeleton-loading-1440.png", 1440, 900, "?state=loading", None),
    ("skeleton-1024.png", 1024, 900, "", None),
]


def capture_with_playwright() -> list[Path]:
    from playwright.sync_api import sync_playwright

    written: list[Path] = []
    with sync_playwright() as p:
        browser = p.chromium.launch(channel="chrome")
        for name, width, height, query, action in SHOTS:
            page = browser.new_page(
                viewport={"width": width, "height": height}, device_scale_factor=2
            )
            page.goto(PAGE.as_uri() + query)
            page.wait_for_timeout(250)
            if action == "drawer":
                page.click("#variance-body .handle")
                page.wait_for_timeout(350)
            overflow = page.evaluate(
                "() => { const w = document.getElementById('table-wrap');"
                " return w.scrollWidth > w.clientWidth + 1; }"
            )
            print(f"  {name} @ {width}px 差异表横向溢出：{'是' if overflow else '否'}")
            out = OUT_DIR / name
            page.screenshot(path=str(out), full_page=True)
            page.close()
            written.append(out)
        browser.close()
    return written


def capture_with_chrome_cli() -> list[Path]:
    written: list[Path] = []
    for name, width, height, query, _action in SHOTS:
        out = OUT_DIR / name
        subprocess.run(
            [
                CHROME, "--headless", "--disable-gpu", "--no-sandbox", "--hide-scrollbars",
                f"--screenshot={out}", f"--window-size={width},{height}",
                PAGE.as_uri() + query,
            ],
            check=True,
            capture_output=True,
        )
        written.append(out)
    return written


def main() -> int:
    if not PAGE.is_file():
        print(f"主屏页面不存在：{PAGE}", file=sys.stderr)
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
