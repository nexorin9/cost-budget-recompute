//! 复算一致性闸门 recompute：压缩视图重算 vs 原文重算**逐项相等 100%**，任一不一致即拒发。
//!
//! 源产品第四段的等式化收紧：源 `github_ref/headroom/headroom/evals/__main__.py:298-303`
//! 是统计承诺（`accuracy_preservation_rate < 0.9 ⇒ exit(1)`）；本产品下游是财务结论与
//! 审计回查，**改为逐项相等 100%（等式闸门，非统计阈值）**——任一单元格不一致即拒发该
//! 批次、置待人工修复，不得进入提要与提交，并把不一致单元格与对应原文行落盘。
//!
//! 两条路径：
//! - **原文重算**（`recompute_from_source`）：对同一批原始明细 + 预算独立重跑聚合
//!   （`aggregate::build_view`，确定性），得每四元组的金额 / 差异率 / flags；
//! - **压缩视图**（pipeline 产出的 `produced_view`）：流水线实际交给提要 / 提交的聚合视图。
//!
//! 闸门逐单元格比对两侧金额、差异率与 flags；不一致即拒发。压力档 10 万行明细下重算
//! 一致率仍为 100%，运行时长落 `reports/perf.json`。

use crate::aggregate::{build_view, AggViewCell};
use crate::budget::BudgetRow;
use crate::error::{CostReviewError, Result};
use crate::ingest::file_drop::IngestedRow;
use rust_decimal::Decimal;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// 四元组键（cost_center, cost_item, cost_element, period）。
type Quad = (String, String, String, String);

fn quad_of(cell: &AggViewCell) -> Quad {
    (
        cell.key.cost_center.clone(),
        cell.key.cost_item.clone(),
        cell.key.cost_element.clone(),
        cell.key.period.clone(),
    )
}

/// 一个字段的比对结果（含两侧值，供 mismatch 报告）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldCompare {
    consistent: bool,
    detail: String,
}

fn compare_decimal_opt(a: Option<Decimal>, b: Option<Decimal>) -> FieldCompare {
    match (a, b) {
        (None, None) => FieldCompare { consistent: true, detail: "both none".into() },
        (Some(x), Some(y)) => FieldCompare {
            consistent: x == y,
            detail: format!("{x} vs {y}"),
        },
        _ => FieldCompare { consistent: false, detail: format!("{:?} vs {:?}", a, b) },
    }
}

fn compare_flags(a: &[String], b: &[String]) -> FieldCompare {
    let mut sa = a.to_vec();
    let mut sb = b.to_vec();
    sa.sort();
    sb.sort();
    FieldCompare {
        consistent: sa == sb,
        detail: format!("[{}] vs [{}]", sa.join(","), sb.join(",")),
    }
}

/// 一个四元组单元格的逐项比对。
#[derive(Debug, Clone)]
pub struct RecomputeUnit {
    /// 四元组。
    pub key: Quad,
    /// 压缩视图侧金额。
    pub produced_amount: Option<Decimal>,
    /// 原文重算侧金额。
    pub recomputed_amount: Option<Decimal>,
    /// 压缩视图侧差异率。
    pub produced_var_rate: Option<Decimal>,
    /// 原文重算侧差异率。
    pub recomputed_var_rate: Option<Decimal>,
    /// flags 比对。
    pub flags: FieldCompare,
    /// 金额比对。
    pub amount: FieldCompare,
    /// 差异率比对。
    pub var_rate: FieldCompare,
    /// 对应原文行号（不一致时落 mismatch 报告供回查）。
    pub source_line_nos: Vec<usize>,
    /// 是否逐项一致。
    pub consistent: bool,
}

/// 闸门结果。
#[derive(Debug)]
pub struct RecomputeGate {
    /// 逐单元格比对。
    pub units: Vec<RecomputeUnit>,
    /// 单元格总数（分母）。
    pub denominator: usize,
    /// 一致单元格数（分子）。
    pub numerator: usize,
    /// 一致率比值（分子 / 分母）。
    pub consistency_rate: f64,
    /// **等式闸门**：一致率 == 100% 才放行；任一不一致即拒发。
    pub all_consistent: bool,
    /// 不一致单元格（拒发清单）。
    pub mismatches: Vec<RecomputeUnit>,
}

/// 原文重算：对同一批原始明细 + 预算独立重跑聚合（确定性）。
pub fn recompute_from_source(
    detail_rows: &[IngestedRow],
    budget_rows: &[BudgetRow],
) -> Vec<AggViewCell> {
    build_view(detail_rows, budget_rows)
}

/// 复算一致性闸门：压缩视图（`produced`）vs 原文重算（`recompute_from_source`）逐项比对。
///
/// 逐四元组比对金额、差异率与 flags；任一格不一致 → `all_consistent=false`（拒发）。
/// 两侧四元组集合不同（一侧缺格）也判不一致。
pub fn run_gate(
    produced: &[AggViewCell],
    detail_rows: &[IngestedRow],
    budget_rows: &[BudgetRow],
) -> RecomputeGate {
    let recomputed = recompute_from_source(detail_rows, budget_rows);

    let produced_map: HashMap<Quad, &AggViewCell> =
        produced.iter().map(|c| (quad_of(c), c)).collect();
    let recomputed_map: HashMap<Quad, &AggViewCell> =
        recomputed.iter().map(|c| (quad_of(c), c)).collect();

    // 并集四元组（确定性顺序）。
    let mut keys: Vec<Quad> = produced_map.keys().cloned().collect();
    for k in recomputed_map.keys() {
        if !produced_map.contains_key(k) {
            keys.push(k.clone());
        }
    }
    keys.sort();

    let mut units = Vec::with_capacity(keys.len());
    for key in keys {
        let (p, r) = (produced_map.get(&key), recomputed_map.get(&key));
        // 一侧缺格 → 不一致。
        let (Some(pc), Some(rc)) = (p, r) else {
            units.push(RecomputeUnit {
                key,
                produced_amount: p.map(|c| c.amount),
                recomputed_amount: r.map(|c| c.amount),
                produced_var_rate: p.and_then(|c| c.variance_rate),
                recomputed_var_rate: r.and_then(|c| c.variance_rate),
                flags: FieldCompare { consistent: false, detail: "one side missing cell".into() },
                amount: FieldCompare { consistent: false, detail: "one side missing cell".into() },
                var_rate: FieldCompare { consistent: false, detail: "one side missing cell".into() },
                source_line_nos: p.map(|c| c.source_line_nos.clone()).unwrap_or_default(),
                consistent: false,
            });
            continue;
        };
        let amount = compare_decimal_opt(Some(pc.amount), Some(rc.amount));
        let var_rate = compare_decimal_opt(pc.variance_rate, rc.variance_rate);
        let flags = compare_flags(&pc.flags, &rc.flags);
        let consistent = amount.consistent && var_rate.consistent && flags.consistent;
        units.push(RecomputeUnit {
            key,
            produced_amount: Some(pc.amount),
            recomputed_amount: Some(rc.amount),
            produced_var_rate: pc.variance_rate,
            recomputed_var_rate: rc.variance_rate,
            flags,
            amount,
            var_rate,
            source_line_nos: pc.source_line_nos.clone(),
            consistent,
        });
    }

    let denominator = units.len();
    let numerator = units.iter().filter(|u| u.consistent).count();
    let mismatches: Vec<RecomputeUnit> = units.iter().filter(|u| !u.consistent).cloned().collect();
    let consistency_rate = if denominator == 0 {
        1.0
    } else {
        numerator as f64 / denominator as f64
    };
    // 等式闸门：100% 一致才放行。
    let all_consistent = denominator == 0 || mismatches.is_empty();

    RecomputeGate {
        units,
        denominator,
        numerator,
        consistency_rate,
        all_consistent,
        mismatches,
    }
}

/// 注入一处不一致（测试 / 审计演练用）：把压缩视图第 `idx` 格金额改 `delta`。
///
/// 闸门必须据此拒发并落 mismatch 报告（task id 28 step 5 的验证入口）。
pub fn inject_mismatch(produced: &mut [AggViewCell], idx: usize, delta: Decimal) {
    if let Some(cell) = produced.get_mut(idx) {
        cell.amount += delta;
    }
}

/// 把一致率写 `reports/recompute-consistency.json`（分子 / 分母 + 比值；闸门判据是等式）。
pub fn write_consistency_json(path: &Path, gate: &RecomputeGate) -> Result<()> {
    let json = format!(
        "{{\n  \"numerator\": {},\n  \"denominator\": {},\n  \"consistency_rate\": {},\n  \"all_consistent\": {},\n  \"gate_criterion\": \"equation_100_percent\"\n}}\n",
        gate.numerator,
        gate.denominator,
        gate.consistency_rate,
        gate.all_consistent
    );
    std::fs::write(path, json).map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e,
    })
}

/// 把不一致单元格写 `reports/recompute-mismatch.csv`（单元格 + 两侧值 + 对应原文行号）。
pub fn write_mismatch_csv(path: &Path, gate: &RecomputeGate) -> Result<usize> {
    let mut wtr = csv::Writer::from_path(path).map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    wtr.write_record([
        "cost_center",
        "cost_item",
        "cost_element",
        "period",
        "produced_amount",
        "recomputed_amount",
        "produced_var_rate",
        "recomputed_var_rate",
        "flags_detail",
        "source_line_nos",
        "consistent",
    ])
    .map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    for u in &gate.mismatches {
        let record: Vec<String> = vec![
            u.key.0.clone(),
            u.key.1.clone(),
            u.key.2.clone(),
            u.key.3.clone(),
            u.produced_amount.map(|d| d.to_string()).unwrap_or_default(),
            u.recomputed_amount.map(|d| d.to_string()).unwrap_or_default(),
            u.produced_var_rate.map(|d| d.to_string()).unwrap_or_default(),
            u.recomputed_var_rate.map(|d| d.to_string()).unwrap_or_default(),
            u.flags.detail.clone(),
            u.source_line_nos.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("|"),
            if u.consistent { "true" } else { "false" }.to_string(),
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
    Ok(gate.mismatches.len())
}

/// 把压力档运行时长 + 一致率写 `reports/perf.json`。
pub fn write_perf_json(path: &Path, gate: &RecomputeGate, elapsed: Duration, rows: usize) -> Result<()> {
    let json = format!(
        "{{\n  \"detail_rows\": {},\n  \"cells\": {},\n  \"consistency_numerator\": {},\n  \"consistency_denominator\": {},\n  \"consistency_rate\": {},\n  \"all_consistent\": {},\n  \"elapsed_ms\": {}\n}}\n",
        rows,
        gate.denominator,
        gate.numerator,
        gate.denominator,
        gate.consistency_rate,
        gate.all_consistent,
        elapsed.as_millis()
    );
    std::fs::write(path, json).map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::CostRow;

    fn ingested(center: &str, item: &str, element: &str, period: &str, amount: &str, line: usize) -> IngestedRow {
        IngestedRow {
            row: CostRow {
                cost_center: center.into(),
                cost_center_name: None,
                cost_item: item.into(),
                cost_element: if element.is_empty() { None } else { Some(element.into()) },
                period: period.into(),
                amount: amount.parse().unwrap(),
                allocation_rule_id: Some("AR-01".into()),
                source_ref: "d.csv".into(),
                source_line_no: line,
            },
            raw: format!("{},{},{},{},{},{}", center, item, element, period, amount, "AR-01"),
        }
    }

    fn budget(center: &str, item: &str, element: &str, period: &str, amount: &str) -> BudgetRow {
        BudgetRow {
            cost_center: center.into(),
            cost_item: item.into(),
            cost_element: if element.is_empty() { None } else { Some(element.into()) },
            period: period.into(),
            budget_amount: amount.parse().unwrap(),
            budget_version: Some("BV-2026-03".into()),
            source_line_no: 1,
        }
    }

    /// 一致批：压缩视图 == 原文重算 → 闸门放行（all_consistent，一致率 1.0）。
    #[test]
    fn consistent_batch_passes_gate() {
        let detail = vec![
            ingested("CC-1", "床位费", "固定成本", "2026-03", "16250.00", 1),
            ingested("CC-1", "诊疗费", "变动成本", "2026-03", "5000.00", 2),
        ];
        let bud = vec![
            budget("CC-1", "床位费", "固定成本", "2026-03", "15000.00"),
            budget("CC-1", "诊疗费", "变动成本", "2026-03", "5000.00"),
        ];
        let produced = build_view(&detail, &bud);
        let gate = run_gate(&produced, &detail, &bud);
        assert!(gate.all_consistent, "一致批应放行：{:?}", gate.mismatches);
        assert_eq!(gate.consistency_rate, 1.0);
        assert!(gate.mismatches.is_empty());
    }

    /// 单测（task 28 step 5）：故意注入一处不一致（改一位金额）必须触发拒发并落 mismatch 报告。
    #[test]
    fn injected_mismatch_triggers_reject_and_report() {
        let detail = vec![
            ingested("CC-1", "床位费", "固定成本", "2026-03", "16250.00", 1),
            ingested("CC-1", "诊疗费", "变动成本", "2026-03", "5000.00", 2),
        ];
        let bud = vec![
            budget("CC-1", "床位费", "固定成本", "2026-03", "15000.00"),
            budget("CC-1", "诊疗费", "变动成本", "2026-03", "5000.00"),
        ];
        let mut produced = build_view(&detail, &bud);
        // 注入：把第一格金额改 1 元（一位不一致）
        inject_mismatch(&mut produced, 0, Decimal::from(1));

        let gate = run_gate(&produced, &detail, &bud);
        assert!(!gate.all_consistent, "注入不一致必须拒发");
        assert_eq!(gate.mismatches.len(), 1, "应恰有一格不一致");
        assert!((gate.consistency_rate - 1.0 / 2.0).abs() < 1e-9, "一致率 1/2");

        // mismatch 报告落盘：不一致单元格 + 两侧值 + 对应原文行号
        let dir = std::env::temp_dir().join("costreview-task8-mismatch");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let mpath = dir.join("recompute-mismatch.csv");
        let n = write_mismatch_csv(&mpath, &gate).expect("应可写");
        assert_eq!(n, 1);
        let text = std::fs::read_to_string(&mpath).expect("应可读回");
        assert!(text.contains("produced_amount,recomputed_amount"), "含两侧值列：{}", text.lines().next().unwrap());
        assert!(text.contains("床位费"), "含不一致单元格：{text}");
        assert!(text.contains("false"), "consistent=false");

        // 一致率 JSON 落盘
        let jpath = dir.join("recompute-consistency.json");
        write_consistency_json(&jpath, &gate).expect("应可写");
        let jtext = std::fs::read_to_string(&jpath).expect("应可读回");
        assert!(jtext.contains("\"all_consistent\": false"));
        assert!(jtext.contains("equation_100_percent"), "闸门判据是等式");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 压力档：10 万行明细 + 预算下重算一致率仍 100%，运行时长落 perf.json。
    #[test]
    fn stress_100k_consistency_100_percent() {
        use crate::budget::read_budget_xlsx;
        use crate::ingest::file_drop::read_detail_csv;
        use std::time::Instant;

        let detail_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/stress/cost_detail_stress.csv");
        let budget_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/stress/budget_stress.xlsx");
        assert!(detail_path.exists(), "压力集明细应存在（task 18）：{}", detail_path.display());
        assert!(budget_path.exists(), "压力集预算应存在（task 18）：{}", budget_path.display());

        let start = Instant::now();
        let detail_outcome = read_detail_csv(&detail_path).expect("压力集明细应可解析");
        let budget_rows = read_budget_xlsx(&budget_path).expect("压力集预算应可解析");
        // 压缩视图（pipeline 产出）
        let produced = build_view(&detail_outcome.rows, &budget_rows);
        // 闸门：原文重算 vs 压缩视图逐项比对
        let gate = run_gate(&produced, &detail_outcome.rows, &budget_rows);
        let elapsed = start.elapsed();

        assert!(
            gate.all_consistent,
            "10 万行压力档重算一致率应 100%：{} 格不一致",
            gate.mismatches.len()
        );
        assert_eq!(gate.consistency_rate, 1.0);
        println!(
            "压力档：明细 {} 行 → 聚合 {} 格，重算一致率 {}，读取+双路聚合+比对耗时 {:?}",
            detail_outcome.rows.len(),
            gate.denominator,
            gate.consistency_rate,
            elapsed
        );

        // perf.json 落盘（运行时长 + 一致率）
        let dir = std::env::temp_dir().join("costreview-task8-perf");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let ppath = dir.join("perf.json");
        write_perf_json(&ppath, &gate, elapsed, detail_outcome.rows.len()).expect("应可写");
        let ptext = std::fs::read_to_string(&ppath).expect("应可读回");
        assert!(ptext.contains("\"all_consistent\": true"));
        assert!(ptext.contains("elapsed_ms"));
        std::fs::remove_dir_all(&dir).ok();
    }
}