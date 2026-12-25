//! cost_center 编码歧义拒绝 entity：精确匹配优先，匹配不上一律 unmatched。
//!
//! 依据 2025 年按病种付费管理暂行办法第四条、第六条 + spec.md：明细与预算表编码
//! 不一致一律标 unmatched，**不猜不合并、不产出偏差候选**。本模块落正交性/版本之外的
//! 第二个判定算子——cost_center 编码在明细与预算表两侧的匹配：
//!
//! - **精确匹配优先**：字节级相等才算匹配；
//! - **禁止模糊匹配与自动合并**：大小写差异、前后空格差异、相似编码**一律 unmatched**，
//!   留人工确认（编码歧义拒绝），不静默归一化后合并；
//! - unmatched 行不参与同比、不产出偏差候选，单列 `reports/unmatched.csv`（含两侧编码与行号）。

use crate::error::{CostReviewError, Result};
use std::path::Path;

/// 编码匹配结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeMatch {
    /// 精确匹配（字节级相等）。
    Exact,
    /// 匹配不上 → unmatched（不猜不合并、不产出偏差候选）。
    Unmatched,
}

/// cost_center 编码精确匹配算子。
///
/// 字节级相等 → [`CodeMatch::Exact`]；其余（含大小写差异、前后空格差异）→
/// [`CodeMatch::Unmatched`]。**禁止模糊匹配与自动合并**——大小写/空格差异属编码歧义，
/// 一律 unmatched 留人工确认，不静默 trim/lowercase 后合并。
pub fn match_cost_center(detail_code: &str, budget_code: &str) -> CodeMatch {
    if detail_code == budget_code {
        CodeMatch::Exact
    } else {
        CodeMatch::Unmatched
    }
}

/// 一个待匹配的明细分组：行号 + 成本中心编码。
#[derive(Debug, Clone)]
pub struct DetailGroup {
    /// 明细行号。
    pub line_no: usize,
    /// 成本中心编码。
    pub cost_center: String,
}

/// 一个预算分组：行号 + 成本中心编码。
#[derive(Debug, Clone)]
pub struct BudgetGroup {
    /// 预算行号。
    pub line_no: usize,
    /// 成本中心编码。
    pub cost_center: String,
}

/// 一条 unmatched 记录（单列 `reports/unmatched.csv`，含两侧编码与行号）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmatchedRow {
    /// 明细行号。
    pub detail_line_no: usize,
    /// 明细侧编码。
    pub detail_code: String,
    /// 预算侧行号（无精确匹配时为 None）。
    pub budget_line_no: Option<usize>,
    /// 预算侧编码（无精确匹配时为 None；大小写/空格边界情形下记录被比对而未匹配的预算编码）。
    pub budget_code: Option<String>,
    /// 原因（人可读，可回告）。
    pub reason: String,
}

/// 匹配结果：matched 组（可产出偏差候选）+ unmatched 组（不参与同比、不产出候选）。
#[derive(Debug, Default)]
pub struct MatchResult {
    /// 精确匹配的 (明细, 预算) 对。
    pub matched: Vec<(DetailGroup, BudgetGroup)>,
    /// 匹配不上的明细组。
    pub unmatched: Vec<UnmatchedRow>,
}

/// 明细分组与预算分组按 cost_center 编码精确匹配。
///
/// 精确匹配优先（字节级相等）；匹配不上一律 unmatched——**不猜不合并、不产出偏差候选**，
/// 单独落 `reports/unmatched.csv`。大小写/前后空格差异属编码歧义，一律 unmatched 留人工确认。
pub fn match_detail_to_budget(details: &[DetailGroup], budgets: &[BudgetGroup]) -> MatchResult {
    let mut result = MatchResult::default();
    for d in details {
        // 精确匹配：找字节级相等的预算编码。
        match budgets.iter().find(|b| b.cost_center == d.cost_center) {
            Some(b) => result.matched.push((d.clone(), b.clone())),
            None => {
                // 无精确匹配。若是大小写/空格歧义（存在仅大小写或 trim 后相等的预算编码），
                // 记录该预算编码供人工核对（但仍判 unmatched，不合并）。
                let ambiguous = budgets.iter().find(|b| {
                    b.cost_center.trim().eq_ignore_ascii_case(d.cost_center.trim())
                        && b.cost_center != d.cost_center
                });
                result.unmatched.push(UnmatchedRow {
                    detail_line_no: d.line_no,
                    detail_code: d.cost_center.clone(),
                    budget_line_no: ambiguous.map(|b| b.line_no),
                    budget_code: ambiguous.map(|b| b.cost_center.clone()),
                    reason: "cost_center 编码在预算表无精确匹配，标 unmatched（不猜不合并、不产出偏差候选，留人工确认）"
                        .to_string(),
                });
            }
        }
    }
    result
}

/// 把 unmatched 记录落 `reports/unmatched.csv`（明细行号 / 明细编码 / 预算行号 / 预算编码 / 原因）。
pub fn write_unmatched_csv(path: &Path, rows: &[UnmatchedRow]) -> Result<usize> {
    let mut wtr = csv::Writer::from_path(path).map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    wtr.write_record([
        "detail_line_no",
        "detail_code",
        "budget_line_no",
        "budget_code",
        "reason",
    ])
    .map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    for r in rows {
        let record: Vec<String> = vec![
            r.detail_line_no.to_string(),
            r.detail_code.clone(),
            r.budget_line_no.map(|n| n.to_string()).unwrap_or_default(),
            r.budget_code.clone().unwrap_or_default(),
            r.reason.clone(),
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
    Ok(rows.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 精确匹配：字节级相等 → Exact。
    #[test]
    fn exact_match_matches() {
        assert_eq!(match_cost_center("CC-1001", "CC-1001"), CodeMatch::Exact);
    }

    /// 边界四：编码大小写差异 → unmatched（禁止模糊匹配，不静默 lowercase 合并）。
    #[test]
    fn case_difference_is_unmatched() {
        assert_eq!(
            match_cost_center("cc-1001", "CC-1001"),
            CodeMatch::Unmatched,
            "大小写差异属编码歧义，一律 unmatched"
        );
        // match_detail_to_budget：大小写歧义记入 unmatched 且记录被比对的预算编码供人工核对
        let details = vec![DetailGroup { line_no: 1, cost_center: "cc-1001".into() }];
        let budgets = vec![BudgetGroup { line_no: 9, cost_center: "CC-1001".into() }];
        let result = match_detail_to_budget(&details, &budgets);
        assert!(result.matched.is_empty(), "大小写差异不应精确匹配");
        assert_eq!(result.unmatched.len(), 1);
        assert_eq!(result.unmatched[0].budget_code.as_deref(), Some("CC-1001"));
        assert_eq!(result.unmatched[0].budget_line_no, Some(9));
    }

    /// 边界五：编码前后空格差异 → unmatched（禁止自动 trim 合并）。
    #[test]
    fn whitespace_difference_is_unmatched() {
        assert_eq!(
            match_cost_center("CC-1001 ", "CC-1001"),
            CodeMatch::Unmatched,
            "前后空格差异属编码歧义，一律 unmatched"
        );
        assert_eq!(
            match_cost_center(" CC-1001", "CC-1001"),
            CodeMatch::Unmatched
        );
    }

    /// 单测断言：编码不一致的样例被标 unmatched、不产出偏差候选，且 unmatched.csv 含两侧编码与行号可读回。
    #[test]
    fn unmatched_excluded_from_candidates_and_csv() {
        let details = vec![
            DetailGroup { line_no: 1, cost_center: "CC-1001".into() }, // 匹配
            DetailGroup { line_no: 2, cost_center: "CC-9999".into() }, // 预算表无此编码 → unmatched
        ];
        let budgets = vec![BudgetGroup { line_no: 8, cost_center: "CC-1001".into() }];
        let result = match_detail_to_budget(&details, &budgets);

        // matched 组（可产出偏差候选）只含精确匹配的 CC-1001
        assert_eq!(result.matched.len(), 1);
        assert_eq!(result.matched[0].0.cost_center, "CC-1001");
        // unmatched 组（不产出偏差候选）含 CC-9999
        assert_eq!(result.unmatched.len(), 1);
        assert_eq!(result.unmatched[0].detail_code, "CC-9999");
        assert_eq!(result.unmatched[0].detail_line_no, 2);

        // unmatched.csv 落盘，两侧编码与行号可读回
        let dir = std::env::temp_dir().join("costreview-task26-unmatched");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("unmatched.csv");
        let n = write_unmatched_csv(&path, &result.unmatched).expect("应可写");
        assert_eq!(n, 1);
        let text = std::fs::read_to_string(&path).expect("应可读回");
        assert!(text.contains("detail_line_no,detail_code,budget_line_no,budget_code,reason"));
        assert!(text.contains("2,CC-9999"), "含明细行号与编码：{text}");
        assert!(text.contains("不产出偏差候选"), "原因可读回：{text}");
        std::fs::remove_dir_all(&dir).ok();
    }
}