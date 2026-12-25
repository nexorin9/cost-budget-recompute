# -*- coding: utf-8 -*-
"""公开数据集下载器 + 断网自动降级（ChaosForge round_135 · task 18）。

用途：
    为成本预算复算系统提供脚本化、可重跑的数据获取路径：
    1. 优先尝试下载固定候选公开数据集 URL（30s 超时）；
    2. 下载后做 sha256 完整性校验（候选未固定哈希 ⇒ fail-closed，视为校验不过）；
    3. 校验通过后按 ingest/header.rs 同词表做明细表头/必需列结构校验；
    4. 全部通过 → data_source=public，数据缓存到 <产品根>/data/cache/；
    5. 网络不可达 / 超时 / 校验不过 / 结构不符 → 捕获异常并打印明确降级原因，
       自动降级为固定种子（seed=20260301）合成生成器（复用 synth.py），
       产物标 synthetic=true，绝不静默产出空数据集。

参数：
    --out DIR          数据集输出目录，默认 <产品根>/tests/stress
    --seed INT         降级合成种子，默认 20260301
    --scale FLOAT      降级合成规模系数，默认 1.0
    --manifest PATH    manifest 输出路径，默认 <产品根>/reports/data-manifest.json
    --cache-dir DIR    下载缓存目录，默认 <产品根>/data/cache
    --timeout SEC      单次下载超时，默认 30
    --no-network       强制降级（断网测试用），不再尝试任何 URL
    --fixture FILE     离线模拟「公开下载成功」：把 FILE 当作已下载数据集走
                       校验-缓存-结构检查-public 全链路（仅用于自测 public 分支，
                       其 sha256 为运行时计算，无外部固定值，manifest 会标注）
    --no-samples       降级时不生成 tests/samples/ 小样例（压力集字节不受影响）

示例：
    python fetch_data.py --out ..\\..\\tests\\stress
    python fetch_data.py --out ..\\..\\tests\\stress --no-network

注意：候选 URL 为占位演练地址（本机预期不可达，这是任务要证明的降级路径）；
      合成数据只固化取数与聚合的结构契约，不冒充产品边界、不作准确率来源。
"""

from __future__ import annotations

import argparse
import csv
import hashlib
import io
import os
import shutil
import sys
import urllib.error
import urllib.request
from datetime import datetime

# 直接脚本运行时把本目录加入 sys.path，保证能 import synth（不要求包安装）
HERE = os.path.dirname(os.path.abspath(__file__))
if __package__ in (None, ""):
    if HERE not in sys.path:
        sys.path.insert(0, HERE)
import synth  # noqa: E402

PROD_ROOT = synth.PROD_ROOT
DEFAULT_OUT = synth.DEFAULT_OUT
DEFAULT_MANIFEST = synth.DEFAULT_MANIFEST


class FetchError(RuntimeError):
    """下载 / 校验 / 结构检查失败（触发降级）。"""


# ---------------------------------------------------------------------------
# 候选公开数据集（固定 URL + 固定 sha256）
# ---------------------------------------------------------------------------
# expected_sha256 为 None 表示该候选没有可核对的公开哈希：按 fail-closed 原则，
# 即使下载成功也视为「校验不过」转降级。不为「下载成功」伪造哈希或数据。
CANDIDATES = [
    {
        "url": "https://data.stats.gov.cn/attached/hospital_cost_detail_2026-03.csv",
        "expected_sha256": None,
        "note": "国家统计局公开数据页候选（占位演练地址）",
    },
    {
        "url": "https://raw.githubusercontent.com/open-health-data-cn/cost-budget-sample/main/detail_100k.csv",
        "expected_sha256": None,
        "note": "开源医疗样例仓库候选（占位演练地址）",
    },
]

# ---------------------------------------------------------------------------
# 表头词表：与 Rust 侧 ingest/header.rs HEADER_TOKENS 一致（结构契约校验用）
# ---------------------------------------------------------------------------
HEADER_TOKENS = {
    "cost_center": ["成本中心编码", "成本中心", "cost_center", "costcenter"],
    "cost_center_name": ["成本中心名称", "科室名称", "cost_center_name"],
    "cost_item": ["收费项目", "成本项目", "cost_item", "costitem"],
    "cost_element": ["成本要素", "cost_element", "costelement"],
    "period": ["所属期间", "期间", "period"],
    "amount": ["发生金额", "金额", "amount"],
    "allocation_rule_id": ["分摊规则编号", "分摊规则", "allocation_rule_id"],
    "budget_amount": ["预算金额", "budget_amount"],
    "budget_version": ["预算版本", "版本号", "budget_version"],
}
DETAIL_REQUIRED = ["cost_center", "cost_item", "period", "amount"]


def log(msg: str) -> None:
    print(f"[fetch_data {datetime.now().strftime('%H:%M:%S')}] {msg}", flush=True)


# ---------------------------------------------------------------------------
# 下载与校验
# ---------------------------------------------------------------------------

def attempt_download(cand: dict, cache_dir: str, timeout: int) -> tuple[str, str]:
    """下载单个候选并做 sha256 校验；通过才落缓存。返回 (缓存路径, sha256)。"""
    url = cand["url"]
    log(f"尝试下载：{url}（timeout={timeout}s）")
    req = urllib.request.Request(url, headers={"User-Agent": "costreview-fetch/1.0"})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = resp.read()
    if not data:
        raise FetchError("下载内容为空")
    digest = hashlib.sha256(data).hexdigest()
    expected = (cand.get("expected_sha256") or "").lower()
    if not expected:
        raise FetchError("候选未固定 sha256，无法核对完整性（fail-closed 转降级）")
    if digest != expected:
        raise FetchError(f"sha256 校验不过：期望 {expected}，实际 {digest}")
    os.makedirs(cache_dir, exist_ok=True)
    base = os.path.basename(url.split("?")[0]) or "dataset.bin"
    cache_path = os.path.join(cache_dir, f"{digest[:16]}_{base}")
    with open(cache_path, "wb") as fh:
        fh.write(data)
    log(f"下载并校验通过：{len(data)} 字节，sha256={digest}，已缓存 {cache_path}")
    return cache_path, digest


def check_detail_schema(path: str) -> tuple[bool, str, int]:
    """按明细必需列词表校验文件结构；返回 (是否通过, 说明, 数据行数)。"""
    raw = open(path, "rb").read()
    text = None
    for enc in ("utf-8-sig", "gb18030"):
        try:
            text = raw.decode(enc)
            break
        except UnicodeDecodeError:
            continue
    if text is None:
        return False, "无法以 utf-8/gb18030 解码", 0
    rows = list(csv.reader(io.StringIO(text)))
    header_idx = None
    for idx, fields in enumerate(rows):
        cells = [c.strip() for c in fields]
        mapped = set()
        for cell in cells:
            if not cell:
                continue
            for name, tokens in HEADER_TOKENS.items():
                if name not in mapped and cell in tokens:
                    mapped.add(name)
                    break
        if all(c in mapped for c in DETAIL_REQUIRED):
            header_idx = idx
            break
    if header_idx is None:
        return False, f"找不到含必需列 {DETAIL_REQUIRED} 的表头行（前 3 行：{rows[:3]}）", 0
    data_rows = sum(1 for r in rows[header_idx + 1:] if any(c.strip() for c in r))
    return True, "结构校验通过", data_rows


def use_fixture(fixture_path: str, cache_dir: str) -> tuple[str, str, int]:
    """离线模拟公开下载成功：fixture → 缓存 → 结构校验 → public。"""
    if not os.path.isfile(fixture_path):
        raise FetchError(f"fixture 不存在：{fixture_path}")
    data = open(fixture_path, "rb").read()
    digest = hashlib.sha256(data).hexdigest()
    os.makedirs(cache_dir, exist_ok=True)
    cache_path = os.path.join(cache_dir, f"fixture_{digest[:16]}_{os.path.basename(fixture_path)}")
    with open(cache_path, "wb") as fh:
        fh.write(data)
    ok, msg, rows = check_detail_schema(cache_path)
    if not ok:
        raise FetchError(f"fixture 结构校验不过：{msg}")
    log(f"fixture 模式：当作公开下载成功处理，sha256={digest}（运行时计算，无外部固定值）")
    return cache_path, digest, rows


# ---------------------------------------------------------------------------
# manifest（public 分支；synthetic 分支复用 synth.build_manifest）
# ---------------------------------------------------------------------------

def build_public_manifest(out_dir: str, cache_path: str, digest: str,
                          source_desc: str, rows: int | None,
                          fixture: bool, threshold_warn: list[str]) -> dict:
    # 把已校验数据复制进输出目录，保证 out_dir 自含
    dest_name = "cost_detail_public.csv"
    dest = os.path.join(out_dir, dest_name)
    os.makedirs(out_dir, exist_ok=True)
    if os.path.abspath(cache_path) != os.path.abspath(dest):
        shutil.copyfile(cache_path, dest)
    return {
        "schema_version": 1,
        "generated_at": datetime.now().astimezone().isoformat(timespec="seconds"),
        "generator": "fetch_data.py",
        "data_source": "public",
        "synthetic": False,
        "fixture": fixture,
        "seed": None,
        "scale": None,
        "fallback_reason": None,
        "thresholds": synth_dict_thresholds(),
        "dataset": {
            "out_dir": os.path.relpath(out_dir, PROD_ROOT).replace(os.sep, "/"),
            "public_file": dest_name,
            "source": source_desc,
            "sha256": digest,
            "public_rows": rows,
            "note": "公开下载分支产物；行数以实际数据集为准，"
                    "低于压力集阈值时由 threshold_warnings 显式标出，不静默补齐",
            "threshold_warnings": threshold_warn,
        },
        "files": synth.collect_file_hashes(out_dir),
    }


def synth_dict_thresholds() -> dict:
    return {
        "detail_rows_min": synth.THRESHOLD_DETAIL_ROWS,
        "budget_rows_min": synth.THRESHOLD_BUDGET_ROWS,
        "variance_notes_min": synth.THRESHOLD_NOTE_FILES,
    }


# ---------------------------------------------------------------------------
# 主流程
# ---------------------------------------------------------------------------

def main(argv: list[str] | None = None) -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")

    ap = argparse.ArgumentParser(description="公开数据集下载器 + 断网自动降级（task 18）")
    ap.add_argument("--out", default=DEFAULT_OUT, help="数据集输出目录（默认 tests/stress）")
    ap.add_argument("--seed", type=int, default=20260301, help="降级合成种子（默认 20260301）")
    ap.add_argument("--scale", type=float, default=1.0, help="降级合成规模系数（默认 1.0）")
    ap.add_argument("--manifest", default=DEFAULT_MANIFEST, help="manifest 输出路径")
    ap.add_argument("--cache-dir", default=os.path.join(PROD_ROOT, "data", "cache"),
                    help="下载缓存目录（默认 <产品根>/data/cache）")
    ap.add_argument("--timeout", type=int, default=30, help="单次下载超时秒数（默认 30）")
    ap.add_argument("--no-network", action="store_true", help="强制降级（断网测试）")
    ap.add_argument("--fixture", default=None, help="离线模拟公开下载成功的本地文件")
    ap.add_argument("--no-samples", action="store_true", help="降级时不生成小样例")
    args = ap.parse_args(argv)

    public_result = None  # (cache_path, digest, source_desc, rows, fixture)
    reasons: list[str] = []

    if args.fixture:
        try:
            cache_path, digest, rows = use_fixture(args.fixture, args.cache_dir)
            public_result = (cache_path, digest, f"fixture:{os.path.basename(args.fixture)}", rows, True)
        except (FetchError, OSError) as exc:
            reasons.append(f"fixture 失败：{exc}")
    elif args.no_network:
        reasons.append("--no-network 强制离线，未尝试任何 URL")
    else:
        for cand in CANDIDATES:
            try:
                cache_path, digest = attempt_download(cand, args.cache_dir, args.timeout)
                ok, msg, rows = check_detail_schema(cache_path)
                if not ok:
                    raise FetchError(msg)
                public_result = (cache_path, digest, cand["url"], rows, False)
                break
            except (urllib.error.URLError, TimeoutError, OSError, FetchError, ValueError) as exc:
                why = exc if isinstance(exc, FetchError) else f"{type(exc).__name__}: {exc}"
                reasons.append(f"{cand['url']}（{cand['note']}）→ {why}")
                log(f"候选失败：{why}")

    if public_result is not None:
        cache_path, digest, source_desc, rows, fixture = public_result
        threshold_warn = []
        if rows is not None and rows < synth.THRESHOLD_DETAIL_ROWS:
            threshold_warn.append(f"公开数据集明细行数 {rows} < {synth.THRESHOLD_DETAIL_ROWS}（压力集阈值）")
        manifest = build_public_manifest(args.out, cache_path, digest, source_desc,
                                         rows, fixture, threshold_warn)
        synth.write_manifest(manifest, args.manifest)
        log(f"data_source=public fixture={fixture} rows={rows} manifest -> {args.manifest}")
        for w in threshold_warn:
            log(f"[warn] {w}")
        return 0

    # ---- 降级：固定种子合成生成器 ----
    fallback_reason = "；".join(reasons) if reasons else "未知原因"
    log(f"降级原因：{fallback_reason}")
    log("转合成生成器（seed=%d, scale=%s）……" % (args.seed, args.scale))
    manifest = synth.generate_dataset(
        seed=args.seed,
        out_dir=args.out,
        scale=args.scale,
        samples_dir=None if args.no_samples else synth.DEFAULT_SAMPLES_DIR,
        generator="fetch_data.py",
    )
    manifest["fallback_reason"] = fallback_reason
    synth.write_manifest(manifest, args.manifest)

    ds = manifest["dataset"]
    log(f"data_source={manifest['data_source']} synthetic={manifest['synthetic']} seed={manifest['seed']}")
    log(f"明细行数={ds['detail_rows']}（阈值≥{synth.THRESHOLD_DETAIL_ROWS}） "
        f"预算行数={ds['budget_rows']}（阈值≥{synth.THRESHOLD_BUDGET_ROWS}） "
        f"差异说明={ds['variance_note_files']} 份（阈值≥{synth.THRESHOLD_NOTE_FILES}）")
    log(f"脏行={ds['dirty_rows']}（{ds['dirty_ratio']:.4%}） "
        f"重复行={ds['duplicate_rows']}（{ds['duplicate_ratio']:.4%}）")
    log(f"manifest -> {args.manifest}")

    problems = synth.check_thresholds(manifest)
    if problems:
        for p in problems:
            log(f"[FAIL] {p}")
        return 1
    log("规模验收：全部达标")
    return 0


if __name__ == "__main__":
    sys.exit(main())
