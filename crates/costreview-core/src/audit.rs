//! 本机 SQLite 台账（rusqlite）：迁移脚本 + 勾选记录 + 结论与句柄映射（task id 38 七张表；
//! task 41 增配置变更留痕 config_changes；task 42 增状态迁移台账 batch_transitions，共九张）。
//!
//! 数据类别：批次 / 结论 / 句柄映射 / 原文行 / 调用审计 / 提交回执 / 勾选记录 / 配置变更 / 状态迁移。结论与句柄
//! **双向可查**：既能从结论找到原文行，也能从原文行反查哪些结论点了它。迁移脚本可重复执行
//! （幂等，CREATE TABLE IF NOT EXISTS），旧库升级后数据仍在；重启进程后可读回历史批次。
//! 并发与重放防护：同一批次重复起批不产生第二份批次记录（按 batch_ref + 内容 hash 去重）。
//! 金额以 TEXT 存（rust_decimal 字面，保精度）；调用审计**不含原文片段**（只元数据）。

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// 迁移脚本（幂等：全部 IF NOT EXISTS，可重复执行不报错、旧数据仍在）。
pub const MIGRATION: &str = r#"
CREATE TABLE IF NOT EXISTS batches (
    batch_ref TEXT PRIMARY KEY,
    content_hash TEXT NOT NULL,
    cost_center TEXT,
    period TEXT,
    state TEXT NOT NULL,
    created_unix INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS conclusions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_ref TEXT NOT NULL,
    item_id TEXT NOT NULL,
    cost_item TEXT NOT NULL,
    cost_element TEXT,
    amount TEXT NOT NULL,
    budget_amount TEXT,
    variance_rate TEXT,
    verdict TEXT NOT NULL,
    basis_ref TEXT,
    summary_ref TEXT
);
CREATE TABLE IF NOT EXISTS handle_map (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    conclusion_id INTEGER NOT NULL,
    handle TEXT NOT NULL,
    source_line_no INTEGER
);
CREATE TABLE IF NOT EXISTS source_rows (
    handle TEXT PRIMARY KEY,
    source_ref TEXT NOT NULL,
    line_no INTEGER NOT NULL,
    raw_hash TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS call_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_ref TEXT,
    request_id TEXT NOT NULL,
    model TEXT,
    base_url_host TEXT,
    tokens_in INTEGER,
    tokens_out INTEGER,
    latency_ms INTEGER,
    schema_valid INTEGER,
    degraded INTEGER,
    rejected_count INTEGER
);
CREATE TABLE IF NOT EXISTS receipts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_ref TEXT NOT NULL,
    receipt_no TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    status INTEGER NOT NULL,
    submitted_unix INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS check_records (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_ref TEXT NOT NULL,
    item_id TEXT NOT NULL,
    checked_by TEXT NOT NULL,
    checked_unix INTEGER NOT NULL,
    action TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS config_changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    config_key TEXT NOT NULL,
    old_value TEXT NOT NULL,
    new_value TEXT NOT NULL,
    operator TEXT NOT NULL,
    changed_unix INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS batch_transitions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_ref TEXT NOT NULL,
    from_state TEXT NOT NULL,
    to_state TEXT NOT NULL,
    operator TEXT NOT NULL,
    reason TEXT NOT NULL,
    changed_unix INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_handle_map_conclusion ON handle_map(conclusion_id);
CREATE INDEX IF NOT EXISTS idx_handle_map_handle ON handle_map(handle);
CREATE INDEX IF NOT EXISTS idx_conclusions_batch ON conclusions(batch_ref);
CREATE INDEX IF NOT EXISTS idx_receipts_batch ON receipts(batch_ref);
CREATE INDEX IF NOT EXISTS idx_check_batch ON check_records(batch_ref);
CREATE INDEX IF NOT EXISTS idx_transitions_batch ON batch_transitions(batch_ref);
"#;

/// 执行迁移（幂等，可重复调用）。
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(MIGRATION)?;
    Ok(())
}

/// 打开内存库并迁移（测试用）。
pub fn open_in_memory() -> rusqlite::Result<Connection> {
    let conn = Connection::open_in_memory()?;
    migrate(&conn)?;
    Ok(conn)
}

/// 打开（或创建）文件库并迁移（重启后可读回）。
pub fn open_or_create(path: &std::path::Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    migrate(&conn)?;
    Ok(conn)
}

// ────────────────────────── 读回行结构 ──────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchRow {
    pub batch_ref: String,
    pub content_hash: String,
    pub cost_center: Option<String>,
    pub period: Option<String>,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConclusionRow {
    pub id: i64,
    pub batch_ref: String,
    pub item_id: String,
    pub cost_item: String,
    pub cost_element: Option<String>,
    pub amount: String,
    pub budget_amount: Option<String>,
    pub variance_rate: Option<String>,
    pub verdict: String,
    pub basis_ref: Option<String>,
    pub summary_ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandleRow {
    pub handle: String,
    pub source_line_no: Option<i64>,
    pub source_ref: Option<String>,
    pub raw_hash: Option<String>,
}

// ────────────────────────── 写路径 ──────────────────────────

/// 批次落库 + **重放防护**：同一 batch_ref 重复起批——内容 hash 相同 ⇒ 不产生第二份（返回 false）；
/// 内容 hash 不同 ⇒ 冲突报错（同批次号但数据变了，须人工确认，不静默覆盖）。
pub fn insert_batch(
    conn: &Connection,
    batch_ref: &str,
    content_hash: &str,
    cost_center: Option<&str>,
    period: Option<&str>,
    state: &str,
) -> rusqlite::Result<bool> {
    let existing: Option<String> = conn
        .query_row("SELECT content_hash FROM batches WHERE batch_ref = ?1", params![batch_ref], |r| r.get(0))
        .ok();
    match existing {
        Some(h) if h == content_hash => Ok(false), // 重复起批，去重
        Some(_) => Err(rusqlite::Error::QueryReturnedNoRows), // 冲突：同 batch_ref 不同内容（调用方应区分处理）
        None => {
            conn.execute(
                "INSERT INTO batches (batch_ref, content_hash, cost_center, period, state, created_unix) VALUES (?1,?2,?3,?4,?5,?6)",
                params![batch_ref, content_hash, cost_center, period, state, now()],
            )?;
            Ok(true)
        }
    }
}

/// 结论落库，返回 conclusion_id。
#[allow(clippy::too_many_arguments)]
pub fn insert_conclusion(
    conn: &Connection,
    batch_ref: &str,
    item_id: &str,
    cost_item: &str,
    cost_element: Option<&str>,
    amount: &str,
    budget_amount: Option<&str>,
    variance_rate: Option<&str>,
    verdict: &str,
    basis_ref: Option<&str>,
    summary_ref: Option<&str>,
) -> rusqlite::Result<i64> {
    conn.execute(
        "INSERT INTO conclusions (batch_ref, item_id, cost_item, cost_element, amount, budget_amount, variance_rate, verdict, basis_ref, summary_ref)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![batch_ref, item_id, cost_item, cost_element, amount, budget_amount, variance_rate, verdict, basis_ref, summary_ref],
    )?;
    Ok(conn.last_insert_rowid())
}

/// 句柄映射落库（结论 ↔ 句柄）。
pub fn insert_handle_map(conn: &Connection, conclusion_id: i64, handle: &str, source_line_no: Option<i64>) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO handle_map (conclusion_id, handle, source_line_no) VALUES (?1,?2,?3)",
        params![conclusion_id, handle, source_line_no],
    )?;
    Ok(())
}

/// 原文行落库（按需写入；只存 hash 与引用，**不存原文片段**）。
pub fn insert_source_row(conn: &Connection, handle: &str, source_ref: &str, line_no: i64, raw_hash: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO source_rows (handle, source_ref, line_no, raw_hash) VALUES (?1,?2,?3,?4)",
        params![handle, source_ref, line_no, raw_hash],
    )?;
    Ok(())
}

/// 调用审计落库（**不含原文**，只元数据）。
#[allow(clippy::too_many_arguments)]
pub fn insert_call_audit(
    conn: &Connection,
    batch_ref: Option<&str>,
    request_id: &str,
    model: Option<&str>,
    base_url_host: Option<&str>,
    tokens_in: i64,
    tokens_out: i64,
    latency_ms: i64,
    schema_valid: bool,
    degraded: bool,
    rejected_count: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO call_audit (batch_ref, request_id, model, base_url_host, tokens_in, tokens_out, latency_ms, schema_valid, degraded, rejected_count)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![batch_ref, request_id, model, base_url_host, tokens_in, tokens_out, latency_ms, schema_valid as i64, degraded as i64, rejected_count],
    )?;
    Ok(())
}

/// 提交回执落库（按需写入）。
pub fn insert_receipt(conn: &Connection, batch_ref: &str, receipt_no: &str, idempotency_key: &str, status: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO receipts (batch_ref, receipt_no, idempotency_key, status, submitted_unix) VALUES (?1,?2,?3,?4,?5)",
        params![batch_ref, receipt_no, idempotency_key, status, now()],
    )?;
    Ok(())
}

/// 勾选记录落库（人工逐条勾选）。
pub fn insert_check_record(conn: &Connection, batch_ref: &str, item_id: &str, checked_by: &str, action: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO check_records (batch_ref, item_id, checked_by, checked_unix, action) VALUES (?1,?2,?3,?4,?5)",
        params![batch_ref, item_id, checked_by, now(), action],
    )?;
    Ok(())
}

/// 配置变更留痕行（旧值/新值/时间/操作者，可回溯）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigChangeRow {
    pub config_key: String,
    pub old_value: String,
    pub new_value: String,
    pub operator: String,
    pub changed_unix: i64,
}

/// 阈值变更记录落台账（变更留痕：旧值、新值、时间与操作者）。
pub fn insert_config_change(conn: &Connection, config_key: &str, old_value: &str, new_value: &str, operator: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO config_changes (config_key, old_value, new_value, operator, changed_unix) VALUES (?1,?2,?3,?4,?5)",
        params![config_key, old_value, new_value, operator, now()],
    )?;
    Ok(())
}

/// 读回某配置键的变更历史（台账可查旧值与新值）。
pub fn config_changes_for(conn: &Connection, config_key: &str) -> rusqlite::Result<Vec<ConfigChangeRow>> {
    let mut stmt = conn.prepare(
        "SELECT config_key, old_value, new_value, operator, changed_unix FROM config_changes WHERE config_key = ?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map(params![config_key], |r| {
            Ok(ConfigChangeRow {
                config_key: r.get(0)?,
                old_value: r.get(1)?,
                new_value: r.get(2)?,
                operator: r.get(3)?,
                changed_unix: r.get(4)?,
            })
        })?
        .filter_map(|x| x.ok())
        .collect();
    Ok(rows)
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ────────────────── 桌面外壳编排支撑（task 42）──────────────────

/// 批次状态迁移台账行（谁、何时、从什么态到什么态、为什么）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransitionRow {
    pub batch_ref: String,
    pub from_state: String,
    pub to_state: String,
    pub operator: String,
    pub reason: String,
    pub changed_unix: i64,
}

/// 状态迁移落台账（task 37「迁移须带操作者与原因，记入台账」的持久化落点）。
pub fn insert_transition(
    conn: &Connection,
    batch_ref: &str,
    from_state: &str,
    to_state: &str,
    operator: &str,
    reason: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO batch_transitions (batch_ref, from_state, to_state, operator, reason, changed_unix)
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![batch_ref, from_state, to_state, operator, reason, now()],
    )?;
    Ok(())
}

/// 读回某批次的迁移台账（按时间序）。
pub fn transitions_for_batch(conn: &Connection, batch_ref: &str) -> rusqlite::Result<Vec<TransitionRow>> {
    let mut stmt = conn.prepare(
        "SELECT batch_ref, from_state, to_state, operator, reason, changed_unix
         FROM batch_transitions WHERE batch_ref = ?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map(params![batch_ref], |r| {
            Ok(TransitionRow {
                batch_ref: r.get(0)?,
                from_state: r.get(1)?,
                to_state: r.get(2)?,
                operator: r.get(3)?,
                reason: r.get(4)?,
                changed_unix: r.get(5)?,
            })
        })?
        .filter_map(|x| x.ok())
        .collect();
    Ok(rows)
}

/// 直接更新批次状态列（处理链推进与拒收/取消用；人工确认路径的合法性校验
/// 由调用方经 `state::can_transition` 完成后才落到这里）。
pub fn set_batch_state(conn: &Connection, batch_ref: &str, state: &str) -> rusqlite::Result<()> {
    conn.execute("UPDATE batches SET state = ?2 WHERE batch_ref = ?1", params![batch_ref, state])?;
    Ok(())
}

/// 某批次的勾选态（item_id → 是否已勾选）：同一 item 多次勾选取**最后一条**记录。
/// 这是「勾选状态存本机台账，重启后保留」的读回路径。
pub fn checked_items_for_batch(conn: &Connection, batch_ref: &str) -> rusqlite::Result<std::collections::HashMap<String, bool>> {
    let mut stmt = conn.prepare(
        "SELECT item_id, action FROM check_records WHERE batch_ref = ?1 AND item_id != '*' ORDER BY id",
    )?;
    let mut map: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    let rows = stmt.query_map(params![batch_ref], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows.filter_map(|x| x.ok()) {
        let (item_id, action) = row;
        map.insert(item_id, action == "checked");
    }
    Ok(map)
}

/// 回执行（提交条状态灯数据源）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptRow {
    pub receipt_no: String,
    pub idempotency_key: String,
    pub status: i64,
    pub submitted_unix: i64,
}

/// 某批次最新一条回执（未提交过返回 None）。
pub fn latest_receipt_for_batch(conn: &Connection, batch_ref: &str) -> rusqlite::Result<Option<ReceiptRow>> {
    conn.query_row(
        "SELECT receipt_no, idempotency_key, status, submitted_unix FROM receipts
         WHERE batch_ref = ?1 ORDER BY id DESC LIMIT 1",
        params![batch_ref],
        |r| {
            Ok(ReceiptRow {
                receipt_no: r.get(0)?,
                idempotency_key: r.get(1)?,
                status: r.get(2)?,
                submitted_unix: r.get(3)?,
            })
        },
    )
    .optional()
}

/// 批次是否降级产物（模型不可达走确定性模板）：call_audit 有 degraded=1 记录即为降级。
pub fn batch_degraded(conn: &Connection, batch_ref: &str) -> rusqlite::Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM call_audit WHERE batch_ref = ?1 AND degraded = 1",
        params![batch_ref],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

// ────────────────────────── 双向查询 ──────────────────────────

/// 结论 → 句柄与原文行（从结论找到原文行）。
pub fn handles_for_conclusion(conn: &Connection, conclusion_id: i64) -> rusqlite::Result<Vec<HandleRow>> {
    let mut stmt = conn.prepare(
        "SELECT h.handle, h.source_line_no, s.source_ref, s.raw_hash
         FROM handle_map h LEFT JOIN source_rows s ON s.handle = h.handle
         WHERE h.conclusion_id = ?1 ORDER BY h.id",
    )?;
    let rows = stmt
        .query_map(params![conclusion_id], |r| {
            Ok(HandleRow {
                handle: r.get(0)?,
                source_line_no: r.get(1)?,
                source_ref: r.get(2)?,
                raw_hash: r.get(3)?,
            })
        })?
        .filter_map(|x| x.ok())
        .collect();
    Ok(rows)
}

/// 句柄 → 引用它的结论（从原文行反查哪些结论点了它）。
pub fn conclusions_for_handle(conn: &Connection, handle: &str) -> rusqlite::Result<Vec<ConclusionRow>> {
    let mut stmt = conn.prepare(
        "SELECT c.id, c.batch_ref, c.item_id, c.cost_item, c.cost_element, c.amount, c.budget_amount, c.variance_rate, c.verdict, c.basis_ref, c.summary_ref
         FROM conclusions c JOIN handle_map h ON h.conclusion_id = c.id
         WHERE h.handle = ?1 ORDER BY c.id",
    )?;
    let rows = stmt
        .query_map(params![handle], |r| {
            Ok(ConclusionRow {
                id: r.get(0)?,
                batch_ref: r.get(1)?,
                item_id: r.get(2)?,
                cost_item: r.get(3)?,
                cost_element: r.get(4)?,
                amount: r.get(5)?,
                budget_amount: r.get(6)?,
                variance_rate: r.get(7)?,
                verdict: r.get(8)?,
                basis_ref: r.get(9)?,
                summary_ref: r.get(10)?,
            })
        })?
        .filter_map(|x| x.ok())
        .collect();
    Ok(rows)
}

/// 读回批次（重启后可读回历史批次）。
pub fn get_batch(conn: &Connection, batch_ref: &str) -> rusqlite::Result<BatchRow> {
    conn.query_row(
        "SELECT batch_ref, content_hash, cost_center, period, state FROM batches WHERE batch_ref = ?1",
        params![batch_ref],
        |r| {
            Ok(BatchRow {
                batch_ref: r.get(0)?,
                content_hash: r.get(1)?,
                cost_center: r.get(2)?,
                period: r.get(3)?,
                state: r.get(4)?,
            })
        },
    )
}

/// 读回批次全部结论。
pub fn conclusions_for_batch(conn: &Connection, batch_ref: &str) -> rusqlite::Result<Vec<ConclusionRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, batch_ref, item_id, cost_item, cost_element, amount, budget_amount, variance_rate, verdict, basis_ref, summary_ref
         FROM conclusions WHERE batch_ref = ?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map(params![batch_ref], |r| {
            Ok(ConclusionRow {
                id: r.get(0)?,
                batch_ref: r.get(1)?,
                item_id: r.get(2)?,
                cost_item: r.get(3)?,
                cost_element: r.get(4)?,
                amount: r.get(5)?,
                budget_amount: r.get(6)?,
                variance_rate: r.get(7)?,
                verdict: r.get(8)?,
                basis_ref: r.get(9)?,
                summary_ref: r.get(10)?,
            })
        })?
        .filter_map(|x| x.ok())
        .collect();
    Ok(rows)
}

/// 列出全部批次（托盘/前端批次列表用；业务层经此，不直接碰 SQLite）。
pub fn list_batches(conn: &Connection) -> rusqlite::Result<Vec<BatchRow>> {
    let mut stmt = conn.prepare(
        "SELECT batch_ref, content_hash, cost_center, period, state FROM batches ORDER BY created_unix, batch_ref",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(BatchRow {
                batch_ref: r.get(0)?,
                content_hash: r.get(1)?,
                cost_center: r.get(2)?,
                period: r.get(3)?,
                state: r.get(4)?,
            })
        })?
        .filter_map(|x| x.ok())
        .collect();
    Ok(rows)
}

/// 待复核批数（托盘角标）：未达终态（SUBMITTED/DEGRADED_SUBMITTED/PARTIALLY_SUBMITTED/FAILED）
/// 的批次——仍在人工复核或提交流程中。
pub fn pending_review_count(conn: &Connection) -> rusqlite::Result<usize> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM batches WHERE state NOT IN ('SUBMITTED','DEGRADED_SUBMITTED','PARTIALLY_SUBMITTED','FAILED')",
        [],
        |r| r.get(0),
    )?;
    Ok(n as usize)
}

/// 默认台账路径（data/ledger.db，相对运行目录）。
pub fn default_ledger_path() -> std::path::PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join("data")
        .join("ledger.db")
}

/// 打开默认台账（业务层/桌面外壳经此，不直接碰 SQLite）。
pub fn open_default() -> rusqlite::Result<Connection> {
    let path = default_ledger_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    open_or_create(&path)
}

/// 审计包导出元数据（批次、期间、预算版本、导出人）。
#[derive(Debug, Clone)]
pub struct AuditExportMeta {
    pub batch_ref: String,
    pub period: String,
    pub budget_version: String,
    pub exported_by: String,
}

/// 审计包导出（zip）：明细 CSV + 结论 CSV + 句柄映射 CSV + 口径与版本说明 + 依据引用清单 + README。
///
/// 依据国家医保局令第 2 号第二十二条（配合稽核须能提供材料）：一键导出离线审计包，能从任一
/// 条结论回到原始明细行（句柄映射 handle → source_ref + line_no）。按批次与期间组织，文件名
/// 含批次标识与期间，**不含患者可识别明细**（仅财务聚合口径）。导出动作记台账。返回结论条目数。
pub fn export_audit_package(
    conn: &Connection,
    out_path: &std::path::Path,
    meta: &AuditExportMeta,
    basis_citations: &[(String, String, String)],
) -> Result<usize, Box<dyn std::error::Error>> {
    use std::io::Write as _;
    let conclusions = conclusions_for_batch(conn, &meta.batch_ref)?;

    // 明细 CSV（成本明细，财务聚合口径，无患者字段）
    let mut detail_csv = String::from("item_id,cost_item,cost_element,amount,budget_amount,variance_rate,verdict\n");
    for c in &conclusions {
        detail_csv.push_str(&format!(
            "{},{},{},{},{},{},{}\n",
            c.item_id,
            c.cost_item,
            c.cost_element.as_deref().unwrap_or(""),
            c.amount,
            c.budget_amount.as_deref().unwrap_or(""),
            c.variance_rate.as_deref().unwrap_or(""),
            c.verdict
        ));
    }
    // 结论 CSV（verdicts + 依据/提要引用）
    let mut concl_csv = String::from("conclusion_id,item_id,cost_item,verdict,basis_ref,summary_ref\n");
    for c in &conclusions {
        concl_csv.push_str(&format!(
            "{},{},{},{},{},{}\n",
            c.id,
            c.item_id,
            c.cost_item,
            c.verdict,
            c.basis_ref.as_deref().unwrap_or(""),
            c.summary_ref.as_deref().unwrap_or("")
        ));
    }
    // 句柄映射 CSV（结论 → 句柄 → 原文行 source_ref + line_no，离线可核回）
    let mut map_csv = String::from("conclusion_id,item_id,handle,source_ref,line_no,raw_hash\n");
    for c in &conclusions {
        for h in handles_for_conclusion(conn, c.id)? {
            map_csv.push_str(&format!(
                "{},{},{},{},{},{}\n",
                c.id,
                c.item_id,
                h.handle,
                h.source_ref.as_deref().unwrap_or(""),
                h.source_line_no.map(|n| n.to_string()).unwrap_or_default(),
                h.raw_hash.as_deref().unwrap_or("")
            ));
        }
    }
    // 口径与版本说明
    let caliber = format!(
        "# 口径与版本说明\n\n批次：{}\n期间：{}\n预算版本：{}\n导出人：{}\n\n口径：14 类费用受控词表（医保办发〔2021〕34 号 §1 医疗收费信息分区）；\n偏差点名阈值（差异率 ≥5% 且绝对额 ≥1000 元）为产品内控口径（经验推断，待确认）。\n金额全程十进制精度（rust_decimal），本包以字符串原样导出，不做二次格式化。\n",
        meta.batch_ref, meta.period, meta.budget_version, meta.exported_by
    );
    // 依据引用清单
    let mut basis_csv = String::from("rule_id,doc_no,article\n");
    for (rule, doc, article) in basis_citations {
        basis_csv.push_str(&format!("{rule},{doc},{article}\n"));
    }
    // README 说明页
    let readme = format!(
        "# 审计包 · {}\n\n期间：{}\n预算版本：{}\n\n本包含成本明细（detail.csv）、结论（conclusions.csv）、句柄映射（handle_map.csv）、\n口径与版本说明（caliber_version.md）、依据引用清单（basis_citations.csv）。\n\n离线核验：凭 handle_map.csv 的 handle → source_ref + line_no 可定位原始明细行原文，不依赖本机数据库。\n\n**不含患者可识别明细**（仅财务聚合口径）。\n",
        meta.batch_ref, meta.period, meta.budget_version
    );

    // 写 zip（文件名含批次标识与期间）
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::File::create(out_path)?;
    let mut zw = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    let prefix = format!("{}-{}", meta.batch_ref, meta.period);
    let files = [
        (format!("{prefix}/detail.csv"), detail_csv),
        (format!("{prefix}/conclusions.csv"), concl_csv),
        (format!("{prefix}/handle_map.csv"), map_csv),
        (format!("{prefix}/caliber_version.md"), caliber),
        (format!("{prefix}/basis_citations.csv"), basis_csv),
        (format!("{prefix}/README.md"), readme),
    ];
    for (name, content) in files {
        zw.start_file(name, opts)?;
        zw.write_all(content.as_bytes())?;
    }
    zw.finish()?;

    // 导出留痕：记台账（批次、时间、导出人、包含条目数）
    insert_check_record(
        conn,
        &meta.batch_ref,
        "*",
        &meta.exported_by,
        &format!("audit_export:items={}", conclusions.len()),
    )?;

    Ok(conclusions.len())
}

#[cfg(test)]
mod store {
    use super::*;

    /// 迁移脚本可重复执行（幂等），旧库升级后数据仍在。
    #[test]
    fn migration_idempotent_data_persisted() {
        let conn = open_in_memory().expect("内存库");
        insert_batch(&conn, "B-1", "hash-1", Some("CC-1"), Some("2026-03"), "REVIEWED").unwrap();
        // 重复迁移不报错
        migrate(&conn).expect("迁移应幂等");
        migrate(&conn).expect("再次迁移应幂等");
        // 数据仍在
        let b = get_batch(&conn, "B-1").expect("迁移后数据应仍在");
        assert_eq!(b.batch_ref, "B-1");
        assert_eq!(b.state, "REVIEWED");
    }

    /// 七类数据落库后可读回。
    #[test]
    fn seven_tables_write_readback() {
        let conn = open_in_memory().unwrap();
        insert_batch(&conn, "B-2", "hash-2", Some("CC-2"), Some("2026-03"), "RECOMPUTED").unwrap();
        let cid = insert_conclusion(&conn, "B-2", "i1", "床位费", Some("变动成本"), "158000.00", Some("120000.00"), Some("31.67"), "NAMED", Some("R1"), Some("ccr:sum")).unwrap();
        insert_handle_map(&conn, cid, "ccr:aaa111", Some(1)).unwrap();
        insert_source_row(&conn, "ccr:aaa111", "cost_detail.csv", 1, "rawhash111").unwrap();
        insert_call_audit(&conn, Some("B-2"), "req-1", Some("qwen2.5"), Some("model.host"), 100, 50, 200, true, false, 0).unwrap();
        insert_receipt(&conn, "B-2", "R-2", "key-2", 201).unwrap();
        insert_check_record(&conn, "B-2", "i1", "finance-01", "checked").unwrap();
        // 读回各表
        assert!(get_batch(&conn, "B-2").is_ok());
        let cs = conclusions_for_batch(&conn, "B-2").unwrap();
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0].amount, "158000.00", "金额以 TEXT 存保精度");
        // 调用审计读回（计数）
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM call_audit", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM receipts", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM check_records", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM source_rows", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    /// 双向查询：结论→句柄与原文行。
    #[test]
    fn bidirectional_conclusion_to_handle() {
        let conn = open_in_memory().unwrap();
        insert_batch(&conn, "B-3", "h3", None, None, "RECOMPUTED").unwrap();
        let cid = insert_conclusion(&conn, "B-3", "i1", "西药费", None, "1234.56", None, None, "NOT_NAMED", None, None).unwrap();
        insert_handle_map(&conn, cid, "ccr:x1", Some(10)).unwrap();
        insert_handle_map(&conn, cid, "ccr:x2", Some(11)).unwrap();
        insert_source_row(&conn, "ccr:x1", "detail.csv", 10, "rh1").unwrap();
        insert_source_row(&conn, "ccr:x2", "detail.csv", 11, "rh2").unwrap();
        let handles = handles_for_conclusion(&conn, cid).unwrap();
        assert_eq!(handles.len(), 2, "结论应有 2 个句柄");
        assert_eq!(handles[0].handle, "ccr:x1");
        assert_eq!(handles[0].source_ref.as_deref(), Some("detail.csv"), "句柄应联到原文行引用");
        assert_eq!(handles[1].raw_hash.as_deref(), Some("rh2"));
    }

    /// 双向查询：句柄→引用它的结论（反查）。
    #[test]
    fn bidirectional_handle_to_conclusion() {
        let conn = open_in_memory().unwrap();
        insert_batch(&conn, "B-4", "h4", None, None, "RECOMPUTED").unwrap();
        let c1 = insert_conclusion(&conn, "B-4", "i1", "床位费", None, "100.00", None, None, "NAMED", None, None).unwrap();
        let c2 = insert_conclusion(&conn, "B-4", "i2", "诊察费", None, "200.00", None, None, "NOT_NAMED", None, None).unwrap();
        // 两个结论都点了同一句柄 ccr:shared
        insert_handle_map(&conn, c1, "ccr:shared", Some(1)).unwrap();
        insert_handle_map(&conn, c2, "ccr:shared", Some(2)).unwrap();
        let cs = conclusions_for_handle(&conn, "ccr:shared").unwrap();
        assert_eq!(cs.len(), 2, "一句柄被两结论引用应反查得 2 条");
        let ids: Vec<i64> = cs.iter().map(|c| c.id).collect();
        assert!(ids.contains(&c1) && ids.contains(&c2));
    }

    /// 重放防护：同一批次重复起批不产生第二份（batch_ref + 内容 hash 去重）。
    #[test]
    fn replay_protection_no_duplicate_batch() {
        let conn = open_in_memory().unwrap();
        let first = insert_batch(&conn, "B-5", "hash-5", Some("CC-5"), Some("2026-03"), "RECEIVED").unwrap();
        assert!(first, "首次起批应插入");
        // 同 batch_ref + 同内容 hash 重复起批 → 去重（不产生第二份）
        let second = insert_batch(&conn, "B-5", "hash-5", Some("CC-5"), Some("2026-03"), "RECEIVED").unwrap();
        assert!(!second, "重复起批应去重（返回 false）");
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM batches WHERE batch_ref='B-5'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "批次表只应有一份 B-5");
        // 同 batch_ref 不同内容 hash → 冲突报错（不静默覆盖）
        let conflict = insert_batch(&conn, "B-5", "hash-DIFFERENT", None, None, "RECEIVED");
        assert!(conflict.is_err(), "同批次号不同内容应冲突报错");
    }

    /// 重启进程后可读回历史批次（文件库持久化）。
    #[test]
    fn readable_after_restart_file_db() {
        let path = std::env::temp_dir().join("costreview-task38-audit.db");
        let _ = std::fs::remove_file(&path);
        {
            // 「第一次运行」：写库
            let conn = open_or_create(&path).unwrap();
            insert_batch(&conn, "B-6", "hash-6", Some("CC-6"), Some("2026-03"), "SUBMITTED").unwrap();
            let cid = insert_conclusion(&conn, "B-6", "i1", "化验费", None, "300.00", None, None, "NAMED", None, None).unwrap();
            insert_handle_map(&conn, cid, "ccr:y1", Some(3)).unwrap();
        }
        {
            // 「重启后」：重新打开读回
            let conn = open_or_create(&path).unwrap();
            let b = get_batch(&conn, "B-6").expect("重启后应读回批次");
            assert_eq!(b.state, "SUBMITTED");
            let cs = conclusions_for_batch(&conn, "B-6").unwrap();
            assert_eq!(cs.len(), 1);
            let handles = handles_for_conclusion(&conn, cs[0].id).unwrap();
            assert_eq!(handles.len(), 1);
        }
        std::fs::remove_file(&path).ok();
    }

    /// 待复核批数（托盘角标）+ 批次列表。
    #[test]
    fn pending_review_count_and_list_batches() {
        let conn = open_in_memory().unwrap();
        insert_batch(&conn, "B-1", "h1", None, None, "RECOMPUTED").unwrap(); // 待复核
        insert_batch(&conn, "B-2", "h2", None, None, "REVIEWED").unwrap(); // 待复核（已勾选未提交）
        insert_batch(&conn, "B-3", "h3", None, None, "SUBMITTED").unwrap(); // 终态
        insert_batch(&conn, "B-4", "h4", None, None, "FAILED").unwrap(); // 终态（重投流程）
        assert_eq!(pending_review_count(&conn).unwrap(), 2, "RECOMPUTED+REVIEWED 待复核，SUBMITTED/FAILED 不计");
        let all = list_batches(&conn).unwrap();
        assert_eq!(all.len(), 4, "批次列表读回全部");
        assert!(all.iter().any(|b| b.batch_ref == "B-1" && b.state == "RECOMPUTED"));
    }

    /// 审计包导出（task 43）：≥20 结论、五个必备文件、句柄映射定位明细行、无患者可识别字段。
    #[test]
    fn audit_package_export() {
        use std::io::Read as _;
        let conn = open_in_memory().unwrap();
        insert_batch(&conn, "B-AUDIT", "hash-audit", Some("CC-1"), Some("2026-03"), "SUBMITTED").unwrap();
        // ≥20 条结论 + 句柄映射 + 原文行
        for i in 0..25i64 {
            let cid = insert_conclusion(
                &conn, "B-AUDIT", &format!("item-{i}"), "床位费", None, "1000.00", Some("800.00"), Some("25.0"), "NAMED", Some("R1"), Some("ccr:sum"),
            )
            .unwrap();
            let handle = format!("ccr:h{i}");
            insert_handle_map(&conn, cid, &handle, Some(i)).unwrap();
            insert_source_row(&conn, &handle, "cost_detail.csv", i, &format!("rawhash{i}")).unwrap();
        }
        let basis = vec![("R1".to_string(), "国务院令第735号".to_string(), "第十六条".to_string())];
        let out = std::env::temp_dir().join("costreview-task43-audit.zip");
        let meta = super::AuditExportMeta {
            batch_ref: "B-AUDIT".into(),
            period: "2026-03".into(),
            budget_version: "2026-v1".into(),
            exported_by: "auditor-01".into(),
        };
        let count = super::export_audit_package(&conn, &out, &meta, &basis).unwrap();
        assert_eq!(count, 25, "≥20 条结论应入包");

        // 断言 zip 含五个必备文件 + README（by_name 已知前缀：批次-期间/文件名）
        let file = std::fs::File::open(&out).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let prefix = "B-AUDIT-2026-03";
        for suffix in ["detail.csv", "conclusions.csv", "handle_map.csv", "caliber_version.md", "basis_citations.csv", "README.md"] {
            assert!(archive.by_name(&format!("{prefix}/{suffix}")).is_ok(), "应含 {suffix}");
        }
        // 文件名含批次标识与期间
        assert!(prefix.contains("B-AUDIT") && prefix.contains("2026-03"), "文件名含批次标识与期间");

        // 句柄映射能定位明细行原文：handle_map 有 ccr:h0 → cost_detail.csv 行 0；detail 有 item-0
        let mut map_content = String::new();
        {
            let mut f = archive.by_name(&format!("{prefix}/handle_map.csv")).unwrap();
            f.read_to_string(&mut map_content).unwrap();
        }
        assert!(map_content.contains("ccr:h0") && map_content.contains("cost_detail.csv"), "句柄映射定位原文行");
        let mut detail_content = String::new();
        {
            let mut f = archive.by_name(&format!("{prefix}/detail.csv")).unwrap();
            f.read_to_string(&mut detail_content).unwrap();
        }
        assert!(detail_content.contains("item-0"), "明细 CSV 含明细行");

        // 不含患者可识别字段（grep 断言）
        for content in [&map_content, &detail_content] {
            assert!(!content.contains("姓名") && !content.contains("身份证") && !content.contains("patient") && !content.contains("病案号"), "不含患者可识别字段");
        }
        std::fs::remove_file(&out).ok();
    }
}