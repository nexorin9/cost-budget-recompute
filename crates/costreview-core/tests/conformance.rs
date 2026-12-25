//! 三 adapter conformance：同一份样例数据走只读 SQL 视图 / 文件投递（CSV+xlsx）/ 正式接口
//! 三条路径，产出逐字段相等的 CostRow。这是「三条路真的通到同一个业务口径」的证据。
//!
//! 夹具：`tests/conformance_data/cost_detail.csv`（GB18030）+ `cost_detail.xlsx`（UTF-8），
//! 与测试内 SQL/JSON 模拟同源同数据。覆盖四类易差字段专项：金额千分位、期间归一、
//! 空值与 null 语义、生僻字编码。任一字段不等即打印字段名、两侧取值与来源行号。

use costreview_core::ingest::db_view::{fetch_cost_rows, DbViewConnector, QueryResult};
use costreview_core::ingest::file_drop::{read_detail_csv, read_detail_xlsx};
use costreview_core::ingest::http_api::{
    fetch_cost_rows_http, ApiConfig, ApiErrorKind, HttpTransport, HttpResponse,
};
use costreview_core::types::CostRow;
use rust_decimal::Decimal;
use std::str::FromStr;
use std::time::Duration;

const FIELDS: [&str; 7] = [
    "cost_center",
    "cost_center_name",
    "cost_item",
    "cost_element",
    "period",
    "amount",
    "allocation_rule_id",
];

/// 业务字段投影（不含 source_ref/source_line_no——二者随路径而异，非口径差）。
fn biz(r: &CostRow) -> Vec<String> {
    vec![
        r.cost_center.clone(),
        r.cost_center_name.clone().unwrap_or_default(),
        r.cost_item.clone(),
        r.cost_element.clone().unwrap_or_default(),
        r.period.clone(),
        r.amount.to_string(),
        r.allocation_rule_id.clone().unwrap_or_default(),
    ]
}

/// 只读 SQL 视图模拟：返回与 CSV/xlsx/JSON 同源的四行（单元格字节，UTF-8）。
struct SqlFixture;
impl DbViewConnector for SqlFixture {
    fn query(&self, _sql: &str) -> std::result::Result<QueryResult, String> {
        let columns: Vec<String> = FIELDS.iter().map(|s| s.to_string()).collect();
        let cell = |s: &str| s.as_bytes().to_vec();
        let rows = vec![
            vec![
                cell("CC-1001"), cell("心血管内科"), cell("床位费"), cell("固定成本"),
                cell("2026-03"), cell("158000.00"), cell("AR-01"),
            ],
            vec![
                cell("CC-1002"), cell("肿瘤科"), cell("西药费"), cell("变动成本"),
                cell("202603"), cell("1,234.56"), cell("AR-02"),
            ],
            vec![
                cell("CC-1003"), cell("急诊科"), cell("诊疗费"), Vec::new(),
                cell("2026-03"), cell("32000.00"), cell("AR-03"),
            ],
            vec![
                cell("CC-1004"), cell("𠮷付Department"), cell("检查费"), cell("变动成本"),
                cell("2026-03"), cell("5000.00"), cell("AR-04"),
            ],
        ];
        Ok(QueryResult { columns, rows })
    }
}

/// 正式接口模拟：返回与 CSV/xlsx/SQL 同源的四项回执 JSON。
struct HttpFixture;
impl HttpTransport for HttpFixture {
    fn get(&self, _url: &str, _token: &str, _timeout: Duration) -> std::result::Result<HttpResponse, ApiErrorKind> {
        let body = concat!(
            r#"{"code":"0","total":4,"data":["#,
            r#"{"cost_center":"CC-1001","cost_center_name":"心血管内科","cost_item":"床位费","cost_element":"固定成本","period":"2026-03","amount":"158000.00","allocation_rule_id":"AR-01"},"#,
            r#"{"cost_center":"CC-1002","cost_center_name":"肿瘤科","cost_item":"西药费","cost_element":"变动成本","period":"202603","amount":"1,234.56","allocation_rule_id":"AR-02"},"#,
            r#"{"cost_center":"CC-1003","cost_center_name":"急诊科","cost_item":"诊疗费","cost_element":null,"period":"2026-03","amount":"32000.00","allocation_rule_id":"AR-03"},"#,
            r#"{"cost_center":"CC-1004","cost_center_name":"𠮷付Department","cost_item":"检查费","cost_element":"变动成本","period":"2026-03","amount":"5000.00","allocation_rule_id":"AR-04"}"#,
            r#"]}"#,
        );
        Ok(HttpResponse { status: 200, body: body.to_string() })
    }
    fn refresh_token(&self, _creds: &str) -> std::result::Result<String, ApiErrorKind> {
        Err(ApiErrorKind::TokenExpired)
    }
}

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/conformance_data")
        .join(name)
}

fn api_cfg() -> ApiConfig {
    ApiConfig::from_values(
        Some("http://internal/cost".into()),
        Some("tok".into()),
        Some("ref".into()),
    )
    .expect("凭据齐备")
}

/// 跑全部四条路径（CSV / xlsx / SQL / HTTP），各产出 Vec<CostRow>。
fn all_paths() -> Vec<(&'static str, Vec<CostRow>)> {
    let csv = read_detail_csv(&fixture("cost_detail.csv")).expect("CSV 应可解析");
    let xlsx = read_detail_xlsx(&fixture("cost_detail.xlsx")).expect("xlsx 应可解析");
    let sql = fetch_cost_rows(&SqlFixture, "SELECT * FROM v_cost_detail").expect("SQL 应可取数");
    let http = fetch_cost_rows_http(&HttpFixture, &api_cfg()).expect("HTTP 应可取数");
    vec![
        ("file_drop_csv", csv.rows.iter().map(|r| r.row.clone()).collect()),
        ("file_drop_xlsx", xlsx.rows.iter().map(|r| r.row.clone()).collect()),
        ("db_view", sql),
        ("http_api", http),
    ]
}

/// 差异定位：逐字段比较，任一不等即打印字段名、两侧取值与来源行号。
fn assert_paths_equal(a: &[CostRow], b: &[CostRow], na: &str, nb: &str) {
    let mut ta: Vec<Vec<String>> = a.iter().map(biz).collect();
    let mut tb: Vec<Vec<String>> = b.iter().map(biz).collect();
    ta.sort();
    tb.sort();
    assert_eq!(ta.len(), tb.len(), "[{na} vs {nb}] 行数不等：{} vs {}", ta.len(), tb.len());
    for (i, (x, y)) in ta.iter().zip(tb.iter()).enumerate() {
        for (fi, field) in FIELDS.iter().enumerate() {
            if x[fi] != y[fi] {
                panic!(
                    "[{na} vs {nb}] 第 {i} 行字段 {field} 不等：{na}={:?}（来源 {}#{:?}） vs {nb}={:?}（来源 {}#{:?}）",
                    x[fi], na, a.get(i).map(|r| r.source_line_no), y[fi], nb, b.get(i).map(|r| r.source_line_no)
                );
            }
        }
    }
}

#[test]
fn conformance_three_paths_produce_equal_costrows() {
    let paths = all_paths();
    // 四路（CSV/xlsx/SQL/HTTP）业务字段逐行相等
    for (i, (na, ra)) in paths.iter().enumerate() {
        for (nb, rb) in paths.iter().skip(i + 1) {
            assert_paths_equal(ra, rb, na, nb);
        }
    }
    // 且每路都解析出 4 行（夹具完整）
    for (name, rows) in &paths {
        assert_eq!(rows.len(), 4, "{name} 应产出 4 行 CostRow");
    }
}

#[test]
fn conformance_amount_precision_thousands_separator() {
    // 金额千分位与小数位：R2「1,234.56」四路都解析为 1234.56（不经 f64 丢精度）
    for (name, rows) in all_paths() {
        let r2 = rows.iter().find(|r| r.cost_center == "CC-1002").expect("应有 CC-1002");
        assert_eq!(
            r2.amount,
            Decimal::from_str("1234.56").unwrap(),
            "{name} 金额千分位解析不一致：{}",
            r2.amount
        );
        let r1 = rows.iter().find(|r| r.cost_center == "CC-1001").expect("应有 CC-1001");
        assert_eq!(r1.amount, Decimal::from_str("158000.00").unwrap(), "{name} R1 金额不一致");
    }
}

#[test]
fn conformance_period_normalization() {
    // period 归一：R2「202603」四路都归一为 2026-03；R1「2026-03」保持
    for (name, rows) in all_paths() {
        let r2 = rows.iter().find(|r| r.cost_center == "CC-1002").expect("应有 CC-1002");
        assert_eq!(r2.period, "2026-03", "{name} 期间 202603 应归一为 2026-03");
        let r1 = rows.iter().find(|r| r.cost_center == "CC-1001").expect("应有 CC-1001");
        assert_eq!(r1.period, "2026-03", "{name} 期间 2026-03 应保持");
    }
}

#[test]
fn conformance_null_semantics() {
    // 空值与 null 语义：R3 cost_element 缺（CSV 空 / xlsx 空单元格 / SQL 空字节 / JSON null）
    // 四路都归一为 None（不互相填补、不当空串）
    for (name, rows) in all_paths() {
        let r3 = rows.iter().find(|r| r.cost_center == "CC-1003").expect("应有 CC-1003");
        assert!(
            r3.cost_element.is_none(),
            "{name} cost_element 空/null 应归一为 None，实际 {:?}",
            r3.cost_element
        );
    }
}

#[test]
fn conformance_rare_char_encoding() {
    // 生僻字编码：R4「𠮷付Department」（U+20BB7）——CSV 为 GB18030 四字节，xlsx/SQL/JSON 为 UTF-8，
    // 四路解码后逐字相等（编码探测不丢生僻字）
    for (name, rows) in all_paths() {
        let r4 = rows.iter().find(|r| r.cost_center == "CC-1004").expect("应有 CC-1004");
        assert_eq!(
            r4.cost_center_name.as_deref(),
            Some("𠮷付Department"),
            "{name} 生僻字解码不一致"
        );
    }
}

// 自检（CI 必跑项）：本文件任一断言失败 → `cargo test -p costreview-core conformance`
// 退出码非 0。差异定位由 `assert_paths_equal` 在字段不等时 panic 并打印字段名/两侧取值/来源行号。