#!/usr/bin/env python3
"""令牌自检：成本预算复算系统 · 设计令牌层守卫

三件事，一件不通过即退出码非 0：

1. **裸值扫描** —— 前端代码（样式与模板文件）里除 ``0`` / ``1px`` / ``100%``
   外不得出现裸色值（hex / rgb / hsl / 具名色）与裸字号（``font-size:`` 直接给
   数值）。令牌层本身（``tokens.css`` 与 ``design-system/``）是白名单。
2. **令牌齐备** —— 语义色、动效四档、圆角、阴影三级、焦点环、中文字体栈
   必须齐备，缺一项即报错。
3. **镜像一致** —— ``design-system/default/tokens.json`` 与
   ``design-system/default/tokens.css`` 必须与权威层 ``tokens.css`` 逐项相同，
   防止两套令牌漂移。

用法::

    python3 scripts/check_tokens.py            # 自检（CI 必跑）
    python3 scripts/check_tokens.py --sync     # 由 tokens.css 重新生成镜像
    python3 scripts/check_tokens.py --root DIR # 指定项目根（默认脚本上级目录）

退出码：0 = 全过；1 = 有命中（逐条打印文件、行号与命中内容）。
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

# --------------------------------------------------------------------------
# 扫描范围
# --------------------------------------------------------------------------

# 承载样式的文件：颜色与字号只可能出现在这些文件里
STYLE_EXTS = {".css", ".scss", ".less", ".html", ".htm", ".vue", ".svelte", ".jsx", ".tsx"}
# 前端脚本：只查颜色字面量（字号在 JS 里极少硬写，且多为设计稿数值）
SCRIPT_EXTS = {".js", ".mjs", ".ts"}

# 目录白名单：令牌层与文档目录不参与裸值扫描
EXCLUDED_DIRS = {
    ".git", "node_modules", "target", "dist", "build", "out", "reports", "data",
    "logs", "tmp", "temp", "coverage", "__pycache__", ".pytest_cache", ".mypy_cache",
    ".ruff_cache", ".venv", "venv", "design-system", "docs", ".idea", ".vscode",
}

# 文件白名单：权威令牌层与其机器可读镜像
TOKEN_FILE_NAMES = {"tokens.css", "tokens.json", "theme.qss", "theme.py"}

# --------------------------------------------------------------------------
# 匹配规则
# --------------------------------------------------------------------------

HEX_RE = re.compile(r"#[0-9a-fA-F]{3,8}\b")
RGB_RE = re.compile(r"\brgba?\s*\(", re.I)
HSL_RE = re.compile(r"\bhsla?\s*\(", re.I)
# font-size 直接给数值（不跟 var(...)）即裸字号
FONT_SIZE_RE = re.compile(r"font-size\s*:\s*([^;}\n]+)", re.I)
# 颜色类属性上出现具名颜色
NAMED_COLOR_RE = re.compile(
    r"(?:color|background|border-color|fill|stroke|outline-color)\s*:\s*"
    r"[^;{}\n]*?\b(white|black|red|green|blue|gray|grey|orange|yellow|purple|silver)\b",
    re.I,
)
VAR_RE = re.compile(r"var\s*\(\s*--", re.I)

NAMED_COLOR_WORDS = {
    "white", "black", "red", "green", "blue", "gray", "grey", "orange",
    "yellow", "purple", "silver",
}

# --------------------------------------------------------------------------
# 令牌齐备清单：每项给出必须在 tokens.css 里出现的键
# --------------------------------------------------------------------------

REQUIRED_TOKENS = {
    "中性层": [
        "--color-bg-page", "--color-bg-card", "--color-bg-subtle", "--color-border",
        "--color-text-primary", "--color-text-secondary", "--color-text-placeholder",
    ],
    "语义色（差异/超支、成功、待确认、失败、降级）": [
        "--color-accent", "--color-accent-strong", "--color-success", "--color-warning",
        "--color-danger", "--color-degraded",
    ],
    "主色与焦点环": ["--color-primary", "--color-on-primary", "--color-ring"],
    "中文字体栈与等宽": ["--font-sans", "--font-mono"],
    "字号阶梯（基数 14）": [
        "--font-size-2xs", "--font-size-xs", "--font-size-sm", "--font-size-base",
        "--font-size-lg", "--font-size-xl", "--font-size-2xl", "--font-size-3xl",
    ],
    "间距栅格（8px 主格）": [
        "--space-1", "--space-2", "--space-3", "--space-4", "--space-5",
        "--space-6", "--space-8", "--space-10",
    ],
    "圆角三级": ["--radius-sm", "--radius-md", "--radius-lg"],
    "阴影三级": ["--shadow-1", "--shadow-2", "--shadow-3"],
    "动效四档": ["--dur-1", "--dur-2", "--dur-3", "--dur-4"],
    "缓动三档": ["--ease-enter", "--ease-exit", "--ease-move"],
    "表格行高三档": ["--row-height", "--row-height-compact", "--row-height-clickable"],
}

REQUIRED_RULES = [
    ("focus-visible 焦点环", r":focus-visible"),
    ("prefers-reduced-motion 降级", r"prefers-reduced-motion"),
    ("tabular-nums 数字等宽", r"tabular-nums"),
]

# --------------------------------------------------------------------------
# 工具
# --------------------------------------------------------------------------


def parse_root_block(css: str) -> dict[str, str]:
    """取出第一个 :root 块里的自定义属性。"""
    start = css.find(":root")
    if start < 0:
        return {}
    brace = css.find("{", start)
    if brace < 0:
        return {}
    depth = 0
    for i in range(brace, len(css)):
        if css[i] == "{":
            depth += 1
        elif css[i] == "}":
            depth -= 1
            if depth == 0:
                block = css[brace + 1 : i]
                break
    else:
        return {}
    tokens: dict[str, str] = {}
    for name, value in re.findall(r"(--[a-z0-9-]+)\s*:\s*([^;]+);", block, re.I):
        tokens[name.strip()] = " ".join(value.split())
    return tokens


def infer_type(value: str) -> str:
    v = value.strip()
    if re.fullmatch(r"#[0-9a-fA-F]{3,8}", v):
        return "color"
    if re.fullmatch(r"rgba?\([^)]*\)", v, re.I):
        return "color"
    if re.fullmatch(r"-?[0-9.]+(px|rem|em|%)", v):
        return "dimension"
    if re.fullmatch(r"[0-9]+ms", v):
        return "duration"
    if v.startswith("cubic-bezier("):
        return "cubicBezier"
    if "rgba(" in v and "px" in v:
        return "shadow"
    if "," in v and re.search(r"[a-zA-Z-]+", v):
        return "fontFamily"
    if re.fullmatch(r"[0-9]+", v):
        return "number"
    return "string"


def to_dtcg(tokens: dict[str, str]) -> dict:
    """扁平自定义属性 → DTCG 分组结构（组 = 首段，其余为键）。"""
    groups: dict[str, dict] = {}
    for name, value in tokens.items():
        key = name.lstrip("-")
        group, _, rest = key.partition("-")
        if not rest:
            group, rest = "misc", key
        groups.setdefault(group, {})[rest] = {"$value": value, "$type": infer_type(value)}
    return {
        "$schema": "https://design-tokens.org/schema.json",
        "$description": "成本预算复算系统 · 设计令牌（由 tokens.css 同步生成，勿手改）",
        **groups,
    }


def build_mirror_css(css_text: str) -> str:
    """镜像 CSS：与权威层同内容，换一段生成标记。"""
    header = (
        "/* 由 scripts/check_tokens.py --sync 从 ../../tokens.css 生成。\n"
        "   权威层是项目根的 tokens.css；要改令牌改那里，再跑一次 --sync。 */\n"
    )
    body = css_text.split("*/\n", 1)[-1] if css_text.startswith("/*") else css_text
    return header + body.lstrip("\n")


def iter_style_files(root: Path):
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        if path.name in TOKEN_FILE_NAMES:
            continue
        rel = path.relative_to(root)
        if any(part in EXCLUDED_DIRS for part in rel.parts[:-1]):
            continue
        if rel.parts and rel.parts[0] in EXCLUDED_DIRS:
            continue
        if path.suffix.lower() in STYLE_EXTS or path.suffix.lower() in SCRIPT_EXTS:
            yield path


def scan_bare_values(root: Path) -> list[str]:
    hits: list[str] = []
    for path in iter_style_files(root):
        try:
            text = path.read_text(encoding="utf-8", errors="ignore")
        except OSError:
            continue
        rel = path.relative_to(root).as_posix()
        is_style = path.suffix.lower() in STYLE_EXTS
        for lineno, line in enumerate(text.splitlines(), 1):
            if line.lstrip().startswith("*") and "var(--" in line:
                continue
            if HEX_RE.search(line) or RGB_RE.search(line) or HSL_RE.search(line):
                hits.append(f"{rel}:{lineno} 裸色值：{line.strip()[:120]}")
                continue
            if is_style:
                m = FONT_SIZE_RE.search(line)
                if m and not VAR_RE.search(m.group(1)):
                    hits.append(f"{rel}:{lineno} 裸字号：{line.strip()[:120]}")
                    continue
                nm = NAMED_COLOR_RE.search(line)
                if nm and nm.group(1).lower() in NAMED_COLOR_WORDS:
                    hits.append(f"{rel}:{lineno} 具名色（应走令牌）：{line.strip()[:120]}")
    return hits


def check_required(root: Path) -> list[str]:
    css_path = root / "tokens.css"
    if not css_path.is_file():
        return ["tokens.css 不存在：令牌层未落地"]
    text = css_path.read_text(encoding="utf-8")
    tokens = parse_root_block(text)
    problems: list[str] = []
    for group, names in REQUIRED_TOKENS.items():
        missing = [n for n in names if n not in tokens]
        if missing:
            problems.append(f"缺少令牌（{group}）：{', '.join(missing)}")
    for label, pattern in REQUIRED_RULES:
        if not re.search(pattern, text, re.I):
            problems.append(f"缺少规则：{label}")
    return problems


def check_mirror(root: Path) -> list[str]:
    css_path = root / "tokens.css"
    if not css_path.is_file():
        return []
    css_text = css_path.read_text(encoding="utf-8")
    tokens = parse_root_block(css_text)
    problems: list[str] = []

    json_path = root / "design-system" / "default" / "tokens.json"
    if not json_path.is_file():
        problems.append("design-system/default/tokens.json 不存在（跑一次 --sync）")
    else:
        want = to_dtcg(tokens)
        have = json.loads(json_path.read_text(encoding="utf-8"))
        want_flat = {f"{g}.{k}": v["$value"] for g, items in want.items() if isinstance(items, dict) for k, v in items.items()}
        have_flat = {f"{g}.{k}": v["$value"] for g, items in have.items() if isinstance(items, dict) for k, v in items.items()}
        if want_flat != have_flat:
            only_want = sorted(set(want_flat) - set(have_flat))
            only_have = sorted(set(have_flat) - set(want_flat))
            diff = [
                k for k in sorted(set(want_flat) & set(have_flat))
                if want_flat[k] != have_flat[k]
            ]
            problems.append(
                "tokens.json 与 tokens.css 不一致："
                f"缺 {only_want[:5]}、多 {only_have[:5]}、值不同 {diff[:5]}"
            )

    mirror_css = root / "design-system" / "default" / "tokens.css"
    if not mirror_css.is_file():
        problems.append("design-system/default/tokens.css 不存在（跑一次 --sync）")
    else:
        have_tokens = parse_root_block(mirror_css.read_text(encoding="utf-8"))
        if have_tokens != tokens:
            problems.append("design-system/default/tokens.css 与 tokens.css 不一致（跑一次 --sync）")
    return problems


def do_sync(root: Path) -> int:
    css_path = root / "tokens.css"
    if not css_path.is_file():
        print("tokens.css 不存在，无从同步", file=sys.stderr)
        return 1
    css_text = css_path.read_text(encoding="utf-8")
    tokens = parse_root_block(css_text)
    out_dir = root / "design-system" / "default"
    out_dir.mkdir(parents=True, exist_ok=True)
    json_path = out_dir / "tokens.json"
    json_path.write_text(
        json.dumps(to_dtcg(tokens), ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    (out_dir / "tokens.css").write_text(build_mirror_css(css_text), encoding="utf-8")
    print(f"已同步镜像：{json_path.relative_to(root)}、tokens.css（{len(tokens)} 个令牌）")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="设计令牌自检")
    ap.add_argument("--root", default=str(Path(__file__).resolve().parent.parent))
    ap.add_argument("--sync", action="store_true", help="由 tokens.css 重新生成镜像")
    args = ap.parse_args()
    root = Path(args.root).resolve()

    if args.sync:
        return do_sync(root)

    problems: list[str] = []
    problems += check_required(root)
    problems += check_mirror(root)
    bare = scan_bare_values(root)
    if bare:
        problems.append(f"前端代码出现 {len(bare)} 处裸值（应走令牌）：")
        problems += [f"    {b}" for b in bare]

    if problems:
        print("令牌自检未通过：", file=sys.stderr)
        for p in problems:
            print(f"  - {p}", file=sys.stderr)
        return 1

    tokens = parse_root_block((root / "tokens.css").read_text(encoding="utf-8"))
    print(f"令牌自检通过：{len(tokens)} 个令牌，齐备项全过，前端代码 0 处裸色值与裸字号，镜像一致。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
