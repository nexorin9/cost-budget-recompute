//! 院内成本明细的内部统一结构 —— 三套取数 adapter 的共同产物。
//!
//! 文件投递 / 只读数据库视图 / 正式接口三条路径最终都必须产出同一套 `CostRow`，
//! 逐字段相等（conformance 测试据此判定「三条路真的通到同一个业务口径」）。

use rust_decimal::Decimal;

/// 一条成本明细行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostRow {
    /// 成本中心编码（权威实体四元组之一）。
    pub cost_center: String,
    /// 成本中心名称（仅供人读，不参与口径判定）。
    pub cost_center_name: Option<String>,
    /// 收费项目（权威实体四元组之一）。
    pub cost_item: String,
    /// 成本要素标签；缺失时该行不与带标签的预算行直接比较。
    pub cost_element: Option<String>,
    /// 所属期间，统一归一到 `YYYY-MM`。
    pub period: String,
    /// 发生金额，十进制精确值，全程不经 f64。
    pub amount: Decimal,
    /// 分摊规则编号。
    pub allocation_rule_id: Option<String>,
    /// 来源标识（文件名或视图名）。
    pub source_ref: String,
    /// 来源物理行号（1 起），证据句柄可回查到行。
    pub source_line_no: usize,
}
