//! 文件投递 · 成本明细 CSV。
//!
//! 院内导出文件的常见毛病在这里被逐条处理，而不是被静默吞掉：
//!
//! - 编码：UTF-8 与 GB18030 自动探测（生僻字科室名在 GB18030 里是四字节，UTF-8 装不下）
//! - 多表头：标题行 + 导出说明行 + 列名行，列名行由词表定位
//! - 期间写法不统一：`2026-03` / `2026/03` / `202603` / `2026年3月` 统一归一到 `YYYY-MM`
//! - 千分位金额：带引号的合法写法解析为金额；不带引号被拆列的进隔离区
//! - 脏行：空值、金额非数、列数不符、重复行 → 进隔离区并给行号，不静默跳过

use crate::error::{CostReviewError, Result};
use crate::ingest::header::{best_header_guess, find_header_row, map_header, DETAIL_REQUIRED};
use crate::types::CostRow;
use rust_decimal::Decimal;
use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;

/// 一条已解析的明细行 + 它的原文锚点。
#[derive(Debug, Clone)]
pub struct IngestedRow {
    /// 内部统一结构。
    pub row: CostRow,
    /// 原始明细行全文（逐字节），作为原文库的 payload。
    pub raw: String,
}

/// 隔离区记录：脏行进这里，带行号与原因。
#[derive(Debug, Clone)]
pub struct QuarantineRow {
    /// 物理行号（1 起）。
    pub line_no: usize,
    /// 隔离原因（人可读，直接可回告成本系统）。
    pub reason: String,
    /// 原始行文本。
    pub raw: String,
}

/// 一次文件投递的读取结果。
#[derive(Debug)]
pub struct IngestOutcome {
    /// 解析成功的明细行（含原文锚点）。
    pub rows: Vec<IngestedRow>,
    /// 脏行隔离区。
    pub quarantine: Vec<QuarantineRow>,
    /// 探测到的编码名（UTF-8 / GB18030）。
    pub encoding: String,
    /// 列名行所在的物理行号。
    pub header_line_no: usize,
    /// 列名行之前的标题行（保留下来便于人核对来源）。
    pub preamble: Vec<String>,
    /// 被判为重复而隔离的行数。
    pub duplicate_rows: usize,
}

/// 一条原始记录：字段 + 原始文本 + 物理行号。
struct RawRecord {
    fields: Vec<String>,
    raw: String,
    line_no: usize,
}

/// 探测编码并解码整份文件。
///
/// 先按 UTF-8 严格解码；失败再按 GB18030 解码，GB18030 也解不出（有替换字符）时
/// 显式报错，不静默产出乱码。
pub fn decode_bytes(bytes: &[u8], path: &str) -> Result<(String, String)> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(("UTF-8".to_string(), text.to_string()));
    }
    let (cow, had_errors) = encoding_rs::GB18030.decode_without_bom_handling(bytes);
    if had_errors {
        return Err(CostReviewError::Encoding {
            path: path.to_string(),
        });
    }
    Ok(("GB18030".to_string(), cow.into_owned()))
}

/// 切出记录，同时保留每条记录的原始文本与物理行号。
fn split_records(text: &str) -> Vec<RawRecord> {
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut rec = csv::StringRecord::new();
    let mut out: Vec<RawRecord> = Vec::new();
    let mut prev_end = 0usize;
    loop {
        let line_no = rdr.position().line() as usize;
        match rdr.read_record(&mut rec) {
            Ok(true) => {}
            Ok(false) => break,
            Err(_) => break,
        }
        let end = rdr.position().byte() as usize;
        let raw = text[prev_end..end].trim_end_matches(['\r', '\n']).to_string();
        prev_end = end;
        let fields: Vec<String> = rec.iter().map(|s| s.to_string()).collect();
        out.push(RawRecord {
            fields,
            raw,
            line_no,
        });
    }
    out
}

/// 解析金额：去千分位与货币符号后按十进制解析，不经 f64。
fn parse_amount(raw: &str) -> Option<Decimal> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',' && *c != '¥' && *c != '￥')
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    Decimal::from_str(&cleaned).ok()
}

/// 期间归一：`2026-03` / `2026/03` / `202603` / `2026年3月` → `YYYY-MM`。
pub fn normalize_period(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 6 {
        let year = &digits[0..4];
        let month = &digits[4..6];
        return format_period(year, month);
    }
    if let Some(idx) = text.find('年') {
        let year: String = text[..idx].chars().filter(|c| c.is_ascii_digit()).collect();
        let month: String = text[idx..].chars().filter(|c| c.is_ascii_digit()).collect();
        if year.len() == 4 && !month.is_empty() {
            return format_period(&year, &month);
        }
    }
    if let Some((year, month)) = text.split_once(['-', '/']) {
        let year: String = year.chars().filter(|c| c.is_ascii_digit()).collect();
        let month: String = month.chars().filter(|c| c.is_ascii_digit()).collect();
        if year.len() == 4 && !month.is_empty() {
            return format_period(&year, &month);
        }
    }
    None
}

fn format_period(year: &str, month: &str) -> Option<String> {
    if year.len() != 4 || month.is_empty() {
        return None;
    }
    let month_num: u32 = month.parse().ok()?;
    if !(1..=12).contains(&month_num) {
        return None;
    }
    Some(format!("{year}-{month_num:02}"))
}

/// 读取并解析一份成本明细 CSV。
pub fn read_detail_csv(path: &Path) -> Result<IngestOutcome> {
    let path_str = path.display().to_string();
    let bytes = std::fs::read(path).map_err(|source| CostReviewError::Io {
        path: path_str.clone(),
        source,
    })?;
    let (encoding, text) = decode_bytes(&bytes, &path_str)?;
    let source_ref = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path_str.clone());

    let records = split_records(&text);
    let field_rows: Vec<Vec<String>> = records.iter().map(|r| r.fields.clone()).collect();
    let (header_idx, header_map) = find_header_row(&field_rows, DETAIL_REQUIRED).ok_or_else(|| {
        CostReviewError::MissingColumns {
            missing: DETAIL_REQUIRED.iter().map(|c| c.to_string()).collect(),
            actual: best_header_guess(&field_rows),
        }
    })?;

    let header_fields = &records[header_idx].fields;
    let header_line_no = records[header_idx].line_no;
    let preamble: Vec<String> = records[..header_idx]
        .iter()
        .map(|r| r.raw.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let mut rows: Vec<IngestedRow> = Vec::new();
    let mut quarantine: Vec<QuarantineRow> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut duplicate_rows = 0usize;

    for record in &records[header_idx + 1..] {
        if record.fields.len() == 1 && record.fields[0].trim().is_empty() {
            // 空行：跳过，不算脏行（导出文件常见的分隔空行）
            continue;
        }
        if record.fields.len() != header_fields.len() {
            quarantine.push(QuarantineRow {
                line_no: record.line_no,
                reason: format!(
                    "列数不符（实际 {} 列，列名行 {} 列）",
                    record.fields.len(),
                    header_fields.len()
                ),
                raw: record.raw.clone(),
            });
            continue;
        }
        let get = |name: &str| -> Option<&str> {
            header_map
                .get(name)
                .and_then(|idx| record.fields.get(*idx))
                .map(|s| s.trim())
        };

        let cost_center = get("cost_center").unwrap_or_default().to_string();
        if cost_center.is_empty() {
            quarantine.push(QuarantineRow {
                line_no: record.line_no,
                reason: "成本中心为空".to_string(),
                raw: record.raw.clone(),
            });
            continue;
        }
        let cost_item = get("cost_item").unwrap_or_default().to_string();
        if cost_item.is_empty() {
            quarantine.push(QuarantineRow {
                line_no: record.line_no,
                reason: "收费项目为空".to_string(),
                raw: record.raw.clone(),
            });
            continue;
        }
        let period_raw = get("period").unwrap_or_default();
        let period = match normalize_period(period_raw) {
            Some(p) => p,
            None => {
                quarantine.push(QuarantineRow {
                    line_no: record.line_no,
                    reason: format!("期间不可归一：{period_raw:?}"),
                    raw: record.raw.clone(),
                });
                continue;
            }
        };
        let amount_raw = get("amount").unwrap_or_default();
        let amount = match parse_amount(amount_raw) {
            Some(a) => a,
            None => {
                quarantine.push(QuarantineRow {
                    line_no: record.line_no,
                    reason: format!("金额非数：{amount_raw:?}"),
                    raw: record.raw.clone(),
                });
                continue;
            }
        };

        // 重复行：内容逐字节相同只留首次，其余进隔离区（不算进金额）
        let content_key = crate::ccr::compute_key(record.raw.as_bytes());
        if let Some(first_line) = seen.get(&content_key) {
            duplicate_rows += 1;
            quarantine.push(QuarantineRow {
                line_no: record.line_no,
                reason: format!("重复行（与第 {first_line} 行内容相同）"),
                raw: record.raw.clone(),
            });
            continue;
        }
        seen.insert(content_key, record.line_no);

        let cost_element = get("cost_element")
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let allocation_rule_id = get("allocation_rule_id")
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let cost_center_name = get("cost_center_name")
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());

        rows.push(IngestedRow {
            row: CostRow {
                cost_center,
                cost_center_name,
                cost_item,
                cost_element,
                period,
                amount,
                allocation_rule_id,
                source_ref: source_ref.clone(),
                source_line_no: record.line_no,
            },
            raw: record.raw.clone(),
        });
    }

    Ok(IngestOutcome {
        rows,
        quarantine,
        encoding,
        header_line_no,
        preamble,
        duplicate_rows,
    })
}

/// 把隔离区写成 CSV（行号 + 原因 + 原始行）。
pub fn write_quarantine_csv(path: &Path, quarantine: &[QuarantineRow]) -> Result<usize> {
    let mut wtr = csv::Writer::from_path(path).map_err(|e| CostReviewError::Workbook(e.to_string()))?;
    wtr.write_record(["line_no", "reason", "raw"])
        .map_err(|e| CostReviewError::Workbook(e.to_string()))?;
    for q in quarantine {
        wtr.write_record([q.line_no.to_string(), q.reason.clone(), q.raw.clone()])
            .map_err(|e| CostReviewError::Workbook(e.to_string()))?;
    }
    wtr.flush()
        .map_err(|e| CostReviewError::Workbook(e.to_string()))?;
    Ok(quarantine.len())
}

/// 取数层用的表头映射（供预算表等其它材料复用同一词表）。
pub fn header_map_for(fields: &[String]) -> HashMap<String, usize> {
    map_header(fields)
}

// ── xlsx 单元格转换（与 budget.rs 同口径；不跨模块复用以免循环依赖）──

fn xl_cell_to_string(value: &calamine::Data) -> String {
    match value {
        calamine::Data::Int(i) => i.to_string(),
        calamine::Data::Float(f) => f.to_string(),
        calamine::Data::String(s) => s.clone(),
        calamine::Data::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn xl_cell_to_decimal(value: &calamine::Data) -> Option<Decimal> {
    match value {
        calamine::Data::Int(i) => Some(Decimal::from(*i)),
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

/// 计算文件内容 hash（blake3，hex）。投递目录幂等跳过用：同内容只处理一次。
pub fn content_hash(path: &Path) -> Result<String> {
    let path_str = path.display().to_string();
    let bytes = std::fs::read(path).map_err(|source| CostReviewError::Io {
        path: path_str,
        source,
    })?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

/// 已处理文件登记处：按内容 hash 幂等跳过已处理文件。
/// 投递目录语义：文件落地即被下一轮起批拾取；同内容已处理过则跳过（不重复计数）。
#[derive(Debug, Default)]
pub struct ProcessedRegistry {
    seen: HashMap<String, ()>,
}

impl ProcessedRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_processed(&self, hash: &str) -> bool {
        self.seen.contains_key(hash)
    }

    /// 投递一个文件：未处理则登记并返回 true（应被本轮拾取）；同内容已处理返回 false（幂等跳过）。
    pub fn intake(&mut self, path: &Path) -> Result<bool> {
        let hash = content_hash(path)?;
        if self.seen.contains_key(&hash) {
            return Ok(false);
        }
        self.seen.insert(hash, ());
        Ok(true)
    }
}

/// 合并单元格展开：把空的关键列按上一行向下填充（院内导出的合并单元格 = 首行有值 + 续行空）。
/// 只展开标签列（cost_center/cost_item/period 等）；金额列不展开（逐行值，空仍进隔离区当脏行）。
pub fn expand_merged_grid(
    grid: &mut [Vec<String>],
    header_map: &HashMap<String, usize>,
    merge_cols: &[&str],
) {
    let mut prev: HashMap<usize, String> = HashMap::new();
    for row in grid.iter_mut() {
        for col in merge_cols {
            if let Some(&idx) = header_map.get(*col) {
                if let Some(field) = row.get_mut(idx) {
                    if field.trim().is_empty() {
                        if let Some(p) = prev.get(&idx) {
                            *field = p.clone();
                        }
                    } else {
                        prev.insert(idx, field.clone());
                    }
                }
            }
        }
    }
}

/// 读取 xlsx 成本明细：合并单元格展开 + 与 CSV 相同的脏行隔离语义。
pub fn read_detail_xlsx(path: &Path) -> Result<IngestOutcome> {
    use calamine::{open_workbook_auto, Reader};

    let path_str = path.display().to_string();
    let source_ref = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path_str.clone());
    let mut workbook = open_workbook_auto(path)
        .map_err(|e| CostReviewError::Workbook(format!("{path_str}：{e}")))?;
    let sheet_name = workbook
        .sheet_names()
        .first()
        .cloned()
        .ok_or_else(|| CostReviewError::Workbook(format!("{path_str}：没有工作表")))?;
    let range = workbook
        .worksheet_range(&sheet_name)
        .map_err(|e| CostReviewError::Workbook(format!("{path_str}：{e}")))?;

    let grid_data: Vec<Vec<calamine::Data>> = range.rows().map(|r| r.to_vec()).collect();
    let mut grid: Vec<Vec<String>> = grid_data
        .iter()
        .map(|r| r.iter().map(xl_cell_to_string).collect())
        .collect();
    let (header_idx, header_map) = find_header_row(&grid, DETAIL_REQUIRED).ok_or_else(|| {
        CostReviewError::MissingColumns {
            missing: DETAIL_REQUIRED.iter().map(|c| c.to_string()).collect(),
            actual: best_header_guess(&grid),
        }
    })?;
    let preamble: Vec<String> = grid[..header_idx]
        .iter()
        .map(|r| r.join(","))
        .filter(|s| !s.trim().is_empty())
        .collect();

    // 合并单元格展开（仅数据行；金额列不在 merge_cols 内，逐行值不填充）
    expand_merged_grid(
        &mut grid[header_idx + 1..],
        &header_map,
        &["cost_center", "cost_item", "period"],
    );

    let mut rows: Vec<IngestedRow> = Vec::new();
    let mut quarantine: Vec<QuarantineRow> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut duplicate_rows = 0usize;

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
        if cost_center.is_empty() {
            quarantine.push(QuarantineRow {
                line_no,
                reason: "成本中心为空".to_string(),
                raw: row.join(","),
            });
            continue;
        }
        let cost_item = get("cost_item").unwrap_or_default().to_string();
        if cost_item.is_empty() {
            quarantine.push(QuarantineRow {
                line_no,
                reason: "收费项目为空".to_string(),
                raw: row.join(","),
            });
            continue;
        }
        let period_raw = get("period").unwrap_or_default();
        let period = match normalize_period(period_raw) {
            Some(p) => p,
            None => {
                quarantine.push(QuarantineRow {
                    line_no,
                    reason: format!("期间不可归一：{period_raw:?}"),
                    raw: row.join(","),
                });
                continue;
            }
        };
        let amount = match header_map
            .get("amount")
            .and_then(|idx| grid_data.get(offset).and_then(|g| g.get(*idx)))
            .and_then(xl_cell_to_decimal)
        {
            Some(a) => a,
            None => {
                let amount_raw = get("amount").unwrap_or_default();
                quarantine.push(QuarantineRow {
                    line_no,
                    reason: format!("金额非数：{amount_raw:?}"),
                    raw: row.join(","),
                });
                continue;
            }
        };

        let content_key = crate::ccr::compute_key(row.join(",").as_bytes());
        if let Some(first_line) = seen.get(&content_key) {
            duplicate_rows += 1;
            quarantine.push(QuarantineRow {
                line_no,
                reason: format!("重复行（与第 {first_line} 行内容相同）"),
                raw: row.join(","),
            });
            continue;
        }
        seen.insert(content_key, line_no);

        let cost_element = get("cost_element").filter(|s| !s.is_empty()).map(|s| s.to_string());
        let allocation_rule_id = get("allocation_rule_id").filter(|s| !s.is_empty()).map(|s| s.to_string());
        let cost_center_name = get("cost_center_name").filter(|s| !s.is_empty()).map(|s| s.to_string());

        rows.push(IngestedRow {
            row: CostRow {
                cost_center,
                cost_center_name,
                cost_item,
                cost_element,
                period,
                amount,
                allocation_rule_id,
                source_ref: source_ref.clone(),
                source_line_no: line_no,
            },
            raw: row.join(","),
        });
    }

    Ok(IngestOutcome {
        rows,
        quarantine,
        encoding: "xlsx".to_string(),
        header_line_no: header_idx + 1,
        preamble,
        duplicate_rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_path(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/samples")
            .join(name)
    }

    #[test]
    fn period_writings_normalize_to_year_month() {
        assert_eq!(normalize_period("2026-03").as_deref(), Some("2026-03"));
        assert_eq!(normalize_period("2026/03").as_deref(), Some("2026-03"));
        assert_eq!(normalize_period("202603").as_deref(), Some("2026-03"));
        assert_eq!(normalize_period("2026年3月").as_deref(), Some("2026-03"));
        assert_eq!(normalize_period("2026年12月").as_deref(), Some("2026-12"));
        assert_eq!(normalize_period(""), None);
        assert_eq!(normalize_period("2026-13"), None);
    }

    #[test]
    fn amount_parsing_strips_thousands_separator_and_currency_symbol() {
        assert_eq!(parse_amount("12,345.67"), Some(rust_decimal::Decimal::new(1234567, 2)));
        assert_eq!(parse_amount("¥8,900.00"), Some(rust_decimal::Decimal::new(890000, 2)));
        assert_eq!(parse_amount("-1200.00"), Some(rust_decimal::Decimal::new(-120000, 2)));
        assert_eq!(parse_amount("N/A"), None);
        assert_eq!(parse_amount(""), None);
    }

    #[test]
    fn gb18030_sample_is_decoded_and_dirty_rows_quarantined() {
        let outcome = read_detail_csv(&sample_path("cost_detail_2026-03.csv")).expect("样例应可解析");
        assert_eq!(outcome.encoding, "GB18030", "生僻字样例按 GB18030 解码");
        assert_eq!(outcome.header_line_no, 3, "列名行在第 3 行（前两行是标题与导出说明）");
        assert_eq!(outcome.rows.len(), 8);
        assert_eq!(outcome.quarantine.len(), 5);
        assert_eq!(outcome.duplicate_rows, 1);
        let reasons: Vec<&str> = outcome
            .quarantine
            .iter()
            .map(|q| q.reason.as_str())
            .collect();
        assert!(reasons.iter().any(|r| r.contains("重复行")));
        assert!(reasons.iter().any(|r| r.contains("金额非数")));
        assert!(reasons.iter().any(|r| r.contains("列数不符")));
        assert!(reasons.iter().any(|r| r.contains("收费项目为空")));
    }

    #[test]
    fn missing_required_column_rejects_the_whole_file() {
        let dir = std::env::temp_dir().join("costreview-task1-missing-column");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("detail.csv");
        std::fs::write(&path, "成本中心,收费项目,期间\nCC-1,床位费,2026-03\n").expect("写入应成功");
        let err = read_detail_csv(&path).expect_err("缺必需列应整批拒收");
        assert!(err.to_string().contains("缺少必需列"), "错误信息：{err}");
    }

    #[test]
    fn undecodable_bytes_are_rejected_explicitly() {
        let err = decode_bytes(&[0x81, 0x20, 0xFF, 0xFE], "broken.csv")
            .expect_err("非法字节应显式报错");
        assert!(err.to_string().contains("编码不可判定"), "错误信息：{err}");
    }

    #[test]
    fn merged_cells_are_expanded_not_quarantined() {
        // 合成网格：cost_center 跨两行合并（续行空）→ 展开向下填充
        let mut header_map = HashMap::new();
        header_map.insert("cost_center".to_string(), 0usize);
        header_map.insert("cost_item".to_string(), 1usize);
        header_map.insert("period".to_string(), 2usize);
        let mut grid = vec![
            vec!["CC-1".to_string(), "床位费".to_string(), "2026-03".to_string()],
            vec![String::new(), "西药费".to_string(), "2026-03".to_string()],
        ];
        expand_merged_grid(&mut grid, &header_map, &["cost_center", "cost_item", "period"]);
        assert_eq!(grid[1][0], "CC-1", "合并单元格续行应向下填充成本中心");
        assert_eq!(grid[1][1], "西药费");
    }

    #[test]
    fn read_detail_xlsx_expands_merged_cells() {
        let path = sample_path("cost_detail_merged.xlsx");
        assert!(path.exists(), "合并单元格 xlsx 样例应存在");
        let outcome = read_detail_xlsx(&path).expect("xlsx 明细应可解析");
        // CC-9001 床位费 + CC-9001 西药费（合并展开）+ CC-9002 检查费 = 3 行
        assert_eq!(outcome.rows.len(), 3, "应解析出 3 行明细");
        assert!(
            outcome
                .rows
                .iter()
                .any(|r| r.row.cost_center == "CC-9001" && r.row.cost_item == "西药费"),
            "合并单元格续行（西药费）应填充到成本中心 CC-9001"
        );
        assert!(
            !outcome.quarantine.iter().any(|q| q.reason.contains("成本中心为空")),
            "合并单元格续行不应被当空成本中心隔离"
        );
    }

    #[test]
    fn quarantine_csv_has_line_numbers_and_reasons() {
        let dir = std::env::temp_dir().join("costreview-task9-quarantine");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("quarantine.csv");
        let q = vec![
            QuarantineRow {
                line_no: 5,
                reason: "金额非数：\"N/A\"".to_string(),
                raw: "CC-1,床位费,2026-03,N/A".to_string(),
            },
            QuarantineRow {
                line_no: 9,
                reason: "重复行（与第 3 行内容相同）".to_string(),
                raw: "CC-1,床位费,2026-03,100".to_string(),
            },
        ];
        let n = write_quarantine_csv(&path, &q).expect("隔离区写出应成功");
        assert_eq!(n, 2);
        let content = std::fs::read_to_string(&path).expect("应可读回");
        assert!(content.contains("line_no,reason,raw"), "表头含行号与原因");
        assert!(content.contains("金额非数"));
        assert!(content.contains("重复行"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn content_hash_idempotent_skip() {
        let dir = std::env::temp_dir().join("costreview-task9-idempotent");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let f1 = dir.join("a.csv");
        let f2 = dir.join("b.csv");
        std::fs::write(&f1, "CC-1,床位费,2026-03,100\n").expect("写入应成功");
        std::fs::write(&f2, "CC-1,床位费,2026-03,100\n").expect("写入应成功");
        let h1 = content_hash(&f1).expect("hash 应可算");
        let h2 = content_hash(&f2).expect("hash 应可算");
        assert_eq!(h1, h2, "同内容应同 hash");
        let mut reg = ProcessedRegistry::new();
        assert!(reg.intake(&f1).expect("投递应成功"), "首次投递应拾取");
        assert!(
            !reg.intake(&f2).expect("投递应成功"),
            "同内容已处理应幂等跳过"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
