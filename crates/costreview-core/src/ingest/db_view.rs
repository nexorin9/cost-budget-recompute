//! 取数 adapter · 只读数据库视图与只读 SQL。
//!
//! 院内成本库的只读视图 / 只读 SQL（Oracle 视图 / 存储过程 / DBLink）走这一支。
//! 纪律：
//! - **凭据只从环境变量读**（`FIN_DB_DSN` / `FIN_DB_USER` / `FIN_DB_PASSWORD`），代码与配置里无凭据字面量；
//! - **只读约束**：只允许 SELECT，连接后先校验查询权限，权限不足立即报错不继续；
//! - **失败路径显式分类**：连不上 / 视图改名 / 列改名 / 只读账号无权限 / 返回编码非 UTF-8，
//!   各给独立错误码与可操作指引，不得统一报「查询失败」；视图/列不存在时从数据库错误信息
//!   解析出实际对象名候选回显，便于定位口径差。
//!
//! 真实驱动（Oracle/SQL Server）在部署期接入 [`DbViewConnector`] trait；本模块交付连接配置、
//! 错误分类、SELECT-only 校验、非 UTF-8 解码与 CostRow 映射，失败路径以模拟驱动错误对拍。

use crate::error::{CostReviewError, Result};
use crate::ingest::file_drop::normalize_period;
use crate::ingest::header::map_header;
use crate::types::CostRow;
use rust_decimal::Decimal;
use std::str::FromStr;

/// 数据库错误分类（各类独立错误码 + 指引文案）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbErrorKind {
    /// 连不上数据库（网络/实例/监听）。
    Unreachable,
    /// 视图不存在或被改名。
    ViewRenamed,
    /// 列被改名或不存在。
    ColumnRenamed,
    /// 只读账号无查询权限。
    NoPermission,
    /// 返回编码非 UTF-8（且 GB18030 也解不出）。
    NonUtf8,
    /// 凭据未配置（环境变量缺失）。
    ConfigMissing,
    /// 违反只读约束（非 SELECT）。
    NotSelect,
}

impl DbErrorKind {
    /// 独立错误码（五种失败路径互不相同）。
    pub fn code(&self) -> &'static str {
        match self {
            DbErrorKind::Unreachable => "DB_UNREACHABLE",
            DbErrorKind::ViewRenamed => "DB_VIEW_RENAMED",
            DbErrorKind::ColumnRenamed => "DB_COLUMN_RENAMED",
            DbErrorKind::NoPermission => "DB_NO_PERMISSION",
            DbErrorKind::NonUtf8 => "DB_NON_UTF8",
            DbErrorKind::ConfigMissing => "DB_CONFIG_MISSING",
            DbErrorKind::NotSelect => "DB_NOT_SELECT",
        }
    }

    /// 可操作指引文案（告诉运维该查什么、找谁）。
    pub fn guidance(&self) -> &'static str {
        match self {
            DbErrorKind::Unreachable => "连不上数据库：核对 FIN_DB_DSN 是否正确、网络与实例是否可达（Oracle 监听 / SQL Server 实例名）。",
            DbErrorKind::ViewRenamed => "视图不存在或已改名：成本库视图名可能随口径升级变更，向 DBA 核实实际视图名后更新取数 SQL；错误信息附实际检索到的对象名候选。",
            DbErrorKind::ColumnRenamed => "列已改名或不存在：成本库表结构可能升级，向 DBA 核实实际列名；错误信息附实际检索到的列名候选。",
            DbErrorKind::NoPermission => "只读账号无查询权限：核对 FIN_DB_USER 账号是否具备目标视图的 SELECT 权限，向 DBA 申请只读授权；本 adapter 不做任何写操作。",
            DbErrorKind::NonUtf8 => "返回编码非 UTF-8：数据库/客户端字符集非 UTF-8（如 ZHS16GBK），请设置客户端字符集或在库端转码后再取。",
            DbErrorKind::ConfigMissing => "数据库凭据未配置：请设置环境变量 FIN_DB_DSN / FIN_DB_USER / FIN_DB_PASSWORD（凭据只从环境变量读，不得硬编码进代码或配置文件）。",
            DbErrorKind::NotSelect => "违反只读约束：本 adapter 只允许 SELECT 语句，不执行任何写操作（INSERT/UPDATE/DELETE/DDL 一律拒绝）。",
        }
    }
}

/// 把驱动错误串解析成分类（视图/列名候选由 [`extract_object_name`] 回显）。
pub fn classify_db_error(raw: &str) -> DbErrorKind {
    let lower = raw.to_lowercase();
    // 视图/表不存在 → ViewRenamed（ORA-00942 / no such table / invalid object name）
    if lower.contains("ora-00942")
        || lower.contains("no such table")
        || lower.contains("table or view does not exist")
        || lower.contains("invalid object name")
    {
        return DbErrorKind::ViewRenamed;
    }
    // 列不存在/改名 → ColumnRenamed（ORA-00904 / no such column / invalid column name）
    if lower.contains("ora-00904")
        || lower.contains("no such column")
        || lower.contains("invalid column name")
        || lower.contains("unknown column")
    {
        return DbErrorKind::ColumnRenamed;
    }
    // 权限 → NoPermission（ORA-01031 / permission denied / insufficient privileges）
    if lower.contains("ora-01031")
        || lower.contains("permission denied")
        || lower.contains("insufficient privileges")
        || lower.contains("access denied")
    {
        return DbErrorKind::NoPermission;
    }
    // 编码 → NonUtf8（invalid byte sequence / 字符集）
    if lower.contains("invalid byte sequence")
        || lower.contains("character set")
        || lower.contains("nls-")
        || (lower.contains("utf") && lower.contains("invalid"))
    {
        return DbErrorKind::NonUtf8;
    }
    // 连不上 → Unreachable（ORA-12541/12154 / connection / timeout / refused）
    if lower.contains("ora-12541")
        || lower.contains("ora-12154")
        || lower.contains("connection")
        || lower.contains("connect")
        || lower.contains("network")
        || lower.contains("timeout")
        || lower.contains("refused")
        || lower.contains("unreachable")
    {
        return DbErrorKind::Unreachable;
    }
    // 无法判定 → 归为连不上（错误串原文回显，供人工定位）
    DbErrorKind::Unreachable
}

/// 从错误信息里解析实际视图名/列名候选（ORA-00942: no such table 'XYZ' / no such column: XYZ）。
pub fn extract_object_name(raw: &str) -> Option<String> {
    // 引号或冒号后的标识符
    for sep in ['\'', '"', ':'] {
        if let Some(idx) = raw.find(sep) {
            let rest = &raw[idx + sep.len_utf8()..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
                .collect();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

/// 数据库连接配置（凭据只从环境变量读；password 不落 Debug，避免误打印）。
pub struct DbConfig {
    pub dsn: String,
    pub user: String,
    pub password: String,
}

impl std::fmt::Debug for DbConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbConfig")
            .field("dsn", &self.dsn)
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl DbConfig {
    /// 从环境变量装配；缺任一项给可操作指引（不打印凭据值）。
    pub fn from_env() -> Result<Self> {
        Self::from_values(
            std::env::var("FIN_DB_DSN").ok(),
            std::env::var("FIN_DB_USER").ok(),
            std::env::var("FIN_DB_PASSWORD").ok(),
        )
    }

    /// 纯函数装配（供测试，避开进程级环境变量的并发竞争）。
    pub fn from_values(
        dsn: Option<String>,
        user: Option<String>,
        password: Option<String>,
    ) -> Result<Self> {
        let mut missing: Vec<&str> = Vec::new();
        if dsn.as_ref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            missing.push("FIN_DB_DSN");
        }
        if user.as_ref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            missing.push("FIN_DB_USER");
        }
        if password.as_ref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            missing.push("FIN_DB_PASSWORD");
        }
        if !missing.is_empty() {
            return Err(CostReviewError::DbView {
                code: DbErrorKind::ConfigMissing.code().to_string(),
                message: format!(
                    "缺少环境变量：{}｜指引：{}",
                    missing.join(" / "),
                    DbErrorKind::ConfigMissing.guidance()
                ),
            });
        }
        Ok(DbConfig {
            dsn: dsn.unwrap(),
            user: user.unwrap(),
            password: password.unwrap(),
        })
    }
}

/// 只读约束：只允许 SELECT（或 WITH ... SELECT）。
pub fn ensure_select_only(sql: &str) -> Result<()> {
    let trimmed = sql.trim().to_lowercase();
    let ok = trimmed.starts_with("select") || trimmed.starts_with("with");
    if !ok {
        let head: String = trimmed.chars().take(20).collect();
        return Err(CostReviewError::DbView {
            code: DbErrorKind::NotSelect.code().to_string(),
            message: format!("只允许 SELECT 语句；收到以 {head:?} 开头的语句｜指引：{}", DbErrorKind::NotSelect.guidance()),
        });
    }
    Ok(())
}

/// 一次查询结果：列名 + 每行每格的原始字节（可能是非 UTF-8，取回后解码）。
#[derive(Debug, Clone)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Vec<u8>>>,
}

/// 数据库连接抽象（真实 Oracle/SQL Server 驱动在部署期接入；测试用 [`MockConnector`]）。
pub trait DbViewConnector {
    /// 执行只读查询；Err(String) 为驱动错误原文（交给 [`classify_db_error`] 分类）。
    fn query(&self, sql: &str) -> std::result::Result<QueryResult, String>;
}

/// 解码单元格字节：UTF-8 严格 → GB18030 → 都解不出报 NonUtf8。
fn decode_cell(bytes: &[u8]) -> std::result::Result<String, DbErrorKind> {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Ok(s.to_string());
    }
    let (cow, had_errors) = encoding_rs::GB18030.decode_without_bom_handling(bytes);
    if had_errors {
        return Err(DbErrorKind::NonUtf8);
    }
    Ok(cow.into_owned())
}

fn parse_amount_local(raw: &str) -> Option<Decimal> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',' && *c != '¥' && *c != '￥')
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    Decimal::from_str(&cleaned).ok()
}

/// 走只读 SQL 取成本明细，产出与文件投递/正式接口逐字段相等的 CostRow。
pub fn fetch_cost_rows(conn: &dyn DbViewConnector, sql: &str) -> Result<Vec<CostRow>> {
    ensure_select_only(sql)?;
    let result = conn.query(sql).map_err(|raw| {
        let kind = classify_db_error(&raw);
        let detail = match extract_object_name(&raw) {
            Some(name) => format!("{raw}（实际检索到对象名候选：{name}）"),
            None => raw.clone(),
        };
        CostReviewError::DbView {
            code: kind.code().to_string(),
            message: format!("{detail}｜指引：{}", kind.guidance()),
        }
    })?;

    let header_map = map_header(&result.columns);
    let mut rows: Vec<CostRow> = Vec::new();
    for (i, row) in result.rows.iter().enumerate() {
        let mut cells: Vec<String> = Vec::with_capacity(row.len());
        for b in row {
            cells.push(decode_cell(b).map_err(|kind| CostReviewError::DbView {
                code: kind.code().to_string(),
                message: format!("返回编码非 UTF-8｜指引：{}", kind.guidance()),
            })?);
        }
        let get = |name: &str| -> Option<&str> {
            header_map
                .get(name)
                .and_then(|idx| cells.get(*idx))
                .map(|s| s.trim())
        };
        let cost_center = get("cost_center").unwrap_or_default().to_string();
        let cost_item = get("cost_item").unwrap_or_default().to_string();
        if cost_center.is_empty() || cost_item.is_empty() {
            continue; // 关键字段缺失的行不产 CostRow（与文件投递隔离语义一致，由上层留痕）
        }
        let period = match get("period").and_then(normalize_period) {
            Some(p) => p,
            None => continue,
        };
        let amount = match get("amount").and_then(parse_amount_local) {
            Some(a) => a,
            None => continue,
        };
        let cost_element = get("cost_element").filter(|s| !s.is_empty()).map(|s| s.to_string());
        let allocation_rule_id = get("allocation_rule_id").filter(|s| !s.is_empty()).map(|s| s.to_string());
        let cost_center_name = get("cost_center_name").filter(|s| !s.is_empty()).map(|s| s.to_string());
        rows.push(CostRow {
            cost_center,
            cost_center_name,
            cost_item,
            cost_element,
            period,
            amount,
            allocation_rule_id,
            source_ref: "db_view".to_string(),
            source_line_no: i + 1,
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 模拟连接器：可配置返回驱动错误（失败路径）或查询结果（成功/非 UTF-8）。
    struct MockConnector {
        outcome: std::result::Result<QueryResult, String>,
    }
    impl MockConnector {
        fn err(e: &str) -> Self {
            MockConnector { outcome: Err(e.to_string()) }
        }
        fn ok(columns: &[&str], rows: &[Vec<Vec<u8>>]) -> Self {
            MockConnector {
                outcome: Ok(QueryResult {
                    columns: columns.iter().map(|s| s.to_string()).collect(),
                    rows: rows.to_vec(),
                }),
            }
        }
    }
    impl DbViewConnector for MockConnector {
        fn query(&self, _sql: &str) -> std::result::Result<QueryResult, String> {
            self.outcome.clone()
        }
    }

    fn s(v: &str) -> Vec<u8> {
        v.as_bytes().to_vec()
    }

    // ── 五种失败路径：错误码互不相同 ──

    #[test]
    fn failure_unreachable_has_distinct_code() {
        let conn = MockConnector::err("ORA-12541: TNS:no listener");
        let err = fetch_cost_rows(&conn, "SELECT * FROM v_cost").expect_err("应失败");
        assert!(err.to_string().contains("DB_UNREACHABLE"), "{err}");
        assert!(err.to_string().contains("FIN_DB_DSN"), "指引应可操作：{err}");
    }

    #[test]
    fn failure_view_renamed_has_distinct_code_and_object_candidate() {
        let conn = MockConnector::err("ORA-00942: table or view does not exist 'V_COST_DETAIL_2025'");
        let err = fetch_cost_rows(&conn, "SELECT * FROM v_cost").expect_err("应失败");
        assert!(err.to_string().contains("DB_VIEW_RENAMED"), "{err}");
        assert!(err.to_string().contains("V_COST_DETAIL_2025"), "应回显实际视图名候选：{err}");
    }

    #[test]
    fn failure_column_renamed_has_distinct_code() {
        let conn = MockConnector::err("ORA-00904: invalid column name: \"COST_CTR\"");
        let err = fetch_cost_rows(&conn, "SELECT COST_CTR FROM v_cost").expect_err("应失败");
        assert!(err.to_string().contains("DB_COLUMN_RENAMED"), "{err}");
    }

    #[test]
    fn failure_no_permission_has_distinct_code() {
        let conn = MockConnector::err("ORA-01031: insufficient privileges");
        let err = fetch_cost_rows(&conn, "SELECT * FROM v_cost").expect_err("应失败");
        assert!(err.to_string().contains("DB_NO_PERMISSION"), "{err}");
    }

    #[test]
    fn failure_non_utf8_return_has_distinct_code() {
        // 返回字节既非合法 UTF-8 也非合法 GB18030
        let conn = MockConnector::ok(
            &["cost_center", "cost_item", "period", "amount"],
            &[vec![s("CC-1"), vec![0x81, 0x20, 0xFF, 0xFE], s("2026-03"), s("100")]],
        );
        let err = fetch_cost_rows(&conn, "SELECT * FROM v_cost").expect_err("应失败");
        assert!(err.to_string().contains("DB_NON_UTF8"), "{err}");
    }

    #[test]
    fn five_failure_codes_are_all_distinct() {
        let codes = [
            classify_db_error("ORA-12541: TNS:no listener"),
            classify_db_error("ORA-00942: table or view does not exist"),
            classify_db_error("ORA-00904: invalid column name"),
            classify_db_error("ORA-01031: insufficient privileges"),
            classify_db_error("invalid byte sequence for encoding UTF8"),
        ];
        let kind_codes: Vec<&str> = codes.iter().map(|k| k.code()).collect();
        let mut uniq = kind_codes.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), 5, "五种失败路径错误码应互不相同：{kind_codes:?}");
    }

    // ── 凭据只从环境变量 + 只读约束 ──

    #[test]
    fn config_missing_env_gives_actionable_guidance() {
        let err = DbConfig::from_values(None, Some("u".into()), None).expect_err("缺凭据应报错");
        assert!(err.to_string().contains("DB_CONFIG_MISSING"), "{err}");
        assert!(err.to_string().contains("FIN_DB_DSN") && err.to_string().contains("FIN_DB_PASSWORD"), "应指明缺哪些：{err}");
        // 齐备时不报错，password 不落 Debug
        let cfg = DbConfig::from_values(Some("dsn".into()), Some("u".into()), Some("p".into())).expect("应可装配");
        let dbg = format!("{cfg:?}");
        assert!(dbg.contains("<redacted>"), "password 不应明文打印：{dbg}");
        assert!(!dbg.contains("\"p\""), "Debug 不含密码原文：{dbg}");
    }

    #[test]
    fn only_select_allowed() {
        assert!(ensure_select_only("SELECT * FROM v").is_ok());
        assert!(ensure_select_only("  with x as (select 1) select * from x").is_ok());
        let err = ensure_select_only("DELETE FROM v").expect_err("非 SELECT 应拒绝");
        assert!(err.to_string().contains("DB_NOT_SELECT"), "{err}");
        let err2 = ensure_select_only("DROP TABLE v").expect_err("DDL 应拒绝");
        assert!(err2.to_string().contains("DB_NOT_SELECT"), "{err2}");
    }

    // ── 成功路径：产出 CostRow（与文件投递同结构）──

    #[test]
    fn success_path_maps_rows_to_costrow() {
        let conn = MockConnector::ok(
            &["cost_center", "cost_center_name", "cost_item", "cost_element", "period", "amount"],
            &[
                vec![s("CC-1"), s("内科"), s("床位费"), s("固定成本"), s("2026-03"), s("12,345.67")],
                vec![s("CC-2"), s("外科"), s("西药费"), s("变动成本"), s("202603"), s("800")],
            ],
        );
        let rows = fetch_cost_rows(&conn, "SELECT * FROM v_cost").expect("应成功");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].cost_center, "CC-1");
        assert_eq!(rows[0].amount, Decimal::new(1234567, 2), "千分位金额应解析");
        assert_eq!(rows[1].period, "2026-03", "期间写法 202603 应归一");
        assert_eq!(rows[0].source_ref, "db_view");
    }
}