#!/usr/bin/env python3
"""把权威令牌层同步到界面目录。

权威层是项目根的 ``tokens.css``（唯一真源）。桌面窗口加载的是
``crates/costreview-app/ui/index.html``，它用同目录相对路径引用 ``tokens.css``，
所以界面目录里需要一份**构建期副本**；Tauri 打包时这一份会随静态产物一起进包，
运行时零外网请求。

本脚本做两件事：

- 默认：把根 ``tokens.css`` 同步到 ``crates/costreview-app/ui/tokens.css``，
  并在文件头写明来源；
- ``--check``：只校验副本与权威层是否一致（CI 用），漂移即退出码非 0。

用法::

    python3 scripts/sync_ui_tokens.py
    python3 scripts/sync_ui_tokens.py --check
"""

from __future__ import annotations

import argparse
import hashlib
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "tokens.css"
TARGET = ROOT / "crates" / "costreview-app" / "ui" / "tokens.css"

HEADER = """/* 由 scripts/sync_ui_tokens.py 从项目根 tokens.css 同步生成，勿手改。
   权威层：<项目根>/tokens.css —— 改令牌改权威层，再跑一次同步脚本。
   本副本是构建期静态产物：桌面窗口离线加载，不联网取样式。 */
"""


def build() -> str:
    return HEADER + SOURCE.read_text(encoding="utf-8")


def main() -> int:
    ap = argparse.ArgumentParser(description="同步界面目录的令牌副本")
    ap.add_argument("--check", action="store_true", help="只校验是否与权威层一致")
    args = ap.parse_args()

    if not SOURCE.is_file():
        print(f"找不到权威令牌层 {SOURCE}", file=sys.stderr)
        return 1

    wanted = build()
    current = TARGET.read_text(encoding="utf-8") if TARGET.is_file() else ""

    if current == wanted:
        digest = hashlib.sha256(wanted.encode("utf-8")).hexdigest()[:12]
        print(f"界面令牌副本已是最新（sha256 {digest}）")
        return 0

    if args.check:
        print("界面令牌副本与权威层 tokens.css 漂移，需跑 scripts/sync_ui_tokens.py", file=sys.stderr)
        return 1

    TARGET.parent.mkdir(parents=True, exist_ok=True)
    TARGET.write_text(wanted, encoding="utf-8")
    digest = hashlib.sha256(wanted.encode("utf-8")).hexdigest()[:12]
    print(f"已同步界面令牌副本 → {TARGET.relative_to(ROOT)}（sha256 {digest}）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
