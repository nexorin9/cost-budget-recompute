//! 判定内核 verdict：NAMED / NOT_NAMED / UNDECIDABLE 三态。
//!
//! 给定一个 `(cost_center, 收费项目, 成本要素, period)` 聚合视图单元格与预算对照，输出
//! 「应否被点名为偏差候选」的三态判定与依据引用。**模型不参与判定**（数字与判定一律
//! 确定性路径给出）。内核须给出可引用的依据句柄，**句柄取不回的行直接落 UNDECIDABLE**。
//!
//! 判定链顺序固定（task id 28 step 2）：
//! 1. **实体匹配**：unmatched（编码不一致）直接不出结论 → UNDECIDABLE；
//! 2. **口径可比性**：口径不可比 / 无基数 / 混列冲突 → UNDECIDABLE（不出同比）；
//! 3. **阈值判定**：差异率与绝对金额双阈值——低于阈值只标不点名 → NOT_NAMED；
//! 4. **句柄可取回性**：达标候选须 ≥1 个可取回证据句柄，取不回即 UNDECIDABLE（无句柄不得 NAMED）。
//!
//! 阈值口径写死并落文档：差异率绝对值 ≥5% **且** 绝对差异额 ≥1000 元才 NAMED（与
//! `slice::var_rate_threshold()`/`var_amount_threshold()` 及金标准 _meta 一致）；阈值可
//! 在配置调整并记入台账（`VerdictConfig`）。注意 `AggViewCell.variance_rate` 是**比率**
//! （(实际−预算)/预算），本内核 ×100 转百分数后与阈值（百分数）比较。

use crate::aggregate::AggViewCell;
use crate::ccr::CcrStore;
use rust_decimal::Decimal;
use std::str::FromStr;

/// 三态判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerdictKind {
    /// 应被点名为偏差候选（双阈值均过 + 句柄可取回）。
    Named,
    /// 可判定但不应点名（低于双阈值，正常波动只标不点名）。
    NotNamed,
    /// 判不了（数据或口径不足：unmatched / 口径不可比 / 无基数 / 混列 / 句柄取不回）。
    Undecidable,
}

impl VerdictKind {
    /// 金标准对拍用的字符串形态（NAMED / NOT_NAMED / UNDECIDABLE）。
    pub fn as_str(&self) -> &'static str {
        match self {
            VerdictKind::Named => "NAMED",
            VerdictKind::NotNamed => "NOT_NAMED",
            VerdictKind::Undecidable => "UNDECIDABLE",
        }
    }
}

/// 判定依据引用（规则 id + 条款 + 人可读原因）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerdictBasis {
    /// 规则 id（R1..R8 / R7b / THRESHOLD）。
    pub rule_id: String,
    /// 条款。
    pub article: String,
    /// 原因（人可读）。
    pub reason: String,
}

/// 一条判定结果（含 verdict + basis + evidence_handles，供金标准对拍与审计回查）。
#[derive(Debug, Clone)]
pub struct DeviationVerdict {
    /// 成本中心。
    pub cost_center: String,
    /// 收费项目。
    pub cost_item: String,
    /// 成本要素。
    pub cost_element: String,
    /// 期间。
    pub period: String,
    /// 三态判定。
    pub verdict: VerdictKind,
    /// 依据引用列表（≥1 条）。
    pub basis: Vec<VerdictBasis>,
    /// 证据句柄列表（来自聚合格；NAMED 须 ≥1 个可取回）。
    pub evidence_handles: Vec<String>,
    /// 实际金额。
    pub amount: Decimal,
    /// 预算金额（无预算为 None）。
    pub budget_amount: Option<Decimal>,
    /// 差异额。
    pub variance_amount: Option<Decimal>,
    /// 差异率（比率；无基数为 None）。
    pub variance_rate: Option<Decimal>,
}

/// 判定内核配置（双阈值，可在配置调整并记入台账）。
#[derive(Debug, Clone)]
pub struct VerdictConfig {
    /// 差异率阈值（百分数，默认 5）。
    pub var_rate_threshold_pct: Decimal,
    /// 绝对差异额阈值（元，默认 1000）。
    pub var_amount_threshold: Decimal,
}

impl Default for VerdictConfig {
    fn default() -> Self {
        Self {
            var_rate_threshold_pct: Decimal::from_str("5").unwrap(),
            var_amount_threshold: Decimal::from_str("1000").unwrap(),
        }
    }
}

fn undecidable(
    cell: &AggViewCell,
    rule_id: &str,
    article: &str,
    reason: &str,
) -> DeviationVerdict {
    DeviationVerdict {
        cost_center: cell.key.cost_center.clone(),
        cost_item: cell.key.cost_item.clone(),
        cost_element: cell.key.cost_element.clone(),
        period: cell.key.period.clone(),
        verdict: VerdictKind::Undecidable,
        basis: vec![VerdictBasis {
            rule_id: rule_id.to_string(),
            article: article.to_string(),
            reason: reason.to_string(),
        }],
        evidence_handles: cell.evidence_handles.clone(),
        amount: cell.amount,
        budget_amount: cell.budget_amount,
        variance_amount: cell.variance_amount,
        variance_rate: cell.variance_rate,
    }
}

/// 判定内核入口：对一个聚合视图单元格出三态判定。
///
/// 判定链顺序固定：实体匹配 → 口径可比性 → 阈值判定 → 句柄可取回性。
pub fn judge(cell: &AggViewCell, store: &dyn CcrStore, cfg: &VerdictConfig) -> DeviationVerdict {
    // 阶段 1：实体匹配——unmatched（编码不一致）直接不出结论。
    if cell.flags.iter().any(|f| f == "unmatched") {
        return undecidable(
            cell,
            "R3",
            "医保局2号令第十六条",
            "cost_center 编码在预算表无精确匹配（unmatched），不猜不合并、不出结论",
        );
    }

    // 阶段 2：口径可比性——不可比 / 无基数 / 混列冲突不出同比。
    if cell.flags.iter().any(|f| f == "口径不可比") {
        return undecidable(
            cell,
            "R7b",
            "医保办发〔2021〕34号§1",
            "成本要素标签缺失或不一致（口径不可比），不出同比",
        );
    }
    if cell.flags.iter().any(|f| f == "无基数") {
        return undecidable(
            cell,
            "R4",
            "医保发〔2025〕18号第六条",
            "预算为零（无基数），不产出差异率、判不了",
        );
    }
    if cell.flags.iter().any(|f| f == "混列冲突") {
        return undecidable(
            cell,
            "R6",
            "医保发〔2025〕18号第二十九条",
            "结余与业务性收入混列，拦截、不出结论",
        );
    }

    // 阶段 3：阈值判定——双阈值（差异率≥5% 且 绝对额≥1000元）。
    // AggViewCell.variance_rate 是比率，×100 转百分数后比较。
    let (Some(rate), Some(variance)) = (cell.variance_rate, cell.variance_amount) else {
        return undecidable(
            cell,
            "R4",
            "医保发〔2025〕18号第六条",
            "无可比预算差异（预算缺失），判不了",
        );
    };
    let rate_pct = rate.abs() * Decimal::from(100);
    let rate_ok = rate_pct >= cfg.var_rate_threshold_pct;
    let amount_ok = variance.abs() >= cfg.var_amount_threshold;
    if !(rate_ok && amount_ok) {
        // 低于双阈值：正常波动，只标不点名。
        return DeviationVerdict {
            cost_center: cell.key.cost_center.clone(),
            cost_item: cell.key.cost_item.clone(),
            cost_element: cell.key.cost_element.clone(),
            period: cell.key.period.clone(),
            verdict: VerdictKind::NotNamed,
            basis: vec![VerdictBasis {
                rule_id: "THRESHOLD".to_string(),
                article: "产品内控口径".to_string(),
                reason: format!(
                    "差异率 {}% 与绝对差异额 {} 元未同时达到双阈值（≥{}% 且 ≥{}元），正常波动只标不点名",
                    rate_pct, variance.abs(), cfg.var_rate_threshold_pct, cfg.var_amount_threshold
                ),
            }],
            evidence_handles: cell.evidence_handles.clone(),
            amount: cell.amount,
            budget_amount: cell.budget_amount,
            variance_amount: cell.variance_amount,
            variance_rate: cell.variance_rate,
        };
    }

    // 阶段 4：句柄可取回性——NAMED 须 ≥1 个可取回证据句柄；无句柄或取不回即 UNDECIDABLE。
    if cell.evidence_handles.is_empty() {
        return undecidable(
            cell,
            "R2",
            "医保局2号令第二十一条",
            "无证据句柄，不得输出 NAMED（每个金额须挂 ≥1 个可回查明细引用）",
        );
    }
    let resolvable: Vec<String> = cell
        .evidence_handles
        .iter()
        .filter(|h| store.get_by_handle(h).is_some())
        .cloned()
        .collect();
    if resolvable.is_empty() {
        return undecidable(
            cell,
            "R1",
            "国务院令第735号第十六条",
            "证据句柄均取不回原始明细行（citation completeness），该结论不得出、不得提交",
        );
    }

    // 双阈值均过 + 句柄可取回 → NAMED。
    DeviationVerdict {
        cost_center: cell.key.cost_center.clone(),
        cost_item: cell.key.cost_item.clone(),
        cost_element: cell.key.cost_element.clone(),
        period: cell.key.period.clone(),
        verdict: VerdictKind::Named,
        basis: vec![
            VerdictBasis {
                rule_id: "THRESHOLD".to_string(),
                article: "产品内控口径".to_string(),
                reason: format!(
                    "差异率 {}% ≥ {}% 且绝对差异额 {} 元 ≥ {} 元，点名为偏差候选",
                    rate_pct, cfg.var_rate_threshold_pct, variance.abs(), cfg.var_amount_threshold
                ),
            },
            VerdictBasis {
                rule_id: "R1/R2".to_string(),
                article: "国务院令第735号第十六条 / 医保局2号令第二十一条".to_string(),
                reason: format!(
                    "{} 个证据句柄可回查原始明细行",
                    resolvable.len()
                ),
            },
        ],
        evidence_handles: cell.evidence_handles.clone(),
        amount: cell.amount,
        budget_amount: cell.budget_amount,
        variance_amount: cell.variance_amount,
        variance_rate: cell.variance_rate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aggregate::{AggKey, AggViewCell};
    use crate::ccr::{handle_for, RowStore};

    /// 构造一个聚合视图单元格（测试用）。
    fn cell(
        center: &str,
        item: &str,
        element: &str,
        period: &str,
        amount: &str,
        budget: Option<&str>,
        variance_rate: Option<&str>,
        variance_amount: Option<&str>,
        flags: Vec<&str>,
        handles: Vec<String>,
    ) -> AggViewCell {
        AggViewCell {
            key: AggKey {
                cost_center: center.into(),
                cost_item: item.into(),
                cost_element: element.into(),
                period: period.into(),
            },
            amount: Decimal::from_str(amount).unwrap(),
            budget_amount: budget.map(|s| Decimal::from_str(s).unwrap()),
            variance_amount: variance_amount.map(|s| Decimal::from_str(s).unwrap()),
            variance_rate: variance_rate.map(|s| Decimal::from_str(s).unwrap()),
            flags: flags.into_iter().map(|s| s.to_string()).collect(),
            evidence_handles: handles,
            source_line_nos: vec![1],
        }
    }

    /// 把一行原文入库，返回其句柄（供 NAMED 候选的可取回句柄）。
    fn put_handle(store: &RowStore, payload: &str) -> String {
        let hash = store.put(payload, "cost_detail.csv", 1);
        handle_for(&hash)
    }

    /// 三态各有样本：NAMED（双阈值过+句柄可取回）/ NOT_NAMED（低于阈值）/ UNDECIDABLE（unmatched）。
    #[test]
    fn three_states_each_have_sample() {
        let store = RowStore::new();
        let cfg = VerdictConfig::default();
        let good_handle = put_handle(&store, "CC-1001,床位费,固定成本,2026-03,16250.00");

        // NAMED：差异率 8.33%（≥5%）+ 差异额 1250（≥1000）+ 句柄可取回
        let named_cell = cell(
            "CC-1001", "床位费", "固定成本", "2026-03", "16250.00",
            Some("15000.00"), Some("0.08333333"), Some("1250.00"),
            vec![], vec![good_handle.clone()],
        );
        let v = judge(&named_cell, &store, &cfg);
        assert_eq!(v.verdict, VerdictKind::Named, "双阈值过+句柄可取回应 NAMED：{:?}", v.basis);
        assert_eq!(v.verdict.as_str(), "NAMED");

        // NOT_NAMED：差异率 2%（<5%）→ 正常波动只标不点名
        let notnamed_cell = cell(
            "CC-1002", "诊疗费", "变动成本", "2026-03", "10200.00",
            Some("10000.00"), Some("0.02"), Some("200.00"),
            vec![], vec![put_handle(&store, "CC-1002,诊疗费,2026-03,10200")],
        );
        let v2 = judge(&notnamed_cell, &store, &cfg);
        assert_eq!(v2.verdict, VerdictKind::NotNamed, "低于双阈值应 NOT_NAMED");
        assert_eq!(v2.verdict.as_str(), "NOT_NAMED");

        // UNDECIDABLE：unmatched（编码不一致）
        let unmatched_cell = cell(
            "CC-9999", "床位费", "固定成本", "2026-03", "16250.00",
            None, None, None, vec!["unmatched"], vec![],
        );
        let v3 = judge(&unmatched_cell, &store, &cfg);
        assert_eq!(v3.verdict, VerdictKind::Undecidable, "unmatched 应 UNDECIDABLE");
        assert_eq!(v3.verdict.as_str(), "UNDECIDABLE");
    }

    /// 输出结构含 verdict + basis + evidence_handles（金标准对拍与审计回查所需）。
    #[test]
    fn verdict_structure_has_verdict_basis_handles() {
        let store = RowStore::new();
        let cfg = VerdictConfig::default();
        let h = put_handle(&store, "CC-1001,床位费,固定成本,2026-03,16250.00");
        let c = cell(
            "CC-1001", "床位费", "固定成本", "2026-03", "16250.00",
            Some("15000.00"), Some("0.0833"), Some("1250.00"), vec![], vec![h],
        );
        let v = judge(&c, &store, &cfg);
        // verdict 三态之一
        assert!(["NAMED", "NOT_NAMED", "UNDECIDABLE"].contains(&v.verdict.as_str()));
        // basis ≥1 条且每条带 rule_id + article + reason
        assert!(!v.basis.is_empty(), "判定须带依据");
        for b in &v.basis {
            assert!(!b.rule_id.is_empty());
            assert!(!b.article.is_empty());
            assert!(!b.reason.is_empty());
        }
        // evidence_handles 齐全
        assert_eq!(v.evidence_handles.len(), 1);
        assert!(v.evidence_handles[0].starts_with("ccr:"));
    }

    /// 无句柄不得输出 NAMED：双阈值过但 evidence_handles 为空 → UNDECIDABLE。
    #[test]
    fn no_handle_no_named() {
        let store = RowStore::new();
        let cfg = VerdictConfig::default();
        // 双阈值过（8.33% + 1250元）但无证据句柄
        let c = cell(
            "CC-1003", "床位费", "固定成本", "2026-03", "16250.00",
            Some("15000.00"), Some("0.0833"), Some("1250.00"), vec![], vec![],
        );
        let v = judge(&c, &store, &cfg);
        assert_eq!(v.verdict, VerdictKind::Undecidable, "无句柄不得 NAMED");
        assert!(v.basis[0].reason.contains("无证据句柄"));
    }

    /// 句柄失效（取不回）→ UNDECIDABLE：双阈值过但句柄指向不存在的行。
    #[test]
    fn stale_handle_falls_to_undecidable() {
        let store = RowStore::new();
        let cfg = VerdictConfig::default();
        // 伪造失效句柄（库里没有）
        let forged = "ccr:000000000000000000000000".to_string();
        let c = cell(
            "CC-1004", "床位费", "固定成本", "2026-03", "16250.00",
            Some("15000.00"), Some("0.0833"), Some("1250.00"), vec![], vec![forged],
        );
        let v = judge(&c, &store, &cfg);
        assert_eq!(v.verdict, VerdictKind::Undecidable, "句柄取不回应 UNDECIDABLE");
        assert!(v.basis[0].reason.contains("取不回"));
    }

    /// 口径不可比 / 无基数 / 混列冲突三类输入分别落 UNDECIDABLE。
    #[test]
    fn incomparable_nobase_mixed_all_undecidable() {
        let store = RowStore::new();
        let cfg = VerdictConfig::default();
        let h = put_handle(&store, "CC-1005,x");

        // 口径不可比
        let incomparable = cell("CC-1005", "卫生材料费", "", "2026-03", "5000", Some("4000"), Some("0.25"), Some("1000"), vec!["口径不可比"], vec![h.clone()]);
        assert_eq!(judge(&incomparable, &store, &cfg).verdict, VerdictKind::Undecidable);

        // 无基数（预算 0）
        let nobase = cell("CC-1005", "床位费", "固定成本", "2026-03", "5000", Some("0"), None, Some("5000"), vec!["无基数"], vec![h.clone()]);
        assert_eq!(judge(&nobase, &store, &cfg).verdict, VerdictKind::Undecidable);

        // 混列冲突
        let mixed = cell("CC-1005", "结余", "固定成本", "2026-03", "5000", Some("4000"), Some("0.25"), Some("1000"), vec!["混列冲突"], vec![h]);
        assert_eq!(judge(&mixed, &store, &cfg).verdict, VerdictKind::Undecidable);
    }

    /// 阈值可配置：调高阈值后同一份样本从 NAMED 翻转为 NOT_NAMED（记入台账的口径）。
    #[test]
    fn threshold_configurable_flips_verdict() {
        let store = RowStore::new();
        let h = put_handle(&store, "CC-1006,床位费,固定成本,2026-03,16250.00");
        let c = cell(
            "CC-1006", "床位费", "固定成本", "2026-03", "16250.00",
            Some("15000.00"), Some("0.0833"), Some("1250.00"), vec![], vec![h],
        );
        // 默认阈值 5% / 1000元 → NAMED
        let v_default = judge(&c, &store, &VerdictConfig::default());
        assert_eq!(v_default.verdict, VerdictKind::Named);
        // 调高绝对额阈值到 2000元 → 1250 < 2000 → NOT_NAMED（翻转）
        let cfg_high = VerdictConfig {
            var_rate_threshold_pct: Decimal::from_str("5").unwrap(),
            var_amount_threshold: Decimal::from_str("2000").unwrap(),
        };
        let v_high = judge(&c, &store, &cfg_high);
        assert_eq!(v_high.verdict, VerdictKind::NotNamed, "调高阈值后应翻转");
    }
}