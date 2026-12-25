#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""规则依据语料版本校验（task 44）：每条依据可检索且现行有效，失效项降级为经验推断。

规则表不能凭印象写。本脚本遍历内核规则表（`crates/costreview-core/src/rules/engine.rs`
的 `default_rules`，R1–R8 + R7b + THRESHOLD）里每条依据的「文件 + 文号 + 条款 + 原文摘录」
四件套，对 `domain/` 资产层做四项核验：

  1. 文件存在：依据 file（相对路径、以 domain/ 开头）在 domain_root 下实际可解析到
     ——**按资产层真实文件路径核对，不硬编码凭印象路径**；miss 时打印实际检索到的候选；
  2. 文号可检索：doc_no 在依据文件正文 / 旁挂 .meta.json / corpus/INDEX.md / 正文核心
     字号（〔YYYY〕N号、第N号）四级来源中至少一处命中（报告注明命中来源）；
  3. 条款可检索：article 整串命中，或拆词后实质性关键词（≥3 字）命中（报告注明命中词）；
  4. 时效现行：spec.md 规则表「现行版本校验」列含「现行」，且溯源齐全
     （corpus 文件须有 .meta.json 的 source_url + fetched_at；字典类文件须有正文「时效」头）。

任一不满足 → 该规则**降级为「经验推断（待确认）」**，写入 reports/basis-review.md 待确认
清单（规则 id + 依据信息 + 缺什么 + 候选文件），并落 reports/basis-pending.json 供运行时
消费——降级规则进待确认清单、**不参与硬判定**（内核 rules/engine.rs 的
`pending_confirmation` 同口径：无依据/依据不完整 ⇒ Inferred，不混进硬规则）。

domain_root 解析顺序：--domain-root 参数 > 环境变量 COSTREVIEW_DOMAIN_ROOT >
产品根 `..\\..\\..\\domain`（仓库域资产层）> 产品根 `..\\domain`（round 根镜像）。

用法：
    python verify_basis.py                     # 校验全部规则，落两份报告
    python verify_basis.py --domain-root D:\\domain
    python verify_basis.py --help

退出码：0 = 全部带依据规则核验通过；1 = 存在降级（经验推断）规则；2 = 环境/解析错误
（规则表或 domain_root 找不到）。
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import re
import sys
from datetime import datetime

HERE = os.path.dirname(os.path.abspath(__file__))
PROD_ROOT = os.path.dirname(os.path.dirname(HERE))  # python/costreview -> cost-budget-recompute
ENGINE_RS = os.path.join(PROD_ROOT, "crates", "costreview-core", "src", "rules", "engine.rs")
SPEC_MD = os.path.join(PROD_ROOT, "..", "spec.md")  # round 根 spec.md（规则表 + 现行版本校验列）
REPORTS_DIR = os.path.join(PROD_ROOT, "reports")

# ---------------------------------------------------------------------------
# 规则表解析（engine.rs default_rules 是依据的唯一真源）
# ---------------------------------------------------------------------------

_STR_RE = re.compile(r'"((?:[^"\\]|\\.)*)"')


def _unescape(s: str) -> str:
    return s.replace('\\"', '"').replace("\\\\", "\\")


def parse_rules(engine_path: str) -> list[dict]:
    """从 engine.rs 提取规则表：rule_id / title / basis(file,doc_no,article,quote)|None。

    结构约定（default_rules 的写法固定）：每条 Rule 块内 `rule_id: "X".into()`，
    随后 `title: "...".into()`，依据为 `basis: Some(basis(\n "file",\n "doc_no",\n
    "article",\n "quote",\n))` 或 `basis: None`。按 rule_id 出现位置切块解析。
    """
    with open(engine_path, "r", encoding="utf-8") as fh:
        text = fh.read()

    matches = list(re.finditer(r'rule_id:\s*"([^"]+)"', text))
    if not matches:
        raise ValueError(f"规则表解析失败：{engine_path} 里找不到 rule_id（内核规则表结构可能已变）")

    rules: list[dict] = []
    for i, m in enumerate(matches):
        rule_id = _unescape(m.group(1))
        end = matches[i + 1].start() if i + 1 < len(matches) else len(text)
        chunk = text[m.end():end]

        tm = re.search(r'title:\s*"((?:[^"\\]|\\.)*)"', chunk)
        title = _unescape(tm.group(1)) if tm else ""

        bm = re.search(r'basis:\s*Some\(basis\(', chunk)
        if bm:
            region = chunk[bm.start():]
            strings = _STR_RE.findall(region)
            if len(strings) < 4:
                raise ValueError(f"规则 {rule_id} 的 basis 四件套不完整（只解析到 {len(strings)} 个字符串）")
            basis = {
                "file": _unescape(strings[0]),
                "doc_no": _unescape(strings[1]),
                "article": _unescape(strings[2]),
                "quote": _unescape(strings[3]),
            }
        elif re.search(r'basis:\s*None', chunk):
            basis = None
        else:
            raise ValueError(f"规则 {rule_id} 既无 Some(basis(...)) 也无 None——规则表结构未知，拒绝猜测")

        rules.append({"rule_id": rule_id, "title": title, "basis": basis})
    return rules


def parse_spec_timeliness(spec_path: str) -> dict[str, str]:
    """从 spec.md 规则表提取每条规则的「现行版本校验」列（rule_id → 时效标记）。

    表形如 `| # | 规则 | 依据 | 判定算子 | 可判定性 | 现行版本校验 |`；
    「同上」继承上一行的标记（R7b 沿用 R7）。找不到表时返回空 dict（时效核验降级为
    仅溯源检查，并在报告注明）。
    """
    if not os.path.isfile(spec_path):
        return {}
    with open(spec_path, "r", encoding="utf-8") as fh:
        lines = fh.read().splitlines()

    marks: dict[str, str] = {}
    last_mark = ""
    in_table = False
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("|") and "现行版本校验" in stripped:
            in_table = True
            continue
        if in_table:
            if not stripped.startswith("|"):
                in_table = False
                continue
            cells = [c.strip() for c in stripped.strip("|").split("|")]
            if len(cells) < 2:
                continue
            rule_id = cells[0]
            if not re.fullmatch(r'R\d+b?|THRESHOLD', rule_id):
                continue
            mark = cells[-1]
            if mark == "同上" and last_mark:
                mark = last_mark
            marks[rule_id] = mark
            last_mark = mark
    return marks


# ---------------------------------------------------------------------------
# domain_root 解析与文件核对
# ---------------------------------------------------------------------------

def resolve_domain_root(explicit: str | None) -> tuple[str, list[str]]:
    """按顺序解析 domain_root，返回 (选中路径, 全部候选路径)。

    显式 --domain-root 必须真实存在（不存在直接返回空串让调用方报错，
    **不静默回退**到默认路径——用户指定的路径不被悄悄替换）。
    """
    if explicit:
        p = os.path.abspath(explicit)
        return (p if os.path.isdir(p) else ""), [p]

    candidates: list[str] = []
    env_root = os.environ.get("COSTREVIEW_DOMAIN_ROOT")
    if env_root:
        candidates.append(os.path.abspath(env_root))
    candidates.append(os.path.normpath(os.path.join(PROD_ROOT, "..", "..", "..", "domain")))
    candidates.append(os.path.normpath(os.path.join(PROD_ROOT, "..", "domain")))

    seen: set[str] = set()
    uniq: list[str] = []
    for c in candidates:
        if c not in seen:
            seen.add(c)
            uniq.append(c)
    for c in uniq:
        if os.path.isdir(c) and (os.path.isdir(os.path.join(c, "corpus")) or os.path.isdir(os.path.join(c, "dictionaries"))):
            return c, uniq
    # 都不含 corpus/dictionaries → 返回第一个存在的（或第一个候选），由调用方报错
    for c in uniq:
        if os.path.isdir(c):
            return c, uniq
    return (uniq[0] if uniq else ""), uniq


def read_text_any_encoding(path: str) -> str | None:
    """UTF-8 优先，失败退 GB18030；都失败返回 None（不产乱码）。"""
    try:
        with open(path, "rb") as fh:
            data = fh.read()
    except OSError:
        return None
    for enc in ("utf-8", "gb18030"):
        try:
            return data.decode(enc)
        except UnicodeDecodeError:
            continue
    return None


def _norm(s: str) -> str:
    """去所有空白后的比较形态（文号/条款检索用，容忍排版空格）。"""
    return re.sub(r"\s+", "", s or "")


def find_candidates(domain_root: str, basis_file: str, limit: int = 5) -> list[str]:
    """依据文件 miss 时，在实际目录下检索名字相近的候选（打印出来供人工核对）。"""
    rel = basis_file
    if rel.startswith("domain/"):
        rel = rel[len("domain/"):]
    parent = os.path.dirname(os.path.join(domain_root, rel))
    stem = os.path.splitext(os.path.basename(rel))[0]
    found: list[str] = []
    if os.path.isdir(parent):
        # 候选 1：同目录、主名前 12 字符前缀相近
        prefix = stem[:12]
        for p in sorted(glob.glob(os.path.join(parent, prefix + "*"))):
            if os.path.isfile(p):
                found.append(os.path.relpath(p, domain_root).replace(os.sep, "/"))
        # 候选 2：同目录、文件名含依据主名里的核心词（取最长 CJK 连续段）
        if len(found) < limit:
            cjk = re.findall(r"[\u4e00-\u9fffA-Za-z0-9]+", stem)
            key = max(cjk, key=len) if cjk else ""
            if key and len(key) >= 4:
                for p in sorted(glob.glob(os.path.join(parent, "*" + key[:8] + "*"))):
                    rp = os.path.relpath(p, domain_root).replace(os.sep, "/")
                    if os.path.isfile(p) and rp not in found:
                        found.append(rp)
    # 候选 3：整个 domain_root 下按核心词搜（目录写错也能找回来）
    if len(found) < limit:
        cjk = re.findall(r"[\u4e00-\u9fff]+", stem)
        key = max(cjk, key=len) if cjk else ""
        if key and len(key) >= 4:
            for p in sorted(glob.glob(os.path.join(domain_root, "**", "*" + key[:8] + "*"), recursive=True)):
                rp = os.path.relpath(p, domain_root).replace(os.sep, "/")
                if os.path.isfile(p) and rp not in found:
                    found.append(rp)
                if len(found) >= limit:
                    break
    return found[:limit]


def check_doc_no(domain_root: str, basis_file: str, doc_no: str, file_text: str | None) -> dict:
    """文号可检索：四级来源依次找，命中即停（报告注明命中来源）。"""
    result = {"ok": False, "source": None, "detail": ""}
    ndoc = _norm(doc_no)
    if not ndoc:
        result["detail"] = "文号为空"
        return result
    # 1) 依据文件正文
    if file_text and ndoc in _norm(file_text):
        result.update(ok=True, source="依据文件正文", detail=f"「{doc_no}」在正文命中")
        return result
    # 2) 旁挂 .meta.json（与依据文件同目录、同主名）
    rel = basis_file[len("domain/"):] if basis_file.startswith("domain/") else basis_file
    abs_path = os.path.join(domain_root, rel)
    meta_path = os.path.splitext(abs_path)[0] + ".meta.json"
    meta = None
    if os.path.isfile(meta_path):
        meta = read_text_any_encoding(meta_path)
        if meta:
            try:
                meta_json = json.loads(meta)
                if _norm(str(meta_json.get("doc_no", ""))) == ndoc or ndoc in _norm(meta):
                    result.update(ok=True, source=f"旁挂 {os.path.basename(meta_path)}",
                                  detail=f"meta.json doc_no=「{meta_json.get('doc_no')}」命中")
                    return result
            except json.JSONDecodeError:
                if ndoc in _norm(meta):
                    result.update(ok=True, source=f"旁挂 {os.path.basename(meta_path)}", detail="meta.json 文本命中")
                    return result
    # 3) corpus/INDEX.md（语料索引登记的文号）
    index_path = os.path.join(domain_root, "corpus", "INDEX.md")
    if os.path.isfile(index_path):
        index_text = read_text_any_encoding(index_path)
        if index_text and ndoc in _norm(index_text):
            result.update(ok=True, source="corpus/INDEX.md", detail=f"「{doc_no}」在语料索引命中（来源文件登记）")
            return result
    # 4) 正文核心字号（〔YYYY〕N号 / 第N号 / N号）
    cores = re.findall(r'〔\d{4}〕\d+号|第\s*\d+\s*号|\d+号', doc_no)
    if file_text:
        ntext = _norm(file_text)
        for core in cores:
            ncore = _norm(core)
            if ncore and ncore in ntext:
                result.update(ok=True, source="依据文件正文（核心字号）",
                              detail=f"精确文号未命中，核心字号「{core}」在正文命中（写法变体，如「国令第735号」）")
                return result
    result["detail"] = f"文号「{doc_no}」在正文/meta.json/INDEX.md/核心字号四处均未检索到"
    return result


def check_article(article: str, file_text: str | None) -> dict:
    """条款可检索：整串命中，或拆词后实质性关键词（≥3 字）命中。"""
    result = {"ok": False, "detail": ""}
    if not file_text:
        result["detail"] = "依据文件正文不可读，条款无法检索"
        return result
    ntext = _norm(file_text)
    nart = _norm(article)
    if nart and nart in ntext:
        result.update(ok=True, detail=f"条款整串「{article}」命中")
        return result
    tokens = [t for t in re.split(r'[·\s、,，]+', article) if t]
    hits = [t for t in tokens if len(t) >= 3 and _norm(t) in ntext]
    substantive = [t for t in hits if len(_norm(t)) >= 3]
    if substantive:
        result.update(ok=True, detail=f"条款整串未命中，关键词命中：{'、'.join(substantive)}（拆词：{'/'.join(tokens)}）")
        return result
    result["detail"] = f"条款「{article}」整串与关键词（{'/'.join(tokens)}）均未命中"
    return result


def check_timeliness(rule_id: str, spec_marks: dict[str, str], domain_root: str, basis_file: str,
                     file_text: str | None) -> dict:
    """时效现行：spec.md 规则表标记含「现行」+ 溯源齐全（meta.json 或正文「时效」头）。"""
    result = {"ok": False, "detail": ""}
    mark = spec_marks.get(rule_id)
    problems: list[str] = []
    if mark is None:
        problems.append("spec.md 规则表无此规则的「现行版本校验」标记")
    elif "现行" not in mark:
        problems.append(f"spec.md 时效标记为「{mark}」，不含「现行」")

    rel = basis_file[len("domain/"):] if basis_file.startswith("domain/") else basis_file
    abs_path = os.path.join(domain_root, rel)
    meta_path = os.path.splitext(abs_path)[0] + ".meta.json"
    provenance = None
    if os.path.isfile(meta_path):
        meta_text = read_text_any_encoding(meta_path)
        if meta_text:
            try:
                mj = json.loads(meta_text)
                src_url = str(mj.get("source_url", "")).strip()
                fetched = str(mj.get("fetched_at", "")).strip()
                if src_url and fetched:
                    provenance = f"meta.json（source_url + fetched_at={fetched}）"
                    # 佐证：corpus INDEX 状态（不作为硬条件，仅记录）
                    index_path = os.path.join(domain_root, "corpus", "INDEX.md")
                    mid = str(mj.get("id", "")).strip()
                    if os.path.isfile(index_path) and mid:
                        idx_text = read_text_any_encoding(index_path) or ""
                        row = next((ln for ln in idx_text.splitlines() if f"| {mid} |" in ln), "")
                        if row and not row.strip().startswith("| OK"):
                            problems.append(f"corpus INDEX.md 中 {mid} 状态非 OK：{row.strip()[:60]}")
                else:
                    problems.append("meta.json 缺 source_url 或 fetched_at")
            except json.JSONDecodeError:
                problems.append("meta.json 解析失败")
    if provenance is None:
        if file_text and "时效" in file_text:
            provenance = "文件正文「时效」头（资产层来源标注规范）"
        else:
            problems.append("无 meta.json 溯源，正文也无「时效」标注")

    if not problems:
        result.update(ok=True, detail=f"spec 标记「{mark}」；溯源：{provenance}")
    else:
        result["detail"] = "；".join(problems) + (f"；溯源：{provenance}" if provenance else "")
    return result


# ---------------------------------------------------------------------------
# 主流程
# ---------------------------------------------------------------------------

def verify_all(rules: list[dict], spec_marks: dict[str, str], domain_root: str) -> list[dict]:
    """逐规则核验，返回结果列表（含 PASS / DEMOTE / 设计内经验推断三类）。"""
    results: list[dict] = []
    for r in rules:
        rule_id, title, basis = r["rule_id"], r["title"], r["basis"]
        entry: dict = {"rule_id": rule_id, "title": title, "basis": basis, "checks": {}}

        if basis is None:
            # 设计内经验推断：产品内控口径（如双阈值），无监管依据——进待确认清单，不算核验失败
            entry["status"] = "经验推断（设计内）"
            entry["missing"] = ["无监管依据（产品内控口径，须财务科确认后方可升级为硬规则）"]
            entry["candidates"] = []
            results.append(entry)
            continue

        rel = basis["file"]
        abs_path = os.path.join(domain_root, rel[len("domain/"):] if rel.startswith("domain/") else rel)
        file_exists = os.path.isfile(abs_path)
        file_text = read_text_any_encoding(abs_path) if file_exists else None

        c_file = {"ok": file_exists,
                  "detail": f"解析到 {os.path.relpath(abs_path, domain_root).replace(os.sep, '/')}" if file_exists
                            else f"未找到：{abs_path}"}
        candidates = [] if file_exists else find_candidates(domain_root, rel)
        if candidates:
            c_file["detail"] += "；候选：" + "、".join(candidates)

        c_doc = check_doc_no(domain_root, rel, basis["doc_no"], file_text)
        c_art = check_article(basis["article"], file_text)
        c_time = check_timeliness(rule_id, spec_marks, domain_root, rel, file_text)

        entry["checks"] = {"file": c_file, "doc_no": c_doc, "article": c_art, "timeliness": c_time}
        entry["candidates"] = candidates
        missing = []
        if not c_file["ok"]:
            missing.append("依据文件缺失")
        if not c_doc["ok"]:
            missing.append(f"文号不可检索（{c_doc['detail']}）")
        if not c_art["ok"]:
            missing.append(f"条款不可检索（{c_art['detail']}）")
        if not c_time["ok"]:
            missing.append(f"时效存疑（{c_time['detail']}）")

        if missing:
            entry["status"] = "降级为经验推断（待确认）"
            entry["missing"] = missing
        else:
            entry["status"] = "现行有效（核验通过）"
            entry["missing"] = []
        results.append(entry)
    return results


def write_review_md(path: str, results: list[dict], domain_root: str, domain_candidates: list[str],
                    spec_marks_available: bool) -> None:
    passed = [e for e in results if e["status"].startswith("现行有效")]
    demoted = [e for e in results if e["status"].startswith("降级")]
    by_design = [e for e in results if e["status"].startswith("经验推断（设计内）")]

    lines: list[str] = []
    lines.append("# 规则依据语料核验（task 44）")
    lines.append("")
    lines.append(f"> 生成时间：{datetime.now().astimezone().isoformat(timespec='seconds')}  ")
    lines.append(f"> domain_root（实际路径）：`{domain_root}`  ")
    lines.append(f"> 候选解析路径：{' → '.join('`%s`' % c for c in domain_candidates)}  ")
    lines.append("> 规则表真源：`crates/costreview-core/src/rules/engine.rs::default_rules`（逐条解析依据四件套）  ")
    lines.append("> 时效标记来源：round 根 `spec.md` 规则表「现行版本校验」列" +
                 ("（已解析）" if spec_marks_available else "（**未找到 spec.md，时效仅做溯源检查**）"))
    lines.append("")
    lines.append("## 核验口径")
    lines.append("")
    lines.append("1. **文件存在**：依据 file 按 domain_root 真实路径解析（不硬编码凭印象路径），miss 打印候选；")
    lines.append("2. **文号可检索**：doc_no 在 依据文件正文 → 旁挂 .meta.json → corpus/INDEX.md → 正文核心字号 四级来源至少一处命中；")
    lines.append("3. **条款可检索**：article 整串命中，或拆词后 ≥3 字关键词命中；")
    lines.append("4. **时效现行**：spec.md 标记含「现行」且溯源齐全（meta.json source_url+fetched_at，或正文「时效」头）。")
    lines.append("")
    lines.append("## 结论摘要")
    lines.append("")
    lines.append(f"- 规则共 **{len(results)}** 条：带依据 {len(passed) + len(demoted)} 条，"
                 f"**核验通过（现行有效）{len(passed)} 条**，**降级为经验推断 {len(demoted)} 条**；"
                 f"另有设计内经验推断 {len(by_design)} 条（无监管依据，本就不进硬规则）。")
    lines.append("- 降级规则进运行时待确认清单（`reports/basis-pending.json`），**不参与硬判定**"
                 "（与内核 `rules/engine.rs::pending_confirmation` 同口径）。")
    lines.append("")
    lines.append("## 逐条核验结果")
    lines.append("")
    lines.append("| 规则 | 标题 | 依据文件 | 文号 | 条款 | 文件存在 | 文号可检索 | 条款可检索 | 时效现行 | 结论 |")
    lines.append("|---|---|---|---|---|---|---|---|---|---|")

    def mark(ok: bool) -> str:
        # 不用符号当标记（UI/报告纪律：中文已表意，emoji/符号图标一律禁止）
        return "是" if ok else "否"

    for e in results:
        b = e["basis"]
        if b is None:
            lines.append(f"| {e['rule_id']} | {e['title']} | —（无依据） | — | — | — | — | — | — | {e['status']} |")
            continue
        c = e["checks"]
        lines.append(
            f"| {e['rule_id']} | {e['title']} | `{b['file'].replace(os.sep, '/')}` | {b['doc_no']} | {b['article']} "
            f"| {mark(c['file']['ok'])} | {mark(c['doc_no']['ok'])} | {mark(c['article']['ok'])} | {mark(c['timeliness']['ok'])} "
            f"| {e['status']} |"
        )
    lines.append("")
    lines.append("## 命中来源与明细（审计核对）")
    lines.append("")
    for e in results:
        if e["basis"] is None:
            continue
        c = e["checks"]
        lines.append(f"- **{e['rule_id']}** {e['title']}")
        lines.append(f"  - 文件：{c['file']['detail']}")
        lines.append(f"  - 文号：{c['doc_no']['detail']}" + (f"（来源：{c['doc_no']['source']}）" if c["doc_no"]["source"] else ""))
        lines.append(f"  - 条款：{c['article']['detail']}")
        lines.append(f"  - 时效：{c['timeliness']['detail']}")
    lines.append("")
    lines.append("## 待确认清单（降级规则，运行时不进硬判定）")
    lines.append("")
    pending = demoted + by_design
    if not pending:
        lines.append("- 无")
    for e in pending:
        lines.append(f"### {e['rule_id']} —— {e['title']}")
        if e["basis"]:
            b = e["basis"]
            lines.append(f"- 依据：`{b['file']}`（{b['doc_no']}，{b['article']}）")
        lines.append(f"- 状态：{e['status']}")
        lines.append(f"- 缺什么：{'；'.join(e['missing'])}")
        if e["candidates"]:
            lines.append(f"- 实际检索到的候选：{'、'.join(e['candidates'])}")
        lines.append("")
    lines.append("## 复现命令")
    lines.append("")
    lines.append("```powershell")
    lines.append("cd cost-budget-recompute")
    lines.append("$env:PYTHONIOENCODING='utf-8'")
    lines.append("python -X utf8 python\\costreview\\verify_basis.py")
    lines.append("```")
    lines.append("")
    lines.append("> 退出码：0 = 全部带依据规则核验通过；1 = 存在降级；2 = 环境/解析错误。")
    lines.append("")

    with open(path, "w", encoding="utf-8", newline="\n") as fh:
        fh.write("\n".join(lines))


def main(argv: list[str] | None = None) -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")

    ap = argparse.ArgumentParser(
        description="规则依据语料版本校验（task 44）：文件存在 / 文号条款可检索 / 时效现行；失效项降级为经验推断",
        epilog="退出码：0 = 全部带依据规则核验通过；1 = 存在降级（经验推断）；2 = 环境/解析错误",
    )
    ap.add_argument("--domain-root", default=None, help="domain 资产层路径（默认按 COSTREVIEW_DOMAIN_ROOT → 仓库域资产层顺序解析）")
    ap.add_argument("--engine", default=ENGINE_RS, help="规则表真源 engine.rs（默认 crates/costreview-core/src/rules/engine.rs）")
    ap.add_argument("--spec", default=os.path.normpath(SPEC_MD), help="spec.md（默认 round 根，取「现行版本校验」列）")
    ap.add_argument("--report", default=os.path.join(REPORTS_DIR, "basis-review.md"), help="报告输出（默认 reports/basis-review.md）")
    ap.add_argument("--pending-json", default=os.path.join(REPORTS_DIR, "basis-pending.json"), help="待确认清单机读输出（默认 reports/basis-pending.json）")
    args = ap.parse_args(argv)

    if not os.path.isfile(args.engine):
        print(f"[basis][FAIL] 规则表文件不存在：{args.engine}", file=sys.stderr)
        return 2

    try:
        rules = parse_rules(args.engine)
    except ValueError as exc:
        print(f"[basis][FAIL] {exc}", file=sys.stderr)
        return 2
    spec_marks = parse_spec_timeliness(args.spec)
    domain_root, domain_candidates = resolve_domain_root(args.domain_root)
    if not domain_root or not os.path.isdir(domain_root):
        print(f"[basis][FAIL] domain_root 解析失败，候选：{'、'.join(domain_candidates)}。"
              f"请用 --domain-root 或环境变量 COSTREVIEW_DOMAIN_ROOT 指定", file=sys.stderr)
        return 2

    print(f"[basis] domain_root = {domain_root}")
    print(f"[basis] 规则表 = {os.path.relpath(args.engine, PROD_ROOT)}（{len(rules)} 条规则）")
    if not spec_marks:
        print(f"[basis][warn] 未解析到 spec.md 规则表时效标记（{args.spec}），时效核验降级为仅溯源检查", file=sys.stderr)

    results = verify_all(rules, spec_marks, domain_root)

    passed = [e for e in results if e["status"].startswith("现行有效")]
    demoted = [e for e in results if e["status"].startswith("降级")]
    by_design = [e for e in results if e["status"].startswith("经验推断（设计内）")]

    os.makedirs(os.path.dirname(args.report), exist_ok=True)
    write_review_md(args.report, results, domain_root, domain_candidates, bool(spec_marks))

    pending_doc = {
        "schema_version": 1,
        "generated_at": datetime.now().astimezone().isoformat(timespec="seconds"),
        "domain_root": domain_root,
        "rules_total": len(results),
        "rules_with_basis": len(passed) + len(demoted),
        "passed": len(passed),
        "demoted": len(demoted),
        "inferred_by_design": len(by_design),
        "pending_confirmation": [
            {
                "rule_id": e["rule_id"],
                "title": e["title"],
                "basis": e["basis"],
                "status": e["status"],
                "missing": e["missing"],
                "candidates": e["candidates"],
                "runtime_effect": "进待确认清单，不参与硬判定（须人工补齐依据并确认时效后方可升级）",
            }
            for e in demoted + by_design
        ],
    }
    with open(args.pending_json, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(pending_doc, fh, ensure_ascii=False, indent=2)
        fh.write("\n")

    # 控制台逐条摘要
    for e in results:
        flag = {"现行有效（核验通过）": "PASS", "降级为经验推断（待确认）": "DEMOTE", "经验推断（设计内）": "INFERRED-BY-DESIGN"}[e["status"]]
        basis_note = ""
        if e["basis"]:
            basis_note = f"｜{e['basis']['file'].replace(os.sep, '/')}｜{e['basis']['doc_no']}｜{e['basis']['article']}"
            if flag != "PASS":
                basis_note += f"｜缺：{'；'.join(e['missing'])}"
        else:
            basis_note = "｜无依据（设计内经验推断）"
        print(f"[basis][{flag}] {e['rule_id']} {e['title']}{basis_note}")

    print("")
    print(f"[basis] 结论：带依据 {len(passed) + len(demoted)} 条 → 核验通过 {len(passed)}，降级 {len(demoted)}；设计内经验推断 {len(by_design)} 条")
    print(f"[basis] 报告 → {args.report}")
    print(f"[basis] 待确认清单（机读） → {args.pending_json}")

    if demoted:
        print(f"[basis] 退出码 1：存在降级规则（{'、'.join(e['rule_id'] for e in demoted)}），须人工补齐依据", file=sys.stderr)
        return 1
    print("[basis] 退出码 0：全部带依据规则核验通过（现行有效）")
    return 0


if __name__ == "__main__":
    sys.exit(main())