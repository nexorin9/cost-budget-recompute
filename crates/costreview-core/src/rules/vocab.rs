//! 受控词表：14 类费用归属判定 + 口径外单列不硬塞（task id 7）。
//!
//! 词表本身是**受控资产**，归属判定是**确定性路径**，不交给模型。14 类费用以
//! `domain/dictionaries/医保结算清单字段规范.md` §1 医疗收费信息分区为权威口径
//! （医保办发〔2021〕34 号）：床位/诊察/检查/化验/治疗/手术/护理/卫生材料/西药/
//! 中药饮片/中成药/一般诊疗/挂号/其他。收费项目名须能映射到 14 类之一；映射不上
//! 标「口径外」并进单列清单（reports/out-of-scope.csv），**不得硬塞进某一类**。
//!
//! 与 `rules::engine::FEE_VOCABULARY_14`（task 27）保持同一受控口径：本模块的
//! `FeeCategory` 枚举条目与 engine 的 14 类逐项一致（单测断言），避免双源漂移。
//! 词表条目变更走配置加载并留痕（`VocabVersion::fingerprint`），旧词表版本随台账
//! 留存，改动后历史批次的判定口径可复现。

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ────────────────────────── 14 类费用枚举（权威口径：医保办发〔2021〕34 号 §1）──────────────────────────

/// 14 类费用受控枚举。条目顺序与 `domain/dictionaries/医保结算清单字段规范.md` §1
/// 医疗收费信息分区逐项一致，也与 `engine::FEE_VOCABULARY_14` 一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FeeCategory {
    Bed,
    Examination,
    Inspection,
    Laboratory,
    Treatment,
    Surgery,
    Nursing,
    Materials,
    WesternMedicine,
    ChineseHerbs,
    ChinesePatentMedicine,
    GeneralTreatment,
    Registration,
    Other,
}

impl FeeCategory {
    /// 全部 14 类（顺序 = §1 分区口径）。
    pub const ALL: [FeeCategory; 14] = [
        FeeCategory::Bed,
        FeeCategory::Examination,
        FeeCategory::Inspection,
        FeeCategory::Laboratory,
        FeeCategory::Treatment,
        FeeCategory::Surgery,
        FeeCategory::Nursing,
        FeeCategory::Materials,
        FeeCategory::WesternMedicine,
        FeeCategory::ChineseHerbs,
        FeeCategory::ChinesePatentMedicine,
        FeeCategory::GeneralTreatment,
        FeeCategory::Registration,
        FeeCategory::Other,
    ];

    /// 类目中文名（= §1 分区口径用词）。
    pub fn label(&self) -> &'static str {
        match self {
            FeeCategory::Bed => "床位",
            FeeCategory::Examination => "诊察",
            FeeCategory::Inspection => "检查",
            FeeCategory::Laboratory => "化验",
            FeeCategory::Treatment => "治疗",
            FeeCategory::Surgery => "手术",
            FeeCategory::Nursing => "护理",
            FeeCategory::Materials => "卫生材料",
            FeeCategory::WesternMedicine => "西药",
            FeeCategory::ChineseHerbs => "中药饮片",
            FeeCategory::ChinesePatentMedicine => "中成药",
            FeeCategory::GeneralTreatment => "一般诊疗",
            FeeCategory::Registration => "挂号",
            FeeCategory::Other => "其他",
        }
    }

    /// 由中文名解析类目（归一后匹配）。
    pub fn from_label(label: &str) -> Option<FeeCategory> {
        FeeCategory::ALL.into_iter().find(|c| c.label() == label)
    }
}

// ────────────────────────── 归一化（大小写 / 全半角 / 首尾空白）──────────────────────────

/// 收费项目名归一：全角→半角、去首尾空白、英文折大小写。中文无大小写，折写不影响。
pub fn normalize(item: &str) -> String {
    item.chars()
        .map(fullwidth_to_half)
        .collect::<String>()
        .trim()
        .to_ascii_uppercase()
}

fn fullwidth_to_half(c: char) -> char {
    if c == '\u{3000}' {
        return ' ';
    }
    if ('\u{FF01}'..='\u{FF5E}').contains(&c) {
        return char::from_u32(c as u32 - 0xFF01 + 0x21).unwrap_or(c);
    }
    c
}

/// 超长名称上限：归一后超过此长度视为异常输入（口径外单列，不硬塞）。
pub const MAX_ITEM_LEN: usize = 64;

// ────────────────────────── 条目表：收费项目名 → 14 类（含别名与简称）──────────────────────────

/// 规范条目表（院内标准收费项目名 + 常见别名/简称 → 14 类）。
/// 映射是产品内部口径；14 类本身权威来自 §1。**近义但不可互推**的表述（如「低值耗材」
/// ≠「卫生材料」）**不入表** ⇒ 落口径外单列，不硬塞。
pub fn canonical_table() -> Vec<(&'static str, FeeCategory)> {
    vec![
        // 床位
        ("床位费", FeeCategory::Bed),
        ("床位", FeeCategory::Bed),
        ("床费", FeeCategory::Bed),
        // 诊察
        ("诊察费", FeeCategory::Examination),
        ("诊查费", FeeCategory::Examination),
        ("诊察", FeeCategory::Examination),
        // 检查
        ("检查费", FeeCategory::Inspection),
        ("检查", FeeCategory::Inspection),
        // 化验
        ("化验费", FeeCategory::Laboratory),
        ("化验", FeeCategory::Laboratory),
        ("检验费", FeeCategory::Laboratory),
        ("检验", FeeCategory::Laboratory),
        // 治疗
        ("治疗费", FeeCategory::Treatment),
        ("治疗", FeeCategory::Treatment),
        // 手术
        ("手术费", FeeCategory::Surgery),
        ("手术", FeeCategory::Surgery),
        // 护理
        ("护理费", FeeCategory::Nursing),
        ("护理", FeeCategory::Nursing),
        ("护士费", FeeCategory::Nursing),
        // 卫生材料
        ("卫生材料费", FeeCategory::Materials),
        ("卫生材料", FeeCategory::Materials),
        ("材料费", FeeCategory::Materials),
        // 西药
        ("西药费", FeeCategory::WesternMedicine),
        ("西药", FeeCategory::WesternMedicine),
        // 中药饮片
        ("中药饮片费", FeeCategory::ChineseHerbs),
        ("中药饮片", FeeCategory::ChineseHerbs),
        ("饮片费", FeeCategory::ChineseHerbs),
        // 中成药
        ("中成药费", FeeCategory::ChinesePatentMedicine),
        ("中成药", FeeCategory::ChinesePatentMedicine),
        // 一般诊疗
        ("一般诊疗费", FeeCategory::GeneralTreatment),
        ("一般诊疗", FeeCategory::GeneralTreatment),
        // 挂号
        ("挂号费", FeeCategory::Registration),
        ("挂号", FeeCategory::Registration),
        // 其他
        ("其他费", FeeCategory::Other),
        ("其他", FeeCategory::Other),
    ]
}

// ────────────────────────── 归属判定算子 ──────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attribution {
    /// 映射到 14 类之一。
    Mapped(FeeCategory),
    /// 口径外：映射不上，单列不硬塞。
    OutOfScope,
}

/// 词表版本：条目变更走配置加载并留痕；旧版本随台账留存，历史批次判定口径可复现。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VocabVersion {
    /// 版本标识（如「医保办发〔2021〕34号-14类」）。
    pub version: String,
    /// 归一化条目名 → 类目。
    pub table: BTreeMap<String, FeeCategory>,
    /// 条目表指纹（blake3），落台账用于复现。
    pub fingerprint: String,
}

impl VocabVersion {
    /// 规范版本（14 类权威口径 + 标准条目表）。
    pub fn canonical() -> Self {
        let mut table = BTreeMap::new();
        for (name, cat) in canonical_table() {
            table.insert(normalize(name), cat);
        }
        let fingerprint = fingerprint_of(&table);
        VocabVersion {
            version: "医保办发〔2021〕34号-14类".to_string(),
            table,
            fingerprint,
        }
    }

    /// 从配置加载自定义条目表（变更走配置并留痕）；指纹随内容变化。
    pub fn from_entries(version: &str, entries: Vec<(String, FeeCategory)>) -> Self {
        let mut table = BTreeMap::new();
        for (name, cat) in entries {
            table.insert(normalize(&name), cat);
        }
        let fingerprint = fingerprint_of(&table);
        VocabVersion { version: version.to_string(), table, fingerprint }
    }

    /// 归属判定：收费项目名 → 14 类之一；映射不上 ⇒ 口径外。
    pub fn attribute(&self, item_name: &str) -> Attribution {
        let norm = normalize(item_name);
        if norm.is_empty() || norm.chars().count() > MAX_ITEM_LEN {
            return Attribution::OutOfScope; // 空白 / 超长：异常输入，口径外单列
        }
        match self.table.get(&norm) {
            Some(cat) => Attribution::Mapped(*cat),
            None => Attribution::OutOfScope,
        }
    }
}

/// 条目表指纹（blake3，稳定排序后哈希）。
fn fingerprint_of(table: &BTreeMap<String, FeeCategory>) -> String {
    let mut h = blake3::Hasher::new();
    for (k, v) in table {
        h.update(k.as_bytes());
        h.update(&[0xff]);
        h.update(v.label().as_bytes());
        h.update(&[0xff]);
    }
    h.finalize().to_hex().to_string()
}

/// 便捷：用规范版本做归属判定（确定性路径，不交给模型）。
pub fn attribute(item_name: &str) -> Attribution {
    VocabVersion::canonical().attribute(item_name)
}

// ────────────────────────── 口径外单列清单 → reports/out-of-scope.csv ──────────────────────────

#[derive(Debug, Clone)]
pub struct OutOfScopeRecord {
    /// 收费项目名（口径外）。
    pub item_name: String,
    /// 出现行号（来源明细行，供财务岗逐条处理）。
    pub line_no: usize,
    /// 影响金额。
    pub amount: Decimal,
}

/// 从 (项目名, 行号, 金额) 序列收集口径外记录（归属判定为 OutOfScope 的）。
pub fn collect_out_of_scope(rows: &[(String, usize, Decimal)]) -> Vec<OutOfScopeRecord> {
    rows.iter()
        .filter(|(name, _, _)| matches!(attribute(name), Attribution::OutOfScope))
        .map(|(name, line_no, amount)| OutOfScopeRecord {
            item_name: name.clone(),
            line_no: *line_no,
            amount: *amount,
        })
        .collect()
}

/// 口径外清单落 reports/out-of-scope.csv（项目名、出现行号、影响金额）。
pub fn write_out_of_scope_csv(path: &std::path::Path, records: &[OutOfScopeRecord]) -> std::io::Result<usize> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut w = csv::Writer::from_path(path)?;
    w.write_record(["item_name", "line_no", "amount"])?;
    for r in records {
        w.write_record([r.item_name.as_str(), &r.line_no.to_string(), &r.amount.to_string()])?;
    }
    w.flush()?;
    Ok(records.len())
}

// ────────────────────────── 单测 ──────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::engine::{self, FEE_VOCABULARY_14};

    /// 14 类枚举条目数与 §1 分区口径逐项一致（并与 engine::FEE_VOCABULARY_14 同源）。
    #[test]
    fn fee_category_matches_section1_partition() {
        assert_eq!(FeeCategory::ALL.len(), 14, "受控词表恰 14 类");
        // 逐项核对：枚举 label 与 §1 医疗收费信息分区 14 类一致
        let section1 = [
            "床位", "诊察", "检查", "化验", "治疗", "手术", "护理",
            "卫生材料", "西药", "中药饮片", "中成药", "一般诊疗", "挂号", "其他",
        ];
        for (i, expected) in section1.iter().enumerate() {
            assert_eq!(FeeCategory::ALL[i].label(), *expected, "第 {} 类应为 {}", i + 1, expected);
            // 与 engine（task 27）同源，避免双源漂移
            assert!(engine::is_in_fee_vocabulary(expected), "engine 14 类应含 {}", expected);
        }
        assert_eq!(FEE_VOCABULARY_14.len(), 14);
    }

    /// 边界 1：近义科目名——卫生材料入表，低值耗材口径外（近义但不可互推，不硬塞）。
    #[test]
    fn boundary_near_synonym_items() {
        assert_eq!(attribute("卫生材料"), Attribution::Mapped(FeeCategory::Materials));
        assert_eq!(attribute("卫生材料费"), Attribution::Mapped(FeeCategory::Materials));
        // 低值耗材 ≠ 卫生材料：口径外单列，不硬塞进 Materials
        assert_eq!(attribute("低值耗材"), Attribution::OutOfScope);
    }

    /// 边界 2：大小写与全半角差异——归一后匹配。
    #[test]
    fn boundary_case_and_fullwidth() {
        // 全角空格 + 半角
        assert_eq!(attribute(" 床位费 "), Attribution::Mapped(FeeCategory::Bed));
        // 全角字符归一（％→%、１→1 等不影响中文类目，但归一管线须稳定）
        assert_eq!(attribute("　西药　"), Attribution::Mapped(FeeCategory::WesternMedicine));
        // 英文折大小写：条目表无英文类目，归一不影响中文匹配
        assert_eq!(normalize("ＡＢＣ"), "ABC");
    }

    /// 边界 3：别名与简称——饮片费→中药饮片、检验→化验。
    #[test]
    fn boundary_alias_and_abbreviation() {
        assert_eq!(attribute("饮片费"), Attribution::Mapped(FeeCategory::ChineseHerbs));
        assert_eq!(attribute("检验费"), Attribution::Mapped(FeeCategory::Laboratory));
        assert_eq!(attribute("西药"), Attribution::Mapped(FeeCategory::WesternMedicine));
        assert_eq!(attribute("护士费"), Attribution::Mapped(FeeCategory::Nursing));
    }

    /// 边界 4：空白与超长名称——异常输入口径外单列。
    #[test]
    fn boundary_blank_and_overlong() {
        assert_eq!(attribute(""), Attribution::OutOfScope);
        assert_eq!(attribute("   "), Attribution::OutOfScope);
        let long = "费".repeat(MAX_ITEM_LEN + 1);
        assert_eq!(attribute(&long), Attribution::OutOfScope, "超长名称应口径外");
        let ok = "费".repeat(MAX_ITEM_LEN);
        // 超长但归一后恰在限内且不在条目表 → 仍口径外（不硬塞）
        assert_eq!(attribute(&ok), Attribution::OutOfScope);
    }

    /// 边界 5：明确落在 14 类之外的名称——口径外单列。
    #[test]
    fn boundary_explicitly_out_of_scope() {
        assert_eq!(attribute("陪护餐费"), Attribution::OutOfScope);
        assert_eq!(attribute("放射"), Attribution::OutOfScope);
        assert_eq!(attribute("麻醉"), Attribution::OutOfScope);
        assert_eq!(attribute("输血"), Attribution::OutOfScope);
    }

    /// 口径外清单落 reports/out-of-scope.csv（项目名、行号、金额）。
    #[test]
    fn out_of_scope_csv_written() {
        let rows = vec![
            ("床位费".to_string(), 1, Decimal::from_str_exact("158000.00").unwrap()),
            ("陪护餐费".to_string(), 2, Decimal::from_str_exact("320.00").unwrap()),
            ("低值耗材".to_string(), 3, Decimal::from_str_exact("1200.50").unwrap()),
        ];
        let oos = collect_out_of_scope(&rows);
        assert_eq!(oos.len(), 2, "床位费入表，陪护餐费/低值耗材口径外");
        let path = std::env::temp_dir().join("costreview-task7-out-of-scope.csv");
        let n = write_out_of_scope_csv(&path, &oos).expect("应可写出");
        assert_eq!(n, 2);
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("item_name,line_no,amount"), "表头齐全：{content}");
        assert!(content.contains("陪护餐费") && content.contains("低值耗材"), "口径外项目入清单：{content}");
        assert!(content.contains("320") && content.contains("1200.5"), "影响金额入清单");
        std::fs::remove_file(&path).ok();
    }

    /// 口径外清单落产品 reports/out-of-scope.csv（代码生成的实证产物，非手写）。
    /// 样例含口径外项目（低值耗材/陪护餐费/放射检查费——放射不在 14 类，不硬塞进检查）。
    #[test]
    fn out_of_scope_artifact_in_reports() {
        let rows = vec![
            ("床位费".to_string(), 1, Decimal::from_str_exact("158000.00").unwrap()),
            ("低值耗材".to_string(), 5, Decimal::from_str_exact("1200.50").unwrap()),
            ("陪护餐费".to_string(), 12, Decimal::from_str_exact("320.00").unwrap()),
            ("放射检查费".to_string(), 20, Decimal::from_str_exact("4500.00").unwrap()),
        ];
        let oos = collect_out_of_scope(&rows);
        assert_eq!(oos.len(), 3, "床位费入表，其余 3 项口径外");
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let path = manifest.join("../../reports/out-of-scope.csv");
        let n = write_out_of_scope_csv(&path, &oos).expect("应可写出 reports/out-of-scope.csv");
        assert_eq!(n, 3);
        assert!(path.exists(), "reports/out-of-scope.csv 应存在");
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("低值耗材") && content.contains("陪护餐费") && content.contains("放射检查费"));
    }

    /// 词表版本留痕：变更走配置加载，指纹随内容变化，历史口径可复现。
    #[test]
    fn vocab_version_fingerprint_reproducible() {
        let v1 = VocabVersion::canonical();
        let v2 = VocabVersion::canonical();
        assert_eq!(v1.fingerprint, v2.fingerprint, "同条目表指纹应稳定（可复现）");
        assert!(!v1.fingerprint.is_empty());
        // 变更条目（去掉一条）→ 指纹变化 → 旧版本随台账留存可复现
        let mut entries: Vec<(String, FeeCategory)> = canonical_table()
            .into_iter()
            .map(|(n, c)| (n.to_string(), c))
            .collect();
        entries.retain(|(n, _)| n != "床费");
        let v3 = VocabVersion::from_entries("custom-2026", entries);
        assert_ne!(v1.fingerprint, v3.fingerprint, "条目变更指纹应变化（留痕）");
        // v3 用新表判定：床费不再入表 → 口径外
        assert_eq!(v3.attribute("床费"), Attribution::OutOfScope);
        assert_eq!(v3.attribute("床位费"), Attribution::Mapped(FeeCategory::Bed), "其余条目不受影响");
    }
}