//! 冗余估计器 · 成本明细 CSV：重复明细行占比 + 关键字段空值率。
//!
//! 判据一（重复明细行占比）：按内容 hash 去重计数，`重复行数 = 总行数 − 唯一内容数`。
//! 明细导出里同一行被反复铺开（合并单元格展开、多次追加写）是院内 CSV 最常见的冗余。
//!
//! 判据二（关键字段空值率）：`cost_center / cost_item / period / amount` 四个关键字段的
//! 空单元格占比。空值行后续会被隔离区拦下，但**估算面对的是原始材料**——空值率高同样
//! 说明这批材料「脏」，值得先压/先清再算。
//!
//! 冗余比 `ratio = max(判据一, 判据二)`：任一维度超标都说明这批明细值得进入压缩链；
//! 取较大者而非加权平均，避免一维度的高冗余被另一维度的低值稀释而漏压。
//!
//! 估计算子只读不改原始行，O(n)，用 rayon 并行（10 万行 p95 < 2s，见测试）。

use crate::bloat::BloatEstimate;
use crate::ingest::header::map_header;
use rayon::prelude::*;
use std::collections::HashMap;
use std::time::Instant;

/// 关键字段（顺序固定：cost_center / cost_item / period / amount）。
pub const KEY_FIELDS: [&str; 4] = ["cost_center", "cost_item", "period", "amount"];

/// 一条明细行（冗余估算视图）：原文 + 关键字段原值。
///
/// 估算只读不改；空值判定以「原值去空白后为空串」为准。金额是否**非数**不在本估计器
/// 判定范围（那是隔离区与解析层的事），这里只看关键字段是否为空。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BloatRow {
    /// 原始行全文（内容 hash 去重用，与原文库 ccr 同一把尺）。
    pub raw: String,
    /// 四个关键字段的原值（空串 = 空值）。
    pub key_fields: [String; 4],
}

impl BloatRow {
    /// 便捷构造。
    pub fn new<T: Into<String>>(raw: impl Into<String>, key_fields: [T; 4]) -> Self {
        Self {
            raw: raw.into(),
            key_fields: key_fields.map(Into::into),
        }
    }
}

/// 冗余估算：重复明细行占比 + 关键字段空值率。
///
/// 空输入（空文件 / 仅表头）返回 ratio=0，不 panic。
pub fn estimate(rows: &[BloatRow]) -> BloatEstimate {
    let start = Instant::now();

    // 判据一：重复明细行占比（按内容 hash 去重计数）。hash 是 O(n) 且可并行的部分。
    let hashes: Vec<String> = rows
        .par_iter()
        .map(|r| crate::ccr::compute_key(r.raw.as_bytes()))
        .collect();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for h in &hashes {
        *counts.entry(h.clone()).or_insert(0) += 1;
    }
    let unique_rows = counts.len();
    let duplicate_rows = rows.len().saturating_sub(unique_rows);

    // 判据二：关键字段空值率（只读不改，par_iter 求和）。
    let null_cells: usize = rows
        .par_iter()
        .map(|r| r.key_fields.iter().filter(|v| v.trim().is_empty()).count())
        .sum();
    let total_cells = rows.len() * KEY_FIELDS.len();

    let duplicate_ratio = if rows.is_empty() {
        0.0
    } else {
        duplicate_rows as f64 / rows.len() as f64
    };
    let null_ratio = if total_cells == 0 {
        0.0
    } else {
        null_cells as f64 / total_cells as f64
    };
    let ratio = duplicate_ratio.max(null_ratio);
    let elapsed_ms = start.elapsed().as_millis();

    BloatEstimate {
        ratio,
        total_rows: rows.len(),
        duplicate_rows,
        null_cells,
        total_cells,
        elapsed_ms,
        detail: format!(
            "明细 CSV 冗余：{} 行中重复 {} 行（占比 {:.4}），关键字段空值 {} / {} 格（占比 {:.4}），取较大者 {:.4}",
            rows.len(),
            duplicate_rows,
            duplicate_ratio,
            null_cells,
            total_cells,
            null_ratio,
            ratio
        ),
    }
}

/// 从 CSV 文本解析出 [`BloatRow`] 视图（header-aware）。
///
/// 用于生产接线：投递目录的明细 CSV 原样进来，**脏行不过滤**（冗余估算面对原始材料）。
/// 列名行取「关键字段映射命中最多」的一行，关键字段列下标由 [`map_header`] 给出；
/// 缺列时对应字段视为空串。
pub fn rows_from_csv_text(text: &str) -> Vec<BloatRow> {
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let records: Vec<csv::StringRecord> = rdr.records().filter_map(|r| r.ok()).collect();
    if records.is_empty() {
        return Vec::new();
    }
    let field_rows: Vec<Vec<String>> = records
        .iter()
        .map(|r| r.iter().map(|s| s.to_string()).collect())
        .collect();
    // 列名行 = 匹配关键字段最多的一行。
    let header_idx = field_rows
        .iter()
        .enumerate()
        .max_by_key(|(_, fields)| map_header(fields).len())
        .map(|(idx, _)| idx)
        .unwrap_or(0);
    let header_map = map_header(&field_rows[header_idx]);
    let col_of = |name: &str| header_map.get(name).copied();

    let mut out = Vec::with_capacity(records.len().saturating_sub(header_idx + 1));
    for record in records.iter().skip(header_idx + 1) {
        // 整行空（导出常见的分隔空行）不计入冗余估算。
        if record.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        let raw = record.iter().collect::<Vec<_>>().join(",");
        let key_fields = [
            field_at(record, col_of("cost_center")),
            field_at(record, col_of("cost_item")),
            field_at(record, col_of("period")),
            field_at(record, col_of("amount")),
        ];
        out.push(BloatRow { raw, key_fields });
    }
    out
}

fn field_at(record: &csv::StringRecord, idx: Option<usize>) -> String {
    idx.and_then(|i| record.get(i))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(raw: &str, center: &str, item: &str, period: &str, amount: &str) -> BloatRow {
        BloatRow::new(
            raw.to_string(),
            [
                center.to_string(),
                item.to_string(),
                period.to_string(),
                amount.to_string(),
            ],
        )
    }

    /// 边界一：空文件（0 行）——ratio=0，不 panic。
    #[test]
    fn empty_file_estimates_zero() {
        let est = estimate(&[]);
        assert_eq!(est.total_rows, 0);
        assert_eq!(est.duplicate_rows, 0);
        assert_eq!(est.null_cells, 0);
        assert_eq!(est.total_cells, 0);
        assert_eq!(est.ratio, 0.0);
        assert_eq!(est.duplicate_ratio(), 0.0);
        assert_eq!(est.null_ratio(), 0.0);
    }

    /// 边界二：仅表头（解析出 0 数据行）——ratio=0。
    #[test]
    fn header_only_estimates_zero() {
        let text = "成本中心编码,收费项目,所属期间,发生金额\n";
        let rows = rows_from_csv_text(text);
        assert!(rows.is_empty(), "仅表头应解析出 0 数据行");
        let est = estimate(&rows);
        assert_eq!(est.ratio, 0.0);
    }

    /// 边界三：全空值列——某一关键字段整列空，空值率体现该列占比。
    #[test]
    fn all_null_column_reflected_in_null_ratio() {
        // 5 行，amount 列整列空 → null_cells = 5，total_cells = 20，null_ratio = 0.25
        let rows: Vec<BloatRow> = (0..5)
            .map(|i| row(&format!("CC-{i},床位费,2026-03,"), &format!("CC-{i}"), "床位费", "2026-03", ""))
            .collect();
        let est = estimate(&rows);
        assert_eq!(est.null_cells, 5);
        assert_eq!(est.total_cells, 20);
        assert!((est.null_ratio() - 0.25).abs() < 1e-9);
        // 无重复 → 重复率 0 → ratio = max(0, 0.25) = 0.25
        assert_eq!(est.duplicate_rows, 0);
        assert!((est.ratio - 0.25).abs() < 1e-9);
    }

    /// 边界四：金额非数字——估算只看空值不看数值合法性，非数金额是非空格→不计空值。
    #[test]
    fn non_numeric_amount_is_not_counted_as_null() {
        let rows = vec![
            row("CC-1,床位费,2026-03,N/A", "CC-1", "床位费", "2026-03", "N/A"),
            row("CC-2,诊疗费,2026-03,1,234.56", "CC-2", "诊疗费", "2026-03", "1,234.56"),
        ];
        let est = estimate(&rows);
        assert_eq!(est.null_cells, 0, "非数金额是非空格，不计入空值");
        assert_eq!(est.ratio, 0.0);
    }

    /// 边界五：同一行重复 1000 次——重复率≈0.999。
    #[test]
    fn same_row_repeated_1000_times() {
        let mut rows = Vec::with_capacity(1000);
        for _ in 0..1000 {
            rows.push(row("CC-1,床位费,2026-03,12500.00", "CC-1", "床位费", "2026-03", "12500.00"));
        }
        let est = estimate(&rows);
        assert_eq!(est.total_rows, 1000);
        assert_eq!(est.duplicate_rows, 999, "1000 行同内容 → 唯一 1 → 重复 999");
        assert!((est.duplicate_ratio() - 0.999).abs() < 1e-9);
        assert!((est.ratio - 0.999).abs() < 1e-9);
    }

    /// 人工计数对拍一：冗余比 0.8 样本（10 行、2 个唯一内容各 5 份 → 重复 8 行）。
    #[test]
    fn manual_count_high_bloat_08() {
        let mut rows = Vec::new();
        for _ in 0..5 {
            rows.push(row("CC-A,床位费,2026-03,100.00", "CC-A", "床位费", "2026-03", "100.00"));
        }
        for _ in 0..5 {
            rows.push(row("CC-B,诊疗费,2026-03,200.00", "CC-B", "诊疗费", "2026-03", "200.00"));
        }
        let est = estimate(&rows);
        // 人工计数：总 10 行，唯一内容 2 种，重复 8 行，空值 0 格
        assert_eq!(est.total_rows, 10);
        assert_eq!(est.duplicate_rows, 8);
        assert_eq!(est.null_cells, 0);
        assert!((est.duplicate_ratio() - 0.8).abs() < 1e-9);
        assert!((est.ratio - 0.8).abs() < 1e-9, "ratio = max(0.8, 0.0) = 0.8");
    }

    /// 人工计数对拍二：冗余比 0.2 样本（10 行、8 个唯一内容 + 2 行重复）。
    #[test]
    fn manual_count_low_bloat_02() {
        let mut rows = Vec::new();
        // 8 个唯一内容
        for i in 0..8 {
            rows.push(row(
                &format!("CC-{i},项目{i},2026-03,{i}00.00"),
                &format!("CC-{i}"),
                &format!("项目{i}"),
                "2026-03",
                &format!("{i}00.00"),
            ));
        }
        // 再重复其中 2 行 → 总 10 行，唯一 8，重复 2
        rows.push(rows[0].clone());
        rows.push(rows[1].clone());
        let est = estimate(&rows);
        // 人工计数：总 10 行，唯一 8，重复 2，空值 0
        assert_eq!(est.total_rows, 10);
        assert_eq!(est.duplicate_rows, 2);
        assert_eq!(est.null_cells, 0);
        assert!((est.duplicate_ratio() - 0.2).abs() < 1e-9);
        assert!((est.ratio - 0.2).abs() < 1e-9, "ratio = max(0.2, 0.0) = 0.2");
    }

    /// CSV 解析冒烟：用 task 1 的真实形态样例（GB18030 解码后）解析出数据行。
    #[test]
    fn parse_real_sample_csv() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/samples/cost_detail_2026-03.csv");
        let bytes = std::fs::read(&path).expect("样例应可读");
        let (encoding, text) = crate::ingest::file_drop::decode_bytes(&bytes, "sample").expect("应可解码");
        assert_eq!(encoding, "GB18030");
        let rows = rows_from_csv_text(&text);
        // 样例含标题+导出说明+列名三行表头与 8 条有效行 + 脏行；解析器应给出非空数据行
        assert!(!rows.is_empty(), "应解析出数据行");
        // 每行都有 4 个关键字段视图
        assert!(rows.iter().all(|r| r.key_fields.len() == 4));
    }

    /// 性能：10 万行明细估算 p95 < 2s（rayon 并行）。
    #[test]
    fn perf_100k_rows_p95_under_2s() {
        // 生成 10 万行：含每 100 行一个空 cost_center（走空值计数路径）
        let mut rows = Vec::with_capacity(100_000);
        for i in 0..100_000 {
            let center = if i % 100 == 0 { "" } else { "CC-1001" };
            let raw = format!("{center},床位费,2026-03,{}.{:02}", i / 100, i % 100);
            rows.push(BloatRow::new(
                raw,
                [center.to_string(), "床位费".to_string(), "2026-03".to_string(), format!("{i}")],
            ));
        }
        // 预热一次（ rayon 线程池启动）
        let _ = estimate(&rows);
        let mut times: Vec<u128> = Vec::with_capacity(15);
        for _ in 0..15 {
            let start = Instant::now();
            let est = estimate(&rows);
            times.push(start.elapsed().as_millis());
            assert_eq!(est.total_rows, 100_000);
        }
        times.sort();
        let p95 = times[(times.len() as f64 * 0.95).ceil() as usize - 1];
        println!("10 万行明细冗余估算：15 次耗时（ms）= {times:?}，p95 = {p95}ms");
        assert!(p95 < 2000, "p95 应 < 2s，实测 {p95}ms");
    }
}