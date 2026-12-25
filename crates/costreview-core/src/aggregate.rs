//! 聚合引擎：四元组分组 + 期间归一 + 金额十进制累加。
//!
//! 四元组 = (成本中心, 收费项目, 成本要素, 期间)。金额全程用十进制精度累加，
//! 不经 f64 —— 财务结论不允许有浮点误差。

use crate::budget::BudgetRow;
use crate::ingest::file_drop::IngestedRow;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashSet};

/// 权威实体四元组。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AggKey {
    pub cost_center: String,
    pub cost_item: String,
    pub cost_element: String,
    pub period: String,
}

/// 聚合后的一格：一个四元组对应的金额与其证据。
#[derive(Debug, Clone)]
pub struct AggCell {
    /// 四元组。
    pub key: AggKey,
    /// 合计金额。
    pub amount: Decimal,
    /// 贡献到本格的证据句柄（按首次出现顺序去重）。
    pub evidence_handles: Vec<String>,
    /// 贡献到本格的原始行号。
    pub source_line_nos: Vec<usize>,
    /// 口径标记：口径不可比 / 缺分摊规则 等。
    pub flags: Vec<String>,
}

/// 按四元组聚合明细行。
///
/// 负数冲销按原值参与汇总；缺成本要素的行照常成格，但打上「口径不可比」标记，
/// 不与带标签的预算行直接比较。
pub fn aggregate(rows: &[IngestedRow]) -> Vec<AggCell> {
    let mut cells: BTreeMap<AggKey, AggCell> = BTreeMap::new();

    for ingested in rows {
        let row = &ingested.row;
        let key = AggKey {
            cost_center: row.cost_center.clone(),
            cost_item: row.cost_item.clone(),
            cost_element: row.cost_element.clone().unwrap_or_default(),
            period: row.period.clone(),
        };
        let handle = crate::ccr::handle_for(&crate::ccr::compute_key(ingested.raw.as_bytes()));
        let entry = cells.entry(key.clone()).or_insert_with(|| AggCell {
            key: key.clone(),
            amount: Decimal::ZERO,
            evidence_handles: Vec::new(),
            source_line_nos: Vec::new(),
            flags: Vec::new(),
        });
        entry.amount += row.amount;
        if !entry.evidence_handles.contains(&handle) {
            entry.evidence_handles.push(handle);
        }
        if !entry.source_line_nos.contains(&row.source_line_no) {
            entry.source_line_nos.push(row.source_line_no);
        }
        if row.cost_element.is_none() && !entry.flags.iter().any(|f| f == "口径不可比") {
            entry.flags.push("口径不可比".to_string());
        }
        if row.allocation_rule_id.is_none()
            && !entry.flags.iter().any(|f| f == "缺分摊规则")
        {
            entry.flags.push("缺分摊规则".to_string());
        }
    }

    cells.into_values().collect()
}

/// 聚合视图的一格：四元组 + 实际 + 预算 + 差异 + 标记。
///
/// 这是确定性聚合层的产出（模型不参与），供压缩与复算使用。差异率口径**写死并落文档**：
/// - `variance_amount = 实际 − 预算`；
/// - `variance_rate = (实际 − 预算) / 预算`；**分母（预算）为 0 时不产出比率（None）、
///   只标「无基数」**，不猜不补；
/// - 预算行缺失或成本要素口径不可比时，`budget_amount`/`variance_*` 为 None 并打标；
/// - 负数冲销按原值参与汇总（`aggregate` 已保证）。
#[derive(Debug, Clone)]
pub struct AggViewCell {
    /// 四元组。
    pub key: AggKey,
    /// 实际金额（明细十进制累加，不经 f64）。
    pub amount: Decimal,
    /// 预算金额（无可比预算行时 None）。
    pub budget_amount: Option<Decimal>,
    /// 差异额 = 实际 − 预算（无预算时 None）。
    pub variance_amount: Option<Decimal>,
    /// 差异率 = (实际−预算)/预算；**预算为 0 时 None 并标「无基数」**。
    pub variance_rate: Option<Decimal>,
    /// 标记：unmatched / 口径不可比 / 无基数 / 缺分摊规则。
    pub flags: Vec<String>,
    /// 证据句柄（贡献到本格）。
    pub evidence_handles: Vec<String>,
    /// 原始行号（贡献到本格）。
    pub source_line_nos: Vec<usize>,
}

/// 构建聚合视图：明细按四元组聚合 + 与预算表联接出差异。
///
/// 联接与标记口径：
/// - 预算按 `(cost_center, cost_item, period)` 建索引；
/// - 明细格找不到任何预算行 → 标 `unmatched`（成本中心编码不一致或该收费项目/期间无预算，
///   不猜不合并）；
/// - 明细格缺成本要素，或预算行成本要素与之不一致 → 标 `口径不可比`，不出同比
///   （spec.md：缺成本要素标签的行不参与同比）；
/// - 可比且预算 > 0 → 算差异额与差异率；预算 = 0 → 标 `无基数`，差异率 None；
/// - 同键多预算行（多版本并存）取表内顺序第一条——**版本可比性收窄是 task id 26 的职责**，
///   本层只保证聚合与差异的确定性。
pub fn build_view(detail_rows: &[IngestedRow], budget_rows: &[BudgetRow]) -> Vec<AggViewCell> {
    // 预算索引：(cost_center, cost_item, period) → 预算行（保持表内顺序）。
    let mut budget_index: BTreeMap<(String, String, String), Vec<&BudgetRow>> = BTreeMap::new();
    let mut budget_centers: HashSet<String> = HashSet::new();
    for b in budget_rows {
        budget_index
            .entry((
                b.cost_center.clone(),
                b.cost_item.clone(),
                b.period.clone(),
            ))
            .or_default()
            .push(b);
        budget_centers.insert(b.cost_center.clone());
    }

    let cells = aggregate(detail_rows);
    let mut out: Vec<AggViewCell> = Vec::with_capacity(cells.len());

    for cell in cells {
        let mut flags = cell.flags.clone(); // 承接 aggregate 的「口径不可比」「缺分摊规则」
        let key = &cell.key;
        let candidates = budget_index
            .get(&(key.cost_center.clone(), key.cost_item.clone(), key.period.clone()));

        let (budget_amount, variance_amount, variance_rate) = match candidates {
            None => {
                // 无预算行：unmatched（成本中心编码不一致，或该收费项目/期间无预算）。
                push_flag(&mut flags, "unmatched");
                (None, None, None)
            }
            Some(rows) => {
                let detail_ce = key.cost_element.trim();
                if detail_ce.is_empty() {
                    // 明细格缺成本要素 → 口径不可比，不出同比。
                    push_flag(&mut flags, "口径不可比");
                    (None, None, None)
                } else {
                    // 成本要素一致才可比（预算行缺要素或要素不同 → 口径不可比）。
                    let matched: Vec<&&BudgetRow> = rows
                        .iter()
                        .filter(|b| {
                            b.cost_element
                                .as_deref()
                                .unwrap_or("")
                                .trim()
                                .eq(detail_ce)
                        })
                        .collect();
                    if matched.is_empty() {
                        push_flag(&mut flags, "口径不可比");
                        (None, None, None)
                    } else {
                        let ba = matched[0].budget_amount;
                        let va = cell.amount - ba;
                        if ba.is_zero() {
                            // 零基数：不产出比率，只标「无基数」，不猜不补。
                            push_flag(&mut flags, "无基数");
                            (Some(ba), Some(va), None)
                        } else {
                            let vr = va / ba;
                            (Some(ba), Some(va), Some(vr))
                        }
                    }
                }
            }
        };

        out.push(AggViewCell {
            key: key.clone(),
            amount: cell.amount,
            budget_amount,
            variance_amount,
            variance_rate,
            flags,
            evidence_handles: cell.evidence_handles,
            source_line_nos: cell.source_line_nos,
        });
    }
    out
}

fn push_flag(flags: &mut Vec<String>, flag: &str) {
    if !flags.iter().any(|f| f == flag) {
        flags.push(flag.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::file_drop::IngestedRow;
    use crate::types::CostRow;
    use std::str::FromStr;

    fn ingested(
        center: &str,
        item: &str,
        element: Option<&str>,
        period: &str,
        amount: &str,
        line_no: usize,
    ) -> IngestedRow {
        let raw = format!("{center},{item},{},{period},{amount},AR-01", element.unwrap_or(""));
        IngestedRow {
            row: CostRow {
                cost_center: center.to_string(),
                cost_center_name: None,
                cost_item: item.to_string(),
                cost_element: element.map(|s| s.to_string()),
                period: period.to_string(),
                amount: rust_decimal::Decimal::from_str(amount).unwrap(),
                allocation_rule_id: Some("AR-01".to_string()),
                source_ref: "cost_detail.csv".to_string(),
                source_line_no: line_no,
            },
            raw,
        }
    }

    #[test]
    fn same_quadruple_sums_into_one_cell_with_evidence() {
        let rows = vec![
            ingested("CC-1001", "床位费", Some("固定成本"), "2026-03", "12500.00", 4),
            ingested("CC-1001", "床位费", Some("固定成本"), "2026-03", "3750.00", 5),
        ];
        let cells = aggregate(&rows);
        assert_eq!(cells.len(), 1);
        assert_eq!(cells[0].amount.to_string(), "16250.00");
        assert_eq!(cells[0].source_line_nos, vec![4, 5]);
        assert_eq!(cells[0].evidence_handles.len(), 2);
        assert!(cells[0].flags.is_empty());
    }

    #[test]
    fn missing_cost_element_is_flagged_not_dropped() {
        let rows = vec![ingested("CC-1003", "诊疗费", None, "2026-03", "3200.00", 11)];
        let cells = aggregate(&rows);
        assert_eq!(cells.len(), 1);
        assert!(cells[0].flags.contains(&"口径不可比".to_string()));
        assert_eq!(cells[0].key.cost_element, "");
    }

    #[test]
    fn negative_reversal_participates_in_the_sum() {
        let rows = vec![
            ingested("CC-1002", "卫生材料", Some("变动成本"), "2026-03", "8600.00", 9),
            ingested("CC-1002", "卫生材料", Some("变动成本"), "2026-03", "-1200.00", 10),
        ];
        let cells = aggregate(&rows);
        assert_eq!(cells[0].amount.to_string(), "7400.00");
    }

    #[test]
    fn different_elements_do_not_merge() {
        let rows = vec![
            ingested("CC-1001", "床位费", Some("固定成本"), "2026-03", "12500.00", 4),
            ingested("CC-1001", "床位费", Some("变动成本"), "2026-03", "3750.00", 5),
        ];
        assert_eq!(aggregate(&rows).len(), 2);
    }

    // ── task id 6 · 聚合视图（预算联接 + 差异率口径）──────────────────────────

    fn budget_row(center: &str, item: &str, element: Option<&str>, period: &str, amount: &str) -> BudgetRow {
        BudgetRow {
            cost_center: center.to_string(),
            cost_item: item.to_string(),
            cost_element: element.map(|s| s.to_string()),
            period: period.to_string(),
            budget_amount: Decimal::from_str(amount).unwrap(),
            budget_version: Some("BV-2026-03".to_string()),
            source_line_no: 1,
        }
    }

    /// 可比预算行 → 差异额与差异率按写死口径产出，无标记。
    #[test]
    fn build_view_matches_budget_and_computes_variance() {
        let rows = vec![ingested("CC-1001", "床位费", Some("固定成本"), "2026-03", "16250.00", 4)];
        let budget = vec![budget_row("CC-1001", "床位费", Some("固定成本"), "2026-03", "15000.00")];
        let view = build_view(&rows, &budget);
        assert_eq!(view.len(), 1);
        let c = &view[0];
        assert_eq!(c.amount.to_string(), "16250.00");
        assert_eq!(c.budget_amount.unwrap().to_string(), "15000.00");
        assert_eq!(c.variance_amount.unwrap().to_string(), "1250.00");
        // 差异率 = (实际−预算)/预算 = 1250/15000（十进制精确，不经 f64）
        let expected_rate = Decimal::from_str("1250").unwrap() / Decimal::from_str("15000").unwrap();
        assert_eq!(c.variance_rate, Some(expected_rate));
        assert!(c.flags.is_empty(), "可比且预算>0 应无标记：{:?}", c.flags);
    }

    /// 无预算行 → unmatched（不猜不合并），无差异。
    #[test]
    fn build_view_unmatched_when_no_budget_row() {
        let rows = vec![ingested("CC-9999", "床位费", Some("固定成本"), "2026-03", "1000.00", 4)];
        let budget = vec![budget_row("CC-1001", "床位费", Some("固定成本"), "2026-03", "15000.00")];
        let view = build_view(&rows, &budget);
        assert_eq!(view.len(), 1);
        assert!(view[0].flags.contains(&"unmatched".to_string()), "应标 unmatched：{:?}", view[0].flags);
        assert!(view[0].budget_amount.is_none());
        assert!(view[0].variance_amount.is_none());
        assert!(view[0].variance_rate.is_none());
    }

    /// 成本要素不一致 → 口径不可比，不出同比（spec.md：缺/异要素标签不参与同比）。
    #[test]
    fn build_view_element_mismatch_is_not_comparable() {
        let rows = vec![ingested("CC-1001", "床位费", Some("固定成本"), "2026-03", "16250.00", 4)];
        let budget = vec![budget_row("CC-1001", "床位费", Some("变动成本"), "2026-03", "15000.00")];
        let view = build_view(&rows, &budget);
        assert!(view[0].flags.contains(&"口径不可比".to_string()), "应标口径不可比：{:?}", view[0].flags);
        assert!(view[0].budget_amount.is_none(), "口径不可比不应出同比");
        assert!(view[0].variance_rate.is_none());
    }

    /// 预算为 0 → 标「无基数」，差异率 None（分母为 0 不产出比率），差异额 = 实际−0。
    #[test]
    fn build_view_zero_budget_flagged_no_base() {
        let rows = vec![ingested("CC-1001", "床位费", Some("固定成本"), "2026-03", "16250.00", 4)];
        let budget = vec![budget_row("CC-1001", "床位费", Some("固定成本"), "2026-03", "0")];
        let view = build_view(&rows, &budget);
        assert!(view[0].flags.contains(&"无基数".to_string()), "应标无基数：{:?}", view[0].flags);
        assert!(view[0].variance_rate.is_none(), "分母为 0 不产出比率");
        assert_eq!(view[0].variance_amount.unwrap().to_string(), "16250.00");
    }

    /// 规模校验：10 万行明细聚合后 sum(明细) 与 sum(聚合) 守恒（十进制精确），耗时记入输出。
    #[test]
    fn conservation_100k_rows() {
        use crate::ingest::file_drop::read_detail_csv;
        use std::path::Path;
        use std::time::Instant;

        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/stress/cost_detail_stress.csv");
        assert!(
            path.exists(),
            "压力集明细应存在（task 18 synth.py 生成）：{}",
            path.display()
        );
        let start = Instant::now();
        let outcome = read_detail_csv(&path).expect("压力集明细应可解析");
        let cells = aggregate(&outcome.rows);
        let elapsed = start.elapsed();

        let sum_detail: Decimal = outcome.rows.iter().map(|r| r.row.amount).sum();
        let sum_agg: Decimal = cells.iter().map(|c| c.amount).sum();
        assert_eq!(
            sum_detail, sum_agg,
            "sum(明细) 与 sum(聚合) 应守恒（每行恰入一格，十进制精确）"
        );
        println!(
            "10 万行聚合守恒：明细 {} 行 → 聚合 {} 格，金额守恒 {}，读取+聚合耗时 {:?}",
            outcome.rows.len(),
            cells.len(),
            sum_detail,
            elapsed
        );
    }
}
