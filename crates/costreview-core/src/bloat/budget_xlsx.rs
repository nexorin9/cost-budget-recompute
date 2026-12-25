//! 冗余估计器 · 预算表 xlsx：重复科目行占比 + 全空列占比。
//!
//! 预算表是第二套判据，与明细 CSV 相互独立、阈值分别落 `config/pipeline.toml`
//! 的不同小节（task id 22 的 gate 消费）。预算表的两类典型冗余：
//!
//! - **重复科目行**：同一 `(cost_center, cost_element, period)` 科目键按月或按科室
//!   反复铺开（导出工具把同一预算行写多遍），按科目键去重计数；
//! - **全空列**：Excel 模板习惯留出的大量空白列（合并单元格展开后的余列、隐藏列、
//!   预留列），整列无数据即计入。
//!
//! 冗余比 `ratio = max(重复科目行占比, 全空列占比)`：与明细 CSV 同一哲学——任一维度
//! 超标都说明这批预算表值得进入压缩/清理链，取较大者避免一维度的高冗余被另一维度的
//! 低值稀释而漏压。估计算子只读不改原始单元格，O(行数 × 列数)。

use crate::error::{CostReviewError, Result};
use crate::ingest::header::map_header;
use std::collections::HashSet;
use std::time::Instant;

/// 预算表原始网格（冗余估算视图）：列名行 + 数据行（单元格原值，空串 = 空）。
///
/// 只读不改；不做预算行有效性过滤（冗余估算面对原始材料，脏行/空行/重复行都在内）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetGrid {
    /// 列名行（用于定位 cost_center / cost_element / period 科目键列）。
    pub header: Vec<String>,
    /// 数据行（列名行之后的所有行，含全空行——估算时自行区分）。
    pub rows: Vec<Vec<String>>,
}

/// 预算表冗余估算结果。
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetBloatEstimate {
    /// 冗余比 0.0–1.0（= max(重复科目行占比, 全空列占比)）。
    pub ratio: f64,
    /// 数据行数（非全空行）。
    pub total_rows: usize,
    /// 唯一科目键数。
    pub unique_keys: usize,
    /// 重复科目行数（数据行数 − 唯一科目键数）。
    pub duplicate_rows: usize,
    /// 全空列列号（0 起）。
    pub empty_columns: Vec<usize>,
    /// 总列数（以列名行宽度为准）。
    pub total_columns: usize,
    /// 估算耗时（毫秒）。
    pub elapsed_ms: u128,
    /// 人可读分项明细（台账与报错用）。
    pub detail: String,
}

impl BudgetBloatEstimate {
    /// 重复科目行占比 0.0–1.0。
    pub fn duplicate_ratio(&self) -> f64 {
        if self.total_rows == 0 {
            0.0
        } else {
            self.duplicate_rows as f64 / self.total_rows as f64
        }
    }

    /// 全空列占比 0.0–1.0。
    pub fn empty_column_ratio(&self) -> f64 {
        if self.total_columns == 0 {
            0.0
        } else {
            self.empty_columns.len() as f64 / self.total_columns as f64
        }
    }
}

/// 冗余估算：重复科目行占比 + 全空列占比。
///
/// 空网格（仅表头 / 无数据行）返回 ratio=0，不 panic。
pub fn estimate(grid: &BudgetGrid) -> BudgetBloatEstimate {
    let start = Instant::now();
    let header_map = map_header(&grid.header);
    let cc = header_map.get("cost_center").copied();
    let ce = header_map.get("cost_element").copied();
    let pe = header_map.get("period").copied();
    let total_columns = grid.header.len();

    // 数据行 = 非全空行（全空行是导出分隔/模板余行，不计入科目行冗余）。
    let data_rows: Vec<&Vec<String>> = grid
        .rows
        .iter()
        .filter(|r| r.iter().any(|c| !c.trim().is_empty()))
        .collect();

    // 判据一：重复科目行占比（按 (cost_center, cost_element, period) 键去重）。
    let mut keys: HashSet<(String, String, String)> = HashSet::new();
    for row in &data_rows {
        let key = (
            cell(row, cc),
            cell(row, ce),
            cell(row, pe),
        );
        keys.insert(key);
    }
    let unique_keys = keys.len();
    let duplicate_rows = data_rows.len().saturating_sub(unique_keys);

    // 判据二：全空列占比（整列在所有数据行上都为空）。
    // 0 数据行时无材料可判空列，返回空（避免 vacuous 全列判空把 ratio 抬到 1）。
    let empty_columns: Vec<usize> = if data_rows.is_empty() {
        Vec::new()
    } else {
        (0..total_columns)
            .filter(|col| {
                data_rows
                    .iter()
                    .all(|row| row.get(*col).map(|c| c.trim().is_empty()).unwrap_or(true))
            })
            .collect()
    };

    let duplicate_ratio = if data_rows.is_empty() {
        0.0
    } else {
        duplicate_rows as f64 / data_rows.len() as f64
    };
    let empty_ratio = if total_columns == 0 || data_rows.is_empty() {
        0.0
    } else {
        empty_columns.len() as f64 / total_columns as f64
    };
    let ratio = duplicate_ratio.max(empty_ratio);
    let elapsed_ms = start.elapsed().as_millis();
    let empty_col_count = empty_columns.len();

    BudgetBloatEstimate {
        ratio,
        total_rows: data_rows.len(),
        unique_keys,
        duplicate_rows,
        empty_columns,
        total_columns,
        elapsed_ms,
        detail: format!(
            "预算表冗余：{} 数据行中重复科目行 {} 行（占比 {:.4}，唯一键 {}），全空列 {} / {} 列（占比 {:.4}），取较大者 {:.4}",
            data_rows.len(),
            duplicate_rows,
            duplicate_ratio,
            unique_keys,
            empty_col_count,
            total_columns,
            empty_ratio,
            ratio
        ),
    }
}

fn cell(row: &[String], idx: Option<usize>) -> String {
    idx.and_then(|i| row.get(i))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// 从 xlsx 路径读取原始网格（生产接线）：定位列名行，返回其后所有数据行。
///
/// 与 [`crate::budget::read_budget_xlsx`] 的差别：那里过滤出有效预算行供聚合，
/// 这里**不过滤**（脏行/空行/重复行都保留），因为冗余估算面对原始材料。
pub fn grid_from_xlsx(path: &std::path::Path) -> Result<BudgetGrid> {
    use calamine::{open_workbook_auto, Data, Reader};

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

    let to_string = |v: &Data| match v {
        Data::Int(i) => i.to_string(),
        Data::Float(f) => {
            // 与 budget.rs 同口径：按分位收口，避免二进制误差渗进估算。
            let d = rust_decimal::Decimal::from_f64_retain(*f)
                .map(|x| x.round_dp(2))
                .unwrap_or_default();
            d.to_string()
        }
        Data::String(s) => s.clone(),
        Data::Bool(b) => b.to_string(),
        _ => String::new(),
    };
    let all_rows: Vec<Vec<String>> = range.rows().map(|r| r.iter().map(to_string).collect()).collect();

    // 列名行 = 科目键映射命中最多的一行（与 detail_csv 同姿势）。
    let header_idx = all_rows
        .iter()
        .enumerate()
        .max_by_key(|(_, fields)| map_header(fields).len())
        .map(|(idx, _)| idx)
        .unwrap_or(0);
    let header = all_rows.get(header_idx).cloned().unwrap_or_default();
    let rows: Vec<Vec<String>> = all_rows.into_iter().skip(header_idx + 1).collect();
    Ok(BudgetGrid { header, rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(header: &[&str], rows: &[Vec<&str>]) -> BudgetGrid {
        BudgetGrid {
            header: header.iter().map(|s| s.to_string()).collect(),
            rows: rows
                .iter()
                .map(|r| r.iter().map(|s| s.to_string()).collect())
                .collect(),
        }
    }

    /// 边界一：合并单元格展开后的空白列——某列在数据行上整列空 → 计入全空列。
    #[test]
    fn merged_cell_blank_column_counted() {
        // 3 列，第 2 列（cost_element）因合并展开整列空
        let g = grid(
            &["成本中心编码", "成本要素", "期间"],
            &[
                vec!["CC-1", "", "2026-03"],
                vec!["CC-2", "", "2026-03"],
                vec!["CC-3", "", "2026-03"],
            ],
        );
        let est = estimate(&g);
        assert_eq!(est.total_rows, 3);
        assert!(est.empty_columns.contains(&1), "第 2 列应判为全空：{:?}", est.empty_columns);
        assert!((est.empty_column_ratio() - 1.0 / 3.0).abs() < 1e-9);
        // 科目键 (CC-i, "", 2026-03) 各唯一 → 重复 0 → dup_ratio 0 → ratio = max(0, 1/3)
        assert_eq!(est.duplicate_rows, 0);
        assert!((est.ratio - 1.0 / 3.0).abs() < 1e-9);
    }

    /// 边界二：空行块——数据行之间的全空行不计入科目行冗余。
    #[test]
    fn empty_row_block_not_counted() {
        let g = grid(
            &["成本中心编码", "成本要素", "期间", "预算金额"],
            &[
                vec!["CC-1", "固定成本", "2026-03", "100"],
                vec!["", "", "", ""],           // 空行块
                vec!["CC-1", "固定成本", "2026-03", "100"], // 与第 1 行同键 → 重复
                vec!["", "", "", ""],           // 空行块
                vec!["CC-2", "变动成本", "2026-03", "200"],
            ],
        );
        let est = estimate(&g);
        assert_eq!(est.total_rows, 3, "2 空行应被排除，只剩 3 数据行");
        // 唯一键：(CC-1,固定,2026-03) 与 (CC-2,变动,2026-03) = 2；重复 = 3-2 = 1
        assert_eq!(est.unique_keys, 2);
        assert_eq!(est.duplicate_rows, 1);
        assert!((est.duplicate_ratio() - 1.0 / 3.0).abs() < 1e-9);
    }

    /// 边界三：只有表头的表（0 数据行）——ratio=0，不 panic，空列不 vacuous 判满。
    #[test]
    fn header_only_table_estimates_zero() {
        let g = grid(&["成本中心编码", "成本要素", "期间", "预算金额"], &[]);
        let est = estimate(&g);
        assert_eq!(est.total_rows, 0);
        assert_eq!(est.duplicate_rows, 0);
        assert_eq!(est.ratio, 0.0, "0 数据行应整体判 0（无材料可压）");
        assert_eq!(est.duplicate_ratio(), 0.0);
        assert_eq!(est.empty_column_ratio(), 0.0);
        assert!(est.empty_columns.is_empty(), "0 数据行不应 vacuous 判全空列");
    }

    /// 边界四：隐藏列/模板预留列——整列空白（模拟 xlsx 隐藏列）计入全空列。
    #[test]
    fn hidden_template_column_counted() {
        // 5 列，第 4、5 列是模板预留（隐藏）空白列
        let g = grid(
            &["成本中心编码", "成本要素", "期间", "预留列1", "预留列2"],
            &[
                vec!["CC-1", "固定成本", "2026-03", "", ""],
                vec!["CC-2", "变动成本", "2026-03", "", ""],
            ],
        );
        let est = estimate(&g);
        assert_eq!(est.total_columns, 5);
        assert!(est.empty_columns.contains(&3) && est.empty_columns.contains(&4),
            "预留空白列应计入：{:?}", est.empty_columns);
        assert!((est.empty_column_ratio() - 2.0 / 5.0).abs() < 1e-9);
        // 科目键各唯一 → dup 0 → ratio = max(0, 0.4) = 0.4
        assert_eq!(est.duplicate_rows, 0);
        assert!((est.ratio - 0.4).abs() < 1e-9);
    }

    /// 人工计数对拍一：冗余比 0.7 样本（10 数据行、3 个唯一科目键 → 重复 7 行）。
    #[test]
    fn manual_count_high_bloat_07() {
        // 3 列全非空；科目键 (CC, 要素, 期间) 共 3 种唯一，铺开 10 行
        let mut rows = Vec::new();
        let keys = [("CC-1", "固定成本"), ("CC-2", "变动成本"), ("CC-3", "固定成本")];
        // CC-1×4, CC-2×3, CC-3×3 = 10 行，唯一键 3，重复 7
        for (i, k) in keys.iter().enumerate() {
            let times = [4, 3, 3][i];
            for _ in 0..times {
                rows.push(vec![k.0, k.1, "2026-03", "100"]);
            }
        }
        let g = grid(&["成本中心编码", "成本要素", "期间", "预算金额"], &rows);
        let est = estimate(&g);
        // 人工计数：10 数据行，唯一键 3，重复 7，全空列 0
        assert_eq!(est.total_rows, 10);
        assert_eq!(est.unique_keys, 3);
        assert_eq!(est.duplicate_rows, 7);
        assert!(est.empty_columns.is_empty());
        assert!((est.duplicate_ratio() - 0.7).abs() < 1e-9);
        assert!((est.ratio - 0.7).abs() < 1e-9, "ratio = max(0.7, 0.0) = 0.7");
    }

    /// 人工计数对拍二：冗余比 0.1 样本（10 数据行、9 个唯一科目键 → 重复 1 行）。
    #[test]
    fn manual_count_low_bloat_01() {
        let header = vec![
            "成本中心编码".to_string(),
            "成本要素".to_string(),
            "期间".to_string(),
            "预算金额".to_string(),
        ];
        let mut rows: Vec<Vec<String>> = Vec::new();
        for i in 0..9 {
            rows.push(vec![
                format!("CC-{i}"),
                "固定成本".to_string(),
                "2026-03".to_string(),
                "100".to_string(),
            ]);
        }
        rows.push(vec![
            "CC-0".to_string(),
            "固定成本".to_string(),
            "2026-03".to_string(),
            "100".to_string(),
        ]); // 重复 CC-0
        let g = BudgetGrid { header, rows };
        let est = estimate(&g);
        // 人工计数：10 数据行，唯一键 9，重复 1，全空列 0
        assert_eq!(est.total_rows, 10);
        assert_eq!(est.unique_keys, 9);
        assert_eq!(est.duplicate_rows, 1);
        assert!((est.duplicate_ratio() - 0.1).abs() < 1e-9);
        assert!((est.ratio - 0.1).abs() < 1e-9, "ratio = max(0.1, 0.0) = 0.1");
    }

    /// 真实样例冒烟：读 task 1 的 budget_2026-03.xlsx 原始网格并估算。
    #[test]
    fn parse_real_budget_xlsx() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/samples/budget_2026-03.xlsx");
        let g = grid_from_xlsx(&path).expect("样例预算表应可读");
        assert!(!g.header.is_empty(), "应定位到列名行");
        let est = estimate(&g);
        assert!(est.total_columns > 0);
        // 真实预算表样例小（个位数行），不 panic 即通过；ratio 在 [0,1]
        assert!((0.0..=1.0).contains(&est.ratio));
    }
}