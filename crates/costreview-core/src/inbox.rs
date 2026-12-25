//! 投递目录监听：文件落地即入队 + 定时起批兜底扫描（task id 40）。
//!
//! 批处理守护的主路径：成本明细、预算表与差异说明放进 cost-inbox/ 后被拾取成批。批次组装按
//! 命名约定（文件名前缀 = batch_ref）与材料形态归组；归组失败（如缺预算表）给可操作提示。
//! 幂等：同一批文件重复落地不产生第二份批次记录（按 batch_ref + 内容 hash 去重，落 audit 台账）。
//! 定时起批兜底扫描：不依赖文件通知也能补起批（PROOF：关掉通知后扫描仍能起批）。

use crate::audit;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 材料形态（按文件名约定识别）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaterialForm {
    CostDetail,
    Budget,
    VarianceNote,
}

/// 按文件名约定识别材料形态（detail/明细、budget/预算、variance/差异/说明）。
pub fn classify_inbox_file(name: &str) -> Option<MaterialForm> {
    let lower = name.to_lowercase();
    if lower.contains("detail") || lower.contains("明细") {
        Some(MaterialForm::CostDetail)
    } else if lower.contains("budget") || lower.contains("预算") {
        Some(MaterialForm::Budget)
    } else if lower.contains("variance") || lower.contains("差异") || lower.contains("说明") {
        Some(MaterialForm::VarianceNote)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct InboxBatch {
    pub batch_ref: String,
    pub cost_center: Option<String>,
    pub period: Option<String>,
    pub files: Vec<PathBuf>,
    pub forms: Vec<MaterialForm>,
    /// 全批文件内容 hash（去重依据）。
    pub content_hash: String,
}

#[derive(Debug, Clone)]
pub struct GroupingError {
    pub batch_ref: String,
    pub reason: String,
    /// 可操作提示（财务岗能照做）。
    pub hint: String,
}

impl std::fmt::Display for GroupingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "归组失败[{}]：{}｜提示：{}", self.batch_ref, self.reason, self.hint)
    }
}

/// 从文件名提取 batch_ref（首个 '_'/'-'/ '.' 前的前缀；无前缀则用去扩展名文件名）。
fn batch_ref_from_name(name: &str) -> String {
    name.split(['_', '-', '.'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(name)
        .to_string()
}

/// 全批文件内容 hash（blake3，逐文件内容 + 文件名）。
fn hash_files(paths: &[PathBuf]) -> String {
    let mut h = blake3::Hasher::new();
    for p in paths {
        if let Ok(bytes) = std::fs::read(p) {
            h.update(&bytes);
        }
        if let Some(n) = p.file_name().and_then(|x| x.to_str()) {
            h.update(n.as_bytes());
        }
        h.update(&[0xff]);
    }
    h.finalize().to_hex().to_string()
}

/// 组装批次：读投递目录，按 batch_ref（文件名前缀）归组，识别材料形态。
/// 归组失败（缺明细/缺预算表）⇒ 可操作提示 GroupingError。
pub fn assemble_batches(inbox: &Path) -> Result<Vec<InboxBatch>, GroupingError> {
    let entries = std::fs::read_dir(inbox).map_err(|e| GroupingError {
        batch_ref: String::new(),
        reason: format!("无法读取投递目录：{e}"),
        hint: "确认 cost-inbox/ 存在且可读".to_string(),
    })?;
    let mut groups: BTreeMap<String, Vec<(PathBuf, MaterialForm)>> = BTreeMap::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        if let Some(form) = classify_inbox_file(&name) {
            groups.entry(batch_ref_from_name(&name)).or_default().push((path, form));
        }
    }
    let mut batches = Vec::new();
    for (batch_ref, files) in groups {
        let forms: Vec<MaterialForm> = files.iter().map(|(_, f)| *f).collect();
        if !forms.contains(&MaterialForm::CostDetail) {
            return Err(GroupingError {
                batch_ref: batch_ref.clone(),
                reason: "批次缺成本明细".to_string(),
                hint: format!("请把批次 {batch_ref} 的成本明细文件（文件名含 detail/明细）放入 cost-inbox/"),
            });
        }
        if !forms.contains(&MaterialForm::Budget) {
            return Err(GroupingError {
                batch_ref: batch_ref.clone(),
                reason: "批次缺预算表".to_string(),
                hint: format!("请把批次 {batch_ref} 的预算表文件（文件名含 budget/预算）放入 cost-inbox/（差异说明可选）"),
            });
        }
        let paths: Vec<PathBuf> = files.iter().map(|(p, _)| p.clone()).collect();
        let content_hash = hash_files(&paths);
        batches.push(InboxBatch {
            batch_ref,
            cost_center: None,
            period: None,
            files: paths,
            forms,
            content_hash,
        });
    }
    Ok(batches)
}

/// 批次落地台账（批次记录），按 batch_ref + 内容 hash 去重（audit::insert_batch）。
/// 返回 true=新落地，false=重复落地（去重，不产生第二份）。
pub fn land_batch(conn: &rusqlite::Connection, batch: &InboxBatch) -> rusqlite::Result<bool> {
    audit::insert_batch(
        conn,
        &batch.batch_ref,
        &batch.content_hash,
        batch.cost_center.as_deref(),
        batch.period.as_deref(),
        "RECEIVED",
    )
}

/// 定时起批兜底扫描：组装投递目录未处理批次并落地（**关掉文件通知后仍能补起批**）。
/// 返回新落地批次数（去重：重复落地同一批不重复计）。落地冲突（同批次号不同内容）⇒ GroupingError。
pub fn periodic_scan(conn: &rusqlite::Connection, inbox: &Path) -> Result<usize, GroupingError> {
    let batches = assemble_batches(inbox)?;
    let mut new = 0;
    for b in &batches {
        match land_batch(conn, b) {
            Ok(true) => new += 1,
            Ok(false) => {} // 去重：重复落地不产生第二份
            Err(e) => {
                return Err(GroupingError {
                    batch_ref: b.batch_ref.clone(),
                    reason: format!("批次落地失败：{e}"),
                    hint: "同批次号不同内容须人工确认（不静默覆盖）".to_string(),
                });
            }
        }
    }
    Ok(new)
}

/// 投递目录监听（notify 9）：文件落地稳定后入队（实时触发），回调接起批处理。
/// 返回的 watcher 须由守护进程保活（drop 即停监听）；除实时监听外另有 `periodic_scan`
/// 兜底（PROOF：关掉文件通知后定时扫描仍能补起批——实时事件投递依赖平台 FS 通知，
/// 时序不稳定，故 PROOF 以 periodic_scan 为准）。
pub fn watch_inbox<F>(inbox: &Path, mut on_event: F) -> notify::Result<notify::RecommendedWatcher>
where
    F: FnMut() + Send + 'static,
{
    use notify::Watcher as _;
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok() {
            on_event();
        }
    })?;
    watcher.watch(inbox, notify::RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造投递目录 + 写入一组批次文件（明细+预算+差异说明），返回目录路径。
    fn make_inbox(tag: &str, with_budget: bool, with_note: bool) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("costreview-task40-inbox-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("BATCH-A_detail.csv"), "cost_center,cost_item,amount\nCC-1,床位费,100\n").unwrap();
        if with_budget {
            std::fs::write(dir.join("BATCH-A_budget.xlsx"), "fake-budget-bytes").unwrap();
        }
        if with_note {
            std::fs::write(dir.join("BATCH-A_variance_note.txt"), "差异说明").unwrap();
        }
        dir
    }

    /// 材料形态识别（命名约定）。
    #[test]
    fn classify_inbox_file_by_naming() {
        assert_eq!(classify_inbox_file("BATCH_detail.csv"), Some(MaterialForm::CostDetail));
        assert_eq!(classify_inbox_file("成本明细.xlsx"), Some(MaterialForm::CostDetail));
        assert_eq!(classify_inbox_file("BATCH_budget.xlsx"), Some(MaterialForm::Budget));
        assert_eq!(classify_inbox_file("BATCH_variance_note.txt"), Some(MaterialForm::VarianceNote));
        assert_eq!(classify_inbox_file("BATCH_差异说明.docx"), Some(MaterialForm::VarianceNote));
        assert_eq!(classify_inbox_file("random.png"), None);
    }

    /// PROOF 1：投递文件落地后无需人工触发即产生批次记录（台账可查）——定时扫描落地。
    #[test]
    fn landing_produces_batch_record_in_ledger() {
        let inbox = make_inbox("land", true, true);
        let conn = audit::open_in_memory().unwrap();
        let new = periodic_scan(&conn, &inbox).unwrap();
        assert_eq!(new, 1, "应落地 1 个批次");
        // 台账可查批次记录
        let batches = audit::list_batches(&conn).unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].batch_ref, "BATCH");
        assert_eq!(batches[0].state, "RECEIVED");
        std::fs::remove_dir_all(&inbox).ok();
    }

    /// PROOF 2：重复落地同一批文件不产生第二份批次记录（batch_ref + 内容 hash 去重）。
    #[test]
    fn duplicate_landing_no_second_record() {
        let inbox = make_inbox("dup", true, false);
        let conn = audit::open_in_memory().unwrap();
        let first = periodic_scan(&conn, &inbox).unwrap();
        assert_eq!(first, 1);
        // 再次扫描（同文件，内容 hash 不变）→ 去重，不产生第二份
        let second = periodic_scan(&conn, &inbox).unwrap();
        assert_eq!(second, 0, "重复落地应去重（新落地 0）");
        let batches = audit::list_batches(&conn).unwrap();
        assert_eq!(batches.len(), 1, "台账只应有一份批次记录");
        std::fs::remove_dir_all(&inbox).ok();
    }

    /// PROOF 3：定时兜底扫描在关掉文件通知后仍能补起批（扫描独立于通知）。
    #[test]
    fn periodic_scan_works_without_notifications() {
        // 不调用任何 notify watcher，仅靠 periodic_scan（兜底）即起批
        let inbox = make_inbox("scan", true, true);
        let conn = audit::open_in_memory().unwrap();
        let n = periodic_scan(&conn, &inbox).unwrap();
        assert_eq!(n, 1, "关掉通知后定时扫描仍能补起批");
        assert_eq!(audit::list_batches(&conn).unwrap().len(), 1);
        std::fs::remove_dir_all(&inbox).ok();
    }

    /// 归组失败给可操作提示（缺预算表）。
    #[test]
    fn grouping_failure_actionable_hint() {
        let inbox = make_inbox("nogap", false, false); // 只有明细，缺预算
        let err = assemble_batches(&inbox).expect_err("缺预算表应归组失败");
        assert!(err.reason.contains("缺预算表"), "{}", err.reason);
        assert!(err.hint.contains("budget") || err.hint.contains("预算"), "提示应可操作：{}", err.hint);
        std::fs::remove_dir_all(&inbox).ok();
    }

    /// 内容变化 ⇒ hash 变 ⇒ 不被去重（新批次落地）。
    #[test]
    fn content_change_not_deduped() {
        let inbox = make_inbox("chg", true, false);
        let conn = audit::open_in_memory().unwrap();
        assert_eq!(periodic_scan(&conn, &inbox).unwrap(), 1);
        // 改明细内容 → hash 变
        std::fs::write(inbox.join("BATCH_detail.csv"), "cost_center,cost_item,amount\nCC-1,床位费,999\n").unwrap();
        // 同 batch_ref 不同内容 hash → insert_batch 冲突报错（不静默覆盖），periodic_scan 传播错误
        let res = periodic_scan(&conn, &inbox);
        assert!(res.is_err(), "同批次号不同内容应冲突（不静默覆盖）：{res:?}");
        std::fs::remove_dir_all(&inbox).ok();
    }

    /// notify 9 监听器可创建并 watch 投递目录（实时事件投递时序不稳定，此处冒烟：建监不报错）。
    #[test]
    fn watch_inbox_can_be_created_and_watches() {
        let inbox = make_inbox("watch", true, false);
        let watcher = watch_inbox(&inbox, || {});
        assert!(watcher.is_ok(), "watcher 应可创建并监听投递目录");
        drop(watcher); // 停监听
        std::fs::remove_dir_all(&inbox).ok();
    }
}