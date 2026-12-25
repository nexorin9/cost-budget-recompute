#!/usr/bin/env python3
"""取 Lucide 内联 SVG 图标并落成图标清单。

图标本体 vendored 进仓库（``design-system/icons/``），院内离线环境直接可用，
不联网加载（UI_BASELINE §5：图标用图标库，禁 emoji 当图标）。

用法::

    python3 scripts/fetch_icons.py            # 缺哪个下哪个，已存在则跳过
    python3 scripts/fetch_icons.py --force    # 全部重下
    python3 scripts/fetch_icons.py --check    # 只校验本地文件与清单是否齐全

清单 ``design-system/icon-list.md`` 由本脚本生成：用途、来源文件名与 sha256
逐条对上，不会与实际文件脱节。
"""

from __future__ import annotations

import argparse
import hashlib
import sys
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ICON_DIR = ROOT / "design-system" / "icons"
LIST_PATH = ROOT / "design-system" / "icon-list.md"

# lucide-static 版本固定：图标形状随版本变化，锁版本才能复现
LUCIDE_VERSION = "1.77.0"
BASE_URL = f"https://unpkg.com/lucide-static@{LUCIDE_VERSION}/icons"

# 图标名 → (用途, 候选文件名)。候选按顺序尝试，兼容 Lucide 改名前后的名字。
ICONS: dict[str, tuple[str, list[str]]] = {
    "inbox": ("顶栏「打开投递目录」入口，批处理守护的投递箱", ["inbox"]),
    "folder-open": ("打开 cost-inbox/ 投递目录", ["folder-open"]),
    "file-spreadsheet": ("成本明细 CSV / 预算表 xlsx 的文件类型标记", ["file-spreadsheet"]),
    "file-text": ("科室差异说明 txt/docx 的文件类型标记", ["file-text"]),
    "table-2": ("差异表主界面入口与表头标记", ["table-2"]),
    "panel-right": ("右侧证据抽屉的开关与标题标记", ["panel-right", "panel-right-open"]),
    "link-2": ("证据句柄 ccr: 徽章，点开取回原始明细行", ["link-2"]),
    "search": ("差异表内检索（按科室 / 成本项 / 期间）", ["search"]),
    "filter": ("按成本中心、成本要素、差异方向筛选", ["filter"]),
    "building-2": ("成本中心（科室）列标记", ["building-2"]),
    "layers": ("成本要素与口径分层标记", ["layers"]),
    "coins": ("金额列与金额汇总标记", ["coins"]),
    "percent": ("差异率列标记", ["percent"]),
    "trending-up": ("超支方向标记（差异为正）", ["trending-up"]),
    "trending-down": ("节约方向标记（差异为负）", ["trending-down"]),
    "circle-alert": ("失败、整批拒收、可重投状态", ["circle-alert"]),
    "triangle-alert": ("待人工确认、临界、部分成功状态", ["triangle-alert", "alert-triangle"]),
    "circle-check": ("已提交、复算一致、通过状态", ["circle-check"]),
    "circle-slash": ("口径不可比、成本中心未匹配、拒判状态", ["circle-slash"]),
    "loader-circle": ("加载态：批次处理中与压缩进度", ["loader-circle", "loader-2"]),
    "send": ("提交到院内成本-预算系统", ["send"]),
    "download": ("导出离线审计包", ["download"]),
    "refresh-cw": ("立即起批、重新复算", ["refresh-cw"]),
    "settings-2": ("运行期阈值设置面板入口", ["settings-2"]),
    "x": ("关闭证据抽屉、取消操作", ["x"]),
}

PREAMBLE = """# 图标清单（Lucide 内联 SVG · 禁 emoji）

本项目的图标一律用 Lucide 的内联 SVG，**不得**用 emoji 代替（UI_BASELINE §5：
emoji 当图标是「像 demo」的最强信号）。图标本体已 vendored 在
`design-system/icons/`，院内离线环境直接可用，不联网加载。

- 图标来源：Lucide（ISC 许可），固定版本 `lucide-static@{version}`
- 尺寸：24×24 视窗，描边 2px，`stroke="currentColor"` —— 颜色随所在文字色，
  因此在暗底上自动变浅，不需要第二套图。
- 用法：`<svg class="icon"><use href="#icon-name"></use></svg>` 或直接把
  `design-system/icons/<file>` 的内容内联进页面（构建期拷贝，运行时不联网）。
- 清单由 `python3 scripts/fetch_icons.py` 生成，用途与文件逐条对应，改图标先改脚本。

| 图标 | 用途 | 来源文件 | sha256 前 12 位 |
|------|------|----------|----------------|
"""


def sha256_of(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def download(candidates: list[str]) -> tuple[str, bytes] | None:
    for name in candidates:
        url = f"{BASE_URL}/{name}.svg"
        try:
            with urllib.request.urlopen(url, timeout=20) as resp:
                body = resp.read()
        except (urllib.error.URLError, TimeoutError, OSError):
            continue
        if body.startswith(b"<!--") and b"<svg" in body:
            return name, body
    return None


def main() -> int:
    ap = argparse.ArgumentParser(description="取 Lucide 图标并生成清单")
    ap.add_argument("--force", action="store_true", help="已存在的也重新下载")
    ap.add_argument("--check", action="store_true", help="只校验本地文件与清单是否齐全")
    args = ap.parse_args()

    ICON_DIR.mkdir(parents=True, exist_ok=True)
    rows: list[str] = []
    missing: list[str] = []

    for icon, (purpose, candidates) in ICONS.items():
        target = ICON_DIR / f"{icon}.svg"
        if target.is_file() and not args.force:
            pass
        elif args.check:
            missing.append(f"{icon}.svg 缺失")
            continue
        else:
            got = download(candidates)
            if got is None:
                missing.append(f"{icon}.svg 下载失败（试过 {', '.join(candidates)}）")
                continue
            src_name, body = got
            target.write_bytes(body)
            print(f"已取 {icon}.svg（上游文件 {src_name}.svg，{len(body)} 字节）")

        if not target.is_file():
            missing.append(f"{icon}.svg 缺失")
            continue
        rows.append(f"| `{icon}` | {purpose} | `design-system/icons/{icon}.svg` | `{sha256_of(target)[:12]}` |")

    if missing:
        print("图标不齐：", file=sys.stderr)
        for m in missing:
            print(f"  - {m}", file=sys.stderr)
        return 1

    LIST_PATH.write_text(
        PREAMBLE.format(version=LUCIDE_VERSION) + "\n".join(rows) + "\n",
        encoding="utf-8",
    )
    print(f"图标清单已更新：{LIST_PATH.relative_to(ROOT)}（{len(rows)} 枚）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
