//! 预算表读取（xlsx）：标题行 + 列名行由同一套词表定位。
//!
//! 预算表给的是「计划数」，明细给的是「实际数」，两者分属两侧。读出来的每一行都带
//! 预算版本 —— 版本不可比时后续判定会拒绝出同比，而不是硬算。

use crate::error::{CostReviewError, Result};
use crate::ingest::file_drop::normalize_period;
use crate::ingest::header::{best_header_guess, find_header_row, BUDGET_REQUIRED};
use rust_decimal::Decimal;
use std::path::Path;
use std::str::FromStr;

/// 一行预算。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetRow {
    pub cost_center: String,
    pub cost_item: String,
    pub cost_element: Option<String>,
    pub period: String,
    pub budget_amount: Decimal,
    pub budget_version: Option<String>,
    /// 来源行号（表内行号，1 起）。
    pub source_line_no: usize,
}

fn cell_to_string(value: &calamine::Data) -> String {
    match value {
        calamine::Data::Int(i) => i.to_string(),
        calamine::Data::Float(f) => f.to_string(),
        calamine::Data::String(s) => s.clone(),
        calamine::Data::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn cell_to_decimal(value: &calamine::Data) -> Option<Decimal> {
    match value {
        calamine::Data::Int(i) => Some(Decimal::from(*i)),
        // 表格软件里的金额本来就是浮点存储，这里按分位收口，避免二进制误差渗进财务结论
        calamine::Data::Float(f) => Decimal::from_f64_retain(*f).map(|d| d.round_dp(2)),
        calamine::Data::String(s) => {
            let cleaned: String = s
                .chars()
                .filter(|c| !c.is_whitespace() && *c != ',' && *c != '¥' && *c != '￥')
                .collect();
            Decimal::from_str(&cleaned).ok()
        }
        _ => None,
    }
}

/// 读取预算表 xlsx。
pub fn read_budget_xlsx(path: &Path) -> Result<Vec<BudgetRow>> {
    use calamine::{open_workbook_auto, Reader};

    let mut workbook = open_workbook_auto(path)
        .map_err(|e| CostReviewError::Workbook(format!("{}：{e}", path.display())))?;
    let sheet_name = workbook
        .sheet_names()
        .first()
        .cloned()
        .ok_or_else(|| CostReviewError::Workbook(format!("{}：没有工作表", path.display())))?;
    let range = workbook
        .worksheet_range(&sheet_name)
        .map_err(|e| CostReviewError::Workbook(format!("{}：{e}", path.display())))?;

    let grid_data: Vec<Vec<calamine::Data>> = range.rows().map(|row| row.to_vec()).collect();
    let grid: Vec<Vec<String>> = grid_data
        .iter()
        .map(|row| row.iter().map(cell_to_string).collect())
        .collect();
    let (header_idx, header_map) = find_header_row(&grid, BUDGET_REQUIRED).ok_or_else(|| {
        CostReviewError::MissingColumns {
            missing: BUDGET_REQUIRED.iter().map(|c| c.to_string()).collect(),
            actual: best_header_guess(&grid),
        }
    })?;

    let mut out: Vec<BudgetRow> = Vec::new();
    for (offset, row) in grid.iter().enumerate().skip(header_idx + 1) {
        let line_no = offset + 1;
        if row.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        let get = |name: &str| -> Option<&str> {
            header_map
                .get(name)
                .and_then(|idx| row.get(*idx))
                .map(|s| s.trim())
        };
        let cost_center = get("cost_center").unwrap_or_default().to_string();
        let cost_item = get("cost_item").unwrap_or_default().to_string();
        if cost_center.is_empty() || cost_item.is_empty() {
            continue;
        }
        let period_raw = get("period").unwrap_or_default();
        let period = match normalize_period(period_raw) {
            Some(p) => p,
            None => continue,
        };
        let budget_amount = match header_map
            .get("budget_amount")
            .and_then(|idx| grid_data[offset].get(*idx))
            .and_then(cell_to_decimal)
        {
            Some(v) => v,
            None => continue,
        };
        let cost_element = get("cost_element")
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let budget_version = get("budget_version")
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        out.push(BudgetRow {
            cost_center,
            cost_item,
            cost_element,
            period,
            budget_amount,
            budget_version,
            source_line_no: line_no,
        });
    }
    Ok(out)
}
