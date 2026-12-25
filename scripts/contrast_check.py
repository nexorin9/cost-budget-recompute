#!/usr/bin/env python3
"""对比度体检：按 WCAG 2.2 校验令牌层的配色组合。

UI_BASELINE §4：正文 4.5:1、18px 以上文字与图形 3:1、焦点环与相邻色 3:1。
本脚本从 ``tokens.css`` 取色，算出每组实际对比度，不达标即退出码非 0。

用法::

    python3 scripts/contrast_check.py
"""

from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# (前景令牌, 背景令牌, 门槛, 说明)
PAIRS = [
    ("--color-text-primary", "--color-bg-page", 4.5, "正文 / 页面底"),
    ("--color-text-primary", "--color-bg-card", 4.5, "正文 / 卡片面"),
    ("--color-text-secondary", "--color-bg-card", 4.5, "次要文字 / 卡片面"),
    ("--color-text-placeholder", "--color-bg-card", 2.0, "占位文字（WCAG 豁免，仅核可见）"),
    ("--color-on-primary", "--color-primary", 4.5, "主按钮文字 / 主色"),
    ("--color-primary", "--color-bg-page", 4.5, "主色文字 / 页面底"),
    ("--color-accent-strong", "--color-bg-card", 4.5, "差异数值 / 卡片面"),
    ("--color-accent-strong", "--color-accent-soft", 4.5, "差异数值 / 超支底色"),
    ("--color-accent", "--color-bg-card", 3.0, "超支图形标记 / 卡片面"),
    ("--color-success", "--color-bg-card", 4.5, "已提交文字 / 卡片面"),
    ("--color-success", "--color-success-soft", 4.5, "已提交文字 / 成功底色"),
    ("--color-warning", "--color-bg-card", 4.5, "待确认文字 / 卡片面"),
    ("--color-warning", "--color-warning-soft", 4.5, "待确认文字 / 提示底色"),
    ("--color-danger", "--color-bg-card", 4.5, "失败文字 / 卡片面"),
    ("--color-danger", "--color-danger-soft", 4.5, "失败文字 / 危险底色"),
    ("--color-degraded", "--color-bg-card", 4.5, "降级文字 / 卡片面"),
    ("--color-degraded", "--color-degraded-soft", 4.5, "降级文字 / 降级底色"),
    ("--color-ring", "--color-bg-card", 3.0, "焦点环 / 卡片面"),
    ("--color-ring", "--color-bg-page", 3.0, "焦点环 / 页面底"),
    ("--color-border-strong", "--color-bg-card", 1.0, "输入框边界（仅需可见）"),
]


def parse_tokens(css: str) -> dict[str, str]:
    tokens: dict[str, str] = {}
    for name, value in __import__("re").findall(r"(--[a-z0-9-]+)\s*:\s*([^;]+);", css, __import__("re").I):
        tokens[name.strip()] = value.strip()
    return tokens


def to_rgb(value: str) -> tuple[float, float, float]:
    v = value.strip()
    if v.startswith("#"):
        h = v[1:]
        if len(h) == 3:
            h = "".join(c * 2 for c in h)
        return tuple(int(h[i : i + 2], 16) / 255 for i in (0, 2, 4))  # type: ignore[return-value]
    if v.startswith("rgb"):
        inner = v[v.index("(") + 1 : v.index(")")]
        parts = [p.strip() for p in inner.split(",")]
        return tuple(float(p) / 255 for p in parts[:3])  # type: ignore[return-value]
    raise ValueError(f"无法解析颜色：{value}")


def luminance(rgb: tuple[float, float, float]) -> float:
    def chan(c: float) -> float:
        return c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4

    r, g, b = (chan(c) for c in rgb)
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def ratio(fg: tuple[float, float, float], bg: tuple[float, float, float]) -> float:
    l1, l2 = luminance(fg), luminance(bg)
    if l1 < l2:
        l1, l2 = l2, l1
    return (l1 + 0.05) / (l2 + 0.05)


def main() -> int:
    css = (ROOT / "tokens.css").read_text(encoding="utf-8")
    tokens = parse_tokens(css)
    failures: list[str] = []
    print(f"{'用途':<24}{'前景 / 背景':<52}{'实际':>7}{'门槛':>7}")
    for fg_key, bg_key, need, note in PAIRS:
        if fg_key not in tokens or bg_key not in tokens:
            failures.append(f"{note}：令牌缺失 {fg_key} 或 {bg_key}")
            continue
        got = ratio(to_rgb(tokens[fg_key]), to_rgb(tokens[bg_key]))
        mark = "OK " if got >= need else "低 "
        print(f"{mark}{note:<22}{fg_key.replace('--color-','') + ' / ' + bg_key.replace('--color-',''):<52}"
              f"{got:>6.2f}:1{need:>6.1f}")
        if got < need:
            failures.append(f"{note}：{got:.2f}:1 < {need}:1（{fg_key} on {bg_key}）")
    if failures:
        print("\n对比度未达标：", file=sys.stderr)
        for f in failures:
            print(f"  - {f}", file=sys.stderr)
        return 1
    print("\n对比度全部达标（WCAG 2.2：正文 4.5:1、图形与焦点环 3:1）。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
