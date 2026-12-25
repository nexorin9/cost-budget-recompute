//! 桌面外壳编排层（task id 42）：起批处理 / 四区详情 / 证据回查 / 提交 / 取消 / 导出 / 配置。
//!
//! 职责边界：本模块**不新增业务规则**——判定与聚合委托 `slice` / `aggregate` / `recompute`，
//! 持久化委托 `audit`（业务层不直接碰 SQLite 的约定在命令层同样成立：src-tauri 命令只调本模块），
//! 提交协议委托 `submit`（真实 reqwest 出站 + 凭据环境变量；测试可注入 `MockTransport`）。
//!
//! 主路径（与运维 CLI `python -m costreview.cli run` 同口径，产物布局一致）：
//! `cost-inbox/` 归组落地（RECEIVED）→ 路由（ROUTED）→ 聚合视图与偏差候选（COMPRESSED）
//! → 复算一致性闸门（RECOMPUTED / 拒收 FAILED）→ 人工逐条勾选（REVIEWED）→ 幂等提交
//! （SUBMITTED / DEGRADED_SUBMITTED / PARTIALLY_SUBMITTED / FAILED）。每次状态迁移记
//! `batch_transitions` 台账（操作者 + 原因），模型永不推进状态（task 37 约定）。
//!
//! 证据回查不落原文：台账 `source_rows` 只存 hash 与引用（task 38 约定「不存原文片段」），
//! `get_evidence` 按批次 manifest 定位原始明细文件、用内核同一解析路径重取原文行并做
//! 内容 hash 校验——文件被替换或行被去重隔离时给可读错误，对应条目禁止勾选（硬闸门语义）。

use crate::ccr::CcrStore as _;
use crate::{aggregate, audit, budget, ccr, inbox, recompute, runtime_config, slice, state, submit};
use rust_decimal::Decimal;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// 应用根路径集合（开发态 = 产品根；安装态 = 安装目录，由外壳在启动时解析并设工作目录）。
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub root: PathBuf,
    /// 本机台账 data/ledger.db。
    pub ledger: PathBuf,
    /// 投递目录 cost-inbox/。
    pub inbox: PathBuf,
    /// 批次工作区 data/batches/<batch_ref>/（out/ reports/ manifest.json）。
    pub batches: PathBuf,
    /// 运行期配置 config/runtime.json（阈值热更新，task 41）。
    pub config: PathBuf,
    /// 导出产物目录 out/。
    pub out: PathBuf,
}

impl AppPaths {
    pub fn from_root(root: PathBuf) -> Self {
        Self {
            ledger: root.join("data").join("ledger.db"),
            inbox: root.join("cost-inbox"),
            batches: root.join("data").join("batches"),
            config: root.join("config").join("runtime.json"),
            out: root.join("out"),
            root,
        }
    }
}

/// 打开（或创建）本机台账：先保证 data/ 父目录存在（安装态首启时目录尚不存在），
/// 再走 audit::open_or_create 幂等迁移。外壳命令与本模块统一经此，不直接碰 SQLite 路径。
pub fn open_ledger(paths: &AppPaths) -> Result<Connection, String> {
    if let Some(parent) = paths.ledger.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_err("创建台账目录失败", e))?;
    }
    audit::open_or_create(&paths.ledger).map_err(|e| io_err("打开台账失败", e))
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn io_err(action: &str, e: impl std::fmt::Display) -> String {
    format!("{action}：{e}")
}

// ────────────────────────── 起批处理（cost-inbox → 台账 + 产物）──────────────────────────

/// 一个批次的处理结果。
#[derive(Debug, Clone, Serialize)]
pub struct LandedBatch {
    pub batch_ref: String,
    pub verdicts_count: usize,
    pub consistency_rate: Option<f64>,
    pub gate_passed: bool,
    pub state: String,
}

/// 一次起批的汇总报告（成功落地 / 去重跳过 / 可操作错误）。
#[derive(Debug, Clone, Serialize)]
pub struct ProcessReport {
    pub landed: Vec<LandedBatch>,
    pub deduped: Vec<String>,
    pub errors: Vec<String>,
}

/// 起批：拾取 cost-inbox/ 落地文件成批并逐批处理（镜像运维 CLI run 的主路径）。
///
/// 归组失败（缺明细/缺预算表）整体报错；单批落地冲突（同批次号异内容）进 errors 不静默覆盖；
/// 同内容重复落地去重跳过。返回报告供顶栏提示与台账核对。
pub fn process_inbox(paths: &AppPaths) -> Result<ProcessReport, String> {
    std::fs::create_dir_all(&paths.inbox)
        .map_err(|e| io_err("创建投递目录失败", e))?;
    let batches = inbox::assemble_batches(&paths.inbox).map_err(|e| e.to_string())?;
    let mut report = ProcessReport {
        landed: Vec::new(),
        deduped: Vec::new(),
        errors: Vec::new(),
    };
    for b in &batches {
        let mut detail: Option<&Path> = None;
        let mut budget_file: Option<&Path> = None;
        let mut note: Option<&Path> = None;
        for (i, form) in b.forms.iter().enumerate() {
            match form {
                inbox::MaterialForm::CostDetail => detail = Some(b.files[i].as_path()),
                inbox::MaterialForm::Budget => budget_file = Some(b.files[i].as_path()),
                inbox::MaterialForm::VarianceNote => note = Some(b.files[i].as_path()),
            }
        }
        let (Some(dp), Some(bp)) = (detail, budget_file) else {
            report.errors.push(format!(
                "批次 {} 缺成本明细或预算表（归组校验未通过）",
                b.batch_ref
            ));
            continue;
        };
        let conn = open_ledger(paths)?;
        match inbox::land_batch(&conn, b) {
            Ok(true) => match process_one_batch(paths, &conn, b, dp, bp, note) {
                Ok(lb) => report.landed.push(lb),
                Err(e) => report
                    .errors
                    .push(format!("批次 {} 处理失败：{}", b.batch_ref, e)),
            },
            Ok(false) => report.deduped.push(b.batch_ref.clone()),
            Err(e) => report.errors.push(format!(
                "批次号冲突：{} 已有记录但输入内容不同（同批次号数据变了须人工确认：换新批次号，或核对后清理旧记录再重投）。底层：{e}",
                b.batch_ref
            )),
        }
    }
    Ok(report)
}

/// 处理单个批次：产物（verdicts.csv / handle_check.txt / quarantine.csv / 复算一致性 JSON /
/// manifest.json）+ 台账（结论 / 句柄映射 / 原文行引用）+ 状态迁移（带操作者与原因）。
fn process_one_batch(
    paths: &AppPaths,
    conn: &Connection,
    b: &inbox::InboxBatch,
    detail: &Path,
    budget_xlsx: &Path,
    note: Option<&Path>,
) -> Result<LandedBatch, String> {
    let batch_dir = paths.batches.join(&b.batch_ref);
    let out_dir = batch_dir.join("out");
    let reports_dir = batch_dir.join("reports");
    std::fs::create_dir_all(&out_dir).map_err(|e| io_err("创建批次产物目录失败", e))?;
    std::fs::create_dir_all(&reports_dir).map_err(|e| io_err("创建批次报告目录失败", e))?;

    // 1) 竖切产物：verdicts.csv + handle_check.txt + reports/quarantine.csv（脏行不静默）
    slice::run(detail, budget_xlsx, &out_dir).map_err(|e| e.to_string())?;

    // 2) 复算一致性闸门：压缩视图 vs 原文重算逐项相等，任一不一致即拒发
    let outcome =
        crate::ingest::file_drop::read_detail_csv(detail).map_err(|e| e.to_string())?;
    let budget_rows =
        budget::read_budget_xlsx(budget_xlsx).map_err(|e| e.to_string())?;
    let produced = aggregate::build_view(&outcome.rows, &budget_rows);
    let gate = recompute::run_gate(&produced, &outcome.rows, &budget_rows);
    recompute::write_consistency_json(
        &reports_dir.join("recompute-consistency.json"),
        &gate,
    )
    .map_err(|e| io_err("写复算一致性报告失败", e))?;

    // 3) 结论落台账（金额十进制字符串保精度；句柄映射带原文行号；source_rows 存 hash 与引用）
    let slice_outcome =
        slice::compute(detail, budget_xlsx).map_err(|e| e.to_string())?;
    let store = ccr::RowStore::new();
    for ing in &outcome.rows {
        store.put(&ing.raw, &ing.row.source_ref, ing.row.source_line_no);
    }
    for v in &slice_outcome.verdicts {
        let item_id = format!(
            "{}|{}|{}|{}",
            v.cost_center, v.cost_item, v.cost_element, v.period
        );
        let amount = format!("{:.2}", v.actual_amount);
        let budget_amount = format!("{:.2}", v.budget_amount);
        let rate = v.variance_rate.map(slice::fmt_rate);
        let cid = audit::insert_conclusion(
            conn,
            &b.batch_ref,
            &item_id,
            &v.cost_item,
            Some(&v.cost_element),
            &amount,
            Some(&budget_amount),
            rate.as_deref(),
            "NAMED",
            Some(&v.basis),
            None,
        )
        .map_err(|e| io_err("结论落台账失败", e))?;
        for (i, handle) in v.evidence_handles.iter().enumerate() {
            let line_no = v.source_line_nos.get(i).copied();
            audit::insert_handle_map(conn, cid, handle, line_no.map(|n| n as i64))
                .map_err(|e| io_err("句柄映射落台账失败", e))?;
            if let Some(stored) = store.get_by_handle(handle) {
                let raw_hash = blake3::hash(stored.payload.as_bytes())
                    .to_hex()
                    .to_string();
                let first_line = stored.line_nos.first().copied().unwrap_or(0) as i64;
                audit::insert_source_row(conn, handle, &stored.source_ref, first_line, &raw_hash)
                    .map_err(|e| io_err("原文行引用落台账失败", e))?;
            }
        }
    }

    // 4) manifest（证据回查与详情组装的定位锚点；键与运维 CLI 产物一致）
    let state_final = if gate.all_consistent { "RECOMPUTED" } else { "FAILED" };
    let consistency_pct = gate.consistency_rate * 100.0;
    let manifest = json!({
        "batch_ref": b.batch_ref,
        "created_unix": now_unix(),
        "state": state_final,
        "gate_passed": gate.all_consistent,
        "inputs": {
            "detail": detail.display().to_string(),
            "budget": budget_xlsx.display().to_string(),
            "note": note.map(|p| p.display().to_string()),
        },
        "content_hash": b.content_hash,
        "detail_rows_valid": outcome.rows.len(),
        "quarantine_rows": outcome.quarantine.len(),
        "verdicts_count": slice_outcome.verdicts.len(),
        "consistency": {
            "numerator": gate.numerator,
            "denominator": gate.denominator,
            "consistency_rate": gate.consistency_rate,
            "all_consistent": gate.all_consistent,
            "gate_criterion": "equation_100_percent",
        },
        "out_dir": out_dir.display().to_string(),
        "reports_dir": reports_dir.display().to_string(),
        "error": if gate.all_consistent {
            Value::Null
        } else {
            Value::String(format!(
                "复算闸门拒发：一致率 {consistency_pct:.4}%（{} / {} 格），清单 reports/recompute-mismatch.csv",
                gate.numerator, gate.denominator
            ))
        },
    });
    std::fs::write(
        batch_dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap_or_default(),
    )
    .map_err(|e| io_err("写 manifest 失败", e))?;

    // 5) 状态迁移（每步带操作者与原因记台账；拒发不是生命周期迁移，直接落 FAILED 并记原因）
    if gate.all_consistent {
        for (from, to, reason) in [
            ("RECEIVED", "ROUTED", "归组与路由完成"),
            ("ROUTED", "COMPRESSED", "聚合视图与偏差候选生成"),
            ("COMPRESSED", "RECOMPUTED", "复算一致性闸门放行"),
        ] {
            advance_state(conn, &b.batch_ref, from, to, "system", reason)?;
        }
    } else {
        advance_state(
            conn,
            &b.batch_ref,
            "COMPRESSED",
            "FAILED",
            "system",
            &format!("复算闸门拒发（一致率 {consistency_pct:.4}%）"),
        )?;
    }

    Ok(LandedBatch {
        batch_ref: b.batch_ref.clone(),
        verdicts_count: slice_outcome.verdicts.len(),
        consistency_rate: Some(gate.consistency_rate),
        gate_passed: gate.all_consistent,
        state: state_final.to_string(),
    })
}

/// 校验合法迁移后落状态列 + 记迁移台账（人工确认路径用状态机校验；处理链与拒发按注释语义放行）。
fn advance_state(
    conn: &Connection,
    batch_ref: &str,
    from: &str,
    to: &str,
    operator: &str,
    reason: &str,
) -> Result<(), String> {
    let (Some(f), Some(t)) = (parse_state(from), parse_state(to)) else {
        return Err(format!("未知批次状态：{from} → {to}"));
    };
    // 状态机校验生命周期迁移（RECEIVED→ROUTED→COMPRESSED→RECOMPUTED→REVIEWED→提交态）。
    // 例外：处理拒收（复算闸门）与人工取消落 FAILED 属处理语义而非生命周期迁移，
    // 仅 REVIEWED→FAILED（提交失败）走状态机校验；其余 →FAILED 直接放行并记原因台账。
    let failed_exception = matches!(t, state::BatchState::Failed)
        && !matches!(f, state::BatchState::Reviewed);
    if !failed_exception && !state::can_transition(f, t) {
        return Err(state::IllegalTransition { from: f, to: t }.to_string());
    }
    audit::set_batch_state(conn, batch_ref, to)
        .map_err(|e| io_err("更新批次状态失败", e))?;
    audit::insert_transition(conn, batch_ref, from, to, operator, reason)
        .map_err(|e| io_err("状态迁移落台账失败", e))?;
    Ok(())
}

fn parse_state(s: &str) -> Option<state::BatchState> {
    match s {
        "RECEIVED" => Some(state::BatchState::Received),
        "ROUTED" => Some(state::BatchState::Routed),
        "COMPRESSED" => Some(state::BatchState::Compressed),
        "RECOMPUTED" => Some(state::BatchState::Recomputed),
        "REVIEWED" => Some(state::BatchState::Reviewed),
        "SUBMITTED" => Some(state::BatchState::Submitted),
        "DEGRADED_SUBMITTED" => Some(state::BatchState::DegradedSubmitted),
        "PARTIALLY_SUBMITTED" => Some(state::BatchState::PartiallySubmitted),
        "FAILED" => Some(state::BatchState::Failed),
        _ => None,
    }
}

// ────────────────────────── 四区详情（顶栏摘要 / 差异表 / 提交条数据源）──────────────────────────

/// 组装批次详情（DATA-CONTRACT.md 的归一化结构：batch / summary / rows / submit，蛇形字段）。
///
/// 台账（SQLite）出结论、勾选与回执；批次工作区（manifest.json / verdicts.csv）出口径版本、
/// flags 与一致率——两处都是产品自身产物，不依赖外部系统在线。
pub fn batch_detail(paths: &AppPaths, conn: &Connection, batch_ref: &str) -> Result<Value, String> {
    let batch = audit::get_batch(conn, batch_ref)
        .map_err(|e| io_err("批次不存在或台账不可读", e))?;
    let conclusions =
        audit::conclusions_for_batch(conn, batch_ref).map_err(|e| e.to_string())?;
    let checked =
        audit::checked_items_for_batch(conn, batch_ref).map_err(|e| e.to_string())?;
    let receipt =
        audit::latest_receipt_for_batch(conn, batch_ref).map_err(|e| e.to_string())?;
    let degraded = audit::batch_degraded(conn, batch_ref).map_err(|e| e.to_string())?;
    let tray_pending =
        audit::pending_review_count(conn).map_err(|e| e.to_string())?;

    let batch_dir = paths.batches.join(batch_ref);
    let manifest: Value = std::fs::read_to_string(batch_dir.join("manifest.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    let verdict_index = read_verdict_index(&batch_dir.join("out").join("verdicts.csv"));

    let mut rows_json: Vec<Value> = Vec::new();
    let mut total = Decimal::ZERO;
    let mut period_votes: BTreeMap<String, usize> = BTreeMap::new();
    let mut pending_check = 0usize;
    for c in &conclusions {
        let parts: Vec<&str> = c.item_id.split('|').collect();
        let (cc, period) = if parts.len() == 4 {
            (parts[0].to_string(), parts[3].to_string())
        } else {
            (String::new(), String::new())
        };
        let actual = Decimal::from_str(&c.amount).unwrap_or_default();
        total += actual;
        if !period.is_empty() {
            *period_votes.entry(period.clone()).or_insert(0) += 1;
        }
        let budget = c
            .budget_amount
            .as_deref()
            .and_then(|s| Decimal::from_str(s).ok());
        let variance = budget.map(|b| actual - b);
        let direction = match variance {
            Some(v) if v > Decimal::ZERO => "up",
            Some(v) if v < Decimal::ZERO => "down",
            _ => "none",
        };
        let handles =
            audit::handles_for_conclusion(conn, c.id).map_err(|e| e.to_string())?;
        let handle_values: Vec<&str> = handles.iter().map(|h| h.handle.as_str()).collect();
        let source_line_nos: Vec<i64> = handles
            .iter()
            .filter_map(|h| h.source_line_no)
            .collect();
        let is_checked = checked.get(&c.item_id).copied().unwrap_or(false);
        if !handle_values.is_empty() && !is_checked {
            pending_check += 1;
        }
        let vrow = verdict_index.get(&c.item_id);
        let flags: Vec<String> = vrow
            .map(|r| {
                r.flags
                    .split_whitespace()
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();
        rows_json.push(json!({
            "item_id": c.item_id,
            "cost_center": cc,
            "cost_item": c.cost_item,
            "cost_element": c.cost_element.clone().unwrap_or_default(),
            "period": period,
            "actual_amount": slice::fmt_amount(actual),
            "budget_amount": budget.map(slice::fmt_amount).unwrap_or_default(),
            "variance_amount": variance.map(slice::fmt_amount).unwrap_or_default(),
            "variance_rate": c.variance_rate.clone().unwrap_or_else(|| "—".to_string()),
            "direction": direction,
            "flags": flags,
            "budget_version": vrow.map(|r| r.budget_version.clone()).unwrap_or_default(),
            "basis": c.basis_ref.clone().unwrap_or_default(),
            "checked": is_checked,
            "evidence_handles": handle_values,
            "source_line_nos": source_line_nos,
        }));
    }

    let (_req, idem_key) = build_submission_request(paths, conn, batch_ref, &batch, &conclusions)?;
    let fingerprint: String = idem_key.chars().take(8).collect();
    let target_system = std::env::var("FIN_BUDGET_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| host_of(&s))
        .unwrap_or_else(|| "未配置提交端点".to_string());
    let (receipt_no, status_lamp) = match &receipt {
        None => (
            String::new(),
            if pending_check > 0 { "pending" } else { "idle" },
        ),
        Some(r) => {
            let lamp = match r.status {
                200 | 201 => {
                    if degraded {
                        "degraded"
                    } else {
                        "submitted"
                    }
                }
                409 => "pending",
                _ => "failed",
            };
            (r.receipt_no.clone(), lamp)
        }
    };

    let period = batch
        .period
        .clone()
        .or_else(|| {
            period_votes
                .iter()
                .max_by_key(|(_, n)| **n)
                .map(|(p, _)| p.clone())
        })
        .unwrap_or_default();
    let cost_center = batch
        .cost_center
        .clone()
        .or_else(|| rows_json.first().and_then(|r| r["cost_center"].as_str()).map(|s| s.to_string()))
        .unwrap_or_default();
    let budget_version = rows_json
        .iter()
        .find_map(|r| r["budget_version"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    let consistency_display = manifest["consistency"]["consistency_rate"]
        .as_f64()
        .map(|r| format!("{:.4}%", r * 100.0))
        .unwrap_or_default();
    let source_files = manifest_inputs_to_files(&manifest);

    Ok(json!({
        "batch": {
            "batch_ref": batch.batch_ref,
            "period": period,
            "budget_version": budget_version,
            "state": batch.state,
            "degraded": degraded,
            "cost_center": cost_center,
            "source_files": source_files,
        },
        "summary": {
            "total_amount": slice::fmt_amount(total),
            "variance_count": rows_json.len(),
            "recompute_consistency": consistency_display,
            "pending_check": pending_check,
            "tray_pending_batches": tray_pending,
        },
        "rows": rows_json,
        "submit": {
            "idempotency_fingerprint": fingerprint,
            "target_system": target_system,
            "receipt_no": receipt_no,
            "status_lamp": status_lamp,
        },
    }))
}

/// verdicts.csv 行索引（item_id → flags / budget_version）。
struct VerdictCsvRow {
    flags: String,
    budget_version: String,
}

fn read_verdict_index(path: &Path) -> BTreeMap<String, VerdictCsvRow> {
    let mut index: BTreeMap<String, VerdictCsvRow> = BTreeMap::new();
    let Ok(mut rdr) = csv::Reader::from_path(path) else {
        return index;
    };
    for rec in rdr.records().flatten() {
        let cost_center = rec.get(0).unwrap_or("");
        let cost_item = rec.get(1).unwrap_or("");
        let cost_element = rec.get(2).unwrap_or("");
        let period = rec.get(3).unwrap_or("");
        let item_id = format!("{cost_center}|{cost_item}|{cost_element}|{period}");
        index.insert(
            item_id,
            VerdictCsvRow {
                flags: rec.get(11).unwrap_or("").to_string(),
                budget_version: rec.get(10).unwrap_or("").to_string(),
            },
        );
    }
    index
}

fn manifest_inputs_to_files(manifest: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let inputs = &manifest["inputs"];
    let detail_rows = manifest["detail_rows_valid"].as_u64();
    if let Some(s) = inputs["detail"].as_str() {
        out.push(json!({"kind": "detail", "name": file_name_of(s), "rows": detail_rows}));
    }
    if let Some(s) = inputs["budget"].as_str() {
        out.push(json!({"kind": "budget", "name": file_name_of(s), "rows": Value::Null}));
    }
    if let Some(s) = inputs["note"].as_str() {
        out.push(json!({"kind": "note", "name": file_name_of(s), "rows": Value::Null}));
    }
    out
}

fn file_name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

fn host_of(base_url: &str) -> String {
    let after_scheme = base_url.split("://").nth(1).unwrap_or(base_url);
    after_scheme
        .split(['/', ':'])
        .next()
        .unwrap_or(after_scheme)
        .to_string()
}

// ────────────────────────── 证据回查（句柄 → 原始明细行 + 行号 + 命中片段）──────────────────────────

/// 回查结果（前端抽屉展示）。
#[derive(Debug, Clone, Serialize)]
pub struct EvidenceRow {
    pub file: String,
    pub line_no: i64,
    pub raw_line: String,
    pub snippet: String,
    pub verified: bool,
}

/// 按句柄回查原始明细行：台账定位批次 → manifest 定位原始文件 → 内核同一解析路径重取 →
/// 内容 hash 校验。取不回时给可读错误（调用方据此禁止勾选该条，task 23 硬闸门语义）。
pub fn get_evidence(paths: &AppPaths, conn: &Connection, handle: &str) -> Result<EvidenceRow, String> {
    let key = ccr::key_of(handle)
        .ok_or_else(|| format!("句柄格式无效（应为 ccr:<24 位哈希>）：{handle}"))?
        .to_string();
    let found: Option<(String, String)> = conn
        .query_row(
            "SELECT c.batch_ref, c.cost_item FROM conclusions c
             JOIN handle_map h ON h.conclusion_id = c.id
             WHERE h.handle = ?1 ORDER BY c.id LIMIT 1",
            params![handle],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| io_err("台账查询失败", e))?;
    let (batch_ref, cost_item) = found.ok_or_else(|| {
        format!("句柄未关联任何结论（台账无此句柄映射）：{handle}")
    })?;

    let manifest_path = paths.batches.join(&batch_ref).join("manifest.json");
    let manifest: Value = std::fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or_else(|| {
            format!("批次 {batch_ref} 产物目录缺 manifest.json，无法定位原始明细文件")
        })?;
    let detail_str = manifest["inputs"]["detail"]
        .as_str()
        .ok_or_else(|| format!("manifest 缺 inputs.detail（批次 {batch_ref}）"))?;
    let detail_path = Path::new(detail_str);
    if !detail_path.is_file() {
        return Err(format!(
            "原始明细文件不存在或已被移走：{detail_str}（句柄取不回，该条不得勾选提交）"
        ));
    }

    let outcome = crate::ingest::file_drop::read_detail_csv(detail_path)
        .map_err(|e| format!("重解析原始明细失败：{e}"))?;
    for ing in &outcome.rows {
        let calc_key = ccr::compute_key(ing.raw.as_bytes());
        let h = ccr::handle_for(&calc_key);
        if h != handle {
            continue;
        }
        if calc_key != key {
            return Err(format!(
                "句柄与原文内容 hash 不一致（原始文件已变化，须重投后重放）：{handle}"
            ));
        }
        let snippet = if cost_item.is_empty() {
            String::new()
        } else {
            ing.raw
                .find(cost_item.as_str())
                .and_then(|start| ing.raw.get(start..start + cost_item.len()))
                .unwrap_or("")
                .to_string()
        };
        return Ok(EvidenceRow {
            file: ing.row.source_ref.clone(),
            line_no: ing.row.source_line_no as i64,
            raw_line: ing.raw.clone(),
            snippet,
            verified: true,
        });
    }
    Err(format!(
        "句柄在原始明细中取不回（文件被替换或该行已被去重隔离）：{handle}——该条不得勾选提交"
    ))
}

// ────────────────────────── 提交（幂等键 + 真实出站协议 + 状态推进）──────────────────────────

/// 提交结果（前端提交条状态灯数据源）。
#[derive(Debug, Clone, Serialize)]
pub struct SubmitResult {
    /// submitted / degraded / partial / failed。
    pub status: String,
    pub receipt_no: Option<String>,
    pub error: Option<String>,
    pub degraded: bool,
    pub state: String,
}

/// 组装提交请求体（字段规范见 submit.rs）：结论 → ReviewItem，幂等键 = sha256(批次|成本中心|期间|结论摘要)。
fn build_submission_request(
    _paths: &AppPaths,
    conn: &Connection,
    batch_ref: &str,
    batch: &audit::BatchRow,
    conclusions: &[audit::ConclusionRow],
) -> Result<(submit::SubmissionRequest, String), String> {
    let mut items: Vec<submit::ReviewItem> = Vec::new();
    for c in conclusions {
        let handles =
            audit::handles_for_conclusion(conn, c.id).map_err(|e| e.to_string())?;
        items.push(submit::ReviewItem {
            item_id: c.item_id.clone(),
            cost_item: c.cost_item.clone(),
            cost_element: c.cost_element.clone(),
            amount: Decimal::from_str(&c.amount).unwrap_or_default(),
            budget_amount: c
                .budget_amount
                .as_deref()
                .and_then(|s| Decimal::from_str(s).ok()),
            variance_rate: c
                .variance_rate
                .as_deref()
                .and_then(|s| Decimal::from_str(s.trim_end_matches('%')).ok()),
            verdict: c.verdict.clone(),
            evidence_handles: handles.iter().map(|h| h.handle.clone()).collect(),
            basis_ref: c.basis_ref.clone(),
        });
    }
    let cost_center = batch
        .cost_center
        .clone()
        .or_else(|| {
            conclusions.first().and_then(|c| {
                c.item_id.split('|').next().map(|s| s.to_string())
            })
        })
        .unwrap_or_default();
    let period = batch.period.clone().or_else(|| {
        conclusions.first().and_then(|c| {
            let parts: Vec<&str> = c.item_id.split('|').collect();
            parts.get(3).map(|s| s.to_string())
        })
    })
    .unwrap_or_default();
    let digest = submit::review_digest(&items);
    let idem_key = submit::idempotency_key(batch_ref, &cost_center, &period, &digest);
    let req = submit::SubmissionRequest {
        batch_ref: batch_ref.to_string(),
        cost_center,
        period,
        review_items: items,
        summary_ref: String::new(),
        source_digest: batch.content_hash.clone(),
        budget_version: String::new(),
        degraded: audit::batch_degraded(conn, batch_ref).unwrap_or(false),
    };
    Ok((req, idem_key))
}

/// 提交一个已完成逐条勾选的批次：服务端复核勾选（唯一人工确认点）→ 幂等键 → 分片提交
/// （真实协议：凭据只从环境变量 FIN_BUDGET_BASE_URL / FIN_BUDGET_TOKEN 读）→ 回执落台账
/// → 状态推进（REVIEWED → SUBMITTED / DEGRADED_SUBMITTED / PARTIALLY_SUBMITTED / FAILED）。
///
/// `transport` 为 None 时走真实 reqwest 出站；测试可注入 `MockTransport`（协议边界不变）。
pub fn submit_reviewed(
    paths: &AppPaths,
    batch_ref: &str,
    transport: Option<Box<dyn submit::SubmitTransport>>,
) -> Result<SubmitResult, String> {
    let conn = open_ledger(paths)?;
    let batch = audit::get_batch(&conn, batch_ref)
        .map_err(|e| io_err("批次不存在或台账不可读", e))?;
    let conclusions =
        audit::conclusions_for_batch(&conn, batch_ref).map_err(|e| e.to_string())?;
    let checked =
        audit::checked_items_for_batch(&conn, batch_ref).map_err(|e| e.to_string())?;

    // 服务端复核：可勾选条目（有证据句柄）必须全部勾选；无句柄条目由提交层硬拦截。
    let mut unchecked = 0usize;
    for c in &conclusions {
        let handles =
            audit::handles_for_conclusion(&conn, c.id).map_err(|e| e.to_string())?;
        if !handles.is_empty() && !checked.get(&c.item_id).copied().unwrap_or(false) {
            unchecked += 1;
        }
    }
    if unchecked > 0 {
        return Err(format!(
            "拒发：还差 {unchecked} 条未勾选（逐条勾选是唯一的人工确认点，不得绕过）"
        ));
    }
    if conclusions.is_empty() {
        return Err("本批没有可提交的结论".to_string());
    }
    if batch.state != "REVIEWED" {
        return Err(format!(
            "批次未处于待复核完成态（当前 {}）：请先完成逐条勾选",
            batch.state
        ));
    }

    let (req, idem_key) = build_submission_request(&paths, &conn, batch_ref, &batch, &conclusions)?;
    let config = match transport {
        Some(_) => submit::SubmitConfig::from_values(
            Some("http://submit.local".to_string()),
            Some("injected-test-token".to_string()),
        )
        .map_err(|e| e.to_string())?,
        None => submit::SubmitConfig::from_env().map_err(|e| e.to_string())?,
    };
    let submitter = match transport {
        Some(t) => submit::Submitter::new(config, t),
        None => {
            let tr =
                submit::ReqwestTransport::new(&config).map_err(|e| e.to_string())?;
            submit::Submitter::new(config, Box::new(tr))
        }
    };
    let cfg =
        runtime_config::RuntimeConfig::load(&paths.config).map_err(|e| e.to_string())?;
    let outcome = submitter.submit_batch(&req, cfg.shard_threshold, true);
    let degraded = req.degraded;

    match outcome.status {
        submit::BatchStatus::AllSubmitted => {
            let receipt_no = outcome
                .shards
                .iter()
                .find_map(|s| s.receipt_no.clone())
                .unwrap_or_default();
            audit::insert_receipt(&conn, batch_ref, &receipt_no, &idem_key, 201)
                .map_err(|e| io_err("回执落台账失败", e))?;
            let to = if degraded {
                "DEGRADED_SUBMITTED"
            } else {
                "SUBMITTED"
            };
            advance_state(
                &conn,
                batch_ref,
                "REVIEWED",
                to,
                "finance",
                &format!("提交成功，回执 {receipt_no}"),
            )?;
            Ok(SubmitResult {
                status: if degraded { "degraded" } else { "submitted" }.to_string(),
                receipt_no: Some(receipt_no),
                error: None,
                degraded,
                state: to.to_string(),
            })
        }
        submit::BatchStatus::PartiallySubmitted => {
            let mut first_receipt = None;
            for s in &outcome.shards {
                if let Some(rn) = &s.receipt_no {
                    if first_receipt.is_none() {
                        first_receipt = Some(rn.clone());
                    }
                    audit::insert_receipt(&conn, batch_ref, rn, &idem_key, 201)
                        .map_err(|e| io_err("回执落台账失败", e))?;
                }
            }
            let msg = format!(
                "{} 条未提交（可原键重投）：{}",
                outcome.unsubmitted_item_ids.len(),
                outcome.unsubmitted_item_ids.join(", ")
            );
            advance_state(
                &conn,
                batch_ref,
                "REVIEWED",
                "PARTIALLY_SUBMITTED",
                "finance",
                &msg,
            )?;
            Ok(SubmitResult {
                status: "partial".to_string(),
                receipt_no: first_receipt,
                error: Some(msg),
                degraded,
                state: "PARTIALLY_SUBMITTED".to_string(),
            })
        }
        submit::BatchStatus::Failed => {
            audit::insert_receipt(&conn, batch_ref, "", &idem_key, 0)
                .map_err(|e| io_err("失败尝试落台账", e))?;
            advance_state(
                &conn,
                batch_ref,
                "REVIEWED",
                "FAILED",
                "finance",
                "全部分片提交失败（端点不可达或拒收），可原键重投",
            )?;
            Ok(SubmitResult {
                status: "failed".to_string(),
                receipt_no: None,
                error: Some("全部分片提交失败（网络/端点问题），可原键重投".to_string()),
                degraded,
                state: "FAILED".to_string(),
            })
        }
        submit::BatchStatus::Intercepted => Err(format!(
            "提交被拦截：{}",
            outcome.intercept_reason.unwrap_or_default()
        )),
    }
}

/// 取消本批：非终态批次标记 FAILED 并记迁移台账（操作者 + 原因）；终态（已提交类）不可取消。
pub fn cancel_batch(conn: &Connection, batch_ref: &str, reason: &str) -> Result<String, String> {
    let batch =
        audit::get_batch(conn, batch_ref).map_err(|e| io_err("批次不存在或台账不可读", e))?;
    if matches!(
        batch.state.as_str(),
        "SUBMITTED" | "DEGRADED_SUBMITTED" | "PARTIALLY_SUBMITTED"
    ) {
        return Err(format!("终态批次不可取消（当前 {}）", batch.state));
    }
    if batch.state == "FAILED" {
        return Err("批次已处于取消/拒收态".to_string());
    }
    let from = batch.state.clone();
    audit::set_batch_state(conn, batch_ref, "FAILED")
        .map_err(|e| io_err("更新批次状态失败", e))?;
    audit::insert_transition(conn, batch_ref, &from, "FAILED", "finance", reason)
        .map_err(|e| io_err("状态迁移落台账失败", e))?;
    Ok(format!("批次 {batch_ref} 已取消（标记 FAILED，原因：{reason}）"))
}

// ────────────────────────── 审计导出 / 脏数据预览 / 运行期配置 ──────────────────────────

/// 导出审计包（task 43 能力接上界面）：明细 + 口径 + 版本 + 结论 + 句柄映射，可离线核回原始行。
/// 返回产物绝对路径与结论条数说明。
pub fn export_audit(paths: &AppPaths, batch_ref: &str) -> Result<String, String> {
    let conn = open_ledger(paths)?;
    let detail = batch_detail(paths, &conn, batch_ref)?;
    let meta = audit::AuditExportMeta {
        batch_ref: batch_ref.to_string(),
        period: detail["batch"]["period"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        budget_version: detail["batch"]["budget_version"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        exported_by: "finance".to_string(),
    };
    let basis: Vec<(String, String, String)> = crate::rules::engine::default_rules()
        .iter()
        .filter_map(|r| {
            r.basis.as_ref().map(|b| {
                (
                    r.rule_id.clone(),
                    b.doc_no.clone(),
                    b.article.clone(),
                )
            })
        })
        .collect();
    std::fs::create_dir_all(&paths.out)
        .map_err(|e| io_err("创建导出目录失败", e))?;
    let out_path = paths
        .out
        .join(format!("{batch_ref}-audit-{}.zip", now_unix()));
    let n = audit::export_audit_package(&conn, &out_path, &meta, &basis)
        .map_err(|e| format!("审计包导出失败：{e}"))?;
    Ok(format!(
        "审计包已导出：{}（结论 {} 条，含依据引用清单）",
        out_path.display(),
        n
    ))
}

/// 脏数据预览行（隔离区前 5 行：行号 + 原因 + 原文）。
#[derive(Debug, Clone, Serialize)]
pub struct DirtyRow {
    pub line_no: usize,
    pub reason: String,
    pub raw: String,
}

/// 读批次隔离区前 5 行（错态「查看前 5 行脏数据」入口）。
pub fn get_dirty_preview(paths: &AppPaths, batch_ref: &str) -> Result<Vec<DirtyRow>, String> {
    let qpath = paths
        .batches
        .join(batch_ref)
        .join("reports")
        .join("quarantine.csv");
    if !qpath.is_file() {
        return Err(format!("本批没有隔离记录（{} 不存在）", qpath.display()));
    }
    let mut rdr = csv::Reader::from_path(&qpath)
        .map_err(|e| io_err("读取隔离区失败", e))?;
    let mut out = Vec::new();
    for rec in rdr.records().flatten().skip(1).take(5) {
        out.push(DirtyRow {
            line_no: rec.get(0).and_then(|s| s.parse().ok()).unwrap_or(0),
            reason: rec.get(1).unwrap_or("").to_string(),
            raw: rec.get(2).unwrap_or("").to_string(),
        });
    }
    Ok(out)
}

/// 读运行期配置（设置面板显示当前阈值）。
pub fn get_config(paths: &AppPaths) -> Result<Value, String> {
    let cfg =
        runtime_config::RuntimeConfig::load(&paths.config).map_err(|e| e.to_string())?;
    Ok(json!({
        "gate_variance_rate_pct": cfg.gate_variance_rate_pct.to_string(),
        "absolute_amount_threshold": cfg.absolute_amount_threshold.to_string(),
        "shard_threshold": cfg.shard_threshold,
    }))
}

/// 改运行期配置（设置面板保存）：留痕台账 + 原子替换写，下一批起生效（本批口径不变，task 41）。
pub fn set_config(paths: &AppPaths, key: &str, value: &str) -> Result<Value, String> {
    let conn = open_ledger(paths)?;
    let mut cfg =
        runtime_config::RuntimeConfig::load(&paths.config).map_err(|e| e.to_string())?;
    let old = match key {
        "gate_variance_rate_pct" => {
            let v = Decimal::from_str(value)
                .map_err(|_| format!("门控阈值须为数字（百分数）：{value}"))?;
            let o = cfg.gate_variance_rate_pct.to_string();
            cfg.gate_variance_rate_pct = v;
            o
        }
        "absolute_amount_threshold" => {
            let v = Decimal::from_str(value)
                .map_err(|_| format!("绝对金额阈值须为数字（元）：{value}"))?;
            let o = cfg.absolute_amount_threshold.to_string();
            cfg.absolute_amount_threshold = v;
            o
        }
        "shard_threshold" => {
            let v: usize = value
                .parse()
                .map_err(|_| format!("提交分片阈值须为整数：{value}"))?;
            let o = cfg.shard_threshold.to_string();
            cfg.shard_threshold = v;
            o
        }
        other => return Err(format!("未知配置项：{other}")),
    };
    runtime_config::apply_change(&conn, &paths.config, key, &old, value, &cfg, "finance")
        .map_err(|e| format!("配置变更失败：{e}"))?;
    get_config(paths)
}

/// 勾选落台账 + 重算待勾选数；可勾选条目全部勾选且批次在 RECOMPUTED 态时推进 REVIEWED
/// （人工确认点完成）。返回新的待勾选数。
pub fn record_check(
    paths: &AppPaths,
    batch_ref: &str,
    item_id: &str,
    checked: bool,
    operator: &str,
) -> Result<usize, String> {
    let conn = open_ledger(paths)?;
    audit::insert_check_record(
        &conn,
        batch_ref,
        item_id,
        operator,
        if checked { "checked" } else { "unchecked" },
    )
    .map_err(|e| io_err("勾选记录落台账失败", e))?;

    let conclusions =
        audit::conclusions_for_batch(&conn, batch_ref).map_err(|e| e.to_string())?;
    let checked_map =
        audit::checked_items_for_batch(&conn, batch_ref).map_err(|e| e.to_string())?;
    let mut checkable = 0usize;
    let mut pending = 0usize;
    for c in &conclusions {
        let handles =
            audit::handles_for_conclusion(&conn, c.id).map_err(|e| e.to_string())?;
        if handles.is_empty() {
            continue;
        }
        checkable += 1;
        if !checked_map.get(&c.item_id).copied().unwrap_or(false) {
            pending += 1;
        }
    }
    if pending == 0 && checkable > 0 {
        if let Ok(batch) = audit::get_batch(&conn, batch_ref) {
            if batch.state == "RECOMPUTED" {
                advance_state(
                    &conn,
                    batch_ref,
                    "RECOMPUTED",
                    "REVIEWED",
                    operator,
                    "逐条勾选完成（人工确认点）",
                )?;
            }
        }
    }
    Ok(pending)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造测试根：拷贝样例材料进 cost-inbox/（批次前缀 task42b），返回 AppPaths（temp 目录）。
    fn setup_root(tag: &str) -> (AppPaths, PathBuf) {
        let root = std::env::temp_dir().join(format!("costreview-task42-{tag}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("cost-inbox")).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        let samples = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("tests")
            .join("samples");
        std::fs::copy(
            samples.join("cost_detail_2026-03.csv"),
            root.join("cost-inbox").join("task42b_detail.csv"),
        )
        .unwrap();
        std::fs::copy(
            samples.join("budget_2026-03.xlsx"),
            root.join("cost-inbox").join("task42b_budget.xlsx"),
        )
        .unwrap();
        (AppPaths::from_root(root.clone()), root)
    }

    fn open_ledger(paths: &AppPaths) -> Connection {
        super::open_ledger(paths).unwrap()
    }

    /// PROOF 1：起批处理——落地成批 + 产物 + 台账（结论/句柄/原文行引用）+ 状态 RECOMPUTED。
    #[test]
    fn process_inbox_lands_batch_with_artifacts_and_ledger() {
        let (paths, root) = setup_root("land");
        let report = process_inbox(&paths).expect("起批应成功");
        assert_eq!(report.landed.len(), 1, "应落地 1 个批次：{report:?}");
        assert!(report.errors.is_empty(), "不应有错误：{:?}", report.errors);
        let lb = &report.landed[0];
        assert_eq!(lb.batch_ref, "task42b");
        assert!(lb.gate_passed, "样例数据复算闸门应放行");
        assert_eq!(lb.state, "RECOMPUTED");
        assert!(lb.verdicts_count >= 1, "样例应出偏差候选");

        // 产物：verdicts.csv / handle_check.txt / quarantine.csv / manifest / 一致性 JSON
        let batch_dir = root.join("data").join("batches").join("task42b");
        assert!(batch_dir.join("out").join("verdicts.csv").is_file());
        assert!(batch_dir.join("out").join("handle_check.txt").is_file());
        assert!(batch_dir.join("reports").join("quarantine.csv").is_file());
        assert!(batch_dir.join("reports").join("recompute-consistency.json").is_file());
        assert!(batch_dir.join("manifest.json").is_file());

        // 台账：批次状态 + 结论 + 句柄映射 + 原文行引用 + 迁移链
        let conn = open_ledger(&paths);
        let batch = audit::get_batch(&conn, "task42b").unwrap();
        assert_eq!(batch.state, "RECOMPUTED");
        let conclusions = audit::conclusions_for_batch(&conn, "task42b").unwrap();
        assert_eq!(conclusions.len(), lb.verdicts_count);
        assert!(!conclusions.is_empty());
        let c0 = &conclusions[0];
        assert!(c0.item_id.contains('|'), "item_id 应为四元组拼接");
        assert_eq!(c0.verdict, "NAMED");
        let handles = audit::handles_for_conclusion(&conn, c0.id).unwrap();
        assert!(!handles.is_empty(), "每条结论须挂证据句柄");
        for h in &handles {
            assert!(h.handle.starts_with("ccr:"));
            assert!(h.source_line_no.is_some(), "句柄映射须带原文行号");
        }
        let transitions = audit::transitions_for_batch(&conn, "task42b").unwrap();
        let chain: Vec<&str> = transitions.iter().map(|t| t.to_state.as_str()).collect();
        assert_eq!(
            chain,
            vec!["ROUTED", "COMPRESSED", "RECOMPUTED"],
            "状态迁移链应逐步落台账"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// PROOF 2：同内容重复起批去重（不产生第二份结论），异内容冲突进 errors 不静默覆盖。
    #[test]
    fn process_inbox_dedupes_and_surfaces_conflicts() {
        let (paths, root) = setup_root("dedup");
        let r1 = process_inbox(&paths).unwrap();
        assert_eq!(r1.landed.len(), 1);
        let r2 = process_inbox(&paths).unwrap();
        assert!(r2.landed.is_empty(), "重复落地应去重跳过");
        assert_eq!(r2.deduped, vec!["task42b".to_string()]);
        let conn = open_ledger(&paths);
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM conclusions WHERE batch_ref = 'task42b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n as usize, r1.landed[0].verdicts_count, "去重不得重复落结论");

        // 同批次号换内容 → 冲突报错（可操作提示），不静默覆盖
        std::fs::write(
            root.join("cost-inbox").join("task42b_detail.csv"),
            "changed,content\n",
        )
        .unwrap();
        let r3 = process_inbox(&paths).unwrap();
        assert!(
            r3.errors.iter().any(|e| e.contains("批次号冲突")),
            "异内容应报冲突：{:?}",
            r3.errors
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// PROOF 3：归组失败（缺预算表）给可操作提示。
    #[test]
    fn process_inbox_grouping_error_is_actionable() {
        let (paths, root) = setup_root("grouping");
        std::fs::remove_file(root.join("cost-inbox").join("task42b_budget.xlsx")).unwrap();
        let err = process_inbox(&paths).unwrap_err();
        assert!(err.contains("缺预算表") || err.contains("预算"), "提示应可操作：{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// PROOF 4：四区详情——summary 数字 / rows 契约字段 / submit 指纹与状态灯（未提交 idle/pending）。
    #[test]
    fn batch_detail_matches_data_contract() {
        let (paths, root) = setup_root("detail");
        process_inbox(&paths).unwrap();
        let conn = open_ledger(&paths);
        let d = batch_detail(&paths, &conn, "task42b").unwrap();

        assert_eq!(d["batch"]["batch_ref"].as_str().unwrap(), "task42b");
        assert!(d["batch"]["state"].as_str().unwrap() == "RECOMPUTED");
        assert!(!d["batch"]["period"].as_str().unwrap().is_empty(), "期间应可从行归一");
        assert!(d["summary"]["total_amount"].as_str().unwrap().contains(','), "总额应千分位");
        let vc = d["summary"]["variance_count"].as_u64().unwrap();
        assert!(vc >= 1);
        assert_eq!(d["summary"]["recompute_consistency"].as_str().unwrap(), "100.0000%");
        let rows = d["rows"].as_array().unwrap();
        assert_eq!(rows.len() as u64, vc);
        let r0 = &rows[0];
        for field in [
            "item_id", "cost_center", "cost_item", "cost_element", "period",
            "actual_amount", "variance_amount", "variance_rate", "direction",
            "flags", "basis", "checked", "evidence_handles", "source_line_nos",
        ] {
            assert!(r0.get(field).is_some(), "行缺契约字段 {field}");
        }
        assert!(r0["evidence_handles"].as_array().unwrap().len() >= 1);
        assert!(!r0["checked"].as_bool().unwrap());
        // 待勾选数 = 可勾选条目数（尚未勾选）
        let checkable = rows
            .iter()
            .filter(|r| r["evidence_handles"].as_array().map(|a| !a.is_empty()).unwrap_or(false))
            .count();
        assert_eq!(d["summary"]["pending_check"].as_u64().unwrap() as usize, checkable);
        // 提交条：指纹 8 位十六进制；未配置端点；未提交
        let fp = d["submit"]["idempotency_fingerprint"].as_str().unwrap();
        assert_eq!(fp.len(), 8);
        assert!(fp.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(d["submit"]["target_system"].as_str().unwrap().contains("未配置")
            || !d["submit"]["target_system"].as_str().unwrap().is_empty());
        assert!(["idle", "pending"].contains(&d["submit"]["status_lamp"].as_str().unwrap()));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// PROOF 5：证据回查——句柄取回原始明细行 + 行号 + 命中片段（收费项目名）；
    /// 坏句柄 / 文件被移走给可读错误（前端据此禁止勾选）。
    #[test]
    fn get_evidence_resolves_and_fails_readably() {
        let (paths, root) = setup_root("evidence");
        process_inbox(&paths).unwrap();
        let conn = open_ledger(&paths);
        let conclusions = audit::conclusions_for_batch(&conn, "task42b").unwrap();
        let handles = audit::handles_for_conclusion(&conn, conclusions[0].id).unwrap();
        let handle = &handles[0].handle;

        let ev = get_evidence(&paths, &conn, handle).expect("句柄应可回查");
        assert!(!ev.raw_line.is_empty(), "应取回原始明细行");
        assert!(ev.line_no >= 1, "应带行号");
        assert!(!ev.file.is_empty(), "应带来源文件");
        assert!(ev.verified);
        assert_eq!(
            ev.snippet, conclusions[0].cost_item,
            "命中片段应为收费项目名（定位词）"
        );
        assert!(ev.raw_line.contains(&ev.snippet));

        // 坏句柄 → 可读错误
        let err = get_evidence(&paths, &conn, "ccr:000000000000000000000000").unwrap_err();
        assert!(err.contains("未关联任何结论"), "坏句柄错误应可读：{err}");
        // 原始文件被移走 → 可读错误（禁止勾选的语义来源）
        let detail_path = manifest_detail(&paths, "task42b").unwrap();
        std::fs::remove_file(std::path::Path::new(&detail_path)).unwrap();
        let err2 = get_evidence(&paths, &conn, handle).unwrap_err();
        assert!(err2.contains("不存在") || err2.contains("取不回"), "文件缺失错误应可读：{err2}");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn manifest_detail(paths: &AppPaths, batch_ref: &str) -> Option<String> {
        let t = std::fs::read_to_string(
            paths.batches.join(batch_ref).join("manifest.json"),
        )
        .ok()?;
        let v: Value = serde_json::from_str(&t).ok()?;
        v["inputs"]["detail"].as_str().map(|s| s.to_string())
    }

    /// PROOF 6：勾选落台账 + 全部勾选推进 REVIEWED；重启后勾选态保留（新连接读回）。
    #[test]
    fn record_check_persists_and_advances_reviewed() {
        let (paths, root) = setup_root("check");
        process_inbox(&paths).unwrap();
        let conn = open_ledger(&paths);
        let d = batch_detail(&paths, &conn, "task42b").unwrap();
        let rows = d["rows"].as_array().unwrap().clone();
        let mut pending = rows.len();
        for r in &rows {
            if r["evidence_handles"].as_array().map(|a| a.is_empty()).unwrap_or(true) {
                continue;
            }
            let item_id = r["item_id"].as_str().unwrap();
            let left = record_check(&paths, "task42b", item_id, true, "finance").unwrap();
            pending = left;
        }
        assert_eq!(pending, 0, "全部勾选后待勾选应为 0");
        // 新连接读回（模拟重启）：勾选态仍在
        let conn2 = open_ledger(&paths);
        let checked = audit::checked_items_for_batch(&conn2, "task42b").unwrap();
        assert!(checked.values().all(|v| *v), "重启后勾选态应保留");
        let batch = audit::get_batch(&conn2, "task42b").unwrap();
        assert_eq!(batch.state, "REVIEWED", "全部勾选应推进 REVIEWED");
        let transitions = audit::transitions_for_batch(&conn2, "task42b").unwrap();
        assert!(transitions.iter().any(|t| t.to_state == "REVIEWED" && t.operator == "finance"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// PROOF 7：提交——未勾选拒发；勾选完成后 MockTransport 成功 ⇒ 回执落台账 + SUBMITTED。
    #[test]
    fn submit_requires_all_checked_then_succeeds_with_injected_transport() {
        let (paths, root) = setup_root("submit");
        process_inbox(&paths).unwrap();
        let conn = open_ledger(&paths);

        // 未勾选 → 拒发（唯一人工确认点）
        let err = submit_reviewed(&paths, "task42b", None).unwrap_err();
        assert!(err.contains("未勾选"), "未勾选应拒发：{err}");

        // 全部勾选 → REVIEWED
        let d = batch_detail(&paths, &conn, "task42b").unwrap();
        for r in d["rows"].as_array().unwrap() {
            if r["evidence_handles"].as_array().map(|a| a.is_empty()).unwrap_or(true) {
                continue;
            }
            record_check(&paths, "task42b", r["item_id"].as_str().unwrap(), true, "finance").unwrap();
        }
        assert_eq!(audit::get_batch(&conn, "task42b").unwrap().state, "REVIEWED");

        // 注入 MockTransport（协议边界不变：仍走 Submitter::submit_batch 分片/幂等/回执语义）
        let transport = Box::new(submit::MockTransport::new(vec![submit::MockTransport::resp(
            201,
            Some("R-TASK42-001"),
        )]));
        let result = submit_reviewed(&paths, "task42b", Some(transport)).unwrap();
        assert_eq!(result.status, "submitted");
        assert_eq!(result.receipt_no.as_deref(), Some("R-TASK42-001"));
        assert_eq!(result.state, "SUBMITTED");
        let receipt = audit::latest_receipt_for_batch(&conn, "task42b").unwrap().unwrap();
        assert_eq!(receipt.receipt_no, "R-TASK42-001");
        assert_eq!(receipt.status, 201);
        let transitions = audit::transitions_for_batch(&conn, "task42b").unwrap();
        assert!(transitions.iter().any(|t| t.from_state == "REVIEWED" && t.to_state == "SUBMITTED"));

        // 详情回读：状态灯绿（submitted）+ 回执号
        let d2 = batch_detail(&paths, &conn, "task42b").unwrap();
        assert_eq!(d2["submit"]["status_lamp"].as_str().unwrap(), "submitted");
        assert_eq!(d2["submit"]["receipt_no"].as_str().unwrap(), "R-TASK42-001");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// PROOF 8：取消——非终态可取消（FAILED + 迁移台账）；终态不可取消。
    #[test]
    fn cancel_batch_marks_failed_and_protects_terminal() {
        let (paths, root) = setup_root("cancel");
        process_inbox(&paths).unwrap();
        let conn = open_ledger(&paths);
        let msg = cancel_batch(&conn, "task42b", "人工取消（测试）").unwrap();
        assert!(msg.contains("已取消"));
        assert_eq!(audit::get_batch(&conn, "task42b").unwrap().state, "FAILED");
        let transitions = audit::transitions_for_batch(&conn, "task42b").unwrap();
        assert!(transitions.iter().any(|t| t.to_state == "FAILED" && t.reason.contains("人工取消")));
        // 再取消 → 报错（已处于取消态）
        let err = cancel_batch(&conn, "task42b", "再取消").unwrap_err();
        assert!(err.contains("取消/拒收态"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// PROOF 9：审计包导出——zip 产物 + 结论条数 + 导出留痕。
    #[test]
    fn export_audit_writes_zip_and_trails() {
        let (paths, root) = setup_root("export");
        process_inbox(&paths).unwrap();
        let msg = export_audit(&paths, "task42b").unwrap();
        assert!(msg.contains("审计包已导出"), "{msg}");
        let zips: Vec<PathBuf> = std::fs::read_dir(&paths.out)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x == "zip").unwrap_or(false))
            .collect();
        assert_eq!(zips.len(), 1);
        let conn = open_ledger(&paths);
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM check_records WHERE batch_ref = 'task42b' AND action LIKE 'audit_export:%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "导出须留痕台账");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// PROOF 10：脏数据预览——隔离区前 5 行（样例含脏行）。
    #[test]
    fn dirty_preview_returns_first_five() {
        let (paths, root) = setup_root("dirty");
        process_inbox(&paths).unwrap();
        let rows = get_dirty_preview(&paths, "task42b").unwrap();
        assert!(!rows.is_empty(), "样例应含隔离行");
        assert!(rows.len() <= 5);
        assert!(rows[0].line_no >= 1);
        assert!(!rows[0].reason.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// PROOF 11：运行期配置——读默认值；改门控阈值留痕 + 原子写 + 读回（下一批生效语义）。
    #[test]
    fn config_roundtrip_with_trail() {
        let (paths, root) = setup_root("config");
        let c0 = get_config(&paths).unwrap();
        assert_eq!(c0["gate_variance_rate_pct"].as_str().unwrap(), "5");
        assert_eq!(c0["absolute_amount_threshold"].as_str().unwrap(), "1000");
        assert_eq!(c0["shard_threshold"].as_u64().unwrap(), 50);
        let c1 = set_config(&paths, "gate_variance_rate_pct", "7").unwrap();
        assert_eq!(c1["gate_variance_rate_pct"].as_str().unwrap(), "7");
        // 文件已原子写
        assert!(paths.config.is_file());
        // 留痕台账可查旧值新值
        let conn = open_ledger(&paths);
        let changes = audit::config_changes_for(&conn, "gate_variance_rate_pct").unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].old_value, "5");
        assert_eq!(changes[0].new_value, "7");
        // 非法值 → 可读错误
        let err = set_config(&paths, "gate_variance_rate_pct", "abc").unwrap_err();
        assert!(err.contains("数字"));
        let _ = std::fs::remove_dir_all(&root);
    }
}