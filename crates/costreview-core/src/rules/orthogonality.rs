//! 正交性校验 orthogonality：收费侧 × 成本侧两轴，缺成本要素标签的行不参与同比。
//!
//! 依据医保办发〔2021〕34 号 §1（收费项目属「医疗收费信息」分区）与国家医保局令第 2 号
//! 第十六条：**收费侧与成本侧是两个正交维度**。本模块落正交性判定算子——缺成本要素
//! 标签的预算行不得与带标签的明细行直接求和、不得出同比；**两轴标签不得互相填补**
//! （不得用收费项目名反推成本要素）。缺标签行进不可比清单 `reports/incomparable.csv`
//! （含行号、缺失字段与影响范围），聚合视图标「口径不可比」。

use crate::error::{CostReviewError, Result};
use std::path::Path;

/// 成本要素标签齐备性分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementLabelState {
    /// 带有效成本要素标签（非空、非纯空白）。
    Labeled,
    /// 标签为 null（字段缺失）。
    Null,
    /// 标签为空白字符串（**区别于 null**——trim 后为空）。
    Blank,
}

/// 判定成本要素标签状态（区分 null / 空白字符串 / 有效）。
pub fn classify_element(element: Option<&str>) -> ElementLabelState {
    match element {
        None => ElementLabelState::Null,
        Some(s) => {
            if s.trim().is_empty() {
                ElementLabelState::Blank
            } else {
                ElementLabelState::Labeled
            }
        }
    }
}

/// 正交性判定的一条记录：行号 + 两轴标签 + 影响范围。
#[derive(Debug, Clone)]
pub struct OrthogonalityRecord {
    /// 行号（来源行，供不可比清单回查）。
    pub line_no: usize,
    /// 成本中心。
    pub cost_center: String,
    /// 收费项目（收费侧轴）。
    pub cost_item: String,
    /// 成本要素（成本侧轴）；`None` = 缺失。
    pub cost_element: Option<String>,
}

/// 一条不可比记录（带判定状态与影响范围）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomparableRow {
    /// 行号。
    pub line_no: usize,
    /// 成本中心。
    pub cost_center: String,
    /// 收费项目。
    pub cost_item: String,
    /// 缺失字段（恒为 `cost_element`）。
    pub missing_field: String,
    /// 标签状态。
    pub state: ElementLabelState,
    /// 影响范围（人可读）。
    pub impact: String,
}

/// 正交性判定结果。
#[derive(Debug, Default)]
pub struct OrthogonalityOutcome {
    /// 带标签行（可参与同比）。
    pub comparable: Vec<OrthogonalityRecord>,
    /// 缺标签行（不参与同比，标「口径不可比」，进不可比清单）。
    pub incomparable: Vec<IncomparableRow>,
}

/// 逐行正交性判定：按成本要素标签齐备性分组。
///
/// - 带标签（Labeled）→ `comparable`，可出同比；
/// - 缺标签（Null / Blank）→ `incomparable`，不参与同比、聚合视图标「口径不可比」；
/// - **两轴标签不得互相填补**：本函数只看 `cost_element` 字段本身，**绝不**用
///   `cost_item`（收费项目名）反推成本要素——收费侧与成本侧正交，互不填补。
pub fn check_orthogonality(records: &[OrthogonalityRecord]) -> OrthogonalityOutcome {
    let mut outcome = OrthogonalityOutcome::default();
    for r in records {
        let state = classify_element(r.cost_element.as_deref());
        match state {
            ElementLabelState::Labeled => outcome.comparable.push(r.clone()),
            ElementLabelState::Null | ElementLabelState::Blank => {
                outcome.incomparable.push(IncomparableRow {
                    line_no: r.line_no,
                    cost_center: r.cost_center.clone(),
                    cost_item: r.cost_item.clone(),
                    missing_field: "cost_element".to_string(),
                    state,
                    impact: match state {
                        ElementLabelState::Null => {
                            "成本要素标签缺失（null），该行不参与同比、不得与带标签明细行直接求和".to_string()
                        }
                        ElementLabelState::Blank => {
                            "成本要素标签为空白字符串（区别于 null），视同缺失，该行不参与同比".to_string()
                        }
                        ElementLabelState::Labeled => unreachable!(),
                    },
                })
            }
        }
    }
    outcome
}

/// 把正交性判定结果写进聚合视图 flags（缺标签行标「口径不可比」）。
///
/// 按行号匹配：`incomparable` 里的行号对应的聚合格补「口径不可比」标记。
pub fn flag_incomparable_cells(
    cells: &mut [crate::aggregate::AggViewCell],
    outcome: &OrthogonalityOutcome,
) {
    let incomparable_lines: std::collections::HashSet<usize> =
        outcome.incomparable.iter().map(|r| r.line_no).collect();
    for cell in cells.iter_mut() {
        if cell
            .source_line_nos
            .iter()
            .any(|ln| incomparable_lines.contains(ln))
        {
            if !cell.flags.iter().any(|f| f == "口径不可比") {
                cell.flags.push("口径不可比".to_string());
            }
        }
    }
}

/// 把不可比行落 `reports/incomparable.csv`（行号 / 成本中心 / 收费项目 / 缺失字段 / 状态 / 影响范围）。
pub fn write_incomparable_csv(path: &Path, rows: &[IncomparableRow]) -> Result<usize> {
    let mut wtr = csv::Writer::from_path(path).map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    wtr.write_record([
        "line_no",
        "cost_center",
        "cost_item",
        "missing_field",
        "state",
        "impact",
    ])
    .map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    for r in rows {
        let state = match r.state {
            ElementLabelState::Labeled => "labeled",
            ElementLabelState::Null => "null",
            ElementLabelState::Blank => "blank",
        };
        let record: Vec<String> = vec![
            r.line_no.to_string(),
            r.cost_center.clone(),
            r.cost_item.clone(),
            r.missing_field.clone(),
            state.to_string(),
            r.impact.clone(),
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

    fn rec(line: usize, center: &str, item: &str, element: Option<&str>) -> OrthogonalityRecord {
        OrthogonalityRecord {
            line_no: line,
            cost_center: center.to_string(),
            cost_item: item.to_string(),
            cost_element: element.map(|s| s.to_string()),
        }
    }

    /// 边界一：全部带标签 → 全部可比，无不可比。
    #[test]
    fn all_labeled_all_comparable() {
        let records = vec![
            rec(1, "CC-1", "床位费", Some("固定成本")),
            rec(2, "CC-1", "诊疗费", Some("变动成本")),
        ];
        let outcome = check_orthogonality(&records);
        assert_eq!(outcome.comparable.len(), 2);
        assert!(outcome.incomparable.is_empty());
    }

    /// 边界二：全部缺标签（null）→ 全部不可比，无可比。
    #[test]
    fn all_missing_all_incomparable() {
        let records = vec![rec(1, "CC-2", "床位费", None), rec(2, "CC-2", "诊疗费", None)];
        let outcome = check_orthogonality(&records);
        assert!(outcome.comparable.is_empty());
        assert_eq!(outcome.incomparable.len(), 2);
        assert!(outcome.incomparable.iter().all(|r| r.state == ElementLabelState::Null));
        assert!(outcome.incomparable.iter().all(|r| r.missing_field == "cost_element"));
    }

    /// 边界三 + 单测断言：混合样例带标签行正常出同比、缺标签行不参与且进不可比清单。
    #[test]
    fn mixed_sample_splits_comparable_and_incomparable() {
        let records = vec![
            rec(1, "CC-3", "床位费", Some("固定成本")), // 带标签 → 可比
            rec(2, "CC-3", "卫生材料费", None),          // 缺标签 → 不可比
            rec(3, "CC-3", "检查费", Some("变动成本")), // 带标签 → 可比
        ];
        let outcome = check_orthogonality(&records);
        assert_eq!(outcome.comparable.len(), 2, "带标签行应正常出同比");
        assert_eq!(outcome.incomparable.len(), 1, "缺标签行应进不可比清单");
        assert_eq!(outcome.incomparable[0].line_no, 2);
        assert_eq!(outcome.incomparable[0].cost_item, "卫生材料费");
    }

    /// 边界四：标签为空白字符串（区别于 null）→ 视同缺失进不可比，但状态可区分。
    #[test]
    fn blank_string_distinct_from_null() {
        let records = vec![
            rec(1, "CC-4", "床位费", Some("   ")), // 空白字符串 → Blank
            rec(2, "CC-4", "诊疗费", None),         // null → Null
        ];
        let outcome = check_orthogonality(&records);
        assert_eq!(outcome.comparable.len(), 0, "空白与 null 都视同缺失，不参与同比");
        assert_eq!(outcome.incomparable.len(), 2);
        assert_eq!(outcome.incomparable[0].state, ElementLabelState::Blank, "空白字符串应判 Blank");
        assert_eq!(outcome.incomparable[1].state, ElementLabelState::Null, "null 应判 Null");
        assert_ne!(
            outcome.incomparable[0].impact, outcome.incomparable[1].impact,
            "空白与 null 的影响范围描述应可区分"
        );
        // classify_element 直接验证三态
        assert_eq!(classify_element(Some("固定成本")), ElementLabelState::Labeled);
        assert_eq!(classify_element(Some("  ")), ElementLabelState::Blank);
        assert_eq!(classify_element(None), ElementLabelState::Null);
    }

    /// 两轴标签不得互相填补：cost_element 缺失但 cost_item 貌似成本要素 → 仍判缺失，不从收费侧反推。
    #[test]
    fn no_cross_axis_fill_from_cost_item() {
        // 收费项目名「固定成本」看似成本要素，但成本侧轴缺失 → 仍不可比（不得用收费项目名反推）
        let records = vec![rec(1, "CC-5", "固定成本", None)];
        let outcome = check_orthogonality(&records);
        assert!(outcome.comparable.is_empty(), "不得用收费项目名反推成本要素");
        assert_eq!(outcome.incomparable.len(), 1);
        assert_eq!(outcome.incomparable[0].state, ElementLabelState::Null);
    }

    /// 不可比行落 reports/incomparable.csv，含行号、缺失字段与影响范围，可读回。
    #[test]
    fn write_incomparable_csv_roundtrip() {
        let records = vec![
            rec(1, "CC-6", "床位费", Some("固定成本")),
            rec(2, "CC-6", "卫生材料费", None),
        ];
        let outcome = check_orthogonality(&records);
        let dir = std::env::temp_dir().join("costreview-task25-incomparable");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("incomparable.csv");
        let n = write_incomparable_csv(&path, &outcome.incomparable).expect("应可写");
        assert_eq!(n, 1);
        let text = std::fs::read_to_string(&path).expect("应可读回");
        assert!(text.contains("line_no,cost_center,cost_item,missing_field,state,impact"));
        assert!(text.contains("2,CC-6,卫生材料费,cost_element,null"));
        assert!(text.contains("不参与同比"), "影响范围应可读：{text}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// flag_incomparable_cells：缺标签行号对应的聚合格标「口径不可比」。
    #[test]
    fn flag_incomparable_cells_tags_view() {
        use crate::aggregate::{AggKey, AggViewCell};
        let records = vec![
            rec(10, "CC-7", "床位费", Some("固定成本")),
            rec(11, "CC-7", "卫生材料费", None),
        ];
        let outcome = check_orthogonality(&records);
        let mut cells = vec![
            AggViewCell {
                key: AggKey {
                    cost_center: "CC-7".into(),
                    cost_item: "卫生材料费".into(),
                    cost_element: "".into(),
                    period: "2026-03".into(),
                },
                amount: rust_decimal::Decimal::from_str_exact("100").unwrap(),
                budget_amount: None,
                variance_amount: None,
                variance_rate: None,
                flags: vec![],
                evidence_handles: vec![],
                source_line_nos: vec![11],
            },
        ];
        flag_incomparable_cells(&mut cells, &outcome);
        assert!(
            cells[0].flags.contains(&"口径不可比".to_string()),
            "缺标签行号对应的聚合格应标口径不可比：{:?}",
            cells[0].flags
        );
    }
}