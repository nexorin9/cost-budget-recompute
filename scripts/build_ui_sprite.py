#!/usr/bin/env python3
"""重建主屏里的内联 SVG 图标精灵。

图标本体是 ``design-system/icons/*.svg``（Lucide，ISC，已 vendored 供离线安装）。
本脚本把它们转成 ``<symbol>`` 精灵，替换 ``crates/costreview-app/ui/index.html``
里 ``<!-- sprite:start -->`` 与 ``<!-- sprite:end -->`` 之间的内容。

为什么内联而不是 ``<use href="icons.svg#...">``：桌面窗口用 ``file://`` 加载
页面，跨文件 ``<use>`` 引用在各 WebView 上行为不一致；内联精灵零请求、
断网可用。

用法::

    python3 scripts/build_ui_sprite.py           # 重建
    python3 scripts/build_ui_sprite.py --check   # 只校验是否已是最新（CI 用）

退出码：0 = 已最新 / 已重建；1 = 有漂移或重建失败。
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ICON_DIR = ROOT / "design-system" / "icons"
INDEX = ROOT / "crates" / "costreview-app" / "ui" / "index.html"

START = "<!-- sprite:start -->"
END = "<!-- sprite:end -->"

# 主屏骨架实际用到的图标（其余图标留在 design-system/icons/ 备用）
USED = [
    "table-2", "building-2", "layers", "coins", "percent", "link-2",
    "search", "filter", "inbox", "folder-open", "refresh-cw", "settings-2",
    "panel-right", "x", "send", "download", "loader-circle", "circle-check",
    "circle-alert", "triangle-alert", "circle-slash", "trending-up", "trending-down",
    "file-spreadsheet",
]


def symbol_for(name: str) -> str:
    """把一个 Lucide SVG 文件转成 <symbol> 片段。"""
    src = (ICON_DIR / f"{name}.svg").read_text(encoding="utf-8")
    inner = re.search(r"<svg\b[^>]*>(.*)</svg>", src, re.S)
    if not inner:
        raise ValueError(f"{name}.svg 解析不出 <svg> 主体")
    body = inner.group(1).strip()
    return (
        f'  <symbol id="icon-{name}" viewBox="0 0 24 24">\n'
        f"{body}\n"
        f"  </symbol>"
    )


def build_sprite() -> str:
    missing = [n for n in USED if not (ICON_DIR / f"{n}.svg").is_file()]
    if missing:
        raise FileNotFoundError(f"design-system/icons/ 缺少图标：{', '.join(missing)}")
    blocks = "\n".join(symbol_for(n) for n in USED)
    return f"{START}\n{blocks}\n{END}"


def main() -> int:
    ap = argparse.ArgumentParser(description="重建内联 SVG 图标精灵")
    ap.add_argument("--check", action="store_true", help="只校验是否已是最新")
    args = ap.parse_args()

    if not INDEX.is_file():
        print(f"找不到 {INDEX}", file=sys.stderr)
        return 1

    try:
        sprite = build_sprite()
    except Exception as exc:  # noqa: BLE001
        print(f"精灵重建失败：{exc}", file=sys.stderr)
        return 1

    text = INDEX.read_text(encoding="utf-8")
    pattern = re.compile(re.escape(START) + r".*?" + re.escape(END), re.S)
    if not pattern.search(text):
        print("index.html 里找不到 sprite 标记块", file=sys.stderr)
        return 1

    current = pattern.search(text).group(0)
    if current == sprite:
        print(f"图标精灵已是最新（{len(USED)} 枚）")
        return 0

    if args.check:
        print("图标精灵与 design-system/icons/ 不同步，需跑 scripts/build_ui_sprite.py", file=sys.stderr)
        return 1

    INDEX.write_text(pattern.sub(lambda _m: sprite, text), encoding="utf-8")
    print(f"已重建图标精灵：{len(USED)} 枚 → {INDEX.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
