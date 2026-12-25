//! 表头识别：按词表定位列名行，把院内各系统的导出表头映射到内部字段名。
//!
//! 同一个词表服务明细 CSV 与预算表 xlsx —— 两份材料的列名写法不同，但都要落到
//! 同一批内部字段上，否则三套 adapter 的 conformance 对拍无从谈起。

use std::collections::HashMap;

/// 内部字段名 → 可接受的表头写法（中英文皆可，按顺序优先匹配）。
pub const HEADER_TOKENS: &[(&str, &[&str])] = &[
    ("cost_center", &["成本中心编码", "成本中心", "cost_center", "costcenter"]),
    ("cost_center_name", &["成本中心名称", "科室名称", "cost_center_name"]),
    ("cost_item", &["收费项目", "成本项目", "cost_item", "costitem"]),
    ("cost_element", &["成本要素", "cost_element", "costelement"]),
    ("period", &["所属期间", "期间", "period"]),
    ("amount", &["发生金额", "金额", "amount"]),
    ("allocation_rule_id", &["分摊规则编号", "分摊规则", "allocation_rule_id"]),
    ("budget_amount", &["预算金额", "budget_amount"]),
    ("budget_version", &["预算版本", "版本号", "budget_version"]),
];

/// 明细必需列：缺任何一列整批拒收。
pub const DETAIL_REQUIRED: &[&str] = &["cost_center", "cost_item", "period", "amount"];

/// 预算表必需列。
pub const BUDGET_REQUIRED: &[&str] = &["cost_center", "cost_item", "period", "budget_amount"];

/// 把一行表头映射成 `内部字段名 → 列下标`。同一列只归属一个内部字段。
pub fn map_header(fields: &[String]) -> HashMap<String, usize> {
    let mut map: HashMap<String, usize> = HashMap::new();
    for (idx, cell) in fields.iter().enumerate() {
        let cell = cell.trim();
        if cell.is_empty() {
            continue;
        }
        for (name, tokens) in HEADER_TOKENS {
            if map.contains_key(*name) {
                continue;
            }
            if tokens.iter().any(|t| cell == *t) {
                map.insert((*name).to_string(), idx);
                break;
            }
        }
    }
    map
}

/// 在若干行里找出列名行：命中全部必需列的第一行即为列名行。
///
/// 找不到时返回 `None`，调用方据此整批拒收（不静默走默认链）。
pub fn find_header_row(
    rows: &[Vec<String>],
    required: &[&str],
) -> Option<(usize, HashMap<String, usize>)> {
    for (idx, fields) in rows.iter().enumerate() {
        let map = map_header(fields);
        if required.iter().all(|c| map.contains_key(*c)) {
            return Some((idx, map));
        }
    }
    None
}

/// 匹配度最高的一行（用于报错时回显实际表头）。
pub fn best_header_guess(rows: &[Vec<String>]) -> Vec<String> {
    rows.iter()
        .max_by_key(|fields| map_header(fields).len())
        .cloned()
        .unwrap_or_default()
}
