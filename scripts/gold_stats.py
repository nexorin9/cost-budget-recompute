#!/usr/bin/env python3
"""金标准夹具自检（task id 3）。

读 tests/gold/cases.json，统计总例数、正/负例数、负样本占比、四类负样本分布、
三态分布、disputed 数；校验每例字段齐全、expected_basis.file 在仓库根 domain/
资产层下真实存在、quote 能在对应原文文件中摘录到（grep 可命中）。

报告写 reports/gold-stats.txt 并打印到 stdout。

退出码：0 = 全部通过（例数 ≥60、负样本占比 ≥50%、四类负样本各 ≥7、校验全过）；
        1 = 数据/校验不通过；2 = 环境或定位错误（cases.json 缺失、找不到仓库根）。

仓库根定位：从脚本位置向上找含 domain/ 的目录（本项目位于
<C:\Agent-CFRS4>\projects\round_XXX\cost-budget-recompute\scripts\，
故向上三级即仓库根）。找不到时打印明确错误，不静默。
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

# Windows 控制台默认 GBK，报告含大量中文：强制 UTF-8 输出，避免乱码。
for _stream in (sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        try:
            _stream.reconfigure(encoding="utf-8", errors="replace")
        except Exception:
            pass

SCRIPT = Path(__file__).resolve()
PROD = SCRIPT.parent.parent  # cost-budget-recompute/
CASES = PROD / "tests" / "gold" / "cases.json"
REPORT = PROD / "reports" / "gold-stats.txt"

REQUIRED_VERDICTS = ("NAMED", "NOT_NAMED", "UNDECIDABLE")
NEGATIVE_CATEGORIES = (
    "undecidable_field",
    "false_deviation_intercept",
    "semantic_undecidable",
    "normal_fluctuation",
)
CATEGORY_LABELS = {
    "undecidable_field": "应判不出（字段缺失/金额非数/14 类之外/无预算行/基数为 0）",
    "false_deviation_intercept": "应判错拦截（跨口径合并/版本不可比/结余与收入混列）",
    "semantic_undecidable": "语义型应判不出（科目名近义不同义）",
    "normal_fluctuation": "正常波动不应点名（双阈值未同时满足）",
}
BASIS_QUAD_KEYS = ("file", "doc_no", "article", "quote")

MIN_TOTAL = 60
MIN_POSITIVE = 30
MIN_NEG_RATIO = 0.50
MIN_PER_CATEGORY = 7


def _domain_has_files(domain_dir: Path) -> bool:
    """domain/ 目录里至少有一个文件（排除 round 根下的空占位 domain/）。"""
    if not domain_dir.is_dir():
        return False
    try:
        next(p for p in domain_dir.rglob("*") if p.is_file())
        return True
    except StopIteration:
        return False


def find_repo_root() -> Path | None:
    """从脚本位置向上找含真实 domain/ 资产层的目录（仓库根）。

    注意：round 根目录下可能存在空的 domain/ 占位目录，须跳过；
    真正的资产层在仓库根（形如 C:\\Agent-CFRS4\\domain）。
    """
    for cand in SCRIPT.parents:
        if _domain_has_files(cand / "domain"):
            return cand
    return None


def check_case(case: object, idx: int, root: Path) -> tuple[list[str], dict | None]:
    """校验单例字段；返回 (错误列表, 归一化后的统计片段或 None)。"""
    errs: list[str] = []
    where = f"cases[{idx}]"

    if not isinstance(case, dict):
        return [f"{where}: 不是对象"], None

    case_id = case.get("case_id")
    if not isinstance(case_id, str) or not case_id.strip():
        errs.append(f"{where}: case_id 缺失或为空")
        case_id = case_id if isinstance(case_id, str) else f"<cases[{idx}]>"
    where = f"[{case_id}]"

    if not isinstance(case.get("input"), dict):
        errs.append(f"{where}: input 缺失或不是对象")

    verdict = case.get("expected_verdict")
    if verdict not in REQUIRED_VERDICTS:
        errs.append(f"{where}: expected_verdict 非法（{verdict!r}，须为 NAMED/NOT_NAMED/UNDECIDABLE）")

    basis = case.get("expected_basis")
    if not isinstance(basis, dict):
        errs.append(f"{where}: expected_basis 缺失或不是对象")
        basis = None
    else:
        for key in BASIS_QUAD_KEYS:
            val = basis.get(key)
            if not isinstance(val, str) or not val.strip():
                errs.append(f"{where}: expected_basis.{key} 缺失或为空")
        if basis.get("file"):
            rel = str(basis["file"]).replace("\\", "/")
            target = (root / rel).resolve()
            domain_dir = (root / "domain").resolve()
            if not target.is_file():
                errs.append(f"{where}: expected_basis.file 不存在：{rel}")
            elif domain_dir not in target.parents and target != domain_dir:
                errs.append(f"{where}: expected_basis.file 不在 domain/ 资产层下：{rel}")
            else:
                try:
                    content = target.read_text(encoding="utf-8-sig")
                except OSError as e:
                    errs.append(f"{where}: expected_basis.file 读取失败：{rel}（{e}）")
                    content = None
                if content is not None:
                    quote = basis.get("quote")
                    if isinstance(quote, str) and quote.strip() and quote not in content:
                        errs.append(f"{where}: expected_basis.quote 未能在原文中摘录到：{rel}")

    is_negative = case.get("is_negative")
    if not isinstance(is_negative, bool):
        errs.append(f"{where}: is_negative 缺失或不是布尔")

    annotator = case.get("annotator")
    if not isinstance(annotator, str) or not annotator.strip():
        errs.append(f"{where}: annotator 缺失或为空")

    source_ref = case.get("source_ref")
    if not isinstance(source_ref, str) or not source_ref.strip():
        errs.append(f"{where}: source_ref 缺失或为空")

    # 三态与正负一致性：正例 = NAMED；负例 = NOT_NAMED / UNDECIDABLE
    neg_cat = case.get("negative_category")
    if is_negative is True:
        if neg_cat not in NEGATIVE_CATEGORIES:
            errs.append(f"{where}: 负例 negative_category 非法（{neg_cat!r}）")
        if verdict == "NAMED":
            errs.append(f"{where}: is_negative=true 但 expected_verdict=NAMED，矛盾")
    elif is_negative is False:
        if verdict != "NAMED":
            errs.append(f"{where}: is_negative=false 但 expected_verdict={verdict}，矛盾")
        if neg_cat is not None:
            errs.append(f"{where}: 正例不应带 negative_category")

    if "disputed" in case and not isinstance(case["disputed"], bool):
        errs.append(f"{where}: disputed 存在但不是布尔")

    if errs:
        return errs, None

    return [], {
        "case_id": case_id,
        "verdict": verdict,
        "is_negative": is_negative,
        "category": neg_cat,
        "disputed": bool(case.get("disputed", False)),
    }


def main() -> int:
    if not CASES.is_file():
        print(f"[错误] 未找到金标准文件：{CASES}")
        return 2

    root = find_repo_root()
    if root is None:
        print(f"[错误] 未找到仓库根：自 {SCRIPT} 向上查找含 domain/ 的目录失败。")
        print("       domain 资产层应位于仓库根（形如 C:\\Agent-CFRS4\\domain）。")
        print("       请确认脚本仍在 <仓库根>\\projects\\round_*\\cost-budget-recompute\\scripts\\ 下。")
        return 2

    try:
        data = json.loads(CASES.read_text(encoding="utf-8-sig"))
    except (json.JSONDecodeError, UnicodeDecodeError) as e:
        print(f"[错误] cases.json 不是合法 JSON：{e}")
        return 1

    if not isinstance(data, dict) or not isinstance(data.get("_meta"), dict) or not isinstance(data.get("cases"), list):
        print("[错误] cases.json 未沿用 {_meta, cases[]} 范式（缺 _meta 对象或 cases 数组）")
        return 1

    cases = data["cases"]
    all_errs: list[str] = []
    seen_ids: set[str] = set()
    frag: list[dict] = []
    for idx, case in enumerate(cases):
        errs, piece = check_case(case, idx, root)
        all_errs.extend(errs)
        if piece is not None:
            if piece["case_id"] in seen_ids:
                all_errs.append(f"[{piece['case_id']}]：case_id 重复")
            seen_ids.add(piece["case_id"])
            frag.append(piece)

    total = len(cases)
    positives = [c for c in frag if not c["is_negative"]]
    negatives = [c for c in frag if c["is_negative"]]
    neg_count = len(negatives)
    neg_ratio = (neg_count / total) if total else 0.0

    verdict_dist = {v: sum(1 for c in frag if c["verdict"] == v) for v in REQUIRED_VERDICTS}
    cat_dist = {k: sum(1 for c in negatives if c["category"] == k) for k in NEGATIVE_CATEGORIES}
    disputed = sum(1 for c in frag if c["disputed"])

    checks: list[tuple[str, bool, str]] = [
        ("例数 ≥ 60", total >= MIN_TOTAL, f"总例数 {total}"),
        ("正例 ≥ 30", len(positives) >= MIN_POSITIVE, f"正例 {len(positives)}"),
        ("负样本占比 ≥ 50%", neg_ratio >= MIN_NEG_RATIO, f"负样本 {neg_count}/{total} = {neg_ratio:.1%}"),
        ("字段校验全过", not all_errs, f"错误 {len(all_errs)} 条"),
    ]
    for cat in NEGATIVE_CATEGORIES:
        checks.append((f"负样本「{cat}」≥ {MIN_PER_CATEGORY}", cat_dist[cat] >= MIN_PER_CATEGORY, f"{cat_dist[cat]} 例"))

    ok = all(passed for _, passed, _ in checks)

    lines: list[str] = []
    lines.append("金标准夹具自检报告（tests/gold/cases.json）")
    lines.append("=" * 56)
    lines.append(f"仓库根（domain 资产层定位）：{root}")
    lines.append(f"金标准文件：{CASES}")
    lines.append("")
    lines.append(f"总例数：{total}")
    lines.append(f"正例（NAMED）：{len(positives)}")
    lines.append(f"负例：{neg_count}（占比 {neg_ratio:.1%}）")
    lines.append("")
    lines.append("三态分布：")
    for v in REQUIRED_VERDICTS:
        lines.append(f"  {v}: {verdict_dist[v]}")
    lines.append("")
    lines.append("四类负样本分布：")
    for cat in NEGATIVE_CATEGORIES:
        lines.append(f"  {cat}（{CATEGORY_LABELS[cat]}）: {cat_dist[cat]}")
    lines.append("")
    lines.append(f"disputed（争议待确认）计数：{disputed}")
    lines.append("")
    lines.append("校验项：")
    for name, passed, detail in checks:
        lines.append(f"  [{'通过' if passed else '未过'}] {name} —— {detail}")
    lines.append("")
    if all_errs:
        lines.append(f"字段/依据错误（{len(all_errs)} 条）：")
        for e in all_errs:
            lines.append(f"  - {e}")
    else:
        lines.append("字段/依据错误：无（每例字段齐全；expected_basis.file 全部命中 domain/ 真实文件；quote 全部可在原文摘录到）")
    lines.append("")
    lines.append("结论：" + ("全部通过（退出码 0）" if ok else "未通过（退出码 1）"))

    report = "\n".join(lines) + "\n"
    REPORT.parent.mkdir(parents=True, exist_ok=True)
    REPORT.write_text(report, encoding="utf-8")
    print(report)
    print(f"[报告已写入] {REPORT}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())