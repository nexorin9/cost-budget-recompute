//! 规则引擎骨架 engine：规则表（依据 + 判定算子 + 可判定性 + 依据状态）+ 依据导出 + 院内制度输入单列。
//!
//! 每条规则都带依据（文件 + 文号 + 条款 + 原文摘录），可随规则表导出（CSV + Markdown）
//! 供审计与合规检查；**无依据项标「经验推断（待确认）」并进待确认清单，不得混进硬规则**。
//! 院内制度文件输入（成本分摊权重与例外条款、院内成本要素口径表、预算科目版本命名规则）
//! 作为「院内输入 · 待财务科确认」单列解析，**不是规则来源**；解析失败即拒绝计算并标注
//! 原因，**不得退回默认权重**。
//!
//! 规则表 R1–R8 + R7b 的依据全部取自 spec.md 规则表 + 已验证金标准夹具
//! `tests/gold/cases.json`（task 3 验证 68/68 expected_basis 指向真实 domain/ 文件），
//! quote 为真实原文摘录（非编造）。

use crate::error::{CostReviewError, Result};
use rust_decimal::Decimal;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

/// 依据三件套 + 原文摘录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleBasis {
    /// 依据文件（相对仓库根、以 domain/ 开头的路径）。
    pub file: String,
    /// 文号。
    pub doc_no: String,
    /// 条款。
    pub article: String,
    /// 原文摘录（1–3 句，真实）。
    pub quote: String,
}

/// 依据状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BasisStatus {
    /// 现行有效（依据四件齐全）。
    Current,
    /// 经验推断（待确认）：缺依据或依据不完整。
    Inferred,
}

/// 可判定性。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decidability {
    /// 可判定（确定性算子）。
    Decidable,
    /// 需模型辅助。
    NeedsModel,
    /// 判不了（模型不得给结论，进判不了清单：分摊规则本身 / 超支业务归因 / 跨口径折算系数）。
    Undecidable,
}

/// 判定算子（对应已实现的算子模块）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleOperator {
    /// R1 引用完整性：结论所引每一行须能按句柄从原文库取回（task 23 handle_gate）。
    CitationCompleteness,
    /// R2 证据必需：提交前每个金额须挂 ≥1 个可回查明细引用（task 23/36）。
    EvidenceRequired,
    /// R3 口径分组：不同口径直接求和 ⇒ 拦截（orthogonality task 25）。
    CaliberGrouping,
    /// R4 版本可比性：两期版本不同 ⇒ 标口径不可比（versioning task 26）。
    VersionComparability,
    /// R5 产物回流：复盘必须产出到院内系统（submit task 36-39）。
    OutputFlowback,
    /// R6 科目互斥：结余类与业务收入类混列 ⇒ 拦截（partition task 24）。
    AccountMutualExclusion,
    /// R7 14 类费用受控词表：映射不上 ⇒ 标口径外单列（vocabulary）。
    FeeVocabulary14,
    /// R7b 维度正交：收费侧 ≠ 成本侧，缺成本要素标签不同比（orthogonality task 25）。
    DimensionOrthogonality,
    /// R8 导出能力：一键导出离线审计包（task 43）。
    AuditExport,
    /// cost_center 编码歧义拒绝：精确匹配优先，匹配不上一律 unmatched（entity task 26）。
    EntityCodeMatch,
    /// 偏差点名双阈值（产品内控口径，非监管依据 → 经验推断待确认）。
    VarianceThreshold,
}

/// 一条规则。
#[derive(Debug, Clone)]
pub struct Rule {
    /// 规则 id（R1..R8 / R7b / THRESHOLD）。
    pub rule_id: String,
    /// 规则标题。
    pub title: String,
    /// 依据（None = 缺依据 → 经验推断待确认）。
    pub basis: Option<RuleBasis>,
    /// 判定算子。
    pub operator: RuleOperator,
    /// 可判定性。
    pub decidability: Decidability,
}

impl Rule {
    /// 依据状态：依据四件齐全 → 现行有效；缺失或不完整 → 经验推断（待确认）。
    pub fn basis_status(&self) -> BasisStatus {
        match &self.basis {
            Some(b)
                if !b.file.is_empty()
                    && !b.doc_no.is_empty()
                    && !b.article.is_empty()
                    && !b.quote.is_empty() =>
            {
                BasisStatus::Current
            }
            _ => BasisStatus::Inferred,
        }
    }

    /// 是否进待确认清单（经验推断）。
    pub fn is_pending_confirmation(&self) -> bool {
        self.basis_status() == BasisStatus::Inferred
    }
}

/// R7：14 类费用受控词表（医保办发〔2021〕34 号 §1 医疗收费信息）。
///
///  authoritative per `domain/dictionaries/医保结算清单字段规范.md`。
/// 注意：**不是** 放射/麻醉/输血（那三项不在 14 类内，映射不上 ⇒ 口径外单列）。
/// 收费项目名 → 14 类的语义映射（如「床位费」→「床位」）由 task id 34 语义对齐承接；
/// 本层只提供类目级词表与归属判定。
pub const FEE_VOCABULARY_14: [&str; 14] = [
    "床位", "诊察", "检查", "化验", "治疗", "手术", "护理", "卫生材料", "西药", "中药饮片",
    "中成药", "一般诊疗", "挂号", "其他",
];

/// 收费项目类目是否落在 14 类受控词表内。
pub fn is_in_fee_vocabulary(category: &str) -> bool {
    FEE_VOCABULARY_14.contains(&category)
}

/// 列出落在 14 类之外的项目（口径外，单列不硬塞）。
pub fn out_of_vocab_items(items: &[String]) -> Vec<String> {
    items
        .iter()
        .filter(|i| !is_in_fee_vocabulary(i))
        .cloned()
        .collect()
}

fn basis(file: &str, doc_no: &str, article: &str, quote: &str) -> RuleBasis {
    RuleBasis {
        file: file.to_string(),
        doc_no: doc_no.to_string(),
        article: article.to_string(),
        quote: quote.to_string(),
    }
}

/// 默认规则表：R1–R8 + R7b（监管规则，现行有效）+ THRESHOLD（产品内控口径，经验推断待确认）。
///
/// 依据 file/doc_no/article/quote 全部取自 spec.md 规则表 + 已验证金标准夹具，quote 为真实原文摘录。
pub fn default_rules() -> Vec<Rule> {
    vec![
        Rule {
            rule_id: "R1".into(),
            title: "费用明细须按规定保管、可回查".into(),
            basis: Some(basis(
                "domain/corpus/regulation/regulation_735_医疗保障基金使用监督管理条例.txt",
                "国务院令第735号",
                "第十六条",
                "定点医药机构应当按照规定保管财务账目、会计凭证、处方、病历、治疗检查记录、费用明细、药品和医用耗材出入库记录等资料，及时通过医疗保障信息系统全面准确传送医疗保障基金使用有关数据，向医疗保障行政部门报告医疗保障基金使用监督管理所需信息，向社会公开医药费用、费用结构等信息，接受社会监督。",
            )),
            operator: RuleOperator::CitationCompleteness,
            decidability: Decidability::Decidable,
        },
        Rule {
            rule_id: "R2".into(),
            title: "对外报送费用结算明细并承担真实性责任 ⇒ 摘要不得替代明细".into(),
            basis: Some(basis(
                "domain/corpus/regulation/hosp_fixed_mgmt_no2_医疗机构医疗保障定点管理暂行办法医保局2号令.txt",
                "国家医疗保障局令第2号",
                "第二十一条",
                "定点医疗机构应按要求及时向统筹地区经办机构报送医疗保障基金结算清单等信息，包括疾病诊断及手术操作，药品、医用耗材、医疗服务项目费用结算明细，医师、护士等信息，并对其真实性负责。",
            )),
            operator: RuleOperator::EvidenceRequired,
            decidability: Decidability::Decidable,
        },
        Rule {
            rule_id: "R3".into(),
            title: "同一笔费用在不同支付口径下算法不同 ⇒ 聚合须按口径分组".into(),
            basis: Some(basis(
                "domain/corpus/regulation/hosp_fixed_mgmt_no2_医疗机构医疗保障定点管理暂行办法医保局2号令.txt",
                "国家医疗保障局令第2号",
                "第十六条",
                "定点医疗机构应当制定相应的内部管理措施，严格掌握出入院指征。按照协议执行医保总额预算指标，执行按项目、按病种、按疾病诊断相关分组、按床日、按人头等支付方式。不得以医保支付政策为由拒收患者。",
            )),
            operator: RuleOperator::CaliberGrouping,
            decidability: Decidability::Decidable,
        },
        Rule {
            rule_id: "R4".into(),
            title: "预算执行须严格、调整须按程序 ⇒ 口径版本必须带".into(),
            basis: Some(basis(
                "domain/corpus/grouper/case_payment_mgmt_2025_医疗保障按病种付费管理暂行办法.txt",
                "医保发〔2025〕18号",
                "第六条",
                "统筹地区医保部门要严格收支预算执行。特殊情况需调整按病种付费总额的，可根据基金实际收入、就医人数变化、待遇政策调整、重大公共卫生事件等因素，按规定程序执行，要确保医保基金使用效益，维护医疗机构和参保人员合法权益。",
            )),
            operator: RuleOperator::VersionComparability,
            decidability: Decidability::Decidable,
        },
        Rule {
            rule_id: "R5".into(),
            title: "结论要回流到被考核对象，不得只躺在本机".into(),
            basis: Some(basis(
                "domain/corpus/grouper/case_payment_mgmt_2025_医疗保障按病种付费管理暂行办法.txt",
                "医保发〔2025〕18号",
                "第二十八条",
                "各地应不断提升医保基金清算效率，加强对定点医疗机构绩效考核，充分利用考核结果，做实按病种付费清算工作。上年度清算完成后一个月左右，做好数据发布工作，提高医疗机构对医保基金清算结果的知晓度。",
            )),
            operator: RuleOperator::OutputFlowback,
            decidability: Decidability::Decidable,
        },
        Rule {
            rule_id: "R6".into(),
            title: "结余与业务性收入不得混列".into(),
            basis: Some(basis(
                "domain/corpus/grouper/case_payment_mgmt_2025_医疗保障按病种付费管理暂行办法.txt",
                "医保发〔2025〕18号",
                "第二十九条",
                "发挥医保支付引导作用，医疗机构通过规范服务行为、主动控制成本获得的病种结余资金，可作为业务性收入。",
            )),
            operator: RuleOperator::AccountMutualExclusion,
            decidability: Decidability::Decidable,
        },
        Rule {
            rule_id: "R7".into(),
            title: "收费项目受控词表 = 14 类费用".into(),
            basis: Some(basis(
                "domain/dictionaries/医保结算清单字段规范.md",
                "医保办发〔2021〕34号",
                "§1 数据指标分区·医疗收费信息",
                "与医疗住院收费票据口径一致：结算期间、金额合计、甲乙类/自费/其他、14 类费用（床位/诊察/检查/化验/治疗/手术/护理/卫生材料/西药/中药饮片/中成药/一般诊疗/挂号/其他）、医保统筹基金支付等",
            )),
            operator: RuleOperator::FeeVocabulary14,
            decidability: Decidability::Decidable,
        },
        Rule {
            rule_id: "R7b".into(),
            title: "收费侧 ≠ 成本侧，两轴正交".into(),
            basis: Some(basis(
                "domain/dictionaries/医保结算清单字段规范.md",
                "医保办发〔2021〕34号",
                "§1 数据指标分区·医疗收费信息（属收费信息分区）+ 医保局2号令第十六条",
                "与医疗住院收费票据口径一致：结算期间、金额合计、甲乙类/自费/其他、14 类费用（床位/诊察/检查/化验/治疗/手术/护理/卫生材料/西药/中药饮片/中成药/一般诊疗/挂号/其他）、医保统筹基金支付等",
            )),
            operator: RuleOperator::DimensionOrthogonality,
            decidability: Decidability::Decidable,
        },
        Rule {
            rule_id: "R8".into(),
            title: "配合稽核须能提供材料".into(),
            basis: Some(basis(
                "domain/corpus/regulation/hosp_fixed_mgmt_no2_医疗机构医疗保障定点管理暂行办法医保局2号令.txt",
                "国家医疗保障局令第2号",
                "第二十二条",
                "定点医疗机构应当配合经办机构开展医保费用审核、稽核检查、绩效考核等工作，接受医疗保障行政部门的监督检查，并按规定提供相关材料。",
            )),
            operator: RuleOperator::AuditExport,
            decidability: Decidability::Decidable,
        },
        Rule {
            // 产品内控口径：双阈值数值 domain 条款未载（金标准 _meta 确认），无监管依据
            // → 经验推断（待财务科确认），不混进硬规则。
            rule_id: "THRESHOLD".into(),
            title: "偏差点名双阈值（差异率绝对值 ≥5% 且绝对差异额 ≥1000 元）".into(),
            basis: None,
            operator: RuleOperator::VarianceThreshold,
            decidability: Decidability::Decidable,
        },
    ]
}

/// 待确认清单（经验推断状态的规则）。
pub fn pending_confirmation(rules: &[Rule]) -> Vec<&Rule> {
    rules.iter().filter(|r| r.is_pending_confirmation()).collect()
}

/// 导出规则表 CSV：rule_id / title / file / doc_no / article / quote / operator / decidability / basis_status。
/// 依据四列（file/doc_no/article/quote）齐全，行数 == 规则数。
pub fn export_rules_csv(path: &Path, rules: &[Rule]) -> Result<usize> {
    let mut wtr = csv::Writer::from_path(path).map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    wtr.write_record([
        "rule_id",
        "title",
        "file",
        "doc_no",
        "article",
        "quote",
        "operator",
        "decidability",
        "basis_status",
    ])
    .map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    for r in rules {
        let (file, doc_no, article, quote) = match &r.basis {
            Some(b) => (
                b.file.clone(),
                b.doc_no.clone(),
                b.article.clone(),
                b.quote.clone(),
            ),
            None => (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ),
        };
        let record: Vec<String> = vec![
            r.rule_id.clone(),
            r.title.clone(),
            file,
            doc_no,
            article,
            quote,
            format!("{:?}", r.operator),
            format!("{:?}", r.decidability),
            format!("{:?}", r.basis_status()),
        ];
        wtr.write_record(record).map_err(|e| CostReviewError::Io {
            path: path.display().to_string(),
            source: e.into(),
        })?;
    }
    wtr.flush().map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    Ok(rules.len())
}

/// 导出规则表 Markdown（可直接交审计核对，含每条规则的依据四件套）。
pub fn export_rules_markdown(path: &Path, rules: &[Rule]) -> Result<usize> {
    let mut md = String::new();
    md.push_str("# 成本预算复算系统 · 规则表（依据可导出）\n\n");
    md.push_str("> 依据 file + doc_no + article + quote 四件套；经验推断（待确认）项单列，不混进硬规则。\n\n");
    md.push_str("| rule_id | 规则 | 依据文件 | 文号 | 条款 | 原文摘录 | 算子 | 可判定性 | 依据状态 |\n");
    md.push_str("|---|---|---|---|---|---|---|---|---|\n");
    for r in rules {
        let status = match r.basis_status() {
            BasisStatus::Current => "现行有效",
            BasisStatus::Inferred => "经验推断（待确认）",
        };
        let (file, doc_no, article, quote) = match &r.basis {
            Some(b) => (b.file.as_str(), b.doc_no.as_str(), b.article.as_str(), b.quote.as_str()),
            None => ("—", "—", "—", "—（产品内控口径，无监管依据）"),
        };
        // Markdown 表格内竖线需转义
        let quote_esc = quote.replace('|', "\\|");
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {:?} | {:?} | {} |\n",
            r.rule_id, r.title, file, doc_no, article, quote_esc, r.operator, r.decidability, status
        ));
    }
    std::fs::write(path, md).map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e,
    })?;
    Ok(rules.len())
}

/// 院内制度输入（单列，**不是规则来源**）：成本要素口径表 / 分摊权重与例外条款 / 版本命名规则。
#[derive(Debug, Clone, Default)]
pub struct HospitalPolicyInput {
    /// 院内成本要素口径表（覆盖默认科目集合，见 partition）。
    pub cost_element_caliber: Vec<String>,
    /// 分摊权重（人员/面积/床日/收入占比等）。
    pub allocation_weights: HashMap<String, Decimal>,
    /// 分摊例外条款。
    pub allocation_exceptions: Vec<String>,
    /// 预算科目版本命名规则。
    pub version_naming: Option<String>,
}

/// 解析院内制度输入文件（TOML）。
///
/// **文件缺失或解析失败即返回错误（拒绝计算并标注原因），不得退回默认权重**——
/// 院内口径是财务科提供的权威输入，静默用默认值会制造「看似算了、其实口径不对」的假结果。
pub fn parse_hospital_policy_input(path: &Path) -> Result<HospitalPolicyInput> {
    let text = std::fs::read_to_string(path).map_err(|e| CostReviewError::HospitalPolicyMissing {
        path: path.display().to_string(),
        reason: format!("院内制度输入文件读取失败：{e}"),
    })?;
    let raw: RawPolicy = toml::from_str(&text).map_err(|e| CostReviewError::HospitalPolicyMissing {
        path: path.display().to_string(),
        reason: format!("院内制度输入解析失败：{e}"),
    })?;
    Ok(HospitalPolicyInput {
        cost_element_caliber: raw.cost_element.caliber,
        allocation_weights: raw.allocation.weights,
        allocation_exceptions: raw.allocation.exceptions,
        version_naming: raw.version_naming.pattern,
    })
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawPolicy {
    cost_element: RawCostElement,
    allocation: RawAllocation,
    version_naming: RawVersionNaming,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawCostElement {
    caliber: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawAllocation {
    weights: HashMap<String, Decimal>,
    exceptions: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawVersionNaming {
    pattern: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    /// 规则表导出件字段齐全性断言：CSV 含依据四列（file/doc_no/article/quote）且行数 == 规则数。
    #[test]
    fn export_csv_has_basis_columns_and_row_count() {
        let rules = default_rules();
        let dir = std::env::temp_dir().join("costreview-task27-engine");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("rules.csv");
        let n = export_rules_csv(&path, &rules).expect("应可导出");
        assert_eq!(n, rules.len(), "导出行数应等于规则数");
        let text = std::fs::read_to_string(&path).expect("应可读回");
        let header = text.lines().next().unwrap();
        for col in ["rule_id", "title", "file", "doc_no", "article", "quote", "operator", "decidability", "basis_status"] {
            assert!(header.contains(col), "CSV 表头应含列 {col}：{header}");
        }
        // 数据行数 == 规则数（表头 + 规则行）
        let data_rows = text.lines().count() - 1;
        assert_eq!(data_rows, rules.len(), "CSV 数据行数应等于规则数");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 规则表导出 Markdown：含每条规则的依据四件套，可直接交审计核对。
    #[test]
    fn export_markdown_has_basis_per_rule() {
        let rules = default_rules();
        let dir = std::env::temp_dir().join("costreview-task27-engine-md");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("rules.md");
        let n = export_rules_markdown(&path, &rules).expect("应可导出");
        assert_eq!(n, rules.len());
        let text = std::fs::read_to_string(&path).expect("应可读回");
        assert!(text.contains("# 成本预算复算系统 · 规则表"));
        // 每条监管规则的依据文件出现在导出件里
        for r in rules.iter().filter(|r| r.basis.is_some()) {
            assert!(text.contains(&r.basis.as_ref().unwrap().doc_no), "导出件应含 {} 的文号", r.rule_id);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 依据状态区分：监管规则（R1–R8+R7b）现行有效；THRESHOLD（产品内控、无监管依据）经验推断待确认。
    #[test]
    fn basis_status_distinguishes_current_and_inferred() {
        let rules = default_rules();
        let regulatory: Vec<&Rule> = rules.iter().filter(|r| r.rule_id != "THRESHOLD").collect();
        for r in &regulatory {
            assert_eq!(r.basis_status(), BasisStatus::Current, "{} 应现行有效（依据齐全）", r.rule_id);
            assert!(!r.is_pending_confirmation());
        }
        let threshold = rules.iter().find(|r| r.rule_id == "THRESHOLD").unwrap();
        assert_eq!(threshold.basis_status(), BasisStatus::Inferred, "双阈值无监管依据应经验推断");
        assert!(threshold.is_pending_confirmation(), "经验推断应进待确认清单");
    }

    /// 待确认清单只含经验推断规则（不混进硬规则）。
    #[test]
    fn pending_confirmation_list_excludes_hard_rules() {
        let rules = default_rules();
        let pending = pending_confirmation(&rules);
        assert_eq!(pending.len(), 1, "只有 THRESHOLD 应进待确认清单");
        assert_eq!(pending[0].rule_id, "THRESHOLD");
    }

    /// 单测断言（正例+负例）：R7 14 类词表——类目内正例、14 类之外负例（口径外单列不硬塞）。
    #[test]
    fn r7_vocabulary_positive_and_negative() {
        // 正例：14 类内类目
        assert!(is_in_fee_vocabulary("床位"));
        assert!(is_in_fee_vocabulary("卫生材料"));
        assert!(is_in_fee_vocabulary("西药"));
        // 负例：14 类之外（放射/麻醉/输血不在 14 类内）→ 口径外单列
        assert!(!is_in_fee_vocabulary("放射"));
        assert!(!is_in_fee_vocabulary("麻醉"));
        assert!(!is_in_fee_vocabulary("输血"));
        let items = vec![
            "床位".to_string(),
            "放射".to_string(),
            "卫生材料".to_string(),
            "麻醉".to_string(),
        ];
        let out = out_of_vocab_items(&items);
        assert_eq!(out, vec!["放射".to_string(), "麻醉".to_string()], "14 类之外应单列口径外");
        assert_eq!(FEE_VOCABULARY_14.len(), 14, "受控词表恰 14 类");
    }

    /// 单测断言（正例+负例）：R4 版本可比——版本相同正例、版本不同负例（不硬算同比）。
    #[test]
    fn r4_version_positive_and_negative() {
        use crate::rules::versioning::{can_compare, VersionComparability, compare_versions};
        // 正例：版本相同 → 可比
        assert_eq!(compare_versions(Some("BV-2026-03"), Some("BV-2026-03")), VersionComparability::Comparable);
        assert!(can_compare(Some("BV-2026-03"), Some("BV-2026-03")));
        // 负例：版本不同 → 不可比（不硬算同比）
        assert_eq!(compare_versions(Some("BV-2026-03"), Some("BV-2025-11")), VersionComparability::VersionMismatch);
        assert!(!can_compare(Some("BV-2026-03"), Some("BV-2025-11")));
        // 负例：版本缺失 → 不可比
        assert!(!can_compare(None, Some("BV-2026-03")));
    }

    /// 单测断言（正例+负例）：R7b 正交——带标签正例、缺标签负例（不参与同比）。
    #[test]
    fn r7b_orthogonality_positive_and_negative() {
        use crate::rules::orthogonality::{check_orthogonality, OrthogonalityRecord, ElementLabelState};
        // 正例：带成本要素标签 → 可比
        let labeled = OrthogonalityRecord {
            line_no: 1,
            cost_center: "CC-1".into(),
            cost_item: "床位费".into(),
            cost_element: Some("固定成本".into()),
        };
        // 负例：缺成本要素标签 → 不参与同比
        let unlabeled = OrthogonalityRecord {
            line_no: 2,
            cost_center: "CC-1".into(),
            cost_item: "卫生材料费".into(),
            cost_element: None,
        };
        let outcome = check_orthogonality(&[labeled, unlabeled]);
        assert_eq!(outcome.comparable.len(), 1, "带标签行应可比");
        assert_eq!(outcome.incomparable.len(), 1, "缺标签行应不可比");
        assert_eq!(outcome.incomparable[0].state, ElementLabelState::Null);
    }

    /// 单测断言（正例+负例）：entity 编码——精确匹配正例、大小写/空格差异负例（unmatched 不合并）。
    #[test]
    fn entity_code_positive_and_negative() {
        use crate::rules::entity::{match_cost_center, CodeMatch};
        // 正例：字节级相等
        assert_eq!(match_cost_center("CC-1001", "CC-1001"), CodeMatch::Exact);
        // 负例：大小写差异 / 前后空格差异 → unmatched（禁模糊匹配合并）
        assert_eq!(match_cost_center("cc-1001", "CC-1001"), CodeMatch::Unmatched);
        assert_eq!(match_cost_center("CC-1001 ", "CC-1001"), CodeMatch::Unmatched);
    }

    /// 单测断言（正例+负例）：R6 分区互斥——未混列正例、混列负例（拦截）。
    #[test]
    fn r6_partition_positive_and_negative() {
        use crate::rules::partition::{check_partition, AccountPartition, PartitionRecord};
        let partition = AccountPartition::default();
        // 正例：仅收入类（未混列）
        let ok = vec![PartitionRecord {
            cost_center: "CC-1".into(),
            period: "2026-03".into(),
            cost_item: "医疗收入".into(),
            amount: Decimal::from_str("9000").unwrap(),
        }];
        assert!(check_partition(&ok, &partition).conflicts.is_empty(), "未混列不应拦截");
        // 负例：结余 + 收入混列 → 拦截
        let mixed = vec![
            PartitionRecord { cost_center: "CC-1".into(), period: "2026-03".into(), cost_item: "结余".into(), amount: Decimal::from_str("5000").unwrap() },
            PartitionRecord { cost_center: "CC-1".into(), period: "2026-03".into(), cost_item: "医疗收入".into(), amount: Decimal::from_str("9000").unwrap() },
        ];
        assert_eq!(check_partition(&mixed, &partition).conflicts.len(), 1, "混列应拦截");
    }

    /// 院内制度输入单列解析：合法文件 → 解析成功；**缺失/解析失败 → 拒绝计算并标注原因，不退回默认权重**。
    #[test]
    fn hospital_policy_input_missing_or_broken_rejects() {
        let dir = std::env::temp_dir().join("costreview-task27-policy");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");

        // 合法文件 → 解析成功（TOML 中文键须加引号——裸键仅 ASCII）
        let good = dir.join("hospital_policy.toml");
        std::fs::write(
            &good,
            "[cost_element]\ncaliber = [\"固定成本\", \"变动成本\"]\n[allocation]\nweights = { \"人员\" = 0.4, \"面积\" = 0.3, \"床日\" = 0.2, \"收入\" = 0.1 }\nexceptions = [\"急诊科例外\"]\n[version_naming]\npattern = \"BV-YYYY-MM\"\n",
        )
        .expect("写入应成功");
        let input = parse_hospital_policy_input(&good).expect("合法院内输入应可解析");
        assert_eq!(input.cost_element_caliber.len(), 2);
        assert_eq!(input.allocation_weights.len(), 4);
        assert_eq!(input.allocation_exceptions, vec!["急诊科例外".to_string()]);
        assert_eq!(input.version_naming.as_deref(), Some("BV-YYYY-MM"));

        // 缺失文件 → 拒绝计算（错误含路径与原因），不退回默认权重
        let missing = dir.join("no_such_policy.toml");
        let err = parse_hospital_policy_input(&missing).expect_err("缺失院内输入应拒绝计算");
        let msg = err.to_string();
        assert!(msg.contains("院内制度输入"), "错误应标注院内输入：{msg}");

        // 解析失败（非法 TOML）→ 拒绝计算并标注原因
        let broken = dir.join("broken.toml");
        std::fs::write(&broken, "this is not valid toml [[[ ").expect("写入应成功");
        let err2 = parse_hospital_policy_input(&broken).expect_err("非法院内输入应拒绝计算");
        assert!(err2.to_string().contains("解析失败") || err2.to_string().contains("院内"), "错误应标注原因：{err2}");

        std::fs::remove_dir_all(&dir).ok();
    }
}