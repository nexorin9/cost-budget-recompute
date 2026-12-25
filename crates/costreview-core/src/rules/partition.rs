//! 规则分区 partition：结余类与业务收入类科目集合互斥判定 + 混列拦截。
//!
//! 依据：2025 年按病种付费管理暂行办法第二十九条——**结余与业务性收入不得混列**。
//! 本模块把这条依据落成可判定算子：同一 `(cost_center, period)` 聚合分组内同时出现
//! 结余类与业务收入类科目即拦截，报出冲突科目清单，写聚合视图 flags（混列冲突）并
//! 单独落 `reports/mixed-accounting.csv`。
//!
//! 科目集合定义**可由院内口径表覆盖**（`AccountPartition::custom`）；默认集合是医院
//! 会计常用口径，仅作兜底，落地时以院内口径表为准。

use crate::error::{CostReviewError, Result};
use rust_decimal::prelude::Zero;
use rust_decimal::Decimal;
use std::collections::HashMap;
use std::path::Path;

/// 分区判定的一条记录：(成本中心, 期间, 科目, 金额)。
#[derive(Debug, Clone)]
pub struct PartitionRecord {
    /// 成本中心编码。
    pub cost_center: String,
    /// 期间（YYYY-MM）。
    pub period: String,
    /// 科目名。
    pub cost_item: String,
    /// 金额（十进制，负数冲销按原值）。
    pub amount: Decimal,
}

/// 科目命中分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PartitionClass {
    /// 仅结余类。
    Surplus,
    /// 仅业务收入类。
    Revenue,
    /// 同时命中两集合（集合定义冲突——两集合应互斥）。
    Both,
    /// 两集合都未命中。
    Neither,
}

/// 两个互斥科目集合（结余类 vs 业务收入类）。集合定义可由院内口径表覆盖。
#[derive(Debug, Clone)]
pub struct AccountPartition {
    /// 结余类科目集合。
    pub surplus_accounts: Vec<String>,
    /// 业务收入类科目集合。
    pub revenue_accounts: Vec<String>,
}

impl Default for AccountPartition {
    /// 默认集合：医院会计常用口径（仅作兜底，落地以院内口径表覆盖为准）。
    fn default() -> Self {
        Self {
            surplus_accounts: vec![
                "结余".into(),
                "本期结余".into(),
                "事业结余".into(),
                "经营结余".into(),
                "专用基金结余".into(),
            ],
            revenue_accounts: vec![
                "医疗收入".into(),
                "药品收入".into(),
                "卫生材料收入".into(),
                "检查化验收入".into(),
                "治疗手术收入".into(),
                "护理收入".into(),
                "挂号收入".into(),
            ],
        }
    }
}

impl AccountPartition {
    /// 自定义集合（院内口径表覆盖）。
    pub fn custom(surplus: Vec<String>, revenue: Vec<String>) -> Self {
        Self {
            surplus_accounts: surplus,
            revenue_accounts: revenue,
        }
    }

    /// 两集合是否都未配置（→ 不可判定，须显式告警而非静默放行）。
    pub fn is_unconfigured(&self) -> bool {
        self.surplus_accounts.is_empty() && self.revenue_accounts.is_empty()
    }

    /// 科目命中哪一集合。
    fn classify(&self, item: &str) -> PartitionClass {
        let in_surplus = self.surplus_accounts.iter().any(|a| a == item);
        let in_revenue = self.revenue_accounts.iter().any(|a| a == item);
        match (in_surplus, in_revenue) {
            (true, true) => PartitionClass::Both,
            (true, false) => PartitionClass::Surplus,
            (false, true) => PartitionClass::Revenue,
            (false, false) => PartitionClass::Neither,
        }
    }
}

/// 一条混列冲突。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixedAccountConflict {
    /// 成本中心编码。
    pub cost_center: String,
    /// 期间。
    pub period: String,
    /// 冲突科目清单（同组内命中结余类或业务收入类的科目，去重排序，可读）。
    pub conflicting_accounts: Vec<String>,
    /// 组内出现的结余类科目。
    pub surplus_seen: Vec<String>,
    /// 组内出现的业务收入类科目。
    pub revenue_seen: Vec<String>,
    /// 同时命中两集合的科目（集合定义冲突——两集合应互斥）。
    pub both_set_accounts: Vec<String>,
    /// 混列金额合计（组内命中科目金额之和，**可能互相抵销为 0 仍须拦截**）。
    pub mixed_amount: Decimal,
}

/// 互斥判定结果。
#[derive(Debug, Default)]
pub struct PartitionOutcome {
    /// 检出的混列冲突。
    pub conflicts: Vec<MixedAccountConflict>,
    /// 集合未配置 → 不可判定（显式告警，不静默放行）。
    pub partition_unconfigured: bool,
}

/// 互斥判定算子：按 `(cost_center, period)` 分组检查结余类与业务收入类是否混列。
///
/// - 同组同时出现结余类与业务收入类科目（含同时命中两集合的科目）→ 拦截，记冲突；
/// - **混列金额互相抵销为 0 仍拦截**（依据是「不得混列」，不是「净额为零就放行」）；
/// - 集合未配置（两集合皆空）→ `partition_unconfigured=true`，显式告警不静默放行；
/// - 同一科目名跨集合命中（既在结余又在收入集合）→ 记入 `both_set_accounts` 并按混列拦截
///   （集合定义本应互斥，命中两集合属配置冲突，保守拦截）。
pub fn check_partition(records: &[PartitionRecord], partition: &AccountPartition) -> PartitionOutcome {
    let mut outcome = PartitionOutcome::default();
    if partition.is_unconfigured() {
        outcome.partition_unconfigured = true;
        return outcome;
    }

    // 按 (cost_center, period) 分组。
    let mut groups: HashMap<(String, String), Vec<&PartitionRecord>> = HashMap::new();
    for r in records {
        groups
            .entry((r.cost_center.clone(), r.period.clone()))
            .or_default()
            .push(r);
    }

    // 确定性输出顺序：分组键排序。
    let mut keys: Vec<&(String, String)> = groups.keys().collect();
    keys.sort();

    for key in keys {
        let group = &groups[key];
        let mut surplus_seen: Vec<String> = Vec::new();
        let mut revenue_seen: Vec<String> = Vec::new();
        let mut both_set_accounts: Vec<String> = Vec::new();
        let mut mixed_amount = Decimal::zero();

        for r in group {
            match partition.classify(&r.cost_item) {
                PartitionClass::Surplus => {
                    surplus_seen.push(r.cost_item.clone());
                    mixed_amount += r.amount;
                }
                PartitionClass::Revenue => {
                    revenue_seen.push(r.cost_item.clone());
                    mixed_amount += r.amount;
                }
                PartitionClass::Both => {
                    both_set_accounts.push(r.cost_item.clone());
                    surplus_seen.push(r.cost_item.clone());
                    revenue_seen.push(r.cost_item.clone());
                    mixed_amount += r.amount;
                }
                PartitionClass::Neither => {}
            }
        }

        // 混列判定：组内同时有结余类与业务收入类科目。
        if !surplus_seen.is_empty() && !revenue_seen.is_empty() {
            let mut conflicting_accounts: Vec<String> =
                surplus_seen.iter().chain(revenue_seen.iter()).cloned().collect();
            conflicting_accounts.sort();
            conflicting_accounts.dedup();
            outcome.conflicts.push(MixedAccountConflict {
                cost_center: key.0.clone(),
                period: key.1.clone(),
                conflicting_accounts,
                surplus_seen,
                revenue_seen,
                both_set_accounts,
                mixed_amount,
            });
        }
    }
    outcome
}

/// 把混列拦截结果写进聚合视图 flags（记为「混列冲突」）。
pub fn flag_mixed_cells(cells: &mut [crate::aggregate::AggViewCell], conflicts: &[MixedAccountConflict]) {
    for conflict in conflicts {
        for cell in cells.iter_mut() {
            if cell.key.cost_center == conflict.cost_center
                && cell.key.period == conflict.period
                && conflict.conflicting_accounts.contains(&cell.key.cost_item)
            {
                if !cell.flags.iter().any(|f| f == "混列冲突") {
                    cell.flags.push("混列冲突".to_string());
                }
            }
        }
    }
}

/// 把混列拦截落 `reports/mixed-accounting.csv`（分组 / 冲突科目清单 / 结余侧 / 收入侧 / 集合冲突 / 金额）。
pub fn write_mixed_accounting_csv(path: &Path, conflicts: &[MixedAccountConflict]) -> Result<usize> {
    let mut wtr = csv::Writer::from_path(path).map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    wtr.write_record([
        "cost_center",
        "period",
        "conflicting_accounts",
        "surplus_seen",
        "revenue_seen",
        "both_set_accounts",
        "mixed_amount",
    ])
    .map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    for c in conflicts {
        wtr.write_record([
            c.cost_center.as_str(),
            c.period.as_str(),
            &c.conflicting_accounts.join("|"),
            &c.surplus_seen.join("|"),
            &c.revenue_seen.join("|"),
            &c.both_set_accounts.join("|"),
            &c.mixed_amount.to_string(),
        ])
        .map_err(|e| CostReviewError::Io {
            path: path.display().to_string(),
            source: e.into(),
        })?;
    }
    wtr.flush().map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    Ok(conflicts.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn rec(center: &str, period: &str, item: &str, amount: &str) -> PartitionRecord {
        PartitionRecord {
            cost_center: center.to_string(),
            period: period.to_string(),
            cost_item: item.to_string(),
            amount: Decimal::from_str(amount).unwrap(),
        }
    }

    /// 混列样本被拦截且冲突科目清单可读；未混列样本不受影响。
    #[test]
    fn mixed_accounts_blocked_with_readable_list() {
        let partition = AccountPartition::default();
        let records = vec![
            rec("CC-1001", "2026-03", "结余", "5000.00"),
            rec("CC-1001", "2026-03", "医疗收入", "20000.00"),
            rec("CC-1001", "2026-03", "药品收入", "8000.00"),
        ];
        let outcome = check_partition(&records, &partition);
        assert_eq!(outcome.conflicts.len(), 1, "同组混列应拦截一处");
        let c = &outcome.conflicts[0];
        assert_eq!(c.cost_center, "CC-1001");
        assert_eq!(c.period, "2026-03");
        // 冲突科目清单可读：结余 + 医疗收入 + 药品收入
        assert!(c.conflicting_accounts.contains(&"结余".to_string()));
        assert!(c.conflicting_accounts.contains(&"医疗收入".to_string()));
        assert!(c.conflicting_accounts.contains(&"药品收入".to_string()));
        assert!(c.surplus_seen.contains(&"结余".to_string()));
        assert!(c.revenue_seen.contains(&"医疗收入".to_string()));
    }

    /// 未混列样本不受影响（仅收入类或仅结余类）。
    #[test]
    fn non_mixed_sample_unaffected() {
        let partition = AccountPartition::default();
        // 仅业务收入类
        let revenue_only = vec![
            rec("CC-1002", "2026-03", "医疗收入", "20000.00"),
            rec("CC-1002", "2026-03", "药品收入", "8000.00"),
        ];
        let o1 = check_partition(&revenue_only, &partition);
        assert!(o1.conflicts.is_empty(), "仅收入类不应拦截");
        assert!(!o1.partition_unconfigured);
        // 仅结余类
        let surplus_only = vec![rec("CC-1003", "2026-03", "本期结余", "5000.00")];
        let o2 = check_partition(&surplus_only, &partition);
        assert!(o2.conflicts.is_empty(), "仅结余类不应拦截");
    }

    /// 边界一：同一科目名跨集合命中（既在结余又在收入集合）→ 记 both_set_accounts 并拦截。
    #[test]
    fn same_account_in_both_sets_is_detected() {
        // 集合定义冲突：「其他收入」同时放进两集合（本应互斥）
        let partition = AccountPartition::custom(
            vec!["结余".into(), "其他收入".into()],
            vec!["医疗收入".into(), "其他收入".into()],
        );
        let records = vec![
            rec("CC-1004", "2026-03", "其他收入", "3000.00"),
            rec("CC-1004", "2026-03", "医疗收入", "9000.00"),
        ];
        let outcome = check_partition(&records, &partition);
        assert_eq!(outcome.conflicts.len(), 1);
        let c = &outcome.conflicts[0];
        assert!(
            c.both_set_accounts.contains(&"其他收入".to_string()),
            "跨集合命中科目应记入 both_set_accounts：{:?}",
            c.both_set_accounts
        );
    }

    /// 边界二：集合未配置 → partition_unconfigured 显式告警，不静默放行（conflicts 空但标记置位）。
    #[test]
    fn unconfigured_partition_warns_not_silent() {
        let partition = AccountPartition::custom(vec![], vec![]);
        assert!(partition.is_unconfigured());
        let records = vec![rec("CC-1005", "2026-03", "医疗收入", "9000.00")];
        let outcome = check_partition(&records, &partition);
        assert!(outcome.partition_unconfigured, "集合未配置应显式告警");
        assert!(outcome.conflicts.is_empty(), "不可判定时不产出冲突（但已告警）");
    }

    /// 边界三：混列金额互相抵销为 0 仍拦截（依据是不得混列，非净额为零放行）。
    #[test]
    fn mixed_amounts_cancelling_to_zero_still_blocked() {
        let partition = AccountPartition::default();
        let records = vec![
            rec("CC-1006", "2026-03", "结余", "5000.00"),
            rec("CC-1006", "2026-03", "医疗收入", "-5000.00"), // 负数冲销
        ];
        let outcome = check_partition(&records, &partition);
        assert_eq!(outcome.conflicts.len(), 1, "抵销为 0 仍须拦截");
        let c = &outcome.conflicts[0];
        assert_eq!(c.mixed_amount, Decimal::zero(), "混列金额合计应为 0");
        assert!(c.conflicting_accounts.contains(&"结余".to_string()));
        assert!(c.conflicting_accounts.contains(&"医疗收入".to_string()));
    }

    /// 拦截结果写聚合视图 flags（混列冲突）。
    #[test]
    fn flag_mixed_cells_tags_aggregate_view() {
        use crate::aggregate::{AggKey, AggViewCell};
        let partition = AccountPartition::default();
        let records = vec![
            rec("CC-1007", "2026-03", "结余", "5000.00"),
            rec("CC-1007", "2026-03", "医疗收入", "9000.00"),
            rec("CC-1007", "2026-03", "挂号收入", "100.00"), // 未命中冲突清单外仍属收入
        ];
        let outcome = check_partition(&records, &partition);
        let mut cells = vec![
            AggViewCell {
                key: AggKey {
                    cost_center: "CC-1007".into(),
                    cost_item: "结余".into(),
                    cost_element: "固定成本".into(),
                    period: "2026-03".into(),
                },
                amount: Decimal::from_str("5000.00").unwrap(),
                budget_amount: None,
                variance_amount: None,
                variance_rate: None,
                flags: vec![],
                evidence_handles: vec![],
                source_line_nos: vec![],
            },
            AggViewCell {
                key: AggKey {
                    cost_center: "CC-1007".into(),
                    cost_item: "医疗收入".into(),
                    cost_element: "固定成本".into(),
                    period: "2026-03".into(),
                },
                amount: Decimal::from_str("9000.00").unwrap(),
                budget_amount: None,
                variance_amount: None,
                variance_rate: None,
                flags: vec![],
                evidence_handles: vec![],
                source_line_nos: vec![],
            },
        ];
        flag_mixed_cells(&mut cells, &outcome.conflicts);
        assert!(
            cells[0].flags.contains(&"混列冲突".to_string()),
            "结余格应被标混列冲突：{:?}",
            cells[0].flags
        );
        assert!(cells[1].flags.contains(&"混列冲突".to_string()));
    }

    /// 混列拦截落 reports/mixed-accounting.csv，冲突科目清单可读回。
    #[test]
    fn write_mixed_accounting_csv_roundtrip() {
        let partition = AccountPartition::default();
        let records = vec![
            rec("CC-1008", "2026-03", "结余", "5000.00"),
            rec("CC-1008", "2026-03", "医疗收入", "9000.00"),
        ];
        let outcome = check_partition(&records, &partition);
        let dir = std::env::temp_dir().join("costreview-task24-mixed");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("mixed-accounting.csv");
        let n = write_mixed_accounting_csv(&path, &outcome.conflicts).expect("应可写");
        assert_eq!(n, 1);
        let text = std::fs::read_to_string(&path).expect("应可读回");
        assert!(text.contains("cost_center,period,conflicting_accounts"));
        assert!(text.contains("CC-1008"));
        // 冲突科目清单按 Unicode 排序拼接（医 U+533B 先于 结 U+7ED3），可读回
        assert!(text.contains("医疗收入|结余"), "冲突科目清单应可读：{text}");
        std::fs::remove_dir_all(&dir).ok();
    }
}