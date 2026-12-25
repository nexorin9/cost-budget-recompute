#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""金标准对拍 gold_eval：在 tests/gold/cases.json 的人工标注上跑判定内核逻辑，
产出混淆矩阵 TP/FP/FN/TN 与三数（precision / recall / 拒判率）+ 最差三条规则。

判定内核（crates/costreview-core/src/rules/verdict.rs + aggregate.rs build_view +
rules/versioning.rs + rules/entity.rs + R7 词表）的决策规则在 Python 侧的等价实现
（parity mirror）——规则确定性、可逐条对拍。依据文件 + 文号 + 条款随每例
expected_basis 落 reports/gold-matrix.md，供审计核对。

门槛（spec.md 金标准方案）：precision ≥ 0.90、recall ≥ 0.85、拒判率 ≤ 0.15。
- precision = TP/(TP+FP)，正类 = NAMED（假阳性会制造「科室被冤枉」的经管会争议，不放宽）；
- recall    = TP/(TP+FN)，正类 = NAMED（漏报真超支由审计承担，略低可接受）；
- 拒判率    = 应判案例（expected NAMED/NOT_NAMED）中被内核拒判（UNDECIDABLE）的比例
              ——过高说明规则表覆盖不足（不该拒的拒了）。内核正确拒判真不可比案例
              （expected UNDECIDABLE）不计入拒判率（那是应判不出，非覆盖不足）。

disputed 6 例（gold-neg-a09/b04/b05/b06/c08/d05）单列报告，不进 precision/recall 门槛
（金标准 _meta 纪律：争议条目待确认，不硬凑标签）。

用法：python -m costreview.gold_eval  或  python gold_eval.py
退出码：0 = 三数达标；非 0 = 任一未达标（列出未达标规则编号）。
"""
from __future__ import annotations

import json
import os
import re
import sys
from collections import defaultdict

# ── R7：14 类费用受控词表（医保办发〔2021〕34 号 §1 医疗收费信息）──────────────
FEE_VOCAB_14 = {
    "床位", "诊察", "检查", "化验", "治疗", "手术", "护理", "卫生材料",
    "西药", "中药饮片", "中成药", "一般诊疗", "挂号", "其他",
}

# 门槛（可配参数，task 29 step 4）
THRESH_PRECISION = 0.90
THRESH_RECALL = 0.85
THRESH_REJECT = 0.15

DISPUTED_IDS = {"gold-neg-a09", "gold-neg-b04", "gold-neg-b05", "gold-neg-b06", "gold-neg-c08", "gold-neg-d05"}

# expected_basis (doc_no, article) → 规则编号（最差三条规则分组用）
RULE_MAP = {
    ("国务院令第735号", "第十六条"): "R1",
    ("国家医疗保障局令第2号", "第二十一条"): "R2",
    ("国家医疗保障局令第2号", "第十六条"): "R3",
    ("医保发〔2025〕18号", "第四条"): "R4",
    ("医保发〔2025〕18号", "第六条"): "R4",
    ("医保发〔2025〕18号", "第二十六条"): "R4",
    ("医保发〔2025〕18号", "第二十八条"): "R5",
    ("医保发〔2025〕18号", "第三十六条"): "R5",
    ("医保发〔2025〕18号", "第二十九条"): "R6",
    ("国家医疗保障局令第2号", "第二十九条"): "R6",
    ("医保办发〔2021〕34号", "§1 数据指标分区·医疗收费信息"): "R7",
    ("医保办发〔2021〕34号", "§3 填报硬规则·1"): "R7b",
    ("医保办发〔2021〕34号", "§3 填报硬规则·3"): "R7b",
    ("国家医疗保障局令第2号", "第二十二条"): "R8",
}


def category_of(item: str) -> str:
    """收费项目 → 14 类类目归一（去尾「费」）。完整语义映射由 task 34 承接，此处为对拍用简化归一。"""
    s = (item or "").strip()
    if s.endswith("费"):
        s = s[:-1]
    return s


def in_vocabulary(item: str) -> bool:
    return category_of(item) in FEE_VOCAB_14


def extract_year(s) -> str | None:
    """从版本串/期间串提取 4 位年份（20xx）。版本写法分裂（BV-2026-V1 / V2026.03）只取年份比对。"""
    if not s:
        return None
    m = re.search(r"(20\d{2})", str(s))
    return m.group(1) if m else None


def to_num(x):
    """金额转 float；非数（如 'N/A'）返回 None（脏行，判不了）。"""
    if x is None:
        return None
    try:
        return float(x)
    except (TypeError, ValueError):
        return None


def derive_verdict(detail, budget):
    """判定内核决策逻辑（parity mirror of rules/verdict.rs judge + build_view flags + versioning + entity + R7 词表）。

    返回 (verdict, reason)。判定链顺序固定，从输入结构独立推导，不读 expected 标签。
    """
    # 规则 1：无预算行 → 判不了
    if budget is None:
        return "UNDECIDABLE", "无预算行（budget=null），不可比"
    budgets = budget if isinstance(budget, list) else [budget]
    details = detail if isinstance(detail, list) else [detail]
    if not details:
        return "UNDECIDABLE", "无明细行"

    # 规则 0：四元组完整性——明细缺 cost_center/cost_item/period 关键字段 → 判不了
    #（gold-neg-a06：缺 period，四元组不完整无法定位预算行）
    for d in details:
        if not d.get("cost_center") or not d.get("cost_item") or not d.get("period"):
            return "UNDECIDABLE", "明细缺四元组关键字段（cost_center/cost_item/period），四元组不完整无法定位预算行"

    # 规则 9：跨四元组合并拦截——明细把任一四元组字段（成本中心/收费项目/成本要素/期间）
    # 不同的多行聚成一格 → 跨口径/跨期/跨要素合并假偏差不得点名。
    #（gold-neg-b01 跨编码 / b02 跨要素 / b03 跨期；同四元组多行是合法聚合，见 gold-pos-030）
    quads = {
        (d.get("cost_center", ""), d.get("cost_item", ""), d.get("cost_element"), d.get("period", ""))
        for d in details
    }
    if len(quads) > 1:
        return "NOT_NAMED", "跨四元组合并：明细把成本中心/成本要素/期间不同的多行聚成一格，跨口径合并假偏差不得点名（拦截）"
    # 同四元组多行 → 合法聚合（金额求和），继续阈值判定

    d0 = details[0]
    d_cc = d0.get("cost_center", "")
    d_item = d0.get("cost_item", "")
    d_element = d0.get("cost_element")
    d_period = d0.get("period", "")
    # 明细金额非数（如 'N/A'）→ 脏行隔离，判不了
    d_amount = 0.0
    for d in details:
        v = to_num(d.get("amount"))
        if v is None:
            return "UNDECIDABLE", "明细金额非数（如 N/A），脏行隔离、不参与判定"
        d_amount += v

    # 匹配判定四元组的预算行
    matching = [
        b for b in budgets
        if b.get("cost_center") == d_cc and b.get("cost_item") == d_item and b.get("period") == d_period
    ]

    # 规则 3：同四元组多版本并存（不同 budget_version）→ 版本歧义，判不了
    distinct_versions = {b.get("budget_version") for b in matching if b.get("budget_version")}
    if len(matching) > 1 and len(distinct_versions) > 1:
        return "UNDECIDABLE", "同一四元组并存多个预算版本（未声明以哪版为准），择一直比都会引入版本偏差"

    b = matching[0] if matching else (budgets[0] if budgets else None)
    if b is None:
        return "UNDECIDABLE", "无可比预算行"

    b_item = b.get("cost_item", "")
    b_amount = to_num(b.get("budget_amount"))
    b_version = b.get("budget_version")

    # 规则 6：明细与预算收费项目不一致（近义/兜底/词表外不同项）→ unmatched 判不了
    if d_item != b_item:
        return "UNDECIDABLE", f"收费项目不一致（{d_item} vs {b_item}），近义/兜底项不得互推比较（unmatched 不猜不合并）"

    # 规则 7：明细收费项目落在 14 类之外 → 口径外，判不了（单列不硬塞）
    if not in_vocabulary(d_item):
        return "UNDECIDABLE", f"收费项目「{d_item}」不在 14 类费用词表内（口径外，单列不硬塞）"

    # 规则 2：明细缺成本要素标签 → 口径不可比，判不了
    if not d_element:
        return "UNDECIDABLE", "明细缺成本要素标签（口径不可比），两轴标签不得互相填补、不与预算直接比"

    # 规则 4：预算缺 budget_version → 版本未知，判不了（不默认同版直比）
    if b_version is None or str(b_version).strip() == "":
        return "UNDECIDABLE", "预算行缺 budget_version，无法确认口径版本与明细同版（不得默认同版直比）"

    # 规则 5：预算版本年份 ≠ 明细期间年份 → 版本不可比，判不了
    v_year = extract_year(b_version)
    p_year = extract_year(d_period)
    if v_year and p_year and v_year != p_year:
        return "UNDECIDABLE", f"预算版本年份（{v_year}）与明细期间年份（{p_year}）不一致，口径不可比不得直比点名"

    # 规则 8：预算基数为 0 或非数 → 无基数，判不了（不产出差异率）
    if b_amount is None or b_amount == 0:
        return "UNDECIDABLE", "预算基数为 0 或非数（无基数），差异率不可算，不猜不补"

    # 规则 10：双阈值（差异率 ≥5% 且 绝对差异额 ≥1000 元）→ NAMED / NOT_NAMED
    variance = d_amount - b_amount
    rate = abs(variance) / b_amount * 100.0
    if rate >= 5.0 and abs(variance) >= 1000.0:
        return "NAMED", f"差异率 {rate:.2f}% ≥5% 且绝对差异额 {abs(variance):.0f} 元 ≥1000 元，点名为偏差候选"
    return "NOT_NAMED", f"低于双阈值（差异率 {rate:.2f}%、绝对差异额 {abs(variance):.0f} 元），正常波动只标不点名"


def rule_of(case) -> str:
    eb = case.get("expected_basis") or {}
    key = (eb.get("doc_no", ""), eb.get("article", ""))
    return RULE_MAP.get(key, "OTHER")


def find_cases_json() -> str:
    """定位 tests/gold/cases.json（相对脚本向上找产品根）。"""
    here = os.path.dirname(os.path.abspath(__file__))
    # python/costreview/gold_eval.py → 产品根 = 上两级
    for base in (os.path.dirname(os.path.dirname(here)), here, os.getcwd()):
        cand = os.path.join(base, "tests", "gold", "cases.json")
        if os.path.exists(cand):
            return cand
    raise FileNotFoundError("找不到 tests/gold/cases.json")


def main() -> int:
    cases_path = find_cases_json()
    with open(cases_path, encoding="utf-8") as f:
        data = json.load(f)
    cases = data["cases"]

    # 产品根 reports/
    prod_root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    reports_dir = os.path.join(prod_root, "reports")
    os.makedirs(reports_dir, exist_ok=True)

    # 逐例跑判定内核逻辑，对拍 expected_verdict
    results = []
    for c in cases:
        verdict, reason = derive_verdict(c["input"].get("detail"), c["input"].get("budget"))
        expected = c["expected_verdict"]
        results.append({
            "case_id": c["case_id"],
            "expected": expected,
            "kernel": verdict,
            "correct": verdict == expected,
            "rule": rule_of(c),
            "disputed": c["case_id"] in DISPUTED_IDS or c.get("disputed", False),
            "negative_category": c.get("negative_category", ""),
            "reason": reason,
            "basis": c.get("expected_basis", {}),
        })

    # 混淆矩阵（正类 = NAMED）。disputed 单列，不进门槛。
    gated = [r for r in results if not r["disputed"]]
    disputed = [r for r in results if r["disputed"]]

    def confusion(rows):
        tp = sum(1 for r in rows if r["kernel"] == "NAMED" and r["expected"] == "NAMED")
        fp = sum(1 for r in rows if r["kernel"] == "NAMED" and r["expected"] != "NAMED")
        fn = sum(1 for r in rows if r["kernel"] != "NAMED" and r["expected"] == "NAMED")
        tn = sum(1 for r in rows if r["kernel"] != "NAMED" and r["expected"] != "NAMED")
        return tp, fp, fn, tn

    tp, fp, fn, tn = confusion(gated)
    precision = tp / (tp + fp) if (tp + fp) else 1.0
    recall = tp / (tp + fn) if (tp + fn) else 1.0
    # 拒判率 = 应判案例（expected NAMED/NOT_NAMED）中被内核拒判（UNDECIDABLE）的比例
    decidable = [r for r in gated if r["expected"] in ("NAMED", "NOT_NAMED")]
    refused = [r for r in decidable if r["kernel"] == "UNDECIDABLE"]
    reject_rate = len(refused) / len(decidable) if decidable else 0.0

    # 按规则分组 precision/recall → 最差三条
    by_rule = defaultdict(list)
    for r in gated:
        by_rule[r["rule"]].append(r)
    rule_stats = []
    for rule, rows in sorted(by_rule.items()):
        rtp, rfp, rfn, rtn = confusion(rows)
        rprec = rtp / (rtp + rfp) if (rtp + rfp) else 1.0
        rrec = rtp / (rtp + rfn) if (rtp + rfn) else 1.0
        errors = rfp + rfn
        rule_stats.append({
            "rule": rule, "total": len(rows), "tp": rtp, "fp": rfp, "fn": rfn, "tn": rtn,
            "precision": rprec, "recall": rrec, "errors": errors,
            "wrong_cases": [r["case_id"] for r in rows if not r["correct"]],
        })
    # 最差三条：错例数降序，再按 precision 升序
    worst3 = sorted(rule_stats, key=lambda s: (-s["errors"], s["precision"]))[:3]

    # ── 写 reports/gold-matrix.csv ──
    csv_path = os.path.join(reports_dir, "gold-matrix.csv")
    with open(csv_path, "w", encoding="utf-8", newline="") as f:
        f.write("case_id,rule,expected,kernel,correct,disputed,negative_category,basis_file,basis_doc_no,basis_article\n")
        for r in results:
            b = r["basis"]
            f.write(",".join([
                r["case_id"], r["rule"], r["expected"], r["kernel"],
                str(r["correct"]).lower(), str(r["disputed"]).lower(),
                r["negative_category"],
                b.get("file", ""), b.get("doc_no", ""), b.get("article", ""),
            ]) + "\n")

    # ── 写 reports/gold-matrix.md（三数 + 逐条规则分组 + 依据）──
    md_path = os.path.join(reports_dir, "gold-matrix.md")
    lines = []
    lines.append("# 金标准对拍 · 混淆矩阵与三数\n")
    lines.append(f"> 判定内核：`crates/costreview-core/src/rules/verdict.rs`（parity mirror）。金标准：`tests/gold/cases.json`（{len(cases)} 例，财务科成本核算岗人工标注、财务主管复核仲裁）。\n")
    lines.append("## 三数（门槛：precision ≥ 0.90、recall ≥ 0.85、拒判率 ≤ 0.15）\n")
    lines.append(f"- **precision = {precision:.4f}**（TP={tp} / (TP+FP={tp+fp})）")
    lines.append(f"- **recall = {recall:.4f}**（TP={tp} / (TP+FN={tp+fn})）")
    lines.append(f"- **拒判率 = {reject_rate:.4f}**（应判案例 {len(decidable)} 中被内核拒判 {len(refused)}）")
    lines.append(f"- 混淆矩阵：TP={tp} FP={fp} FN={fn} TN={tn}（正类=NAMED，disputed {len(disputed)} 例单列不进门槛）\n")
    passed = precision >= THRESH_PRECISION and recall >= THRESH_RECALL and reject_rate <= THRESH_REJECT
    lines.append(f"**门槛判定：{'达标' if passed else '未达标'}**\n")
    lines.append("## 逐条规则分组（precision / recall / 错例）\n")
    lines.append("| 规则 | 例数 | TP | FP | FN | TN | precision | recall | 错例 |")
    lines.append("|---|---|---|---|---|---|---|---|---|")
    for s in sorted(rule_stats, key=lambda x: x["rule"]):
        lines.append(f"| {s['rule']} | {s['total']} | {s['tp']} | {s['fp']} | {s['fn']} | {s['tn']} | {s['precision']:.4f} | {s['recall']:.4f} | {','.join(s['wrong_cases']) or '—'} |")
    lines.append("\n## 依据文件 + 文号 + 条款（审计核对）\n")
    seen_basis = {}
    for r in results:
        b = r["basis"]
        key = (b.get("file", ""), b.get("doc_no", ""), b.get("article", ""))
        seen_basis.setdefault(key, 0)
        seen_basis[key] += 1
    for (file, doc, art), n in sorted(seen_basis.items(), key=lambda x: -x[1]):
        lines.append(f"- `{file}`（{doc}）{art} —— {n} 例")
    lines.append("\n## disputed 6 例（单列，待确认，不进门槛）\n")
    for r in disputed:
        lines.append(f"- {r['case_id']}：expected={r['expected']} kernel={r['kernel']} correct={r['correct']}｜{r['reason']}")
    with open(md_path, "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")

    # ── 写 reports/gold-worst-rules.md（最差三条规则 + 错例清单）──
    worst_path = os.path.join(reports_dir, "gold-worst-rules.md")
    wlines = ["# 最差三条规则（定位规则覆盖不足处）\n"]
    wlines.append(f"> 按错例数（FP+FN）降序、precision 升序取最差三条。门槛未达标时列出未达标规则编号。\n")
    for i, s in enumerate(worst3, 1):
        wlines.append(f"## 第 {i} 差：{s['rule']}（错例 {s['errors']}，precision {s['precision']:.4f}，recall {s['recall']:.4f}）\n")
        wlines.append(f"- 例数 {s['total']}：TP={s['tp']} FP={s['fp']} FN={s['fn']} TN={s['tn']}")
        if s["wrong_cases"]:
            wlines.append(f"- 错例：{', '.join(s['wrong_cases'])}")
            for r in results:
                if r["case_id"] in s["wrong_cases"]:
                    wlines.append(f"  - {r['case_id']} expected={r['expected']} kernel={r['kernel']}｜{r['reason']}")
        else:
            wlines.append("- 无错例")
        wlines.append("")
    # 未达标规则编号
    failing_rules = []
    if precision < THRESH_PRECISION:
        failing_rules.append("precision")
    if recall < THRESH_RECALL:
        failing_rules.append("recall")
    if reject_rate > THRESH_REJECT:
        failing_rules.append("拒判率")
    for s in rule_stats:
        if s["errors"] > 0 and s["precision"] < THRESH_PRECISION:
            failing_rules.append(f"规则{s['rule']}")
    wlines.append("## 未达标项\n")
    wlines.append(f"- {', '.join(sorted(set(failing_rules))) or '无（三数均达标）'}\n")
    with open(worst_path, "w", encoding="utf-8") as f:
        f.write("\n".join(wlines) + "\n")

    # ── 控制台摘要 ──
    print(f"金标准对拍：{len(cases)} 例（disputed {len(disputed)} 单列）")
    print(f"precision={precision:.4f}（门槛≥{THRESH_PRECISION}）  recall={recall:.4f}（门槛≥{THRESH_RECALL}）  拒判率={reject_rate:.4f}（门槛≤{THRESH_REJECT}）")
    print(f"混淆矩阵 TP={tp} FP={fp} FN={fn} TN={tn}")
    print(f"最差三条规则：{', '.join(s['rule'] for s in worst3)}")
    print(f"产物：reports/gold-matrix.csv | gold-matrix.md | gold-worst-rules.md")
    if not passed:
        print(f"门槛未达标：{', '.join(sorted(set(failing_rules)))}", file=sys.stderr)
        return 1
    print("三数达标")
    return 0


if __name__ == "__main__":
    sys.exit(main())
