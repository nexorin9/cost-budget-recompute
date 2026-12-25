#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! 成本预算复算系统 · 桌面常驻外壳（Tauri v2）。
//!
//! 系统托盘（tauri::tray，feature tray-icon）：菜单四项——打开窗口 / 打开投递目录 / 立即起批 / 退出；
//! 角标 tooltip 显示「N 批待复核」（读本机台账 audit::pending_review_count，随批次状态变化刷新）。
//! 窗口加载 crates/costreview-app/ui/ 静态产物（构建期拷贝，运行时不依赖 Node 与外网）。
//!
//! Tauri 命令（task 42 接真实数据）：批次列表 / 批次详情（四区契约结构）/ 证据回查 / 勾选 /
//! 起批处理 / 提交 / 取消 / 审计导出 / 脏数据预览 / 运行期配置——业务层不直接碰 SQLite，
//! 一律委托 costreview_core::batchops 与 costreview_core::audit。
//!
//! 常驻守护：启动后投递目录监听（notify 实时事件）+ 定时兜底扫描（30s）自动起批处理，
//! 与托盘「立即起批」、顶栏按钮同一条处理路径（process_inbox，互斥锁防重入）。

use costreview_core::{audit, batchops};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::Manager;

const TRAY_ID: &str = "main-tray";

// ────────────────────────── 应用根路径解析 ──────────────────────────

/// 应用根目录：开发态从 exe 向上找产品根（含 Cargo.toml / data / cost-inbox）；
/// 安装态（NSIS 把 exe 放进用户可写目录）直接用 exe 所在目录，data/ 与 cost-inbox/ 随其创建。
fn app_root() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|x| x.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let mut candidate = exe_dir.clone();
    for _ in 0..5 {
        if candidate.join("Cargo.toml").is_file()
            || candidate.join("data").is_dir()
            || candidate.join("cost-inbox").is_dir()
        {
            return candidate;
        }
        match candidate.parent() {
            Some(p) => candidate = p.to_path_buf(),
            None => break,
        }
    }
    exe_dir
}

/// 刷新托盘角标：待复核批数（非终态批次计数）。
fn refresh_tray_badge<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let paths = app.state::<Arc<batchops::AppPaths>>();
    let pending = batchops::open_ledger(&paths)
        .and_then(|conn| audit::pending_review_count(&conn).map_err(|e| e.to_string()))
        .unwrap_or(0);
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(format!("成本预算复算 · {pending} 批待复核")));
    }
}

/// 起批处理（托盘菜单 / 顶栏按钮 / 后台守护共用）：处理 + 角标刷新；互斥锁防重入。
fn run_start_batch<R: tauri::Runtime>(app: &tauri::AppHandle<R>, busy: &Arc<Mutex<bool>>) -> Result<batchops::ProcessReport, String> {
    let Ok(_guard) = busy.try_lock() else {
        return Err("已有起批任务在处理中，请稍候再试".to_string());
    };
    let paths = app.state::<Arc<batchops::AppPaths>>();
    let report = batchops::process_inbox(&paths)?;
    refresh_tray_badge(app);
    Ok(report)
}

// ────────────────────────── Tauri 命令（委托 batchops/audit，不直接碰 SQLite）──────────────────────────

/// 批次列表 + 待复核批数（顶栏批次切换器与托盘角标数据源）。
#[tauri::command(rename_all = "camelCase")]
fn list_batches(state: tauri::State<'_, Arc<batchops::AppPaths>>) -> Result<serde_json::Value, String> {
    let conn = batchops::open_ledger(&state)?;
    let batches = audit::list_batches(&conn).map_err(|e| e.to_string())?;
    let pending = audit::pending_review_count(&conn).map_err(|e| e.to_string())?;
    Ok(json!({ "batches": batches, "pending_review": pending }))
}

/// 批次详情：四区契约结构（batch / summary / rows / submit，见 ui/DATA-CONTRACT.md）。
#[tauri::command(rename_all = "camelCase")]
fn get_batch_detail(
    batch_ref: String,
    state: tauri::State<'_, Arc<batchops::AppPaths>>,
) -> Result<serde_json::Value, String> {
    let conn = batchops::open_ledger(&state)?;
    batchops::batch_detail(&state, &conn, &batch_ref)
}

/// 证据回查：句柄 → 原始明细行 + 行号 + 命中片段（取不回给可读错误，前端禁止勾选该条）。
#[tauri::command(rename_all = "camelCase")]
fn get_evidence(
    handle: String,
    state: tauri::State<'_, Arc<batchops::AppPaths>>,
) -> Result<batchops::EvidenceRow, String> {
    let conn = batchops::open_ledger(&state)?;
    batchops::get_evidence(&state, &conn, &handle)
}

/// 逐条勾选（唯一的人工确认点）：落台账 + 全部勾选后推进 REVIEWED；返回新的待勾选数。
#[tauri::command(rename_all = "camelCase")]
fn toggle_check(
    batch_ref: String,
    item_id: String,
    checked: bool,
    state: tauri::State<'_, Arc<batchops::AppPaths>>,
) -> Result<usize, String> {
    batchops::record_check(&state, &batch_ref, &item_id, checked, "finance")
}

/// 起批：拾取 cost-inbox/ 落地文件成批并处理（返回报告：落地 / 去重 / 可操作错误）。
#[tauri::command(rename_all = "camelCase")]
fn start_batch(
    app: tauri::AppHandle,
    busy: tauri::State<'_, Arc<Mutex<bool>>>,
) -> Result<batchops::ProcessReport, String> {
    run_start_batch(&app, &busy)
}

/// 提交：服务端复核勾选 → 幂等键 → 真实出站协议（凭据只从环境变量读）→ 回执落台账 → 状态推进。
#[tauri::command(rename_all = "camelCase")]
fn submit_batch(
    batch_ref: String,
    state: tauri::State<'_, Arc<batchops::AppPaths>>,
) -> Result<batchops::SubmitResult, String> {
    batchops::submit_reviewed(&state, &batch_ref, None)
}

/// 取消本批：非终态标记 FAILED 并记迁移台账；终态（已提交类）不可取消。
#[tauri::command(rename_all = "camelCase")]
fn cancel_batch(
    batch_ref: String,
    reason: String,
    state: tauri::State<'_, Arc<batchops::AppPaths>>,
) -> Result<String, String> {
    let conn = batchops::open_ledger(&state)?;
    batchops::cancel_batch(&conn, &batch_ref, &reason)
}

/// 导出审计包：明细 + 口径 + 版本 + 结论 + 句柄映射，可离线核回原始行（task 43 能力接上界面）。
#[tauri::command(rename_all = "camelCase")]
fn export_audit(
    batch_ref: String,
    state: tauri::State<'_, Arc<batchops::AppPaths>>,
) -> Result<String, String> {
    batchops::export_audit(&state, &batch_ref)
}

/// 脏数据预览：批次隔离区前 5 行（行号 + 原因 + 原文）。
#[tauri::command(rename_all = "camelCase")]
fn get_dirty_preview(
    batch_ref: String,
    state: tauri::State<'_, Arc<batchops::AppPaths>>,
) -> Result<Vec<batchops::DirtyRow>, String> {
    batchops::get_dirty_preview(&state, &batch_ref)
}

/// 读运行期配置（设置面板：三阈值当前值）。
#[tauri::command(rename_all = "camelCase")]
fn get_config(state: tauri::State<'_, Arc<batchops::AppPaths>>) -> Result<serde_json::Value, String> {
    batchops::get_config(&state)
}

/// 改运行期配置：留痕台账 + 原子替换写，下一批起生效（本批口径不变，task 41）。
#[tauri::command(rename_all = "camelCase")]
fn set_config(
    key: String,
    value: String,
    state: tauri::State<'_, Arc<batchops::AppPaths>>,
) -> Result<serde_json::Value, String> {
    batchops::set_config(&state, &key, &value)
}

/// 打开投递目录（资源管理器）；返回目录绝对路径供界面提示。
#[tauri::command(rename_all = "camelCase")]
fn open_inbox(state: tauri::State<'_, Arc<batchops::AppPaths>>) -> Result<String, String> {
    std::fs::create_dir_all(&state.inbox).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    std::process::Command::new("explorer")
        .arg(&state.inbox)
        .spawn()
        .map_err(|e| format!("打开投递目录失败：{e}（目录：{}）", state.inbox.display()))?;
    Ok(state.inbox.display().to_string())
}

// ────────────────────────── 守护线程：投递监听 + 定时兜底扫描 ──────────────────────────

/// 启动常驻守护：notify 实时监听投递目录（文件落地即触发处理）+ 30s 定时兜底扫描
/// （关掉文件通知仍能补起批，task 40 PROOF 语义）。处理与手动起批同一路径、互斥防重入。
fn spawn_inbox_daemon<R: tauri::Runtime>(app: &tauri::AppHandle<R>, paths: Arc<batchops::AppPaths>, busy: Arc<Mutex<bool>>) {
    let inbox = paths.inbox.clone();
    let _ = std::fs::create_dir_all(&inbox);

    // 实时监听：事件到达即起批处理（失败静默，下个周期或人工「立即起批」兜底）
    let app_watcher = app.clone();
    let busy_watcher = busy.clone();
    let paths_watcher = paths.clone();
    let watcher_result = costreview_core::inbox::watch_inbox(&inbox, move || {
        let Ok(_guard) = busy_watcher.try_lock() else {
            return;
        };
        let _ = batchops::process_inbox(&paths_watcher);
        refresh_tray_badge(&app_watcher);
    });
    match watcher_result {
        Ok(watcher) => {
            // watcher 须保活：放进后台线程作用域（drop 即停监听）
            std::thread::spawn(move || {
                let _keep = watcher;
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(3600));
                }
            });
        }
        Err(e) => {
            eprintln!("投递目录实时监听不可用（定时扫描兜底仍有效）：{e}");
        }
    }

    // 定时兜底扫描：30s 一轮
    let app_for_scan = app.clone();
    std::thread::spawn(move || {
        let paths = paths.clone();
        let busy = busy.clone();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(30));
            let Ok(_guard) = busy.try_lock() else {
                continue;
            };
            let _ = batchops::process_inbox(&paths);
            refresh_tray_badge(&app_for_scan);
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 工作目录钉到应用根：core 的相对路径默认值（台账/配置/投递目录）与外壳解析一致
    let root = app_root();
    let _ = std::env::set_current_dir(&root);
    let paths = Arc::new(batchops::AppPaths::from_root(root));
    let busy = Arc::new(Mutex::new(false));

    tauri::Builder::default()
        .manage(paths.clone())
        .manage(busy.clone())
        .setup(move |app| {
            // 托盘菜单四项：打开窗口 / 打开投递目录 / 立即起批 / 退出
            let menu = Menu::new(app)?;
            let open_item = MenuItem::with_id(app, "open", "打开窗口", true, None::<&str>)?;
            let inbox_item = MenuItem::with_id(app, "inbox", "打开投递目录", true, None::<&str>)?;
            let start_item = MenuItem::with_id(app, "start", "立即起批", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            menu.append(&open_item)?;
            menu.append(&inbox_item)?;
            menu.append(&start_item)?;
            menu.append(&quit_item)?;

            let pending = batchops::open_ledger(&app.state::<Arc<batchops::AppPaths>>())
                .and_then(|conn| audit::pending_review_count(&conn).map_err(|e| e.to_string()))
                .unwrap_or(0);
            let _tray = TrayIconBuilder::with_id(TRAY_ID)
                .menu(&menu)
                .tooltip(format!("成本预算复算 · {pending} 批待复核"))
                .on_menu_event({
                    let paths_for_event = app.handle().state::<Arc<batchops::AppPaths>>().inner().clone();
                    let busy_for_event = busy.clone();
                    move |app, event| {
                        match event.id().0.as_str() {
                            "open" => {
                                if let Some(w) = app.get_webview_window("main") {
                                    let _ = w.show();
                                    let _ = w.set_focus();
                                }
                            }
                            "inbox" => {
                                let _ = std::fs::create_dir_all(&paths_for_event.inbox);
                                #[cfg(windows)]
                                let _ = std::process::Command::new("explorer")
                                    .arg(&paths_for_event.inbox)
                                    .spawn();
                            }
                            "start" => {
                                // 立即起批：与顶栏按钮同一路径（后台线程跑，避免阻塞菜单事件）
                                let app_handle = app.clone();
                                let busy_handle = busy_for_event.clone();
                                std::thread::spawn(move || {
                                    let _ = run_start_batch(&app_handle, &busy_handle);
                                });
                            }
                            "quit" => {
                                app.exit(0);
                            }
                            _ => {}
                        }
                    }
                })
                .build(app)?;

            // 常驻守护：投递监听 + 定时兜底扫描
            spawn_inbox_daemon(app.handle(), paths.clone(), busy.clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_batches,
            get_batch_detail,
            get_evidence,
            toggle_check,
            start_batch,
            submit_batch,
            cancel_batch,
            export_audit,
            get_dirty_preview,
            get_config,
            set_config,
            open_inbox
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

fn main() {
    run();
}