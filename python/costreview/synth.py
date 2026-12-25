# -*- coding: utf-8 -*-
"""固定种子合成数据生成器（ChaosForge round_135 · task 18）。

用途：
    院内真实成本分摊明细本轮拿不到，本脚本以固定随机种子（默认 seed=20260301）
    生成一套可重跑、结构契约与 Rust 侧 types.rs CostRow / ingest/header.rs 词表
    一致的合成数据集，供取数、冗余估计、聚合与压力任务使用：

    1. 成本明细 CSV（UTF-8 主文件 + GB18030 变体，证明生僻字可落盘）：
       列 = 成本中心编码 / 成本中心名称 / 收费项目 / 成本要素 / 期间 / 金额 / 分摊规则编号。
       含负数冲销行、空收费项目行、落在 14 类费用之外的项目名行、近义科目别名行、
       含生僻字（U+20BB7 等）的科室名行、四种期间写法（2026-03 / 2026/03 / 202603 / 2026年3月）、
       千分位金额行（带引号合法写法 + 不带引号被拆列的脏写法）、约 2% 原样重复行、
       少量脏行（金额非数 / 缺列 / 空行）——脏行与重复行比例写入 manifest。
    2. 预算表 xlsx（openpyxl 不可用时退化为 CSV 并在 manifest 注明）：
       列 = 成本中心 / 收费项目 / 成本要素 / 期间 / 预算金额 / 预算版本，
       预算版本含 BV-2026-03 与 BV-2025-11 两版，≥2000 行。
    3. 差异说明 txt ≥20 份（科室口径自由文本，每份 3-10 段，
       含「低值耗材」「卫生材料」「诊疗费」「一般诊疗费」等近义表述，供语义对齐任务用）。
    4. 小规模真实形态样例 synth_detail_small.csv（≤50 行，多表头 + 缺列脏行）
       写入 tests/samples/，与压力集物理分离；绝不覆盖该目录既有三个夹具文件。
    5. 数据清单 reports/data-manifest.json：data_source / seed / 三个规模数字 /
       脏行与重复行比例 / 各文件 sha256 / 生成时间。

确定性约定（可重跑验收的基础）：
    - 全部随机数走 random.Random(seed) 实例，不用全局 random；
      主数据流顺序固定：明细 → 预算 → 差异说明；小样例用独立实例，不影响主数据流。
    - CSV 行尾固定 \\n；xlsx 经确定性重打包（固定 zip 时间戳与条目顺序、
      固定 core.xml 时间），同 seed 两次生成逐字节一致。
    - manifest 自身含 generated_at 时间戳，两次运行仅该字段不同，属预期。

参数：
    --seed INT         随机种子，默认 20260301
    --out DIR          压力集输出目录，默认 <产品根>/tests/stress
    --scale FLOAT      规模系数（明细基数 = 100000*scale），默认 1.0
    --manifest PATH    manifest 输出路径，默认 <产品根>/reports/data-manifest.json
    --samples-dir DIR  小样例输出目录，默认 <产品根>/tests/samples
    --no-samples       跳过小样例生成（压力集字节不受影响）

示例：
    python synth.py --seed 20260301 --out ..\\..\\tests\\stress

注意：合成数据只固化取数与聚合的结构契约，不冒充产品边界、不作准确率来源；
      tests/gold/ 的金标准样例不得由本生成器产出。
"""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import os
import random
import re
import sys
import zipfile
from datetime import datetime

# ---------------------------------------------------------------------------
# 路径常量
# ---------------------------------------------------------------------------

HERE = os.path.dirname(os.path.abspath(__file__))
PROD_ROOT = os.path.dirname(os.path.dirname(HERE))  # python/costreview -> cost-budget-recompute
DEFAULT_OUT = os.path.join(PROD_ROOT, "tests", "stress")
DEFAULT_MANIFEST = os.path.join(PROD_ROOT, "reports", "data-manifest.json")
DEFAULT_SAMPLES_DIR = os.path.join(PROD_ROOT, "tests", "samples")

# tests/samples/ 下 task 1 的既有夹具，本任务只新增文件，绝不覆盖
PROTECTED_SAMPLE_FILES = {"make_samples.py", "cost_detail_2026-03.csv", "budget_2026-03.xlsx"}

DETAIL_FILE = "cost_detail_stress.csv"
DETAIL_FILE_GB18030 = "cost_detail_stress_gb18030.csv"
BUDGET_FILE_XLSX = "budget_stress.xlsx"
BUDGET_FILE_CSV = "budget_stress.csv"
NOTES_DIRNAME = "variance_notes"
SMALL_SAMPLE_FILE = "synth_detail_small.csv"

# ---------------------------------------------------------------------------
# 业务词表（与 Rust 侧契约对齐）
# ---------------------------------------------------------------------------

# 明细列名：全部命中 ingest/header.rs HEADER_TOKENS 词表
DETAIL_HEADER = ["成本中心编码", "成本中心名称", "收费项目", "成本要素", "期间", "金额", "分摊规则编号"]
BUDGET_HEADER = ["成本中心编码", "收费项目", "成本要素", "期间", "预算金额", "预算版本"]

# 14 类费用受控词表（spec.md R7；domain/dictionaries/医保结算清单字段规范.md，
# 医保办发〔2021〕34 号 §1 医疗收费信息：床位/诊察/检查/化验/治疗/手术/护理/
# 卫生材料/西药/中药饮片/中成药/一般诊疗/挂号/其他）
COST_ITEMS_14 = [
    "床位费", "诊察费", "检查费", "化验费", "治疗费", "手术费", "护理费",
    "卫生材料费", "西药费", "中药饮片费", "中成药费", "一般诊疗费", "挂号费", "其他费",
]

# 落在 14 类之外的项目名（复算侧应标「口径外」单列，不硬塞）
OUT_OF_SCOPE_ITEMS = [
    "放射费", "麻醉费", "输血费", "陪护费", "空调费", "救护车费", "洗衣费", "体检套餐费",
]

# 近义别名（科目名近义不同义，供语义对齐与映射任务压测）
ALIAS_ITEMS = ["卫生材料", "诊费", "检验费", "药品费"]

# 成本要素（可缺失：缺失行不与带标签的预算行直接比较）
COST_ELEMENTS = ["固定成本", "变动成本"]
MISSING_ELEMENT_RATIO = 0.08

# 期间四种写法，归一后均为 2026-03
PERIOD_FORMATS = ["2026-03", "2026/03", "202603", "2026年3月"]

# 分摊规则编号（可缺失）
ALLOCATION_RULES = ["AR-01", "AR-02", "AR-03", "AR-04", "AR-05", "AR-06", "AR-07", "AR-08"]
MISSING_RULE_RATIO = 0.10

# 40 个明细侧成本中心（CC-1001..CC-1040）；CC-1002/CC-1004 科室名含生僻字
COST_CENTERS = [
    ("CC-1001", "心血管内科"), ("CC-1002", "肿瘤科髹病区"), ("CC-1003", "急诊科"),
    ("CC-1004", "𠮷星重症医学科"), ("CC-1005", "重症医学科"), ("CC-1006", "骨科"),
    ("CC-1007", "设备科"), ("CC-1008", "呼吸内科"), ("CC-1009", "消化内科"),
    ("CC-1010", "神经内科"), ("CC-1011", "内分泌科"), ("CC-1012", "肾内科"),
    ("CC-1013", "血液科"), ("CC-1014", "风湿免疫科"), ("CC-1015", "老年医学科"),
    ("CC-1016", "神经外科"), ("CC-1017", "泌尿外科"), ("CC-1018", "胸外科"),
    ("CC-1019", "心脏大血管外科"), ("CC-1020", "烧伤整形科"), ("CC-1021", "妇科"),
    ("CC-1022", "产科"), ("CC-1023", "新生儿科"), ("CC-1024", "小儿内科"),
    ("CC-1025", "小儿外科"), ("CC-1026", "眼科"), ("CC-1027", "耳鼻咽喉科"),
    ("CC-1028", "口腔科"), ("CC-1029", "皮肤科"), ("CC-1030", "精神心理科"),
    ("CC-1031", "康复医学科"), ("CC-1032", "疼痛科"), ("CC-1033", "全科医学科"),
    ("CC-1034", "中医科"), ("CC-1035", "针灸理疗科"), ("CC-1036", "感染性疾病科"),
    ("CC-1037", "病理科"), ("CC-1038", "医学影像科"), ("CC-1039", "超声医学科"),
    ("CC-1040", "输血科"),
]

# 35 个仅预算侧成本中心（CC-8001..CC-8035）：明细里没有对应行，
# 复算侧应暴露 unmatched，而不是猜合并
BUDGET_ONLY_CENTERS = [
    ("CC-8001", "医务科"), ("CC-8002", "护理部"), ("CC-8003", "财务科"),
    ("CC-8004", "信息科"), ("CC-8005", "总务科"), ("CC-8006", "基建科"),
    ("CC-8007", "保卫科"), ("CC-8008", "审计科"), ("CC-8009", "医保办"),
    ("CC-8010", "病案室"), ("CC-8011", "采购中心"), ("CC-8012", "消毒供应中心"),
    ("CC-8013", "中心药房"), ("CC-8014", "体检中心"), ("CC-8015", "门诊办公室"),
    ("CC-8016", "科教科"), ("CC-8017", "人事科"), ("CC-8018", "院办"),
    ("CC-8019", "监察室"), ("CC-8020", "工会"), ("CC-8021", "图书馆"),
    ("CC-8022", "车队"), ("CC-8023", "食堂管理"), ("CC-8024", "物业中心"),
    ("CC-8025", "洗涤中心"), ("CC-8026", "配餐中心"), ("CC-8027", "被服中心"),
    ("CC-8028", "氧气站"), ("CC-8029", "污水站"), ("CC-8030", "变电站"),
    ("CC-8031", "制冷站"), ("CC-8032", "电梯维保"), ("CC-8033", "保安中心"),
    ("CC-8034", "后勤仓库"), ("CC-8035", "院感科"),
]

BUDGET_VERSIONS = ["BV-2026-03", "BV-2025-11"]
BUDGET_PERIOD = "2026-03"

# 规模验收阈值（task.json id 18）
THRESHOLD_DETAIL_ROWS = 100000
THRESHOLD_BUDGET_ROWS = 2000
THRESHOLD_NOTE_FILES = 20

# 明细基数 / 重复行比例 / 脏行比例 / 冲销行比例 / 千分位行比例 / 空科目行比例
BASE_DETAIL_ROWS = 100000
DUPLICATE_RATIO = 0.02
DIRTY_RATIO = 0.003
REVERSAL_RATIO = 0.03
THOUSAND_SEP_RATIO = 0.10
EMPTY_ITEM_RATIO = 0.01
ALIAS_ITEM_RATIO = 0.03
OUT_OF_SCOPE_ITEM_RATIO = 0.05

NOTE_FILE_COUNT = 24


# ---------------------------------------------------------------------------
# 工具函数
# ---------------------------------------------------------------------------

def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _fmt_amount(amount: float, thousand_sep: bool) -> str:
    if thousand_sep:
        return f"{amount:,.2f}"
    return f"{amount:.2f}"


# 生僻字白名单（院内导出常见的冷僻字）+ GBK 基本区上界之外的字符都算生僻字。
# 髹 U+9AF9 在 GBK 基本区内但属冷僻字；𠮷 U+20BB7 是 GB18030 四字节扩展字。
RARE_CHARS = {"髹", "𠮷"}
GBK_BASIC_MAX = 0x9FA5


def _is_rare_char_name(name: str) -> bool:
    """科室名是否含生僻字（白名单字符，或 GBK 基本区之外的字符）。"""
    return any(ch in RARE_CHARS or ord(ch) > GBK_BASIC_MAX for ch in name)


def _write_deterministic_xlsx(wb, path: str) -> None:
    """openpyxl 保存后做确定性重打包：固定条目顺序与 zip 时间戳、固定 core.xml 时间。

    不做这一步，xlsx 内 zip 时间戳会导致同 seed 两次生成 sha256 不一致。
    """
    tmp = path + ".tmp"
    wb.save(tmp)
    with zipfile.ZipFile(tmp) as zin:
        names = zin.namelist()
        # [Content_Types].xml 置首，其余按名排序，保证条目顺序确定
        ordered = sorted(names, key=lambda n: (n != "[Content_Types].xml", n))
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as zout:
            for name in ordered:
                data = zin.read(name)
                if name == "docProps/core.xml":
                    data = re.sub(
                        rb"(<dcterms:created[^>]*>)[^<]*(</dcterms:created>)",
                        rb"\g<1>1980-01-01T00:00:00Z\g<2>", data)
                    data = re.sub(
                        rb"(<dcterms:modified[^>]*>)[^<]*(</dcterms:modified>)",
                        rb"\g<1>1980-01-01T00:00:00Z\g<2>", data)
                zi = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
                zi.compress_type = zipfile.ZIP_DEFLATED
                zi.external_attr = 0o600 << 16
                zout.writestr(zi, data)
    os.remove(tmp)


def _write_xlsx(rows: list, path: str) -> None:
    from openpyxl import Workbook

    wb = Workbook()
    ws = wb.active
    ws.title = "2026-03 预算(合成)"
    wb.properties.creator = "costreview-synth"
    wb.properties.created = datetime(1980, 1, 1)
    wb.properties.modified = datetime(1980, 1, 1)
    ws.merge_cells(start_row=1, start_column=1, end_row=1, end_column=len(BUDGET_HEADER))
    ws.cell(row=1, column=1, value="XX市第一人民医院 2026年3月 成本预算表（合成样例 synthetic=true）")
    ws.append(BUDGET_HEADER)
    for row in rows:
        ws.append(list(row))
    _write_deterministic_xlsx(wb, path)


def _write_budget_csv(rows: list, path: str) -> None:
    with open(path, "w", encoding="utf-8", newline="") as fh:
        w = csv.writer(fh, lineterminator="\n")
        w.writerow(["合成样例标题行（openpyxl/xlsxwriter 均不可用时的退化输出）"])
        w.writerow(BUDGET_HEADER)
        for row in rows:
            w.writerow(row)


# ---------------------------------------------------------------------------
# 明细生成
# ---------------------------------------------------------------------------

def generate_detail_rows(rng: random.Random, n_base: int) -> dict:
    """生成明细数据行（不含表头/前置说明），返回 (行列表, 统计)。

    行内字段顺序与 DETAIL_HEADER 一致；脏行以「字段数不符 / 金额非数 / 空行」
    的真实形态混入，重复行为前一行原样复制（插在其后）。
    """
    n_dup = int(n_base * DUPLICATE_RATIO)
    n_dirty = int(n_base * DIRTY_RATIO)

    rows: list[list[str]] = []
    stats = {
        "reversal_rows": 0, "thousand_sep_rows": 0, "empty_item_rows": 0,
        "missing_element_rows": 0, "missing_rule_rows": 0, "alias_item_rows": 0,
        "out_of_scope_item_rows": 0, "rare_char_rows": 0,
        "period_format_counts": {p: 0 for p in PERIOD_FORMATS},
    }

    for _ in range(n_base):
        cc, cc_name = COST_CENTERS[rng.randrange(len(COST_CENTERS))]
        r = rng.random()
        if r < EMPTY_ITEM_RATIO:
            item = ""
            stats["empty_item_rows"] += 1
        elif r < EMPTY_ITEM_RATIO + OUT_OF_SCOPE_ITEM_RATIO:
            item = OUT_OF_SCOPE_ITEMS[rng.randrange(len(OUT_OF_SCOPE_ITEMS))]
            stats["out_of_scope_item_rows"] += 1
        elif r < EMPTY_ITEM_RATIO + OUT_OF_SCOPE_ITEM_RATIO + ALIAS_ITEM_RATIO:
            item = ALIAS_ITEMS[rng.randrange(len(ALIAS_ITEMS))]
            stats["alias_item_rows"] += 1
        else:
            item = COST_ITEMS_14[rng.randrange(len(COST_ITEMS_14))]

        if rng.random() < MISSING_ELEMENT_RATIO:
            element = ""
            stats["missing_element_rows"] += 1
        else:
            element = COST_ELEMENTS[rng.randrange(2)]

        period = PERIOD_FORMATS[rng.randrange(len(PERIOD_FORMATS))]
        stats["period_format_counts"][period] += 1

        amount = round(rng.lognormvariate(9.0, 1.2), 2)
        if amount <= 0:
            amount = round(rng.uniform(50, 5000), 2)
        if rng.random() < REVERSAL_RATIO:
            amount = -amount
            stats["reversal_rows"] += 1
        thousand_sep = rng.random() < THOUSAND_SEP_RATIO
        if thousand_sep:
            stats["thousand_sep_rows"] += 1

        if rng.random() < MISSING_RULE_RATIO:
            rule = ""
            stats["missing_rule_rows"] += 1
        else:
            rule = ALLOCATION_RULES[rng.randrange(len(ALLOCATION_RULES))]

        if _is_rare_char_name(cc_name):
            stats["rare_char_rows"] += 1

        rows.append([cc, cc_name, item, element, period,
                     _fmt_amount(amount, thousand_sep), rule])

    # 重复行：约 2%，原样复制插在被复制行之后（确定性：先定源下标集合再单遍重建）
    dup_sources = set(rng.sample(range(n_base), n_dup))
    final: list[list[str]] = []
    for idx, row in enumerate(rows):
        final.append(row)
        if idx in dup_sources:
            final.append(list(row))

    # 脏行：金额非数 / 缺列 / 千分位未加引号被拆列 / 空行，轮换混入
    dirty_kinds = ["amount_na", "amount_empty", "amount_dash",
                   "missing_columns", "split_thousand", "empty_row"]
    dirty_stats = {k: 0 for k in dirty_kinds}
    for i in range(n_dirty):
        kind = dirty_kinds[i % len(dirty_kinds)]
        dirty_stats[kind] += 1
        base = rows[rng.randrange(n_base)]
        cc, cc_name, item, element, period, _amt, rule = base
        if kind == "amount_na":
            final.append([cc, cc_name, item, element, period, "N/A", rule])
        elif kind == "amount_empty":
            final.append([cc, cc_name, item, element, period, "", rule])
        elif kind == "amount_dash":
            final.append([cc, cc_name, item, element, period, "-", rule])
        elif kind == "missing_columns":
            final.append([cc, cc_name, ""])
        elif kind == "split_thousand":
            # 金额 9,800.00 未加引号 → 被逗号拆成两列，整行 8 列（列名行 7 列）
            final.append([cc, cc_name, item, element, period, "9", "800.00", rule])
        else:
            final.append([])

    stats["dirty_rows"] = n_dirty
    stats["dirty_kind_counts"] = dirty_stats
    stats["duplicate_rows"] = n_dup
    stats["total_rows"] = len(final)
    return {"rows": final, "stats": stats}


def write_detail_csv(rows: list[list[str]], path: str, encoding: str) -> None:
    """写明细 CSV：2 行前置说明（模拟院内导出多表头）+ 列名行 + 数据行。"""
    with open(path, "w", encoding=encoding, newline="") as fh:
        fh.write("XX市第一人民医院 2026年3月 科室成本分摊明细表（合成样例 synthetic=true）\n")
        fh.write("导出时间：2026-04-03 09:12:33    币种：人民币    单位：元    口径：按成本中心归集\n")
        w = csv.writer(fh, lineterminator="\n")
        w.writerow(DETAIL_HEADER)
        for row in rows:
            w.writerow(row)


# ---------------------------------------------------------------------------
# 预算生成
# ---------------------------------------------------------------------------

def generate_budget_rows(rng: random.Random) -> tuple[list, dict]:
    """预算表行：75 个成本中心 × 14 类科目 × 2 个预算版本 = 2100 行。

    含「仅预算侧」成本中心（明细无对应行，复算应标 unmatched）与少量
    缺成本要素行（口径不可比，不得与带标签明细行直比）。
    """
    all_centers = COST_CENTERS + BUDGET_ONLY_CENTERS
    rows: list[list] = []
    missing_element = 0
    for cc, _cc_name in all_centers:
        for item in COST_ITEMS_14:
            base_amount = round(rng.lognormvariate(8.5, 1.0), 2)
            if base_amount <= 0:
                base_amount = round(rng.uniform(100, 3000), 2)
            for version in BUDGET_VERSIONS:
                if version == BUDGET_VERSIONS[0]:
                    amount = base_amount
                else:
                    # 旧版本金额与新版有偏差，供「预算版本不可比却直比」负例压测
                    amount = round(base_amount * rng.uniform(0.85, 1.15), 2)
                element = ""
                if rng.random() < 0.05:
                    element = ""
                    missing_element += 1
                else:
                    element = COST_ELEMENTS[rng.randrange(2)]
                rows.append([cc, item, element, BUDGET_PERIOD, amount, version])
    stats = {
        "budget_rows": len(rows),
        "budget_centers": len(all_centers),
        "budget_only_centers": len(BUDGET_ONLY_CENTERS),
        "budget_missing_element_rows": missing_element,
        "budget_versions": BUDGET_VERSIONS,
    }
    return rows, stats


# ---------------------------------------------------------------------------
# 差异说明生成
# ---------------------------------------------------------------------------

_NOTE_OPTIONAL_PARAGRAPHS = [
    "化验与检验口径：本科室把「化验费」「检验费」与部分检查项目混在一张申请单上，"
    "成本系统按开单科室归集后，与预算表的化验费科目出现口径差，建议复算时按单据拆分。",
    "药品近义表述：说明里写的「药品费」实际包含西药费与中成药费两块，"
    "与预算侧按发药数量归集的药品材料费不是同一口径，差异说明只能作解释线索，不能改数。",
    "成本要素正交：预算侧用人员经费、材料经费、折旧、水电等成本要素口径，"
    "明细侧是收费科目口径，两条轴不得裸合并；缺成本要素标签的行本次未参与同比。",
    "预算版本：本说明参照 BV-2025-11 旧版预算编写，与 BV-2026-03 现行版不可直比，"
    "差异率以现行版为准，旧版仅作过程留痕。",
    "冲销与重复：本月含退费冲销行与导出重复行，重复行已按只留首次处理，"
    "冲销行按负数原值参与汇总，请复核冲销原因栏。",
    "业务量因素：本月出院人次较预算口径增长，床位费与护理费自然超支，"
    "属正常波动还是口径差，建议结合绝对金额阈值判断，不单看差异率。",
    "一次性支出：本月购入一次性设备一台，计入其他费，属一次性因素，"
    "建议复算时单列，不进常态差异。",
    "分摊规则：部分共用成本按 AR-01 至 AR-08 规则分摊进本科室，"
    "规则权重由财务科年度文件给定，明细行缺分摊规则编号的已单列待确认。",
    "缺项说明：个别行收费项目为空或成本要素为空，属源系统导出缺项，"
    "本说明不替其猜测归属，列入待确认清单。",
    "口径外项目：说明中提到的「陪护费」「空调费」不在 14 类费用受控词表内，"
    "复算侧应标口径外单列，不得硬塞进其他费。",
]


def generate_variance_notes(rng: random.Random, out_dir: str) -> list[dict]:
    """生成 ≥20 份科室差异说明 txt（每份 3-10 段，含近义表述）。"""
    notes_dir = os.path.join(out_dir, NOTES_DIRNAME)
    os.makedirs(notes_dir, exist_ok=True)
    written: list[dict] = []
    cn_nums = "一二三四五六七八九十"
    for i in range(NOTE_FILE_COUNT):
        cc, cc_name = COST_CENTERS[i % len(COST_CENTERS)]
        # 必含 3 段 + 可选 0-7 段，总段数控制在 3-10
        n_optional = rng.randint(0, 7)
        optional = rng.sample(_NOTE_OPTIONAL_PARAGRAPHS, n_optional)
        amt_a = round(rng.lognormvariate(9.5, 1.0), 2)
        amt_b = round(amt_a * rng.uniform(0.8, 1.3), 2)
        body = [
            f"总体情况：{cc_name}（{cc}）2026年3月实际发生合计约 {amt_a:,.2f} 元，"
            f"预算口径约 {amt_b:,.2f} 元，差异由口径差、业务量与一次性因素共同造成，"
            f"本说明为科室自述（synthetic=true），只作解释线索，不作数字来源。",
            "低值耗材与卫生材料：科室台账里「低值耗材」「卫生材料」「一次性耗材」"
            "常混用，预算表科目为卫生材料费，三者范围不一致，"
            "建议复算时先做科目名近义对齐，再比较金额。",
            "诊疗费与一般诊疗：说明中「诊疗费」有时指诊察费加治疗费之和，"
            "与受控词表里的一般诊疗费不是同一科目，需按单据明细拆分核对。",
        ]
        body.extend(optional)
        assert 3 <= len(body) <= 10, len(body)
        paragraphs = [f"{cn_nums[j]}、{p}" for j, p in enumerate(body)]
        fname = f"variance_note_{i + 1:02d}.txt"
        path = os.path.join(notes_dir, fname)
        with open(path, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(f"科室成本差异说明 · {cc} {cc_name} · 2026-03（合成样例 synthetic=true）\n")
            fh.write("编制口径：科室自述（非权威）    关联预算版本：BV-2026-03 / BV-2025-11\n\n")
            fh.write("\n\n".join(paragraphs))
            fh.write("\n")
        written.append({"file": os.path.join(NOTES_DIRNAME, fname),
                        "cost_center": cc, "paragraphs": len(paragraphs)})
    return written


# ---------------------------------------------------------------------------
# 小规模真实形态样例（tests/samples/ 新增文件，不覆盖既有夹具）
# ---------------------------------------------------------------------------

def generate_small_sample(rng: random.Random) -> list[list]:
    """≤50 行小样例：多表头 + 缺列/非数金额/拆列等脏行 + 各类特殊形态。

    用独立 Random 实例（调用方传入），不消耗主数据流随机数，
    因此 --no-samples 与否不影响压力集字节。
    """
    rows: list[list] = [
        # 正常行，四种期间写法各一条
        ["CC-1001", "心血管内科", "床位费", "固定成本", "2026-03", "12500.00", "AR-01"],
        ["CC-1001", "心血管内科", "诊察费", "变动成本", "2026/03", "3200.50", "AR-02"],
        ["CC-1008", "呼吸内科", "卫生材料费", "变动成本", "202603", "860.00", "AR-03"],
        ["CC-1009", "消化内科", "化验费", "固定成本", "2026年3月", "1240.00", "AR-01"],
        # 重复行（与第 1 条数据行逐字段相同）
        ["CC-1001", "心血管内科", "床位费", "固定成本", "2026-03", "12500.00", "AR-01"],
        # 千分位金额（带引号合法写法，csv.writer 自动加引号）
        ["CC-1001", "心血管内科", "治疗费", "变动成本", "2026-03", "18,900.50", "AR-02"],
        # 负数冲销
        ["CC-1002", "肿瘤科髹病区", "卫生材料费", "变动成本", "2026-03", "-1200.00", "AR-03"],
        # 缺成本要素（口径不可比）
        ["CC-1003", "急诊科", "诊察费", "", "2026-03", "3200.00", "AR-02"],
        # 生僻字科室名 + 缺分摊规则编号
        ["CC-1004", "𠮷星重症医学科", "治疗费", "变动成本", "2026-03", "4100.00", ""],
        # 落在 14 类之外的项目名
        ["CC-1005", "重症医学科", "陪护费", "变动成本", "2026-03", "260.00", "AR-04"],
        # 近义别名科目
        ["CC-1006", "骨科", "卫生材料", "变动成本", "2026-03", "980.00", "AR-03"],
        # 金额非数
        ["CC-1005", "重症医学科", "诊察费", "变动成本", "2026-03", "N/A", "AR-02"],
        # 千分位未加引号被拆列（8 列，列名行 7 列）
        ["CC-1005", "重症医学科", "床位费", "固定成本", "2026-03", "9", "800.00", "AR-01"],
        # 缺列
        ["CC-1006", "骨科", ""],
        # 收费项目为空
        ["CC-1007", "设备科", "", "固定成本", "2026-03", "900.00", "AR-04"],
        # 空行
        [],
    ]
    # 再用 rng 补几条正常行，把数据行凑到 ≤50 行总量内（含前置说明与表头）
    while len(rows) < 34:
        cc, cc_name = COST_CENTERS[rng.randrange(len(COST_CENTERS))]
        item = COST_ITEMS_14[rng.randrange(len(COST_ITEMS_14))]
        element = COST_ELEMENTS[rng.randrange(2)] if rng.random() > 0.1 else ""
        period = PERIOD_FORMATS[rng.randrange(len(PERIOD_FORMATS))]
        amount = round(rng.lognormvariate(8.0, 1.1), 2)
        rule = ALLOCATION_RULES[rng.randrange(len(ALLOCATION_RULES))] if rng.random() > 0.12 else ""
        rows.append([cc, cc_name, item, element, period, f"{amount:.2f}", rule])
    return rows


def write_small_sample(rows: list[list], samples_dir: str) -> dict:
    target = os.path.join(samples_dir, SMALL_SAMPLE_FILE)
    if os.path.basename(target) in PROTECTED_SAMPLE_FILES:
        raise RuntimeError(f"拒绝覆盖受保护夹具：{target}")
    os.makedirs(samples_dir, exist_ok=True)
    with open(target, "w", encoding="utf-8", newline="") as fh:
        fh.write("XX市第一人民医院 2026年3月 科室成本分摊明细表（小规模合成样例 synthetic=true）\n")
        fh.write("导出时间：2026-04-03 09:12:33    币种：人民币    单位：元    用途：单测边界\n")
        w = csv.writer(fh, lineterminator="\n")
        w.writerow(DETAIL_HEADER)
        for row in rows:
            w.writerow(row)
    total_lines = sum(1 for _ in open(target, "r", encoding="utf-8"))
    if total_lines > 50:
        raise RuntimeError(f"小样例超过 50 行：{total_lines}")
    return {"file": target, "rows_including_preamble": total_lines,
            "data_rows": len(rows), "sha256": sha256_file(target)}


# ---------------------------------------------------------------------------
# manifest
# ---------------------------------------------------------------------------

def collect_file_hashes(out_dir: str) -> dict:
    files = {}
    for root, _dirs, names in os.walk(out_dir):
        for name in sorted(names):
            path = os.path.join(root, name)
            rel = os.path.relpath(path, out_dir).replace(os.sep, "/")
            files[rel] = {"sha256": sha256_file(path), "bytes": os.path.getsize(path)}
    return dict(sorted(files.items()))


def build_manifest(generator: str, data_source: str, seed: int, scale: float,
                   out_dir: str, detail_stats: dict, budget_stats: dict,
                   budget_file: str, budget_format: str,
                   notes: list[dict], fallback_reason: str | None,
                   small_sample: dict | None) -> dict:
    total = detail_stats["total_rows"]
    manifest = {
        "schema_version": 1,
        "generated_at": datetime.now().astimezone().isoformat(timespec="seconds"),
        "generator": generator,
        "data_source": data_source,
        "synthetic": data_source == "synthetic",
        "seed": seed,
        "scale": scale,
        "fallback_reason": fallback_reason,
        "thresholds": {
            "detail_rows_min": THRESHOLD_DETAIL_ROWS,
            "budget_rows_min": THRESHOLD_BUDGET_ROWS,
            "variance_notes_min": THRESHOLD_NOTE_FILES,
        },
        "dataset": {
            "out_dir": os.path.relpath(out_dir, PROD_ROOT).replace(os.sep, "/"),
            "detail_file": DETAIL_FILE,
            "detail_file_gb18030": DETAIL_FILE_GB18030,
            "detail_rows": total,
            "detail_base_rows": int(BASE_DETAIL_ROWS * scale),
            "detail_encoding_main": "utf-8",
            "detail_encoding_variant": "gb18030",
            "budget_file": budget_file,
            "budget_file_format": budget_format,
            "budget_rows": budget_stats["budget_rows"],
            "budget_centers": budget_stats["budget_centers"],
            "budget_only_centers": budget_stats["budget_only_centers"],
            "budget_versions": budget_stats["budget_versions"],
            "budget_missing_element_rows": budget_stats["budget_missing_element_rows"],
            "variance_notes_dir": NOTES_DIRNAME,
            "variance_note_files": len(notes),
            "dirty_rows": detail_stats["dirty_rows"],
            "dirty_ratio": round(detail_stats["dirty_rows"] / total, 6),
            "dirty_kind_counts": detail_stats["dirty_kind_counts"],
            "duplicate_rows": detail_stats["duplicate_rows"],
            "duplicate_ratio": round(detail_stats["duplicate_rows"] / total, 6),
            "reversal_rows": detail_stats["reversal_rows"],
            "thousand_separator_rows": detail_stats["thousand_sep_rows"],
            "empty_item_rows": detail_stats["empty_item_rows"],
            "alias_item_rows": detail_stats["alias_item_rows"],
            "out_of_scope_item_rows": detail_stats["out_of_scope_item_rows"],
            "missing_cost_element_rows": detail_stats["missing_element_rows"],
            "missing_allocation_rule_rows": detail_stats["missing_rule_rows"],
            "rare_char_department_rows": detail_stats["rare_char_rows"],
            "period_format_counts": detail_stats["period_format_counts"],
            "cost_centers_detail": len(COST_CENTERS),
        },
        "variance_notes": notes,
        "files": collect_file_hashes(out_dir),
    }
    if small_sample is not None:
        manifest["small_samples"] = {
            "file": os.path.relpath(small_sample["file"], PROD_ROOT).replace(os.sep, "/"),
            "rows_including_preamble": small_sample["rows_including_preamble"],
            "data_rows": small_sample["data_rows"],
            "sha256": small_sample["sha256"],
            "note": "新增于 tests/samples/，未覆盖既有三个 task 1 夹具",
        }
    return manifest


def write_manifest(manifest: dict, path: str) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(manifest, fh, ensure_ascii=False, indent=2)
        fh.write("\n")


# ---------------------------------------------------------------------------
# 总装
# ---------------------------------------------------------------------------

def generate_dataset(seed: int, out_dir: str, scale: float,
                     samples_dir: str | None = None,
                     generator: str = "synth.py") -> dict:
    """生成完整合成数据集并返回 manifest dict（写文件，不写 manifest 本体）。

    fetch_data.py 降级路径与本函数共用，保证两条入口产出逐字节一致。
    """
    os.makedirs(out_dir, exist_ok=True)
    rng = random.Random(seed)  # 主数据流唯一随机源，顺序固定

    detail = generate_detail_rows(rng, int(BASE_DETAIL_ROWS * scale))
    write_detail_csv(detail["rows"], os.path.join(out_dir, DETAIL_FILE), "utf-8")
    write_detail_csv(detail["rows"], os.path.join(out_dir, DETAIL_FILE_GB18030), "gb18030")

    budget_rows, budget_stats = generate_budget_rows(rng)
    budget_format = "xlsx"
    budget_file = BUDGET_FILE_XLSX
    try:
        _write_xlsx(budget_rows, os.path.join(out_dir, BUDGET_FILE_XLSX))
    except ImportError as exc:  # openpyxl 不可用 → 退化 CSV，manifest 注明
        budget_format = "csv"
        budget_file = BUDGET_FILE_CSV
        _write_budget_csv(budget_rows, os.path.join(out_dir, BUDGET_FILE_CSV))
        print(f"[warn] openpyxl 不可用（{exc}），预算表退化为 CSV：{budget_file}", file=sys.stderr)

    notes = generate_variance_notes(rng, out_dir)

    small_sample = None
    if samples_dir is not None:
        # 小样例用独立 Random 实例，不消耗主数据流
        small_rows = generate_small_sample(random.Random(seed))
        small_sample = write_small_sample(small_rows, samples_dir)

    manifest = build_manifest(
        generator=generator,
        data_source="synthetic",
        seed=seed,
        scale=scale,
        out_dir=out_dir,
        detail_stats=detail["stats"],
        budget_stats=budget_stats,
        budget_file=budget_file,
        budget_format=budget_format,
        notes=notes,
        fallback_reason=None,
        small_sample=small_sample,
    )
    return manifest


def check_thresholds(manifest: dict) -> list[str]:
    ds = manifest["dataset"]
    problems = []
    if ds["detail_rows"] < THRESHOLD_DETAIL_ROWS:
        problems.append(f"明细行数 {ds['detail_rows']} < {THRESHOLD_DETAIL_ROWS}")
    if ds["budget_rows"] < THRESHOLD_BUDGET_ROWS:
        problems.append(f"预算行数 {ds['budget_rows']} < {THRESHOLD_BUDGET_ROWS}")
    if ds["variance_note_files"] < THRESHOLD_NOTE_FILES:
        problems.append(f"差异说明 {ds['variance_note_files']} < {THRESHOLD_NOTE_FILES}")
    return problems


def main(argv: list[str] | None = None) -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")

    ap = argparse.ArgumentParser(description="固定种子合成数据生成器（task 18）")
    ap.add_argument("--seed", type=int, default=20260301, help="随机种子（默认 20260301）")
    ap.add_argument("--out", default=DEFAULT_OUT, help="压力集输出目录（默认 tests/stress）")
    ap.add_argument("--scale", type=float, default=1.0, help="规模系数（默认 1.0）")
    ap.add_argument("--manifest", default=DEFAULT_MANIFEST, help="manifest 输出路径")
    ap.add_argument("--samples-dir", default=DEFAULT_SAMPLES_DIR, help="小样例输出目录")
    ap.add_argument("--no-samples", action="store_true", help="跳过小样例生成")
    args = ap.parse_args(argv)

    manifest = generate_dataset(
        seed=args.seed,
        out_dir=args.out,
        scale=args.scale,
        samples_dir=None if args.no_samples else args.samples_dir,
        generator="synth.py",
    )
    write_manifest(manifest, args.manifest)

    ds = manifest["dataset"]
    print(f"[synth] data_source={manifest['data_source']} synthetic={manifest['synthetic']} seed={manifest['seed']}")
    print(f"[synth] 明细行数={ds['detail_rows']}（阈值≥{THRESHOLD_DETAIL_ROWS}） "
          f"预算行数={ds['budget_rows']}（阈值≥{THRESHOLD_BUDGET_ROWS}） "
          f"差异说明={ds['variance_note_files']} 份（阈值≥{THRESHOLD_NOTE_FILES}）")
    print(f"[synth] 脏行={ds['dirty_rows']}（{ds['dirty_ratio']:.4%}） "
          f"重复行={ds['duplicate_rows']}（{ds['duplicate_ratio']:.4%}）")
    print(f"[synth] manifest -> {args.manifest}")

    problems = check_thresholds(manifest)
    if problems:
        for p in problems:
            print(f"[synth][FAIL] {p}", file=sys.stderr)
        return 1
    print("[synth] 规模验收：全部达标")
    return 0


if __name__ == "__main__":
    sys.exit(main())
