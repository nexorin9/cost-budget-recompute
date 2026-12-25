//! 命令行入口：内核的子命令。
//!
//! 本轮落 `slice`（端到端竖切）与 `recompute-check`（复算一致性闸门，task id 8）。
//! 后续的 doctor / run / replay 由运维 CLI 任务（task id 45）补齐。

use crate::error::{CostReviewError, Result};
use crate::slice;
use clap::{Parser, Subcommand};
use std::path::Path;

/// 成本预算复算系统 · 机制内核。
#[derive(Debug, Parser)]
#[command(
    name = "costreview-core",
    version,
    about = "成本预算复算系统 · 机制内核（内容分派 / 原文证据句柄 / 复算等式闸门）"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

/// 内核子命令。
#[derive(Debug, Subcommand)]
pub enum Command {
    /// 端到端竖切：明细 CSV + 预算表 → 偏差候选与证据句柄。
    Slice {
        /// 成本明细 CSV 路径（UTF-8 / GB18030）。
        #[arg(long = "in", value_name = "CSV")]
        input: String,
        /// 预算表 xlsx 路径。
        #[arg(long, value_name = "XLSX")]
        budget: String,
        /// 产物输出目录（写 verdicts.csv 与 handle_check.txt）。
        #[arg(long, default_value = "out", value_name = "DIR")]
        out: String,
    },
    /// 复算一致性闸门：压缩视图 vs 原文重算逐项相等，任一不一致即拒发（task id 8）。
    RecomputeCheck {
        /// 成本明细 CSV 路径。
        #[arg(long = "detail", value_name = "CSV")]
        detail: String,
        /// 预算表 xlsx 路径。
        #[arg(long, value_name = "XLSX")]
        budget: String,
        /// 报告输出目录（写 recompute-consistency.json / perf.json / recompute-mismatch.csv）。
        #[arg(long, default_value = "reports", value_name = "DIR")]
        reports: String,
    },
    /// 排障导出：输出与界面同款的批次详情 JSON + 全量句柄回查快照
    /// （核对台账、前端数据与证据可回查性；task id 42）。
    Dump {
        /// 批次号。
        #[arg(long, value_name = "REF")]
        batch: String,
        /// 应用根目录（默认当前目录；台账在 <root>/data/ledger.db）。
        #[arg(long, value_name = "DIR")]
        root: Option<String>,
    },
}

/// 执行子命令。
pub fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Slice {
            input,
            budget,
            out,
        } => slice::run(
            Path::new(&input),
            Path::new(&budget),
            Path::new(&out),
        ),
        Command::RecomputeCheck {
            detail,
            budget,
            reports,
        } => recompute_check(Path::new(&detail), Path::new(&budget), Path::new(&reports)),
        Command::Dump { batch, root } => dump(&batch, root.as_deref()),
    }
}

/// dump 的子命令错误映射（台账/产物路径可定位）。
fn dump_io_err(path: &Path, e: impl std::fmt::Display) -> CostReviewError {
    CostReviewError::Io {
        path: path.display().to_string(),
        source: std::io::Error::other(e.to_string()),
    }
}

/// 排障导出：批次详情（界面四区同款 JSON）+ 全量证据句柄回查快照。
fn dump(batch: &str, root: Option<&str>) -> Result<()> {
    use crate::audit;
    use crate::batchops::{self, AppPaths};
    use serde_json::json;

    let root_path = Path::new(root.unwrap_or("."));
    let paths = AppPaths::from_root(root_path.to_path_buf());
    let conn = batchops::open_ledger(&paths).map_err(|e| dump_io_err(&paths.ledger, e))?;
    let detail = batchops::batch_detail(&paths, &conn, batch)
        .map_err(|e| dump_io_err(&paths.ledger, e))?;

    let conclusions =
        audit::conclusions_for_batch(&conn, batch).map_err(|e| dump_io_err(&paths.ledger, e))?;
    let mut evidence = serde_json::Map::new();
    let (mut ok_count, mut err_count) = (0usize, 0usize);
    for c in &conclusions {
        let handles =
            audit::handles_for_conclusion(&conn, c.id).map_err(|e| dump_io_err(&paths.ledger, e))?;
        for h in &handles {
            match batchops::get_evidence(&paths, &conn, &h.handle) {
                Ok(ev) => {
                    ok_count += 1;
                    evidence.insert(h.handle.clone(), json!(ev));
                }
                Err(e) => {
                    err_count += 1;
                    evidence.insert(h.handle.clone(), json!({ "error": e }));
                }
            }
        }
    }

    let dump_dir = paths.batches.join(batch).join("dump");
    std::fs::create_dir_all(&dump_dir).map_err(|e| dump_io_err(&dump_dir, e))?;
    let detail_path = dump_dir.join("detail.json");
    std::fs::write(
        &detail_path,
        serde_json::to_string_pretty(&detail).unwrap_or_default(),
    )
    .map_err(|e| dump_io_err(&detail_path, e))?;
    let evidence_path = dump_dir.join("evidence.json");
    std::fs::write(
        &evidence_path,
        serde_json::to_string_pretty(&serde_json::Value::Object(evidence)).unwrap_or_default(),
    )
    .map_err(|e| dump_io_err(&evidence_path, e))?;

    println!(
        "dump 导出：批次 {batch} → {}（详情）+ {}（证据回查 成功 {ok_count} / 失败 {err_count}）",
        detail_path.display(),
        evidence_path.display()
    );
    Ok(())
}

/// 复算一致性闸门：对同一批明细 + 预算跑「压缩视图聚合」与「原文重算」两条路径，
/// 逐单元格比对金额 / 差异率 / flags；一致率 100% 才放行，任一不一致即拒发（非零退出）
/// 并落 `reports/recompute-mismatch.csv`。一致率与运行时长落 `reports/recompute-consistency.json`
/// 与 `reports/perf.json`。
fn recompute_check(detail: &Path, budget: &Path, reports: &Path) -> Result<()> {
    use crate::aggregate::build_view;
    use crate::budget::read_budget_xlsx;
    use crate::ingest::file_drop::read_detail_csv;
    use crate::recompute::{run_gate, write_consistency_json, write_mismatch_csv, write_perf_json};
    use std::time::Instant;

    std::fs::create_dir_all(reports).map_err(|e| CostReviewError::Io {
        path: reports.display().to_string(),
        source: e,
    })?;

    let start = Instant::now();
    let detail_outcome = read_detail_csv(detail)?;
    let budget_rows = read_budget_xlsx(budget)?;
    // 压缩视图（pipeline 产出）+ 原文重算（独立重跑聚合）→ 逐项比对。
    let produced = build_view(&detail_outcome.rows, &budget_rows);
    let gate = run_gate(&produced, &detail_outcome.rows, &budget_rows);
    let elapsed = start.elapsed();

    write_consistency_json(&reports.join("recompute-consistency.json"), &gate)?;
    write_perf_json(&reports.join("perf.json"), &gate, elapsed, detail_outcome.rows.len())?;

    if !gate.all_consistent {
        let mismatch_path = reports.join("recompute-mismatch.csv");
        write_mismatch_csv(&mismatch_path, &gate)?;
        return Err(CostReviewError::RecomputeMismatch {
            count: gate.mismatches.len(),
            path: mismatch_path.display().to_string(),
        });
    }

    println!(
        "复算一致性闸门：放行 — 一致率 {}（{} / {} 格），明细 {} 行，预算 {} 行，耗时 {:?}",
        gate.consistency_rate,
        gate.numerator,
        gate.denominator,
        detail_outcome.rows.len(),
        budget_rows.len(),
        elapsed
    );
    Ok(())
}
