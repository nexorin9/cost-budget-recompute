#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""运维 CLI（task 45）：`python -m costreview.cli doctor / run / replay`。

形态参照既有开源运维工具的参考实现（click 组 + 子命令 + --help 约定 +
非零退出码），落到本产品三个运维命令：

- **doctor**  上线前体检：配置文件 / cost-inbox 投递目录 / 本机 SQLite 可写 /
  出站凭据位是否存在（**只报存在与否，绝不打印值**）/ 模型端点可达性（超时可控）。
  缺项给可操作指引（缺哪个环境变量、怎么设、在哪设），任一缺项退出码非 0。
- **run**     手动起批：对 cost-inbox/ 的批次材料（或显式 --detail/--budget）
  调内核 CLI `slice` + `recompute-check`，打印处理条数 / 失败条数 / 复算一致率，
  批次与结论、证据句柄落本机台账（data/ledger.db，表结构与内核 audit.rs 迁移一致）。
- **replay**  按批次号重放：从台账打印该批结论与证据句柄，并用记录的输入重跑
  `slice` 比对 verdicts.csv 摘要——**输出 == 原始** 才算重放一致（排障与审计复现）。

凭据只从环境变量读（FIN_BUDGET_BASE_URL / FIN_BUDGET_TOKEN / OPENAI_BASE_URL /
OPENAI_API_KEY / OPENAI_MODEL），与内核 submit.rs / modelgw.rs 同口径；无硬编码。

退出码约定（写进各命令 --help）：
- doctor：0 = 全部通过；1 = 存在缺项（逐项指引）；
- run：0 = 全部批次过闸；1 = 有批次失败/拒发/归组错误；2 = 环境错误（二进制缺失等）；
- replay：0 = 重放一致（或仅台账记录）；1 = 重放输出与原始不一致。

用法示例：
    cd cost-budget-recompute\\python
    python -m costreview.cli doctor
    python -m costreview.cli run --detail ..\\tests\\samples\\cost_detail_2026-03.csv --budget ..\\tests\\samples\\budget_2026-03.xlsx
    python -m costreview.cli replay --list
    python -m costreview.cli replay manual-20260301-120000
"""

from __future__ import annotations

import csv
import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import time
from datetime import datetime

import click

__version__ = "0.1.0"

HERE = os.path.dirname(os.path.abspath(__file__))
PROD_ROOT = os.path.dirname(os.path.dirname(HERE))  # python/costreview -> cost-budget-recompute

CONFIG_PATH = os.path.join(PROD_ROOT, "config", "pipeline.toml")
INBOX_DIR = os.path.join(PROD_ROOT, "cost-inbox")
DATA_DIR = os.path.join(PROD_ROOT, "data")
LEDGER_PATH = os.path.join(DATA_DIR, "ledger.db")
BATCHES_ROOT = os.path.join(DATA_DIR, "batches")

# 凭据位（与内核 submit.rs / modelgw.rs 的 from_env 一致）；doctor 只报存在与否
CREDENTIAL_SLOTS = [
    ("FIN_BUDGET_BASE_URL", "提交回执端点基址", "crates/costreview-core/src/submit.rs（SubmitConfig::from_env）"),
    ("FIN_BUDGET_TOKEN", "提交回执 Bearer 令牌", "crates/costreview-core/src/submit.rs（SubmitConfig::from_env）"),
    ("OPENAI_BASE_URL", "模型服务端点（OpenAI-compatible）", "crates/costreview-core/src/modelgw.rs（ModelGatewayConfig::from_env）"),
    ("OPENAI_API_KEY", "模型服务密钥", "crates/costreview-core/src/modelgw.rs（ModelGatewayConfig::from_env）"),
    ("OPENAI_MODEL", "模型名", "crates/costreview-core/src/modelgw.rs（ModelGatewayConfig::from_env）"),
]

# 台账迁移：与 crates/costreview-core/src/audit.rs 的 MIGRATION 同表结构
# （幂等 CREATE TABLE IF NOT EXISTS；Python 侧 sqlite3 执行，金额以 TEXT 存保精度）。
MIGRATION_SQL = """
CREATE TABLE IF NOT EXISTS batches (
    batch_ref TEXT PRIMARY KEY,
    content_hash TEXT NOT NULL,
    cost_center TEXT,
    period TEXT,
    state TEXT NOT NULL,
    created_unix INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS conclusions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_ref TEXT NOT NULL,
    item_id TEXT NOT NULL,
    cost_item TEXT NOT NULL,
    cost_element TEXT,
    amount TEXT NOT NULL,
    budget_amount TEXT,
    variance_rate TEXT,
    verdict TEXT NOT NULL,
    basis_ref TEXT,
    summary_ref TEXT
);
CREATE TABLE IF NOT EXISTS handle_map (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    conclusion_id INTEGER NOT NULL,
    handle TEXT NOT NULL,
    source_line_no INTEGER
);
CREATE TABLE IF NOT EXISTS source_rows (
    handle TEXT PRIMARY KEY,
    source_ref TEXT NOT NULL,
    line_no INTEGER NOT NULL,
    raw_hash TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS call_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_ref TEXT,
    request_id TEXT NOT NULL,
    model TEXT,
    base_url_host TEXT,
    tokens_in INTEGER,
    tokens_out INTEGER,
    latency_ms INTEGER,
    schema_valid INTEGER,
    degraded INTEGER,
    rejected_count INTEGER
);
CREATE TABLE IF NOT EXISTS receipts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_ref TEXT NOT NULL,
    receipt_no TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    status INTEGER NOT NULL,
    submitted_unix INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS check_records (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_ref TEXT NOT NULL,
    item_id TEXT NOT NULL,
    checked_by TEXT NOT NULL,
    checked_unix INTEGER NOT NULL,
    action TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS config_changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    config_key TEXT NOT NULL,
    old_value TEXT NOT NULL,
    new_value TEXT NOT NULL,
    operator TEXT NOT NULL,
    changed_unix INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS batch_transitions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_ref TEXT NOT NULL,
    from_state TEXT NOT NULL,
    to_state TEXT NOT NULL,
    operator TEXT NOT NULL,
    reason TEXT NOT NULL,
    changed_unix INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_handle_map_conclusion ON handle_map(conclusion_id);
CREATE INDEX IF NOT EXISTS idx_handle_map_handle ON handle_map(handle);
CREATE INDEX IF NOT EXISTS idx_conclusions_batch ON conclusions(batch_ref);
CREATE INDEX IF NOT EXISTS idx_receipts_batch ON receipts(batch_ref);
CREATE INDEX IF NOT EXISTS idx_check_batch ON check_records(batch_ref);
CREATE INDEX IF NOT EXISTS idx_transitions_batch ON batch_transitions(batch_ref);
"""


# ---------------------------------------------------------------------------
# 通用工具
# ---------------------------------------------------------------------------

def _reconfigure_utf8() -> None:
    """控制台编码兜底（与包内其它脚本同约定；GBK 控制台不炸中文输出）。"""
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            try:
                stream.reconfigure(encoding="utf-8", errors="replace")
            except Exception:
                pass


def find_core_bin(explicit: str | None = None) -> tuple[list[str], str]:
    """定位内核 CLI 二进制：显式 → target/release → target/debug → PATH。

    不默认 cargo run：会与并行构建抢 target 锁（构建由主流程负责）。
    """
    if explicit:
        if os.path.isfile(explicit):
            return [explicit], explicit
        raise FileNotFoundError(f"--core-bin 指向的文件不存在：{explicit}")
    for name in ("costreview-core.exe", "costreview-core"):
        for cfg in ("release", "debug"):
            cand = os.path.join(PROD_ROOT, "target", cfg, name)
            if os.path.isfile(cand):
                return [cand], cand
    which = shutil.which("costreview-core")
    if which:
        return [which], which
    raise FileNotFoundError(
        "未找到内核二进制 costreview-core（target/release|debug）。"
        "请先在 cost-budget-recompute 下执行 `cargo build -p costreview-core`，"
        "或用 --core-bin 指定已构建的二进制。"
    )


def sha256_of_files(paths: list[str]) -> str:
    """输入文件内容 hash（批次去重依据；Python 侧 sha256 口径，内核侧 blake3，互不混用）。"""
    h = hashlib.sha256()
    for p in sorted(paths):
        with open(p, "rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 20), b""):
                h.update(chunk)
        h.update(os.path.basename(p).encode("utf-8"))
        h.update(b"\xff")
    return h.hexdigest()


def open_ledger() -> sqlite3.Connection:
    """打开（或创建）本机台账并执行幂等迁移；台账固定在产品根 data/ledger.db（不随 cwd 漂移）。"""
    os.makedirs(DATA_DIR, exist_ok=True)
    conn = sqlite3.connect(LEDGER_PATH)
    conn.executescript(MIGRATION_SQL)
    conn.commit()
    return conn


def read_verdicts(path: str) -> list[dict]:
    with open(path, "r", encoding="utf-8", newline="") as fh:
        return list(csv.DictReader(fh))


# ---------------------------------------------------------------------------
# doctor：上线前体检
# ---------------------------------------------------------------------------

class CheckResult:
    def __init__(self, name: str, status: str, detail: str, guidance: str | None = None):
        self.name = name
        self.status = status  # PASS / FAIL / SKIP
        self.detail = detail
        self.guidance = guidance

    def line(self) -> str:
        mark = {"PASS": "[通过]", "FAIL": "[缺项]", "SKIP": "[跳过]"}[self.status]
        out = f"{mark} {self.name}：{self.detail}"
        if self.guidance:
            out += f"\n        ↳ {self.guidance}"
        return out


def check_config() -> CheckResult:
    name = "配置文件 config/pipeline.toml"
    if not os.path.isfile(CONFIG_PATH):
        return CheckResult(name, "FAIL", f"不存在：{CONFIG_PATH}",
                           "从仓库模板恢复：确认 config/pipeline.toml 入库（门控与压缩链参数，[gate]/[ccr] 两节必需）")
    try:
        with open(CONFIG_PATH, "r", encoding="utf-8") as fh:
            text = fh.read()
    except OSError as exc:
        return CheckResult(name, "FAIL", f"读取失败：{exc}", "检查文件权限")
    if not text.strip():
        return CheckResult(name, "FAIL", "文件为空", "恢复模板内容后重试")
    missing_sections = [s for s in ("gate", "ccr") if not re.search(rf"^\s*\[\s*{s}\s*\]", text, re.M)]
    if missing_sections:
        return CheckResult(name, "FAIL", f"缺少节：{'/'.join(missing_sections)}",
                           "对照模板补齐 [gate]（门控阈值）与 [ccr]（原文库容量/TTL）两节")
    return CheckResult(name, "PASS", f"存在且含 [gate]/[ccr] 节（{len(text)} 字节）")


def check_inbox() -> CheckResult:
    name = "投递目录 cost-inbox/"
    if not os.path.isdir(INBOX_DIR):
        return CheckResult(name, "FAIL", f"不存在：{INBOX_DIR}",
                           f"创建目录：New-Item -ItemType Directory -Path \"{INBOX_DIR}\"；"
                           "然后把批次材料放入（文件名前缀=批次号，明细含 detail/明细、预算含 budget/预算），"
                           "或起批时改用 run --detail <csv> --budget <xlsx> 显式指定")
    if not os.access(INBOX_DIR, os.R_OK | os.W_OK):
        return CheckResult(name, "FAIL", "存在但不可读/不可写", "检查目录权限（icacls）")
    n = sum(1 for e in os.scandir(INBOX_DIR) if e.is_file())
    return CheckResult(name, "PASS", f"存在且可读写（当前 {n} 个文件）")


def check_sqlite_writable() -> CheckResult:
    name = "本机 SQLite 台账可写 data/ledger.db"
    try:
        conn = open_ledger()
    except (OSError, sqlite3.Error) as exc:
        return CheckResult(name, "FAIL", f"打开失败：{exc}", f"检查 {DATA_DIR} 权限与磁盘空间")
    try:
        conn.execute("CREATE TABLE IF NOT EXISTS _doctor_probe (id INTEGER PRIMARY KEY)")
        conn.execute("INSERT INTO _doctor_probe DEFAULT VALUES")
        conn.execute("DELETE FROM _doctor_probe")
        conn.execute("DROP TABLE IF EXISTS _doctor_probe")
        conn.commit()
        n_tables = conn.execute(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'"
        ).fetchone()[0]
        return CheckResult(name, "PASS", f"可写（迁移幂等执行成功，现有 {n_tables} 张表）")
    except sqlite3.Error as exc:
        return CheckResult(name, "FAIL", f"探测写入失败：{exc}", "删除或修复 ledger.db 后重试（台账可重建）")
    finally:
        conn.close()


def check_credentials() -> list[CheckResult]:
    results: list[CheckResult] = []
    for key, purpose, used_by in CREDENTIAL_SLOTS:
        value = os.environ.get(key, "")
        if value.strip():
            results.append(CheckResult(f"凭据位 {key}", "PASS", "已设置（值不打印）", None))
        else:
            results.append(CheckResult(
                f"凭据位 {key}", "FAIL", f"未设置（{purpose}）",
                f"设置：$env:{key}='<值>'（当前会话）或 "
                f"[Environment]::SetEnvironmentVariable('{key}','<值>','User')（持久）；"
                f"使用方：{used_by}"))
    return results


def check_endpoint_probe(timeout_s: float) -> CheckResult:
    name = "模型端点可达性"
    base = os.environ.get("OPENAI_BASE_URL", "").strip()
    if not base:
        return CheckResult(name, "SKIP", "OPENAI_BASE_URL 未设置（见凭据位检查），跳过探测", None)
    import urllib.error
    import urllib.request

    url = base.rstrip("/") + "/models"
    try:
        req = urllib.request.Request(url, method="GET")
        with urllib.request.urlopen(req, timeout=timeout_s) as resp:
            return CheckResult(name, "PASS", f"{base} 可达（HTTP {resp.status}，超时 {timeout_s}s）", None)
    except urllib.error.HTTPError as exc:
        # 服务器有响应（401/403/404 等）＝端点可达；鉴权问题由凭据位检查覆盖
        return CheckResult(name, "PASS", f"{base} 可达（HTTP {exc.code}，超时 {timeout_s}s）", None)
    except (urllib.error.URLError, OSError, ValueError) as exc:
        reason = getattr(exc, "reason", exc)
        return CheckResult(name, "FAIL", f"{base} 不可达（{reason}，超时 {timeout_s}s）",
                           "核对 OPENAI_BASE_URL 地址与内网代理；院内部署常见为本地模型服务，"
                           "确认服务已起且端口正确；可用 doctor --timeout 调大超时重试")


def check_binary() -> CheckResult:
    name = "内核二进制 costreview-core"
    try:
        _, label = find_core_bin()
        return CheckResult(name, "PASS", f"已定位：{os.path.relpath(label, PROD_ROOT)}", None)
    except FileNotFoundError as exc:
        return CheckResult(name, "FAIL", str(exc), None)


# ---------------------------------------------------------------------------
# run：手动起批
# ---------------------------------------------------------------------------

def classify_inbox_file(filename: str) -> str | None:
    """材料形态识别（镜像内核 inbox.rs classify_inbox_file）：detail / budget / variance。"""
    lower = filename.lower()
    if "detail" in lower or "明细" in filename:
        return "detail"
    if "budget" in lower or "预算" in filename:
        return "budget"
    if "variance" in lower or "差异" in filename or "说明" in filename:
        return "variance"
    return None


def batch_ref_from_name(filename: str) -> str:
    """批次号 = 文件名首个 _/-/. 前的前缀（镜像内核 inbox.rs batch_ref_from_name）。"""
    prefix = re.split(r"[_\-\.]", filename)[0]
    return prefix or os.path.splitext(filename)[0]


def assemble_inbox_batches(inbox: str, only_ref: str | None) -> tuple[list[dict], list[str]]:
    """从投递目录归组批次；返回 (批次列表, 归组错误提示列表)。"""
    groups: dict[str, dict[str, list[str]]] = {}
    for entry in sorted(os.scandir(inbox), key=lambda e: e.name):
        if not entry.is_file():
            continue
        form = classify_inbox_file(entry.name)
        if form is None:
            continue
        ref = batch_ref_from_name(entry.name)
        groups.setdefault(ref, {}).setdefault(form, []).append(entry.path)

    batches: list[dict] = []
    errors: list[str] = []
    for ref in sorted(groups):
        if only_ref and ref != only_ref:
            continue
        forms = groups[ref]
        if "detail" not in forms:
            errors.append(f"归组失败[{ref}]：批次缺成本明细｜提示：请把批次 {ref} 的成本明细文件（文件名含 detail/明细，.csv）放入 cost-inbox/")
            continue
        if "budget" not in forms:
            errors.append(f"归组失败[{ref}]：批次缺预算表｜提示：请把批次 {ref} 的预算表文件（文件名含 budget/预算，.xlsx）放入 cost-inbox/（差异说明可选）")
            continue
        detail = forms["detail"][0]
        budget = forms["budget"][0]
        if len(forms["detail"]) > 1:
            errors.append(f"归组失败[{ref}]：成本明细有 {len(forms['detail'])} 个文件，无法确定用哪份｜提示：一个批次只放一份明细（多余的移走）")
            continue
        if not detail.lower().endswith(".csv"):
            errors.append(f"归组失败[{ref}]：明细 {os.path.basename(detail)} 不是 .csv（内核 slice 读 CSV）｜提示：换成 .csv 明细")
            continue
        if not budget.lower().endswith(".xlsx"):
            errors.append(f"归组失败[{ref}]：预算 {os.path.basename(budget)} 不是 .xlsx（内核读 xlsx）｜提示：换成 .xlsx 预算表")
            continue
        batches.append({"batch_ref": ref, "detail": detail, "budget": budget,
                        "variance": forms.get("variance", [])})
    return batches, errors


def record_batch_ledger(conn: sqlite3.Connection, batch_ref: str, content_hash: str,
                        state: str, verdicts: list[dict], force: bool) -> str:
    """批次落台账（镜像内核 insert_batch 去重/冲突语义）。返回 new/deduped/replaced。"""
    row = conn.execute("SELECT content_hash FROM batches WHERE batch_ref = ?", (batch_ref,)).fetchone()
    if row is not None:
        if row[0] == content_hash and not force:
            return "deduped"
        if force:
            # 覆盖重录：先删旧结论与句柄映射，再删批次行
            old_ids = [r[0] for r in conn.execute(
                "SELECT id FROM conclusions WHERE batch_ref = ?", (batch_ref,)).fetchall()]
            for cid in old_ids:
                conn.execute("DELETE FROM handle_map WHERE conclusion_id = ?", (cid,))
            conn.execute("DELETE FROM conclusions WHERE batch_ref = ?", (batch_ref,))
            conn.execute("DELETE FROM batches WHERE batch_ref = ?", (batch_ref,))
            action = "replaced"
        else:
            raise click.ClickException(
                f"批次号冲突：{batch_ref} 已有记录但输入内容 hash 不同（同批次号数据变了）。"
                f"请人工确认：换新批次号，或加 --force 覆盖重录（不静默覆盖）。"
            )
    else:
        action = "new"
    conn.execute(
        "INSERT INTO batches (batch_ref, content_hash, cost_center, period, state, created_unix) "
        "VALUES (?, ?, NULL, NULL, ?, ?)",
        (batch_ref, content_hash, state, int(time.time())),
    )
    for v in verdicts:
        item_id = f"{v['cost_center']}|{v['cost_item']}|{v['cost_element']}|{v['period']}"
        cur = conn.execute(
            "INSERT INTO conclusions (batch_ref, item_id, cost_item, cost_element, amount, "
            "budget_amount, variance_rate, verdict, basis_ref, summary_ref) VALUES (?,?,?,?,?,?,?,?,?,?)",
            (batch_ref, item_id, v["cost_item"], v["cost_element"] or None,
             (v.get("actual_amount") or "").replace(",", ""),
             (v.get("budget_amount") or "").replace(",", "") or None,
             (v.get("variance_rate") or "").strip() or None,
             "NAMED", v.get("basis") or None, None),
        )
        cid = cur.lastrowid
        handles = [h for h in (v.get("evidence_handles") or "").split() if h]
        line_nos = [n for n in (v.get("source_line_nos") or "").split() if n]
        for i, handle in enumerate(handles):
            line_no = int(line_nos[i]) if i < len(line_nos) and line_nos[i].isdigit() else None
            conn.execute("INSERT INTO handle_map (conclusion_id, handle, source_line_no) VALUES (?,?,?)",
                         (cid, handle, line_no))
    conn.commit()
    return action


def run_one_batch(core_cmd: list[str], batch: dict, force: bool) -> dict:
    """跑一个批次：slice + recompute-check + 台账落地 + manifest。返回结果 dict。"""
    batch_ref = batch["batch_ref"]
    detail, budget = batch["detail"], batch["budget"]
    batch_dir = os.path.join(BATCHES_ROOT, batch_ref)
    out_dir = os.path.join(batch_dir, "out")
    reports_dir = os.path.join(batch_dir, "reports")
    os.makedirs(out_dir, exist_ok=True)
    os.makedirs(reports_dir, exist_ok=True)

    content_hash = sha256_of_files([detail, budget])
    result: dict = {"batch_ref": batch_ref, "state": "FAILED", "gate_passed": False}

    conn = open_ledger()
    try:
        # 台账去重/冲突检查（镜像内核 insert_batch 语义；先查再跑，避免白跑）：
        # 同批次号 + 同内容 hash ⇒ 去重跳过；同批次号 + 异内容 ⇒ 冲突报错（不静默覆盖）
        row = conn.execute("SELECT content_hash FROM batches WHERE batch_ref = ?", (batch_ref,)).fetchone()
        if row is not None and row[0] == content_hash and not force:
            result["state"] = "DEDUPED"
            result["deduped"] = True
            return result
        if row is not None and row[0] != content_hash and not force:
            raise click.ClickException(
                f"批次号冲突：{batch_ref} 已有记录但输入内容 hash 不同（同批次号数据变了）。"
                f"请人工确认：换新批次号，或加 --force 覆盖重录（不静默覆盖）。"
            )
    finally:
        conn.close()

    # 1) slice：明细 + 预算 → 偏差候选 + 句柄回查
    t0 = time.perf_counter()
    slice_proc = subprocess.run(
        core_cmd + ["slice", "--in", detail, "--budget", budget, "--out", out_dir],
        capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    slice_elapsed = time.perf_counter() - t0
    result["slice_rc"] = slice_proc.returncode
    if slice_proc.returncode != 0:
        result["error"] = f"slice 失败（exit {slice_proc.returncode}）"
        result["stderr_tail"] = (slice_proc.stderr or slice_proc.stdout or "").strip().splitlines()[-3:]
        _record_batch_artifacts(batch=batch, content_hash=content_hash, result=result,
                                out_dir=out_dir, reports_dir=reports_dir, force=force)
        return result

    valid_rows = quarantine_rows = verdict_count = None
    for line in (slice_proc.stdout or "").splitlines():
        m = re.search(r"有效 (\d+) 行，隔离 (\d+) 行", line)
        if m:
            valid_rows, quarantine_rows = int(m.group(1)), int(m.group(2))
        m2 = re.search(r"偏差候选：(\d+) 条", line)
        if m2:
            verdict_count = int(m2.group(1))

    # 2) recompute-check：等式闸门（压缩视图 vs 原文重算逐项相等）
    t0 = time.perf_counter()
    check_proc = subprocess.run(
        core_cmd + ["recompute-check", "--detail", detail, "--budget", budget, "--reports", reports_dir],
        capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    check_elapsed = time.perf_counter() - t0
    result["check_rc"] = check_proc.returncode
    result["elapsed_ms"] = round((slice_elapsed + check_elapsed) * 1000, 1)

    consistency_path = os.path.join(reports_dir, "recompute-consistency.json")
    consistency = {}
    if os.path.isfile(consistency_path):
        with open(consistency_path, encoding="utf-8") as fh:
            consistency = json.load(fh)
    result["consistency"] = consistency

    verdicts_path = os.path.join(out_dir, "verdicts.csv")
    verdicts = read_verdicts(verdicts_path) if os.path.isfile(verdicts_path) else []
    result["detail_rows_valid"] = valid_rows
    result["quarantine_rows"] = quarantine_rows
    result["verdicts_count"] = len(verdicts)

    gate_passed = check_proc.returncode == 0 and consistency.get("all_consistent", False)
    result["gate_passed"] = gate_passed
    result["state"] = "RECOMPUTED" if gate_passed else "FAILED"
    if not gate_passed:
        mismatch_path = os.path.join(reports_dir, "recompute-mismatch.csv")
        result["error"] = (f"复算闸门拒发（一致率 {consistency.get('consistency_rate', '?')}，"
                           f"不一致 {consistency.get('denominator', 0) - consistency.get('numerator', 0)} 格）"
                           + (f"；清单：{mismatch_path}" if os.path.isfile(mismatch_path) else ""))

    # 3) 台账落地（批次 + 结论 + 句柄映射）+ manifest
    _record_batch_artifacts(batch=batch, content_hash=content_hash, result=result,
                            out_dir=out_dir, reports_dir=reports_dir, force=force,
                            verdicts=verdicts, valid_rows=valid_rows,
                            quarantine_rows=quarantine_rows)
    return result


def _record_batch_artifacts(batch: dict, content_hash: str, result: dict,
                            out_dir: str, reports_dir: str, force: bool,
                            verdicts: list[dict] | None = None,
                            valid_rows: int | None = None,
                            quarantine_rows: int | None = None) -> None:
    """批次/结论/句柄落台账 + manifest 落盘（成功与失败都记，失败原因进 manifest）。"""
    batch_ref = batch["batch_ref"]
    conn = open_ledger()
    try:
        action = record_batch_ledger(conn, batch_ref, content_hash, result["state"], verdicts or [], force)
        result["ledger_action"] = action
    finally:
        conn.close()

    verdicts_path = os.path.join(out_dir, "verdicts.csv")
    manifest = {
        "batch_ref": batch_ref,
        "created_at": datetime.now().astimezone().isoformat(timespec="seconds"),
        "state": result["state"],
        "gate_passed": result["gate_passed"],
        "inputs": {"detail": os.path.abspath(batch["detail"]), "budget": os.path.abspath(batch["budget"])},
        "content_hash": content_hash,
        "detail_rows_valid": valid_rows if valid_rows is not None else result.get("detail_rows_valid"),
        "quarantine_rows": quarantine_rows if quarantine_rows is not None else result.get("quarantine_rows"),
        "verdicts_count": result.get("verdicts_count", len(verdicts or [])),
        "consistency": result.get("consistency", {}),
        "verdicts_sha256": sha256_of_files([verdicts_path]) if os.path.isfile(verdicts_path) else None,
        "out_dir": out_dir,
        "reports_dir": reports_dir,
        "error": result.get("error"),
        "stderr_tail": result.get("stderr_tail"),
    }
    manifest_path = os.path.join(os.path.dirname(out_dir), "manifest.json")
    with open(manifest_path, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(manifest, fh, ensure_ascii=False, indent=2)
        fh.write("\n")
    result["manifest_path"] = manifest_path


# ---------------------------------------------------------------------------
# click 入口
# ---------------------------------------------------------------------------

@click.group(context_settings={"help_option_names": ["--help", "-?"]})
@click.version_option(__version__, "--version", "-v", prog_name="costreview")
def main() -> None:
    """成本预算复算系统 · 运维 CLI（doctor / run / replay）。

    \b
    示例：
        python -m costreview.cli doctor     上线前体检（缺项给指引，退出码非 0）
        python -m costreview.cli run        手动起批（打印处理/失败条数与复算一致率）
        python -m costreview.cli replay X   按批次号重放（输出 == 原始）
    """
    _reconfigure_utf8()


@main.command()
@click.option("--timeout", type=float, default=3.0, show_default=True, help="模型端点可达性探测超时（秒）")
@click.option("--skip-endpoint", is_flag=True, help="跳过模型端点可达性探测（只查凭据位存在性）")
def doctor(timeout: float, skip_endpoint: bool) -> None:
    """上线前体检：配置 / cost-inbox / SQLite 可写 / 凭据位存在 / 模型端点可达。

    \b
    检查项（任一缺项 → 退出码 1，逐项给可操作指引）：
      1. 配置文件 config/pipeline.toml（存在 + [gate]/[ccr] 节齐全）
      2. 投递目录 cost-inbox/（存在 + 可读写）
      3. 本机 SQLite 台账 data/ledger.db（可写，迁移幂等执行）
      4. 凭据位是否存在（FIN_BUDGET_BASE_URL / FIN_BUDGET_TOKEN /
         OPENAI_BASE_URL / OPENAI_API_KEY / OPENAI_MODEL）——只报存在与否，
         绝不打印凭据值
      5. 模型端点可达性（OPENAI_BASE_URL 已设置时探测，超时由 --timeout 控制）
      6. 内核二进制 costreview-core（run/replay 依赖）

    \b
    退出码：0 = 全部通过；1 = 存在缺项。
    """
    checks: list[CheckResult] = [check_config(), check_inbox(), check_sqlite_writable()]
    checks.extend(check_credentials())
    if skip_endpoint:
        checks.append(CheckResult("模型端点可达性", "SKIP", "--skip-endpoint 指定，跳过", None))
    else:
        checks.append(check_endpoint_probe(timeout))
    checks.append(check_binary())

    click.echo("costreview doctor · 上线前体检")
    click.echo("=" * 52)
    n_fail = 0
    for c in checks:
        click.echo(c.line())
        if c.status == "FAIL":
            n_fail += 1
    click.echo("-" * 52)
    n_pass = sum(1 for c in checks if c.status == "PASS")
    n_skip = sum(1 for c in checks if c.status == "SKIP")
    if n_fail:
        click.echo(f"体检结论：{n_pass} 项通过，{n_skip} 项跳过，{n_fail} 项缺项 → 退出码 1")
        click.echo("按上方 ↳ 指引补齐后重跑 doctor；凭据只进环境变量，不落盘、不打印。")
        sys.exit(1)
    click.echo(f"体检结论：{n_pass} 项通过，{n_skip} 项跳过，0 项缺项 → 退出码 0")


@main.command("run")
@click.option("--detail", "detail_path", default=None, help="成本明细 CSV（显式模式，与 --budget 同给）")
@click.option("--budget", "budget_path", default=None, help="预算表 xlsx（显式模式，与 --detail 同给）")
@click.option("--inbox", "inbox_dir", default=INBOX_DIR, show_default=True, help="投递目录（默认 cost-inbox/）")
@click.option("--batch", "batch_ref", default=None, help="批次号（显式模式命名；投递模式只跑该批次）")
@click.option("--force", is_flag=True, help="同批次号覆盖重录（默认：同内容去重跳过、异内容报冲突）")
@click.option("--core-bin", default=None, help="内核二进制路径（默认 target/release → debug → PATH）")
def run_cmd(detail_path: str | None, budget_path: str | None, inbox_dir: str,
            batch_ref: str | None, force: bool, core_bin: str | None) -> None:
    """手动起批：调内核 slice + recompute-check，打印处理条数 / 失败条数 / 复算一致率。

    \b
    两种模式：
      显式：run --detail <csv> --budget <xlsx> [--batch 批次号]
      投递：把材料放入 cost-inbox/（文件名前缀=批次号；明细含 detail/明细 .csv，
            预算含 budget/预算 .xlsx，差异说明可选），run 自动归组起批

    批次记录、结论与证据句柄落本机台账 data/ledger.db（表结构同内核 audit.rs），
    产物落 data/batches/<批次号>/；replay 据此重放比对。

    \b
    退出码：0 = 全部批次过闸；1 = 有批次失败/拒发/归组错误；2 = 环境错误。
    """
    try:
        core_cmd, _ = find_core_bin(core_bin)
    except FileNotFoundError as exc:
        click.echo(f"Error: {exc}", err=True)
        sys.exit(2)

    # 组装批次
    batches: list[dict] = []
    errors: list[str] = []
    if detail_path or budget_path:
        if not (detail_path and budget_path):
            click.echo("Error: 显式模式需要 --detail 与 --budget 同给（或都不给，走投递目录模式）", err=True)
            sys.exit(1)
        for p, label in ((detail_path, "明细"), (budget_path, "预算")):
            if not os.path.isfile(p):
                click.echo(f"Error: {label}文件不存在：{p}", err=True)
                sys.exit(1)
        ref = batch_ref or f"manual-{datetime.now():%Y%m%d-%H%M%S}"
        batches.append({"batch_ref": ref, "detail": os.path.abspath(detail_path),
                        "budget": os.path.abspath(budget_path), "variance": []})
    else:
        if not os.path.isdir(inbox_dir):
            click.echo(
                f"Error: 投递目录不存在：{inbox_dir}\n"
                f"  ↳ 创建：New-Item -ItemType Directory -Path \"{inbox_dir}\"；"
                "或改用 run --detail <csv> --budget <xlsx> 显式起批", err=True)
            sys.exit(1)
        batches, errors = assemble_inbox_batches(inbox_dir, batch_ref)
        if batch_ref and not batches and not errors:
            click.echo(f"Error: 投递目录中没有批次 {batch_ref} 的材料（文件名前缀需为 {batch_ref}_）", err=True)
            sys.exit(1)

    for err in errors:
        click.echo(f"[run] {err}", err=True)

    if not batches:
        click.echo("Error: 没有可跑的批次（投递目录为空或全部归组失败）", err=True)
        sys.exit(1)

    click.echo(f"[run] 内核：{core_cmd[0]}")
    click.echo(f"[run] 待起批次：{len(batches)} 个（{'、'.join(b['batch_ref'] for b in batches)}）")

    n_ok = 0
    n_bad = 0
    for batch in batches:
        result = run_one_batch(core_cmd, batch, force)
        ref = result["batch_ref"]
        if result.get("deduped"):
            click.echo(f"[run] 批次 {ref}：已有同内容记录，去重跳过（--force 可覆盖重录）")
            n_ok += 1
            continue
        if result["state"] == "RECOMPUTED":
            n_ok += 1
            cons = result.get("consistency", {})
            rate = cons.get("consistency_rate")
            rate_text = f"{rate * 100:.4f}%" if isinstance(rate, (int, float)) else "?"
            click.echo(
                f"[run] 批次 {ref}：处理 {result.get('detail_rows_valid', '?')} 条，"
                f"失败 {result.get('quarantine_rows', '?')} 条（隔离区），"
                f"复算一致率 {rate_text}（{cons.get('numerator', '?')}/{cons.get('denominator', '?')}），"
                f"偏差候选 {result.get('verdicts_count', '?')} 条，耗时 {result.get('elapsed_ms', '?')} ms"
            )
            click.echo(f"        台账：data/ledger.db（state=RECOMPUTED）｜产物：{result.get('manifest_path', '')}")
        else:
            n_bad += 1
            click.echo(f"[run] 批次 {ref}：失败（state=FAILED）｜{result.get('error', '未知原因')}", err=True)
            for line in result.get("stderr_tail", []) or []:
                click.echo(f"        {line}", err=True)
            click.echo(f"        台账：data/ledger.db（state=FAILED）｜产物：{result.get('manifest_path', '')}", err=True)

    click.echo("-" * 52)
    click.echo(f"[run] 结论：{n_ok} 个批次过闸/去重，{n_bad + len(errors)} 个批次失败/归组错误")
    if n_bad or errors:
        sys.exit(1)
    sys.exit(0)


@main.command("replay")
@click.argument("batch_ref", required=False)
@click.option("--list", "do_list", is_flag=True, help="列出台账中的批次")
@click.option("--core-bin", default=None, help="内核二进制路径（默认 target/release → debug → PATH）")
def replay_cmd(batch_ref: str | None, do_list: bool, core_bin: str | None) -> None:
    """按批次号重放：打印该批结论与证据句柄，并重跑 slice 比对（输出 == 原始）。

    \b
    replay --list            列出台账批次（批次号 / 状态 / 时间 / hash 前 12 位）
    replay <批次号>          打印结论 + 句柄；用 manifest 记录的输入重跑 slice，
                             verdicts.csv 摘要与原始一致 → 退出码 0，不一致 → 1

    台账缺批次或无 manifest 时如实说明（历史批次仅打印台账记录，不假装可比对）。

    \b
    退出码：0 = 重放一致（或仅台账记录）；1 = 输出与原始不一致；2 = 环境错误。
    """
    conn = open_ledger()
    try:
        if do_list or not batch_ref:
            rows = conn.execute(
                "SELECT batch_ref, state, created_unix, content_hash FROM batches ORDER BY created_unix"
            ).fetchall()
            if not rows:
                click.echo("台账（data/ledger.db）中还没有批次。先跑：python -m costreview.cli run ...")
                sys.exit(0)
            click.echo(f"台账批次（{len(rows)} 个）：")
            for ref, state, created, chash in rows:
                when = datetime.fromtimestamp(created).astimezone().isoformat(timespec="seconds")
                click.echo(f"  {ref}  state={state}  created={when}  hash={chash[:12]}…")
            if do_list:
                sys.exit(0)
            click.echo("指定批次号重放：python -m costreview.cli replay <批次号>", err=True)
            sys.exit(1)

        batch_row = conn.execute(
            "SELECT batch_ref, state, content_hash FROM batches WHERE batch_ref = ?", (batch_ref,)
        ).fetchone()
        if batch_row is None:
            click.echo(f"Error: 台账中没有批次 {batch_ref}。可用批次见：replay --list", err=True)
            sys.exit(1)

        conclusions = conn.execute(
            "SELECT id, item_id, cost_item, cost_element, amount, budget_amount, variance_rate, "
            "verdict, basis_ref FROM conclusions WHERE batch_ref = ? ORDER BY id", (batch_ref,)
        ).fetchall()
        handles = conn.execute(
            "SELECT h.conclusion_id, h.handle, h.source_line_no FROM handle_map h "
            "JOIN conclusions c ON c.id = h.conclusion_id WHERE c.batch_ref = ? ORDER BY h.id", (batch_ref,)
        ).fetchall()
    finally:
        conn.close()

    handle_by_conclusion: dict[int, list[tuple[str, int | None]]] = {}
    for cid, handle, line_no in handles:
        handle_by_conclusion.setdefault(cid, []).append((handle, line_no))

    click.echo(f"[replay] 批次 {batch_ref}（台账 state={batch_row[1]}）：结论 {len(conclusions)} 条，"
               f"证据句柄 {len(handles)} 个")
    click.echo("-" * 72)
    for cid, item_id, cost_item, cost_element, amount, budget_amount, variance_rate, verdict, basis_ref in conclusions:
        click.echo(f"  [{verdict}] {item_id}")
        click.echo(f"        实际 {amount} / 预算 {budget_amount} / 差异率 {variance_rate or '（无基数）'}")
        for handle, line_no in handle_by_conclusion.get(cid, []):
            click.echo(f"        句柄 {handle} → 明细第 {line_no if line_no is not None else '?'} 行")
        if basis_ref:
            click.echo(f"        依据：{basis_ref}")
    click.echo("-" * 72)

    # 重放比对：用 manifest 记录的输入重跑 slice，verdicts.csv 摘要须与原始一致
    manifest_path = os.path.join(BATCHES_ROOT, batch_ref, "manifest.json")
    if not os.path.isfile(manifest_path):
        click.echo("[replay] 无 manifest（历史批次）：仅台账记录，无法重跑比对。")
        sys.exit(0)
    with open(manifest_path, encoding="utf-8") as fh:
        manifest = json.load(fh)
    detail_in = manifest.get("inputs", {}).get("detail")
    budget_in = manifest.get("inputs", {}).get("budget")
    if not (detail_in and budget_in and os.path.isfile(detail_in) and os.path.isfile(budget_in)):
        click.echo(f"[replay] 输入文件缺失（{detail_in} / {budget_in}）：仅台账记录，无法重跑比对。")
        sys.exit(0)

    try:
        core_cmd, _ = find_core_bin(core_bin)
    except FileNotFoundError as exc:
        click.echo(f"Error: {exc}", err=True)
        sys.exit(2)

    replay_out = os.path.join(BATCHES_ROOT, batch_ref, "replay_out")
    os.makedirs(replay_out, exist_ok=True)
    proc = subprocess.run(
        core_cmd + ["slice", "--in", detail_in, "--budget", budget_in, "--out", replay_out],
        capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    if proc.returncode != 0:
        click.echo(f"[replay] 重跑 slice 失败（exit {proc.returncode}）：", err=True)
        for line in (proc.stderr or proc.stdout or "").strip().splitlines()[-3:]:
            click.echo(f"        {line}", err=True)
        sys.exit(1)

    new_verdicts = os.path.join(replay_out, "verdicts.csv")
    stored_hash = manifest.get("verdicts_sha256")
    if not (stored_hash and os.path.isfile(new_verdicts)):
        click.echo("[replay] 摘要缺失：无法比对（台账/产物不完整）。")
        sys.exit(1)
    new_hash = sha256_of_files([new_verdicts])
    if new_hash == stored_hash:
        click.echo(f"[replay] 重放比对：一致（verdicts.csv sha256 {new_hash[:16]}… 与原始批次相同，输出 == 原始）")
        sys.exit(0)
    click.echo(f"[replay] 重放比对：不一致（重跑 {new_hash[:16]}… 与原始 {stored_hash[:16]}… 不同；"
               "输入数据可能已变化，须人工核对）", err=True)
    sys.exit(1)


if __name__ == "__main__":
    main()
