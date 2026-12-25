#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""基准模拟器（task 13）：「Excel 透视 + 手工回查」人工基线流程。

本脚本不是产品，是 benchmark 的**基线对照**：用同一批输入（成本明细 CSV +
预算表 xlsx）模拟经办人员在 Excel 里做预算复算的完整人工流程，供
python/costreview/bench.py 计时对照。流程与口径逐段对应内核实现
（crates/costreview-core/src/ingest/file_drop.rs + aggregate.rs + slice.rs +
budget.rs），但全部走解释执行的「人工等价步骤」，不复用内核二进制：

  1. 编码探测：UTF-8 严格解码，失败退 GB18030（生僻字科室名）；
  2. 多表头对齐：按词表（成本中心编码/收费项目/期间/金额…）定位列名行，
     前置标题行/导出说明行跳过；
  3. 脏行隔离：列数不符 / 成本中心为空 / 收费项目为空 / 期间不可归一 /
     金额非数 → 逐行记原因，不静默吞掉；
  4. 重复行去重：原文逐字节相同只留首次（模拟 Excel「删除重复值」）；
  5. 四元组透视：(成本中心, 收费项目, 成本要素, 期间) 分组求和
     （Decimal 精确累加，负数冲销按原值参与）；
  6. 预算版本口径判断：同一四元组并存多版本预算时，优先取与明细期间
     匹配的版本（BV-YYYY-MM），取不到退表内第一条——人工流程必须有人
     声明「以哪版为准」，不声明就直比是口径错误；
  7. 双阈值点名：|差异率| ≥ 5% 且 |差异额| ≥ 1000 元才进偏差候选；
  8. 手工回查：对每条点名结论回到源表核对贡献行号（模拟 Excel 筛选
     定位原文行；产品侧对应的是证据句柄回查 handle_check）。

与产品的已知差异（benchmark 报告如实写明，不掩盖）：
  - 基线的「证据」是源表行号（Excel 筛选结果），**没有内容 hash 句柄**，
    因此「证据句柄可回查率」是产品独有指标，基线不参与该比率；
  - 内核 slice 子命令的预算联接为四元组精确键「表内末条胜出」，本基线
    按人工 best practice 做版本口径判断（第 6 步）；两者点名集合可能因
    预算版本选取不同而有差异，bench.py 会把该差异作为补充指标报出。

用法：
    python baseline_pivot.py --detail <明细CSV> --budget <预算XLSX> --out <输出目录>

产物（写入 --out）：
    baseline_verdicts.csv  基线偏差候选（列形态与产品 verdicts.csv 对齐，
                           evidence_handles 列留空——人工流程无句柄）
    baseline_stats.json    分段计时 + 各类计数（bench.py 消费）

退出码：0 = 跑通；非 0 = 输入缺失/解析失败（打印可操作原因）。
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import re
import sys
import time
from decimal import Decimal, InvalidOperation

# ---------------------------------------------------------------------------
# 词表与口径（镜像 crates/costreview-core/src/ingest/header.rs）
# ---------------------------------------------------------------------------

HEADER_TOKENS: list[tuple[str, tuple[str, ...]]] = [
    ("cost_center", ("成本中心编码", "成本中心", "cost_center", "costcenter")),
    ("cost_center_name", ("成本中心名称", "科室名称", "cost_center_name")),
    ("cost_item", ("收费项目", "成本项目", "cost_item", "costitem")),
    ("cost_element", ("成本要素", "cost_element", "costelement")),
    ("period", ("所属期间", "期间", "period")),
    ("amount", ("发生金额", "金额", "amount")),
    ("allocation_rule_id", ("分摊规则编号", "分摊规则", "allocation_rule_id")),
    ("budget_amount", ("预算金额", "budget_amount")),
    ("budget_version", ("预算版本", "版本号", "budget_version")),
]

DETAIL_REQUIRED = ("cost_center", "cost_item", "period", "amount")
BUDGET_REQUIRED = ("cost_center", "cost_item", "period", "budget_amount")

# 双阈值（镜像 slice.rs：var_rate_threshold=5%、var_amount_threshold=1000 元）
VAR_RATE_THRESHOLD_PCT = Decimal("5")
VAR_AMOUNT_THRESHOLD = Decimal("1000")


def map_header(fields: list[str]) -> dict[str, int]:
    """一行表头 → 内部字段名 → 列下标（同一列只归属一个字段，与内核一致）。"""
    mapping: dict[str, int] = {}
    for idx, cell in enumerate(fields):
        cell = (cell or "").strip()
        if not cell:
            continue
        for name, tokens in HEADER_TOKENS:
            if name in mapping:
                continue
            if cell in tokens:
                mapping[name] = idx
                break
    return mapping


def find_header_row(rows: list[list[str]], required: tuple[str, ...]) -> tuple[int, dict[str, int]] | None:
    """命中全部必需列的第一行即列名行；找不到返回 None（整批拒收）。"""
    for idx, fields in enumerate(rows):
        mapping = map_header(fields)
        if all(c in mapping for c in required):
            return idx, mapping
    return None


def normalize_period(raw: str) -> str | None:
    """期间归一（镜像 file_drop.rs normalize_period）：四种写法 → YYYY-MM。"""
    text = (raw or "").strip()
    if not text:
        return None
    digits = "".join(ch for ch in text if ch.isdigit() and ch.isascii())
    if len(digits) == 6:
        return _format_period(digits[0:4], digits[4:6])
    m = re.search(r"^(.*?)年(.*)$", text)
    if m:
        year = "".join(ch for ch in m.group(1) if ch.isascii() and ch.isdigit())
        month = "".join(ch for ch in m.group(2) if ch.isascii() and ch.isdigit())
        if len(year) == 4 and month:
            return _format_period(year, month)
    for sep in ("-", "/"):
        if sep in text:
            year_s, _, month_s = text.partition(sep)
            year = "".join(ch for ch in year_s if ch.isascii() and ch.isdigit())
            month = "".join(ch for ch in month_s if ch.isascii() and ch.isdigit())
            if len(year) == 4 and month:
                return _format_period(year, month)
    return None


def _format_period(year: str, month: str) -> str | None:
    if len(year) != 4 or not month:
        return None
    try:
        month_num = int(month)
    except ValueError:
        return None
    if not 1 <= month_num <= 12:
        return None
    return f"{year}-{month_num:02d}"


def parse_amount(raw: str) -> Decimal | None:
    """金额解析（镜像 file_drop.rs parse_amount）：去千分位/货币符号/空白后按十进制。"""
    cleaned = "".join(
        ch for ch in (raw or "")
        if not ch.isspace() and ch not in (",", "¥", "￥")
    )
    if not cleaned:
        return None
    try:
        return Decimal(cleaned)
    except InvalidOperation:
        return None


# ---------------------------------------------------------------------------
# 第 1 步：编码探测 + 明细读取（镜像 file_drop.rs read_detail_csv 的清洗语义）
# ---------------------------------------------------------------------------

def decode_bytes(data: bytes) -> tuple[str, str]:
    """UTF-8 严格解码优先，失败退 GB18030；都解不出显式报错（不产乱码）。"""
    try:
        return "UTF-8", data.decode("utf-8")
    except UnicodeDecodeError:
        pass
    try:
        return "GB18030", data.decode("gb18030")
    except UnicodeDecodeError as exc:
        raise ValueError(f"编码不可判定：UTF-8 与 GB18030 均解码失败（{exc}）") from exc


def read_detail_csv(path: str) -> dict:
    """读明细 CSV：编码探测 → 多表头对齐 → 脏行隔离 → 去重 → 透视。"""
    t0 = time.perf_counter()
    with open(path, "rb") as fh:
        data = fh.read()
    encoding, text = decode_bytes(data)
    t_decode = time.perf_counter() - t0

    t0 = time.perf_counter()
    records: list[list[str]] = []
    for row in csv.reader(text.splitlines()):
        records.append(row)
    found = find_header_row(records, DETAIL_REQUIRED)
    if found is None:
        raise ValueError(
            f"缺少必需列（{'/'.join(DETAIL_REQUIRED)}）：整批拒收，请核对列名行是否在文件里"
        )
    header_idx, header_map = found
    n_header_cols = len(records[header_idx])
    t_header = time.perf_counter() - t0

    t0 = time.perf_counter()
    rows: list[dict] = []
    quarantine: list[dict] = []
    seen: dict[str, int] = {}
    dup_count = 0
    for offset in range(header_idx + 1, len(records)):
        fields = records[offset]
        line_no = offset + 1  # 物理行号（1 起），与内核口径一致
        if not fields or (len(fields) == 1 and not fields[0].strip()):
            # 空行：导出的分隔空行，不算脏行（Python csv 空行给 0 字段，
            # Rust csv crate 给 1 个空字段，两种形态都跳过）
            continue
        if len(fields) != n_header_cols:
            quarantine.append({"line_no": line_no, "reason": f"列数不符（实际 {len(fields)} 列，列名行 {n_header_cols} 列）"})
            continue

        def get(name: str) -> str:
            idx = header_map.get(name)
            if idx is None or idx >= len(fields):
                return ""
            return (fields[idx] or "").strip()

        cost_center = get("cost_center")
        if not cost_center:
            quarantine.append({"line_no": line_no, "reason": "成本中心为空"})
            continue
        cost_item = get("cost_item")
        if not cost_item:
            quarantine.append({"line_no": line_no, "reason": "收费项目为空"})
            continue
        period_raw = get("period")
        period = normalize_period(period_raw)
        if period is None:
            quarantine.append({"line_no": line_no, "reason": f"期间不可归一：{period_raw!r}"})
            continue
        amount = parse_amount(get("amount"))
        if amount is None:
            quarantine.append({"line_no": line_no, "reason": f"金额非数：{get('amount')!r}"})
            continue
        # 重复行：原文逐字节相同只留首次（模拟 Excel「删除重复值」）
        raw_key = ",".join(fields)
        if raw_key in seen:
            dup_count += 1
            quarantine.append({"line_no": line_no, "reason": f"重复行（与第 {seen[raw_key]} 行内容相同）"})
            continue
        seen[raw_key] = line_no

        rows.append({
            "cost_center": cost_center,
            "cost_item": cost_item,
            "cost_element": get("cost_element"),
            "period": period,
            "amount": amount,
            "allocation_rule_id": get("allocation_rule_id"),
            "line_no": line_no,
        })
    t_clean = time.perf_counter() - t0

    return {
        "encoding": encoding,
        "header_line_no": header_idx + 1,
        "rows": rows,
        "quarantine": quarantine,
        "duplicate_rows": dup_count,
        "timings_ms": {
            "decode": round(t_decode * 1000, 1),
            "header_align": round(t_header * 1000, 1),
            "clean_dedup": round(t_clean * 1000, 1),
        },
    }


# ---------------------------------------------------------------------------
# 预算表读取（镜像 budget.rs read_budget_xlsx；openpyxl 读值）
# ---------------------------------------------------------------------------

def _cell_to_str(value) -> str:
    if value is None:
        return ""
    if isinstance(value, float):
        # 与内核同口径：浮点按分位收口，避免二进制误差渗进结论
        return str(Decimal(str(value)).quantize(Decimal("0.01")))
    return str(value).strip()


def read_budget_xlsx(path: str) -> dict:
    t0 = time.perf_counter()
    from openpyxl import load_workbook

    wb = load_workbook(path, read_only=True, data_only=True)
    ws = wb.worksheets[0]
    grid: list[list[str]] = [[_cell_to_str(c) for c in row] for row in ws.iter_rows(values_only=True)]
    wb.close()

    found = find_header_row(grid, BUDGET_REQUIRED)
    if found is None:
        raise ValueError(
            f"预算表缺少必需列（{'/'.join(BUDGET_REQUIRED)}）：整批拒收，请核对列名行"
        )
    header_idx, header_map = found

    rows: list[dict] = []
    for offset in range(header_idx + 1, len(grid)):
        row = grid[offset]
        if all(not (c or "").strip() for c in row):
            continue

        def get(name: str) -> str:
            idx = header_map.get(name)
            if idx is None or idx >= len(row):
                return ""
            return (row[idx] or "").strip()

        cost_center = get("cost_center")
        cost_item = get("cost_item")
        if not cost_center or not cost_item:
            continue
        period = normalize_period(get("period"))
        if period is None:
            continue
        amount = parse_amount(get("budget_amount"))
        if amount is None:
            continue
        rows.append({
            "cost_center": cost_center,
            "cost_item": cost_item,
            "cost_element": get("cost_element"),
            "period": period,
            "budget_amount": amount,
            "budget_version": get("budget_version"),
            "line_no": offset + 1,
        })
    return {"rows": rows, "timings_ms": {"budget_read": round((time.perf_counter() - t0) * 1000, 1)}}


# ---------------------------------------------------------------------------
# 第 5-8 步：透视 + 版本口径判断 + 双阈值点名 + 手工回查
# ---------------------------------------------------------------------------

def pivot_and_judge(detail: dict, budget: dict) -> dict:
    t0 = time.perf_counter()

    # 第 5 步：四元组透视（Decimal 精确累加；缺要素/缺分摊规则打标不丢行）
    cells: dict[tuple, dict] = {}
    quad_line_index: dict[tuple, list[int]] = {}  # 回查用：四元组 → 源行号
    for r in detail["rows"]:
        key = (r["cost_center"], r["cost_item"], r["cost_element"], r["period"])
        cell = cells.get(key)
        if cell is None:
            cell = {"amount": Decimal("0"), "flags": set()}
            cells[key] = cell
        cell["amount"] += r["amount"]
        if not r["cost_element"]:
            cell["flags"].add("口径不可比")
        if not r["allocation_rule_id"]:
            cell["flags"].add("缺分摊规则")
        quad_line_index.setdefault(key, []).append(r["line_no"])
    t_pivot = time.perf_counter() - t0

    # 预算索引：(成本中心, 收费项目, 期间) → 表内顺序的候选行
    t0 = time.perf_counter()
    budget_index: dict[tuple, list[dict]] = {}
    for b in budget["rows"]:
        budget_index.setdefault((b["cost_center"], b["cost_item"], b["period"]), []).append(b)
    t_index = time.perf_counter() - t0

    # 第 6-7 步：版本口径判断 + 双阈值点名
    t0 = time.perf_counter()
    verdicts: list[dict] = []
    version_pref_hit = 0
    version_fallback = 0
    unmatched = 0
    not_comparable = 0
    for key in sorted(cells.keys()):
        cc, item, element, period = key
        cell = cells[key]
        if not element:
            not_comparable += 1  # 缺成本要素：口径不可比，不与预算直比
            continue
        candidates = budget_index.get((cc, item, period))
        if not candidates:
            unmatched += 1  # 无预算行：不猜不合并
            continue
        matched = [b for b in candidates if (b["cost_element"] or "") == element]
        if not matched:
            not_comparable += 1  # 预算侧要素缺失/不一致：口径不可比
            continue
        # 人工 best practice：优先取与明细期间匹配的版本（BV-YYYY-MM），
        # 取不到退表内第一条（并计数，报告里如实披露口径选择）。
        preferred = f"BV-{period}"
        chosen = next((b for b in matched if (b["budget_version"] or "") == preferred), matched[0])
        if (chosen["budget_version"] or "") == preferred:
            version_pref_hit += 1
        else:
            version_fallback += 1

        budget_amount = chosen["budget_amount"]
        variance = cell["amount"] - budget_amount
        if budget_amount == 0:
            flags = sorted(cell["flags"] | {"无基数"})
            # 无基数：不产出差异率，只记录不点名（与内核一致）
            verdicts.append({
                "cost_center": cc, "cost_item": item, "cost_element": element, "period": period,
                "actual_amount": cell["amount"], "budget_amount": budget_amount,
                "variance_amount": variance, "variance_rate": None,
                "budget_version": chosen["budget_version"], "flags": flags,
                "named": False, "source_line_nos": quad_line_index.get(key, []),
            })
            continue
        rate_pct = (variance / budget_amount * 100).quantize(Decimal("0.0001"))
        named = abs(rate_pct) >= VAR_RATE_THRESHOLD_PCT and abs(variance) >= VAR_AMOUNT_THRESHOLD
        if named:
            # 第 8 步：手工回查——回到源表核对该四元组的贡献行（行号即人工证据）
            verdicts.append({
                "cost_center": cc, "cost_item": item, "cost_element": element, "period": period,
                "actual_amount": cell["amount"], "budget_amount": budget_amount,
                "variance_amount": variance, "variance_rate": rate_pct,
                "budget_version": chosen["budget_version"], "flags": sorted(cell["flags"]),
                "named": True, "source_line_nos": quad_line_index.get(key, []),
            })
    t_judge = time.perf_counter() - t0

    return {
        "cells": len(cells),
        "verdicts": verdicts,
        "named": [v for v in verdicts if v["named"]],
        "unmatched": unmatched,
        "not_comparable": not_comparable,
        "version_pref_hit": version_pref_hit,
        "version_fallback": version_fallback,
        "timings_ms": {
            "pivot": round(t_pivot * 1000, 1),
            "budget_index": round(t_index * 1000, 1),
            "judge_verify": round(t_judge * 1000, 1),
        },
    }


# ---------------------------------------------------------------------------
# 产物落盘
# ---------------------------------------------------------------------------

def fmt_amount(value: Decimal) -> str:
    return f"{value:.2f}"


def write_verdicts_csv(verdicts: list[dict], path: str) -> None:
    """基线偏差候选 CSV：列形态与产品 verdicts.csv 对齐；evidence_handles 留空。"""
    with open(path, "w", encoding="utf-8", newline="") as fh:
        w = csv.writer(fh, lineterminator="\n")
        w.writerow([
            "cost_center", "cost_item", "cost_element", "period",
            "actual_amount", "budget_amount", "variance_amount", "variance_rate",
            "evidence_handles", "source_line_nos", "budget_version", "flags", "basis",
        ])
        for v in verdicts:
            rate_text = f"{v['variance_rate']}%" if v["variance_rate"] is not None else ""
            lines_text = " ".join(str(n) for n in v["source_line_nos"])
            direction = "低于预算" if v["variance_amount"] < 0 else "超出预算"
            basis = (
                f"实际 {fmt_amount(v['actual_amount'])} 元，{direction} "
                f"{fmt_amount(v['budget_amount'])} 元，差异 {fmt_amount(v['variance_amount'])} 元"
                + (f"（{rate_text}）" if rate_text else "（差异率无基数）")
                + f"；来源：明细第 {lines_text} 行（人工筛选回查，无内容句柄）"
            )
            w.writerow([
                v["cost_center"], v["cost_item"], v["cost_element"], v["period"],
                fmt_amount(v["actual_amount"]), fmt_amount(v["budget_amount"]),
                fmt_amount(v["variance_amount"]), rate_text,
                "", lines_text, v["budget_version"] or "", " ".join(v["flags"]), basis,
            ])


def main(argv: list[str] | None = None) -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")

    ap = argparse.ArgumentParser(description="基准模拟器：Excel 透视 + 手工回查人工基线流程（task 13）")
    ap.add_argument("--detail", required=True, help="成本明细 CSV 路径（与产品同一份输入）")
    ap.add_argument("--budget", required=True, help="预算表 xlsx 路径（与产品同一份输入）")
    ap.add_argument("--out", required=True, help="产物输出目录（baseline_verdicts.csv / baseline_stats.json）")
    args = ap.parse_args(argv)

    if not os.path.isfile(args.detail):
        print(f"[baseline][FAIL] 明细文件不存在：{args.detail}", file=sys.stderr)
        return 2
    if not os.path.isfile(args.budget):
        print(f"[baseline][FAIL] 预算文件不存在：{args.budget}", file=sys.stderr)
        return 2
    os.makedirs(args.out, exist_ok=True)

    t_start = time.perf_counter()
    try:
        detail = read_detail_csv(args.detail)
        budget = read_budget_xlsx(args.budget)
        result = pivot_and_judge(detail, budget)
    except ValueError as exc:
        print(f"[baseline][FAIL] {exc}", file=sys.stderr)
        return 1
    t_total = time.perf_counter() - t_start

    write_verdicts_csv(result["verdicts"], os.path.join(args.out, "baseline_verdicts.csv"))

    q_reasons: dict[str, int] = {}
    for q in detail["quarantine"]:
        head = q["reason"].split("：")[0].split("（")[0]
        q_reasons[head] = q_reasons.get(head, 0) + 1

    stats = {
        "generator": "baseline_pivot.py",
        "note": "人工基线模拟（Excel 透视 + 手工回查），非产品；evidence_handles 为空属预期",
        "inputs": {"detail": os.path.abspath(args.detail), "budget": os.path.abspath(args.budget)},
        "encoding": detail["encoding"],
        "header_line_no": detail["header_line_no"],
        "detail_rows_valid": len(detail["rows"]),
        "detail_rows_quarantined": len(detail["quarantine"]),
        "quarantine_reasons": q_reasons,
        "duplicate_rows": detail["duplicate_rows"],
        "budget_rows": len(budget["rows"]),
        "pivot_cells": result["cells"],
        "unmatched_cells": result["unmatched"],
        "not_comparable_cells": result["not_comparable"],
        "verdicts_total": len(result["verdicts"]),
        "verdicts_named": len(result["named"]),
        "version_pref_hit": result["version_pref_hit"],
        "version_fallback": result["version_fallback"],
        "timings_ms": {
            **{f"detail_{k}": v for k, v in detail["timings_ms"].items()},
            **budget["timings_ms"],
            **{f"judge_{k}": v for k, v in result["timings_ms"].items()},
            "total": round(t_total * 1000, 1),
        },
    }
    stats_path = os.path.join(args.out, "baseline_stats.json")
    with open(stats_path, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(stats, fh, ensure_ascii=False, indent=2)
        fh.write("\n")

    print(
        f"[baseline] 编码={detail['encoding']} 列名行=第{detail['header_line_no']}行 "
        f"有效={len(detail['rows'])}行 隔离={len(detail['quarantine'])}行（重复 {detail['duplicate_rows']}） "
        f"预算={len(budget['rows'])}行 透视={result['cells']}格 "
        f"候选={len(result['verdicts'])}条（点名 {len(result['named'])}） "
        f"耗时={stats['timings_ms']['total']}ms"
    )
    print(f"[baseline] 产物：{os.path.join(args.out, 'baseline_verdicts.csv')} | {stats_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())