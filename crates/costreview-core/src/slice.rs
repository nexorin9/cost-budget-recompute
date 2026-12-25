//! 端到端竖切：明细 CSV → 四元组聚合 → 与预算表比对 → 第一条带原文锚点的偏差候选。
//!
//! 这条链是整个产品主路径的最窄一条，先跑通它，后面的内容分派、门控、复算闸门
//! 才有挂靠的地方。产出两件东西：
//!
//! - `out/verdicts.csv`：偏差候选（金额 + 差异率 + 证据句柄 + 判定依据）
//! - `out/handle_check.txt`：句柄 → 原文行 + 行号 的回查结果（每条结论都能点回原始行）

use crate::aggregate::{aggregate, AggCell};
use crate::budget::{read_budget_xlsx, BudgetRow};
use crate::ccr::{CcrStore, RowStore};
use crate::error::Result;
use crate::ingest::file_drop::{read_detail_csv, write_quarantine_csv};
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// 差异率阈值（绝对值，百分数）：差异率低于此值只记录不点名。
pub fn var_rate_threshold() -> Decimal {
    Decimal::new(5, 0)
}

/// 绝对金额阈值（元）：差异额低于此值只记录不点名。
pub fn var_amount_threshold() -> Decimal {
    Decimal::new(1000, 0)
}

/// 一条偏差候选。
#[derive(Debug, Clone)]
pub struct Verdict {
    pub cost_center: String,
    pub cost_item: String,
    pub cost_element: String,
    pub period: String,
    pub actual_amount: Decimal,
    pub budget_amount: Decimal,
    pub variance_amount: Decimal,
    pub variance_rate: Option<Decimal>,
    pub evidence_handles: Vec<String>,
    pub source_line_nos: Vec<usize>,
    pub budget_version: Option<String>,
    pub flags: Vec<String>,
    /// 判定依据（一句话，写清数字从哪来）。
    pub basis: String,
}

/// 竖切结果。
#[derive(Debug)]
pub struct SliceOutcome {
    pub verdicts: Vec<Verdict>,
    pub quarantine_count: usize,
    pub detail_rows: usize,
    pub budget_rows: usize,
    pub encoding: String,
    pub store_len: usize,
}

/// 千分位金额格式（两位小数）。
pub fn fmt_amount(value: Decimal) -> String {
    let text = format!("{value:.2}");
    let (int_part, frac) = match text.split_once('.') {
        Some((i, f)) => (i.to_string(), Some(f.to_string())),
        None => (text.clone(), None),
    };
    let (sign, digits) = match int_part.strip_prefix('-') {
        Some(rest) => ("-", rest.to_string()),
        None => ("", int_part.clone()),
    };
    let mut grouped = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    match frac {
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    }
}

/// 差异率格式（百分数，四位小数）。
pub fn fmt_rate(rate: Decimal) -> String {
    format!("{rate:.4}%")
}

/// 跑一次竖切：读明细 → 聚合 → 比预算 → 出偏差候选。
pub fn compute(
    detail_csv: &Path,
    budget_xlsx: &Path,
) -> Result<SliceOutcome> {
    let outcome = read_detail_csv(detail_csv)?;
    let budget_rows = read_budget_xlsx(budget_xlsx)?;

    // 原文入库：原始明细行按内容 hash 存进行级原文库，同内容重复投递只补记行号
    let store = RowStore::new();
    for ingested in &outcome.rows {
        store.put(
            &ingested.raw,
            &ingested.row.source_ref,
            ingested.row.source_line_no,
        );
    }

    let cells = aggregate(&outcome.rows);
    let budget_index = index_budget(&budget_rows);

    let mut verdicts: Vec<Verdict> = Vec::new();
    for cell in &cells {
        if let Some(verdict) = judge(cell, &budget_index) {
            verdicts.push(verdict);
        }
    }

    Ok(SliceOutcome {
        detail_rows: outcome.rows.len(),
        budget_rows: budget_rows.len(),
        quarantine_count: outcome.quarantine.len(),
        encoding: outcome.encoding.clone(),
        store_len: store.len(),
        verdicts,
    })
}

fn index_budget(rows: &[BudgetRow]) -> BTreeMap<(String, String, String, String), &BudgetRow> {
    let mut index = BTreeMap::new();
    for row in rows {
        index.insert(
            (
                row.cost_center.clone(),
                row.cost_item.clone(),
                row.cost_element.clone().unwrap_or_default(),
                row.period.clone(),
            ),
            row,
        );
    }
    index
}

/// 与预算比对并给出判定。缺成本要素、找不到预算行的情况不出候选。
fn judge(cell: &AggCell, budget_index: &BTreeMap<(String, String, String, String), &BudgetRow>) -> Option<Verdict> {
    // 口径不可比：缺成本要素标签的格子不与预算直接比（两轴标签不得互相填补）
    if cell.key.cost_element.is_empty() {
        return None;
    }
    let key = (
        cell.key.cost_center.clone(),
        cell.key.cost_item.clone(),
        cell.key.cost_element.clone(),
        cell.key.period.clone(),
    );
    let budget = budget_index.get(&key)?;

    let variance = cell.amount - budget.budget_amount;
    let rate = if budget.budget_amount.is_zero() {
        None
    } else {
        variance
            .checked_div(budget.budget_amount)
            .map(|r| (r * Decimal::from(100)).round_dp(4))
    };

    // 双阈值：差异率与绝对金额都要过，只记录不点名的格子不进候选
    let rate_ok = rate
        .map(|r| r.abs() >= var_rate_threshold())
        .unwrap_or(false);
    let amount_ok = variance.abs() >= var_amount_threshold();
    if !(rate_ok && amount_ok) {
        return None;
    }

    let mut flags = cell.flags.clone();
    if rate.is_none() {
        flags.push("无基数".to_string());
    }
    let direction = if variance.is_sign_negative() {
        "低于预算"
    } else {
        "超出预算"
    };
    let rate_text = rate
        .map(|r| format!("（{}）", fmt_rate(r)))
        .unwrap_or_else(|| "（差异率无基数）".to_string());

    let handles_text = cell
        .evidence_handles
        .iter()
        .map(|h| h.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let lines_text = cell
        .source_line_nos
        .iter()
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join("、");
    let basis = format!(
        "实际 {} 元，{} {} 元，差异 {} 元{}；来源：成本明细第 {} 行（证据句柄 {}）",
        fmt_amount(cell.amount),
        direction,
        fmt_amount(budget.budget_amount),
        fmt_amount(variance),
        rate_text,
        lines_text,
        handles_text
    );

    Some(Verdict {
        cost_center: cell.key.cost_center.clone(),
        cost_item: cell.key.cost_item.clone(),
        cost_element: cell.key.cost_element.clone(),
        period: cell.key.period.clone(),
        actual_amount: cell.amount,
        budget_amount: budget.budget_amount,
        variance_amount: variance,
        variance_rate: rate,
        evidence_handles: cell.evidence_handles.clone(),
        source_line_nos: cell.source_line_nos.clone(),
        budget_version: budget.budget_version.clone(),
        flags,
        basis,
    })
}

/// 跑一次竖切并落盘产物。
pub fn run(detail_csv: &Path, budget_xlsx: &Path, out_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(out_dir).map_err(|source| crate::error::CostReviewError::Io {
        path: out_dir.display().to_string(),
        source,
    })?;
    let reports_dir = out_dir.parent().unwrap_or(Path::new(".")).join("reports");
    std::fs::create_dir_all(&reports_dir).map_err(|source| crate::error::CostReviewError::Io {
        path: reports_dir.display().to_string(),
        source,
    })?;

    // 隔离区先落盘：脏行不静默吞掉
    let outcome = read_detail_csv(detail_csv)?;
    let quarantined = write_quarantine_csv(&reports_dir.join("quarantine.csv"), &outcome.quarantine)?;

    // 原文入库 + 聚合 + 比预算
    let store = RowStore::new();
    for ingested in &outcome.rows {
        store.put(
            &ingested.raw,
            &ingested.row.source_ref,
            ingested.row.source_line_no,
        );
    }
    let cells = aggregate(&outcome.rows);
    let budget_rows = read_budget_xlsx(budget_xlsx)?;
    let budget_index = index_budget(&budget_rows);
    let verdicts: Vec<Verdict> = cells
        .iter()
        .filter_map(|cell| judge(cell, &budget_index))
        .collect();

    // 产物一：偏差候选
    let verdicts_path = out_dir.join("verdicts.csv");
    {
        let mut wtr = csv::Writer::from_path(&verdicts_path)
            .map_err(|e| crate::error::CostReviewError::Workbook(e.to_string()))?;
        wtr.write_record([
            "cost_center",
            "cost_item",
            "cost_element",
            "period",
            "actual_amount",
            "budget_amount",
            "variance_amount",
            "variance_rate",
            "evidence_handles",
            "source_line_nos",
            "budget_version",
            "flags",
            "basis",
        ])
        .map_err(|e| crate::error::CostReviewError::Workbook(e.to_string()))?;
        for v in &verdicts {
            wtr.write_record([
                v.cost_center.clone(),
                v.cost_item.clone(),
                v.cost_element.clone(),
                v.period.clone(),
                fmt_amount(v.actual_amount),
                fmt_amount(v.budget_amount),
                fmt_amount(v.variance_amount),
                v.variance_rate.map(fmt_rate).unwrap_or_default(),
                v.evidence_handles.join(" "),
                v.source_line_nos
                    .iter()
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(" "),
                v.budget_version.clone().unwrap_or_default(),
                v.flags.join(" "),
                v.basis.clone(),
            ])
            .map_err(|e| crate::error::CostReviewError::Workbook(e.to_string()))?;
        }
        wtr.flush()
            .map_err(|e| crate::error::CostReviewError::Workbook(e.to_string()))?;
    }

    // 产物二：句柄回查结果 —— 每条结论都要能点回原始明细行
    let handle_path = out_dir.join("handle_check.txt");
    let mut text = String::new();
    let _ = writeln!(
        text,
        "# 证据句柄回查（明细源：{}；句柄总数 {}）",
        detail_csv.display(),
        store.len()
    );
    let mut all_resolved = true;
    for v in &verdicts {
        let _ = writeln!(
            text,
            "\n[{cost_center} / {cost_item} / {cost_element} / {period}]",
            cost_center = v.cost_center,
            cost_item = v.cost_item,
            cost_element = v.cost_element,
            period = v.period
        );
        for handle in &v.evidence_handles {
            match store.get_by_handle(handle) {
                Some(stored) => {
                    let _ = writeln!(
                        text,
                        "{handle} | 已回查 | {source_ref} 第 {lines} 行",
                        handle = handle,
                        source_ref = stored.source_ref,
                        lines = stored
                            .line_nos
                            .iter()
                            .map(|n| n.to_string())
                            .collect::<Vec<_>>()
                            .join("、")
                    );
                    let _ = writeln!(text, "    原文：{}", stored.payload);
                }
                None => {
                    all_resolved = false;
                    let _ = writeln!(text, "{handle} | 取不回 | ——");
                }
            }
        }
    }
    let _ = writeln!(
        text,
        "\n合计：结论 {} 条，证据句柄 {} 个，全部回查成功：{}",
        verdicts.len(),
        verdicts.iter().map(|v| v.evidence_handles.len()).sum::<usize>(),
        if all_resolved { "是" } else { "否" }
    );
    std::fs::write(&handle_path, text).map_err(|source| crate::error::CostReviewError::Io {
        path: handle_path.display().to_string(),
        source,
    })?;

    // 终端：首条判定 + 依据原文
    println!("读取明细：{}（编码 {}，有效 {} 行，隔离 {} 行）", detail_csv.display(), outcome.encoding, outcome.rows.len(), quarantined);
    println!("读取预算：{}（{} 行）", budget_xlsx.display(), budget_rows.len());
    println!("偏差候选：{} 条 → {}", verdicts.len(), verdicts_path.display());
    if let Some(first) = verdicts.first() {
        println!("\n首条判定：{} / {} / {} / {}", first.cost_center, first.cost_item, first.cost_element, first.period);
        println!("判定依据：{}", first.basis);
        for handle in &first.evidence_handles {
            if let Some(stored) = store.get_by_handle(handle) {
                println!(
                    "原文锚点 {handle} → {} 第 {} 行：{}",
                    stored.source_ref,
                    stored.line_nos.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("、"),
                    stored.payload
                );
            }
        }
    }
    println!("句柄回查：{}（全部回查成功：{}）", handle_path.display(), if all_resolved { "是" } else { "否" });
    if !all_resolved {
        return Err(crate::error::CostReviewError::UnresolvableHandle(
            "存在取不回原文的证据句柄".to_string(),
        ));
    }

    Ok(())
}
