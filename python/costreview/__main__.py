# -*- coding: utf-8 -*-
"""`python -m costreview` 入口：转发到 costreview.cli（task 45 运维 CLI）。

与 `python -m costreview.cli` 等价；从任意工作目录运行都可（自动把包根
python/ 放进 sys.path）。三个子命令 doctor / run / replay 的约定见
`python -m costreview.cli --help` 与各子命令 --help。
"""

from __future__ import annotations

import os
import sys

# 包根（python/）入 sys.path：无论 cwd 在哪，`python -m costreview` 都能定位包
_PKG_PARENT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
if _PKG_PARENT not in sys.path:
    sys.path.insert(0, _PKG_PARENT)

from costreview.cli import main  # noqa: E402

if __name__ == "__main__":
    main()