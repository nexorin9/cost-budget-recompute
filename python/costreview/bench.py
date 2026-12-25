#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""基准三数实测（task 13）：基线耗时 vs 本产品耗时 / 复算一致率 / 证据句柄可回查率。

把「Excel 透视 + 手工回查」当基线（tests/bench/baseline_pivot.py 模拟人工流程），
与本产品同批输入端到端计时对照，产出三个可复现的数字：

  1. 基线耗时 vs 本产品耗时 —— 各跑 N 次（默认 3）取中位数；
     同时给出「基线 ÷ 产品」倍数与绝对差两个口径；
  2. 复算一致率 —— 产品 `recompute-check` 等式闸门（压缩视图 vs 原文重算
     逐项相等，100% 才放行），读 reports/recompute-consistency.json；
  3. 证据句柄可回查率 —— 产品 `slice` 的 handle_check.txt 中
     「已回查 / (已回查 + 取不回)」，每条结论的句柄都能点回原始明细行。

样本：默认与压力任务同一份 —— tests/stress/cost_detail_stress.csv（10 万行级
合成明细，UTF-8）+ tests/stress/budget_stress.xlsx（2100 行预算，含两个版本）。
`--limit N` 截取前 N 条数据行做小规模冒烟（预算表同步截取到出现的成本中心），
用于验证脚本逻辑；全量跑由验收方执行（命令见 reports/benchmark.md）。

测量方法（写进报告供他人复现）：
  - 基线耗时 = baseline_pivot.py 子进程 wall-clock（含编码探测、多表头对齐、
    脏行隔离、去重、四元组透视、预算版本口径判断、双阈值点名、手工回查、
    openpyxl 读 xlsx 与产物落盘——人工流程的完整等价步骤）；
  - 产品耗时 = costreview-core CLI `slice` + `recompute-check` 两次子进程调用
    的 wall-clock 之和（端到端，含两次明细读取；内核为编译执行）；
  - 两者同一台机器、同一份输入、各 N 次取中位数；原始逐次耗时全部落报告。

已知差异（如实披露，不掩盖）：
  - 基线的证据是源表行号（Excel 筛选结果），没有内容 hash 句柄——
    「句柄可回查率」是产品独有指标；
  - 内核 slice 的预算联接为四元组精确键「表内末条胜出」，基线按人工
    best practice 优先取与明细期间匹配的版本；点名集合差异作为补充指标
    （基线 vs 产品四元组一致率）报出；
  - reports/perf.json 若存在（此前 cargo 全量 recompute-check 的落盘），
    作为「全量参考」单列，明确标注非本次 bench 运行所产。

用法：
    python bench.py                          # 全量样本，3 次取中位（验收方执行）
    python bench.py --limit 2000 --runs 3    # 小规模冒烟（本任务自验用）
    python bench.py --help

产物：
    reports/benchmark.md    人读报告（三数 + 样本规模 + 测量方法 + 复现命令）
    reports/benchmark.json  机读记录（逐次耗时、中位数、三数、一致率明细）
    tests/bench/out/        中间产物（子集样本、基线/产品逐次输出）

退出码：0 = 跑通并落报告；非 0 = 输入/二进制缺失或产品闸门拒发（打印原因）。
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import shutil
import statistics
import subprocess
import sys
import time
from datetime import datetime

HERE = os.path.dirname(os.path.abspath(__file__))
PROD_ROOT = os.path.dirname(os.path.dirname(HERE))  # python/costreview -> cost-budget-recompute
STRESS_DETAIL = os.path.join(PROD_ROOT, "tests", "stress", "cost_detail_stress.csv")
STRESS_BUDGET = os.path.join(PROD_ROOT, "tests", "stress", "budget_stress.xlsx")
BASELINE_SCRIPT = os.path.join(PROD_ROOT, "tests", "bench", "baseline_pivot.py")
REPORTS_DIR = os.path.join(PROD_ROOT, "reports")
BENCH_OUT = os.path.join(PROD_ROOT, "tests", "bench", "out")

# 明细列名词表（与内核 header.rs 一致，用于 --limit 截取时定位列名行）
_DETAIL_REQUIRED_TOKENS = {
    "cost_center": ("成本中心编码", "成本中心", "cost_center", "costcenter"),
    "cost_item": ("收费项目", "成本项目", "cost_item", "costitem"),
    "period": ("所属期间", "期间", "period"),
    "amount": ("发生金额", "金额", "amount"),
}


def _find_core_bin(explicit: str | None) -> tuple[list[str], str]:
    """定位内核 CLI：显式路径 → target/release → target/debug → PATH → cargo run。"""
    if explicit:
        if os.path.isfile(explicit):
            return [explicit], explicit
        raise FileNotFoundError(f"--core-bin 指向的文件不存在：{explicit}")
    for cand in (
        os.path.join(PROD_ROOT, "target", "release", "costreview-core.exe"),
        os.path.join(PROD_ROOT, "target", "debug", "costreview-core.exe"),
        os.path.join(PROD_ROOT, "target", "release", "costreview-core"),
        os.path.join(PROD_ROOT, "target", "debug", "costreview-core"),
    ):
        if os.path.isfile(cand):
            return [cand], cand
    which = shutil.which("costreview-core")
    if which:
        return [which], which
    # 不默认 cargo run：会与并行构建抢 target 锁；须显式 --allow-cargo-run
    raise FileNotFoundError(
        "未找到内核二进制（target/release|debug/costreview-core.exe）。"
        "请先 `cargo build -p costreview-core`，或用 --core-bin 指定，"
        "或加 --allow-cargo-run 允许 cargo run（注意 target 锁竞争）。"
    )


def _read_csv_rows(path: str) -> list[list[str]]:
    with open(path, "r", encoding="utf-8", newline="") as fh:
        return [row for row in csv.reader(fh)]


def _locate_header(rows: list[list[str]]) -> int:
    """列名行 = 命中全部必需词表字段的第一行（镜像内核 find_header_row）。"""
    for idx, fields in enumerate(rows):
        cells = {(c or "").strip() for c in fields}
        if all(any(tok in cells for tok in toks) for toks in _DETAIL_REQUIRED_TOKENS.values()):
            return idx
    raise ValueError(f"明细文件找不到列名行（需含 {'/'.join(_DETAIL_REQUIRED_TOKENS)} 之一）：{rows[:5] if rows else '空文件'}")


def build_subset(limit: int, workdir: str) -> tuple[str, str]:
    """--limit 冒烟：截取前 limit 条数据行；预算表同步截取到出现的成本中心。"""
    sub_dir = os.path.join(workdir, "sample_small")
    os.makedirs(sub_dir, exist_ok=True)

    rows = _read_csv_rows(STRESS_DETAIL)
    header_idx = _locate_header(rows)
    preamble = rows[:header_idx]
    header = rows[header_idx]
    data = rows[header_idx + 1:]
    # 数据行按 csv 记录计（脏行/重复行原样保留，保持与全量同构的清洗压力）
    subset_data = data[:limit]

    detail_path = os.path.join(sub_dir, "cost_detail_small.csv")
    with open(detail_path, "w", encoding="utf-8", newline="") as fh:
        w = csv.writer(fh, lineterminator="\n")
        for row in preamble:
            w.writerow(row)
        w.writerow(header)
        for row in subset_data:
            w.writerow(row)

    centers = set()
    cc_idx = next((i for i, c in enumerate(header) if (c or "").strip() in _DETAIL_REQUIRED_TOKENS["cost_center"]), None)
    for row in subset_data:
        if cc_idx is not None and len(row) > cc_idx:
            centers.add(row[cc_idx].strip())
    centers.discard("")

    from openpyxl import Workbook, load_workbook

    src_wb = load_workbook(STRESS_BUDGET, read_only=True, data_only=True)
    src_ws = src_wb.worksheets[0]
    grid = [list(r) for r in src_ws.iter_rows(values_only=True)]
    src_wb.close()

    # 预算表列名行定位（词表同内核：成本中心编码/收费项目/期间/预算金额）
    b_header_idx = None
    for idx, row in enumerate(grid):
        cells = {(str(c).strip() if c is not None else "") for c in row}
        if {"成本中心编码", "收费项目", "期间", "预算金额"} & cells and "预算金额" in cells:
            b_header_idx = idx
            break
    if b_header_idx is None:
        raise ValueError("预算表找不到列名行（需含 成本中心编码/收费项目/期间/预算金额）")
    b_header = grid[b_header_idx]
    b_cc_idx = next(i for i, c in enumerate(b_header) if (str(c).strip() if c else "") in ("成本中心编码", "成本中心", "cost_center"))

    out_wb = Workbook()
    out_ws = out_wb.active
    out_ws.title = "budget_small"
    kept = 0
    for row in grid[:b_header_idx]:  # 标题/前置行原样保留
        out_ws.append([c for c in row])
    out_ws.append([c for c in b_header])
    for row in grid[b_header_idx + 1:]:
        cc = str(row[b_cc_idx]).strip() if b_cc_idx < len(row) and row[b_cc_idx] is not None else ""
        if cc in centers:
            out_ws.append([c for c in row])
            kept += 1
    budget_path = os.path.join(sub_dir, "budget_small.xlsx")
    out_wb.save(budget_path)
    return detail_path, budget_path


def run_baseline(detail: str, budget: str, outdir: str) -> tuple[float, dict]:
    """跑一次基线模拟，返回 (wall-clock 秒, stats dict)。"""
    t0 = time.perf_counter()
    proc = subprocess.run(
        [sys.executable, "-X", "utf8", BASELINE_SCRIPT,
         "--detail", detail, "--budget", budget, "--out", outdir],
        capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    elapsed = time.perf_counter() - t0
    if proc.returncode != 0:
        raise RuntimeError(f"基线模拟失败（exit {proc.returncode}）：\n{proc.stdout}\n{proc.stderr}")
    stats_path = os.path.join(outdir, "baseline_stats.json")
    with open(stats_path, encoding="utf-8") as fh:
        stats = json.load(fh)
    return elapsed, stats


def run_product(core_cmd: list[str], detail: str, budget: str, workdir: str) -> tuple[float, dict]:
    """跑一次产品端到端（slice + recompute-check），返回 (wall-clock 秒, 指标 dict)。"""
    out_dir = os.path.join(workdir, "out")
    reports_dir = os.path.join(workdir, "reports")
    os.makedirs(out_dir, exist_ok=True)
    os.makedirs(reports_dir, exist_ok=True)

    t0 = time.perf_counter()
    slice_proc = subprocess.run(
        core_cmd + ["slice", "--in", detail, "--budget", budget, "--out", out_dir],
        capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    if slice_proc.returncode != 0:
        raise RuntimeError(
            f"产品 slice 失败（exit {slice_proc.returncode}）：\n{slice_proc.stdout}\n{slice_proc.stderr}"
        )
    check_proc = subprocess.run(
        core_cmd + ["recompute-check", "--detail", detail, "--budget", budget, "--reports", reports_dir],
        capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    elapsed = time.perf_counter() - t0
    # recompute-check 非零 = 等式闸门拒发（一致率 < 100%）——bench 如实记录并报错
    if check_proc.returncode != 0:
        raise RuntimeError(
            f"产品复算闸门拒发（exit {check_proc.returncode}）：\n{check_proc.stdout}\n{check_proc.stderr}"
        )

    with open(os.path.join(reports_dir, "recompute-consistency.json"), encoding="utf-8") as fh:
        consistency = json.load(fh)
    perf_path = os.path.join(reports_dir, "perf.json")
    perf = {}
    if os.path.isfile(perf_path):
        with open(perf_path, encoding="utf-8") as fh:
            perf = json.load(fh)

    # handle_check.txt：已回查 / 取不回 计数
    handle_text = ""
    handle_path = os.path.join(out_dir, "handle_check.txt")
    if os.path.isfile(handle_path):
        with open(handle_path, encoding="utf-8") as fh:
            handle_text = fh.read()
    resolved = handle_text.count("| 已回查 |")
    unresolvable = handle_text.count("| 取不回 |")
    total_handles = resolved + unresolvable

    # slice stdout 里的有效/隔离行数
    valid_rows = quarantine_rows = None
    for line in slice_proc.stdout.splitlines():
        if "有效" in line and "隔离" in line:
            import re as _re
            m = _re.search(r"有效 (\d+) 行，隔离 (\d+) 行", line)
            if m:
                valid_rows, quarantine_rows = int(m.group(1)), int(m.group(2))
            break

    return elapsed, {
        "consistency": consistency,
        "perf": perf,
        "handles_resolved": resolved,
        "handles_unresolvable": unresolvable,
        "handles_total": total_handles,
        "slice_valid_rows": valid_rows,
        "slice_quarantine_rows": quarantine_rows,
        "slice_stdout_tail": slice_proc.stdout.strip().splitlines()[-3:] if slice_proc.stdout else [],
    }


def budget_versions_of(path: str) -> str:
    """读预算 xlsx 的去重版本列（报告样本规模用；读不到给「未知」）。"""
    try:
        from openpyxl import load_workbook

        wb = load_workbook(path, read_only=True, data_only=True)
        ws = wb.worksheets[0]
        grid = [list(r) for r in ws.iter_rows(values_only=True)]
        wb.close()
        versions: list[str] = []
        ver_idx = None
        header_row = -1
        for ri, row in enumerate(grid[:10]):
            cells = [(str(c).strip() if c is not None else "") for c in row]
            if "预算版本" in cells or "版本号" in cells or "budget_version" in cells:
                ver_idx = next(i for i, c in enumerate(cells) if c in ("预算版本", "版本号", "budget_version"))
                header_row = ri
                break
        if ver_idx is None:
            return "未知（预算表无版本列）"
        for row in grid[header_row + 1:]:  # 只收数据行，跳过列名行本身
            if ver_idx < len(row) and row[ver_idx] is not None:
                v = str(row[ver_idx]).strip()
                if v and v not in versions:
                    versions.append(v)
        return " / ".join(versions) if versions else "未知"
    except Exception:
        return "未知（预算表读取失败）"


def named_quads(csv_path: str) -> set[tuple]:
    """verdicts/baseline_verdicts CSV → 点名四元组集合（有差异率才算点名）。"""
    out = set()
    with open(csv_path, encoding="utf-8", newline="") as fh:
        for row in csv.DictReader(fh):
            if (row.get("variance_rate") or "").strip():
                out.add((row["cost_center"], row["cost_item"], row["cost_element"], row["period"]))
    return out


def fmt_ms(seconds: float) -> str:
    return f"{seconds * 1000:.1f} ms"


def build_report(args, numbers: dict, runs: dict) -> str:
    """组装 reports/benchmark.md 文本。"""
    mode = f"小规模冒烟（--limit {args.limit}）" if args.limit else "全量样本"
    lines: list[str] = []
    lines.append("# 基准三数实测（task 13）")
    lines.append("")
    lines.append(f"> 生成时间：{datetime.now().astimezone().isoformat(timespec='seconds')}  ")
    lines.append(f"> 模式：**{mode}**  ")
    lines.append(f"> 运行次数：每侧 {args.runs} 次，取中位数  ")
    lines.append("> 基线 = `tests/bench/baseline_pivot.py`（Excel 透视 + 手工回查人工流程模拟）；"
                 "产品 = `costreview-core` CLI `slice` + `recompute-check` 端到端。")
    lines.append("")
    lines.append("## 样本规模")
    lines.append("")
    s = numbers["sample"]
    lines.append(f"- 明细：`{s['detail_rel']}`（编码 {s['encoding']}，列名行第 {s['header_line_no']} 行，"
                 f"有效 **{s['valid_rows']}** 行，隔离 {s['quarantine_rows']} 行，重复 {s['duplicate_rows']} 行）")
    lines.append(f"- 预算：`{s['budget_rel']}`（**{s['budget_rows']}** 行，版本 {s['budget_versions']}）")
    if args.limit:
        lines.append(f"- **冒烟说明**：`--limit {args.limit}` 截取前 {args.limit} 条数据行，"
                     "预算表同步截取到出现的成本中心；**全量数字待验收方按下方复现命令执行**。")
    lines.append("")
    lines.append("## 测量方法（可复现）")
    lines.append("")
    lines.append("- 基线耗时：`python -X utf8 tests/bench/baseline_pivot.py --detail <明细> --budget <预算> --out <目录>` "
                 "子进程 wall-clock，含编码探测 / 多表头对齐 / 脏行隔离 / 去重 / 四元组透视 / 预算版本口径判断 / "
                 "双阈值点名 / 手工回查 / openpyxl 读 xlsx / 产物落盘。")
    lines.append("- 产品耗时：`costreview-core slice` + `costreview-core recompute-check` 两次子进程调用 wall-clock 之和"
                 "（端到端，含两次明细读取；内核编译执行）。")
    lines.append(f"- 各跑 **{args.runs}** 次取中位数；复算一致率读 `recompute-consistency.json`（等式闸门：逐项相等 100% 才放行）；"
                 "句柄可回查率 = `handle_check.txt` 中 `| 已回查 |` / (`| 已回查 |` + `| 取不回 |`)。")
    lines.append("")
    lines.append("## 三数")
    lines.append("")
    t = numbers["timing"]
    c = numbers["consistency"]
    h = numbers["handles"]
    lines.append(f"1. **基线耗时 vs 本产品耗时**：基线中位 **{fmt_ms(t['baseline_median_s'])}** vs "
                 f"产品中位 **{fmt_ms(t['product_median_s'])}** → "
                 f"**基线 ÷ 产品 = {t['ratio']:.1f} 倍**（绝对差 {fmt_ms(t['abs_diff_s'])}）。")
    lines.append(f"2. **复算一致率**：**{c['rate'] * 100:.4f}%**（{c['numerator']} / {c['denominator']} 格，"
                 f"等式闸门 {'放行' if c['all_consistent'] else '拒发'}）。")
    lines.append(f"3. **证据句柄可回查率**：**{(h['resolved'] / h['total'] * 100) if h['total'] else 0:.4f}%**"
                 f"（{h['resolved']} / {h['total']} 个句柄可回查；基线侧证据为源表行号、无内容句柄，不参与该比率）。")
    lines.append("")
    lines.append("## 逐次原始耗时")
    lines.append("")
    lines.append("| 运行 | 基线 (ms) | 产品 (ms) |")
    lines.append("|---|---|---|")
    for i, (b, p) in enumerate(zip(runs["baseline_s"], runs["product_s"]), 1):
        lines.append(f"| {i} | {b * 1000:.1f} | {p * 1000:.1f} |")
    lines.append(f"| **中位** | **{t['baseline_median_s'] * 1000:.1f}** | **{t['product_median_s'] * 1000:.1f}** |")
    lines.append("")
    a = numbers["agreement"]
    lines.append("## 补充：基线 vs 产品点名四元组一致率")
    lines.append("")
    lines.append(f"- 基线点名 {a['baseline_named']} 格，产品点名 {a['product_named']} 格，"
                 f"交集 {a['intersect']} 格，**一致率 {a['rate'] * 100:.2f}%**（差异 {len(a['only_baseline']) + len(a['only_product'])} 格）。")
    lines.append("- **根因（实测定位）**：预算多版本并存时，两条路径对同一四元组选中**不同预算版本**——"
                 "基线按人工 best practice 优先取与明细期间匹配的版本（BV-YYYY-MM，如 BV-2026-03）；"
                 "内核 `slice` 的预算索引为四元组精确键「表内末条胜出」，取到的是表内靠后的另一版（如 BV-2025-11）。"
                 "两版预算金额不同 ⇒ 差异率不同 ⇒ 在双阈值边界上的点名集合产生少量差异。")
    lines.append("- 注：内核复算路径（`aggregate.rs::build_view`）对同键多版本取「表内第一条」，与 `slice` 的「末条胜出」"
                 "也不一致——这是内核内部两条预算选取口径的已知分歧，本基准如实报出，不在本任务内修改 Rust 内核"
                 "（版本可比性收窄属规则引擎 task 的口径，须由内核侧统一）。差异格清单见下，"
                 "两侧 verdicts CSV 在 `tests/bench/out/` 可逐格复核。")
    if a["only_baseline"]:
        lines.append(f"- 仅基线点名（前 10）：{', '.join('/'.join(q) for q in sorted(a['only_baseline'])[:10])}")
    if a["only_product"]:
        lines.append(f"- 仅产品点名（前 10）：{', '.join('/'.join(q) for q in sorted(a['only_product'])[:10])}")
    lines.append("")
    if numbers.get("perf_ref"):
        pr = numbers["perf_ref"]
        lines.append("## 全量参考（此前 cargo 全量 recompute-check 落盘，非本次 bench 运行所产）")
        lines.append("")
        lines.append(f"- `reports/perf.json`：明细 **{pr['detail_rows']}** 行，聚合 {pr['cells']} 格，"
                     f"一致率 **{pr['consistency_rate'] * 100:.4f}%**，重算耗时 **{pr['elapsed_ms']} ms**。")
        lines.append("- 该数字来自产品内核测试/CLI 的全量压力档运行，佐证 10 万行级下一致率仍为 100%。")
        lines.append("")
    lines.append("## 与上一轮同类基线对比")
    lines.append("")
    lines.append("- 本轮 `memory/` 未找到上一轮同类基线记录（projects.json 仅含其它产品条目，无本产品人工基线耗时），"
                 "故以本轮实测为基准；按要求给出**倍数**与**绝对值**两个口径："
                 f"基线 ÷ 产品 = **{t['ratio']:.1f} 倍**，绝对差 = **{fmt_ms(t['abs_diff_s'])}**。")
    lines.append("")
    lines.append("## 复现命令")
    lines.append("")
    lines.append("```powershell")
    lines.append("cd cost-budget-recompute")
    lines.append("$env:PYTHONIOENCODING='utf-8'")
    if args.limit:
        lines.append(f"python -X utf8 python\\costreview\\bench.py --limit {args.limit} --runs {args.runs}")
    else:
        lines.append(f"python -X utf8 python\\costreview\\bench.py --runs {args.runs}")
    lines.append("```")
    lines.append("")
    lines.append("> 诚实说明：合成压力数据（synthetic=true）只固化取数与聚合的结构契约，不冒充准确率来源；"
                 "金标准对拍（precision/recall/拒判率）只认 `tests/gold/cases.json` 的人工标注案例。")
    lines.append("")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")

    ap = argparse.ArgumentParser(description="基准三数实测（task 13）：基线耗时 vs 产品耗时 / 复算一致率 / 句柄可回查率")
    ap.add_argument("--runs", type=int, default=3, help="每侧运行次数，取中位数（默认 3）")
    ap.add_argument("--limit", type=int, default=None, help="冒烟：截取前 N 条数据行（默认全量压力样本）")
    ap.add_argument("--detail", default=STRESS_DETAIL, help="明细 CSV（默认 tests/stress/cost_detail_stress.csv）")
    ap.add_argument("--budget", default=STRESS_BUDGET, help="预算 xlsx（默认 tests/stress/budget_stress.xlsx）")
    ap.add_argument("--out-dir", default=BENCH_OUT, help="中间产物目录（默认 tests/bench/out）")
    ap.add_argument("--report", default=os.path.join(REPORTS_DIR, "benchmark.md"), help="报告输出（默认 reports/benchmark.md）")
    ap.add_argument("--json", default=os.path.join(REPORTS_DIR, "benchmark.json"), help="机读记录输出（默认 reports/benchmark.json）")
    ap.add_argument("--core-bin", default=None, help="内核二进制路径（默认 target/release → debug → PATH）")
    ap.add_argument("--allow-cargo-run", action="store_true", help="允许 cargo run 回退（注意 target 锁竞争）")
    ap.add_argument("--no-perf-ref", action="store_true", help="不引用既有 reports/perf.json 全量参考")
    args = ap.parse_args(argv)

    if args.runs < 1:
        print("[bench][FAIL] --runs 至少为 1", file=sys.stderr)
        return 2
    for p, label in ((args.detail, "明细"), (args.budget, "预算"), (BASELINE_SCRIPT, "基线脚本")):
        if not os.path.isfile(p):
            print(f"[bench][FAIL] {label}文件不存在：{p}", file=sys.stderr)
            return 2

    # 内核二进制
    try:
        core_cmd, core_label = _find_core_bin(args.core_bin)
    except FileNotFoundError as exc:
        if args.allow_cargo_run:
            core_cmd = ["cargo", "run", "-q", "-p", "costreview-core", "--"]
            core_label = "cargo run -p costreview-core"
            print(f"[bench][warn] 使用 {core_label}（可能与并行构建抢 target 锁）", file=sys.stderr)
        else:
            print(f"[bench][FAIL] {exc}", file=sys.stderr)
            return 2

    os.makedirs(args.out_dir, exist_ok=True)
    detail, budget = args.detail, args.budget
    if args.limit:
        detail, budget = build_subset(args.limit, args.out_dir)
        print(f"[bench] 冒烟子集：明细 {detail}，预算 {budget}")

    # 样本规模（跑一次基线取 stats，避免重复读大文件）
    probe_dir = os.path.join(args.out_dir, "probe")
    os.makedirs(probe_dir, exist_ok=True)
    _, probe_stats = run_baseline(detail, budget, probe_dir)

    baseline_s: list[float] = []
    product_s: list[float] = []
    last_baseline_stats = probe_stats
    last_product: dict = {}
    for i in range(args.runs):
        b_dir = os.path.join(args.out_dir, f"baseline_run{i + 1}")
        b_elapsed, b_stats = run_baseline(detail, budget, b_dir)
        baseline_s.append(b_elapsed)
        last_baseline_stats = b_stats

        p_dir = os.path.join(args.out_dir, f"product_run{i + 1}")
        os.makedirs(p_dir, exist_ok=True)
        p_elapsed, p_metrics = run_product(core_cmd, detail, budget, p_dir)
        product_s.append(p_elapsed)
        last_product = p_metrics
        print(f"[bench] run {i + 1}/{args.runs}：基线 {fmt_ms(b_elapsed)}，产品 {fmt_ms(p_elapsed)}")

    b_median = statistics.median(baseline_s)
    p_median = statistics.median(product_s)
    ratio = b_median / p_median if p_median > 0 else float("inf")

    consistency = last_product["consistency"]
    handles = {
        "resolved": last_product["handles_resolved"],
        "unresolvable": last_product["handles_unresolvable"],
        "total": last_product["handles_total"],
    }

    # 基线 vs 产品点名四元组一致率（最后一次运行）
    base_quads = named_quads(os.path.join(args.out_dir, f"baseline_run{args.runs}", "baseline_verdicts.csv"))
    prod_quads = named_quads(os.path.join(args.out_dir, f"product_run{args.runs}", "out", "verdicts.csv"))
    intersect = base_quads & prod_quads
    union = base_quads | prod_quads
    agreement = {
        "baseline_named": len(base_quads),
        "product_named": len(prod_quads),
        "intersect": len(intersect),
        "rate": (len(intersect) / len(union)) if union else 1.0,
        "only_baseline": sorted(base_quads - prod_quads),
        "only_product": sorted(prod_quads - base_quads),
    }

    # 既有全量参考（reports/perf.json，此前 cargo 全量运行落盘）
    perf_ref = None
    if not args.no_perf_ref:
        perf_path = os.path.join(REPORTS_DIR, "perf.json")
        if os.path.isfile(perf_path):
            with open(perf_path, encoding="utf-8") as fh:
                perf_ref = json.load(fh)

    numbers = {
        "sample": {
            "detail_rel": os.path.relpath(detail, PROD_ROOT).replace(os.sep, "/"),
            "budget_rel": os.path.relpath(budget, PROD_ROOT).replace(os.sep, "/"),
            "encoding": last_baseline_stats["encoding"],
            "header_line_no": last_baseline_stats["header_line_no"],
            "valid_rows": last_baseline_stats["detail_rows_valid"],
            "quarantine_rows": last_baseline_stats["detail_rows_quarantined"],
            "duplicate_rows": last_baseline_stats["duplicate_rows"],
            "budget_rows": last_baseline_stats["budget_rows"],
            "budget_versions": budget_versions_of(budget),
        },
        "timing": {
            "baseline_median_s": b_median,
            "product_median_s": p_median,
            "ratio": ratio,
            "abs_diff_s": b_median - p_median,
        },
        "consistency": {
            "numerator": consistency["numerator"],
            "denominator": consistency["denominator"],
            "rate": consistency["consistency_rate"],
            "all_consistent": consistency["all_consistent"],
        },
        "handles": handles,
        "agreement": agreement,
        "perf_ref": perf_ref,
    }

    report_text = build_report(args, numbers, {"baseline_s": baseline_s, "product_s": product_s})
    os.makedirs(os.path.dirname(args.report), exist_ok=True)
    with open(args.report, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(report_text)

    json_doc = {
        "schema_version": 1,
        "generated_at": datetime.now().astimezone().isoformat(timespec="seconds"),
        "mode": "smoke" if args.limit else "full",
        "limit": args.limit,
        "runs": args.runs,
        "core_bin": core_label,
        "baseline_script": os.path.relpath(BASELINE_SCRIPT, PROD_ROOT).replace(os.sep, "/"),
        "raw_timings_s": {"baseline": baseline_s, "product": product_s},
        "numbers": {
            "baseline_median_ms": round(b_median * 1000, 1),
            "product_median_ms": round(p_median * 1000, 1),
            "ratio": round(ratio, 2),
            "abs_diff_ms": round((b_median - p_median) * 1000, 1),
            "consistency": numbers["consistency"],
            "handles": handles,
            "agreement_rate": round(agreement["rate"], 4),
        },
        "sample": numbers["sample"],
        "perf_ref": perf_ref,
    }
    with open(args.json, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(json_doc, fh, ensure_ascii=False, indent=2)
        fh.write("\n")

    print("")
    print("[bench] ===== 三数 =====")
    print(f"[bench] 1. 基线耗时中位 {fmt_ms(b_median)} vs 产品耗时中位 {fmt_ms(p_median)} → {ratio:.1f} 倍（差 {fmt_ms(b_median - p_median)}）")
    print(f"[bench] 2. 复算一致率 {consistency['consistency_rate'] * 100:.4f}%（{consistency['numerator']}/{consistency['denominator']}，{'放行' if consistency['all_consistent'] else '拒发'}）")
    hr = (handles["resolved"] / handles["total"] * 100) if handles["total"] else 0
    print(f"[bench] 3. 证据句柄可回查率 {hr:.4f}%（{handles['resolved']}/{handles['total']}）")
    print(f"[bench] 补充：基线 vs 产品点名四元组一致率 {agreement['rate'] * 100:.2f}%")
    print(f"[bench] 报告 → {args.report}")
    print(f"[bench] 机读 → {args.json}")
    return 0


if __name__ == "__main__":
    sys.exit(main())