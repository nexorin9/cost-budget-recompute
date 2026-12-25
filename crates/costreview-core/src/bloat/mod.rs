//! 分形态冗余估计器（门控判据）：判定某形态的材料「值不值得压」。
//!
//! 源产品每种 offload 自带一个廉价的 `estimate_bloat`（见
//! `github_ref/headroom/crates/headroom-core/src/transforms/pipeline/offloads/mod.rs`
//! 的 `estimate_bloat` 与 `pipeline/mod.rs:142-155` 的门控语义）。本产品落三套院内判据：
//!
//! - [`detail_csv`]：成本明细 CSV —— 重复明细行占比 + 关键字段空值率（task id 19）
//! - `budget_xlsx`：预算表 xlsx —— 重复科目行占比 + 空白列占比（task id 20）
//! - `variance_note`：科室差异说明 —— 长文本占比 + 重复段落占比（task id 21）
//!
//! 三套判据相互独立、阈值分别落 `config/pipeline.toml`（task id 22 的 gate 消费）。
//! 估计算子一律**只读不改原始行**，O(n) 且用 rayon 并行。

pub mod budget_xlsx;
pub mod detail_csv;
pub mod gate;
pub mod variance_note;

/// 冗余估算结果（三形态共用）。
#[derive(Debug, Clone, PartialEq)]
pub struct BloatEstimate {
    /// 冗余比 0.0–1.0，供门控与阈值比较。判据见各估计器（明细 CSV 取两判据较大者）。
    pub ratio: f64,
    /// 总行数。
    pub total_rows: usize,
    /// 重复行数（总行数 − 唯一内容数）。
    pub duplicate_rows: usize,
    /// 关键字段空值单元格数。
    pub null_cells: usize,
    /// 关键字段单元格总数（总行数 × 关键字段数）。
    pub total_cells: usize,
    /// 估算耗时（毫秒）。
    pub elapsed_ms: u128,
    /// 人可读分项明细（台账与报错用）。
    pub detail: String,
}

impl BloatEstimate {
    /// 重复行占比 0.0–1.0。
    pub fn duplicate_ratio(&self) -> f64 {
        if self.total_rows == 0 {
            0.0
        } else {
            self.duplicate_rows as f64 / self.total_rows as f64
        }
    }

    /// 关键字段空值率 0.0–1.0。
    pub fn null_ratio(&self) -> f64 {
        if self.total_cells == 0 {
            0.0
        } else {
            self.null_cells as f64 / self.total_cells as f64
        }
    }
}