//! 行级原文库 —— 证据句柄的存放处。
//!
//! 机制沿用源产品的「按内容 hash 存取、重复 put 幂等」：同一份内容永远得到同一个
//! 内容键，重复投递不产生第二份原文，只补记行号。句柄形如 `ccr:<hash>`，点开即回到
//! 原始明细行与行号 —— 这是「每条结论都能点回原始明细行」这条承诺的落点。
//!
//! 与源产品的差别（task id 5，对照 `github_ref/headroom/crates/headroom-core/src/ccr/mod.rs`）：
//! - 源产品存整段压缩文本、标记是正文里的 `<<ccr:hash>>`；本产品存**行级 payload + 行号
//!   区间**，标记是 UI 徽章上的 `ccr:<hash>`（`marker_for` 同形改语义）。
//! - 容量源产品 `DEFAULT_CAPACITY=1000` 按**会话内 payload 条数**；本产品按**行数**设计
//!   （`StoreConfig.max_rows`，默认 100000 行），超容按滑窗淘汰最旧。
//! - TTL 源产品 `DEFAULT_TTL=1800s` 会话滑窗；本产品拉长到**以天计**（默认 30 天），
//!   **滑窗语义保留**：TTL 是空闲窗口而非墙钟，每次成功 `get` 重启计时；
//!   `DEFAULT_MAX_LIFETIME_MULTIPLIER=8` 的绝对上限保留（从插入起算封顶滑窗）。
//! - 源产品 `CcrStore` trait（put/get/len）→ 本产品 `CcrStore` trait（put/get/get_by_handle/len），
//!   `RowStore` 为进程内默认实现（生产持久化由 task 38 SQLite 台账承接）。

use crate::error::{CostReviewError, Result};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// 内容键：内容哈希的前 24 位十六进制（96 bit）。与源产品 `compute_key` 同法。
pub fn compute_key(payload: &[u8]) -> String {
    let hex = blake3::hash(payload).to_hex().to_string();
    hex[..24].to_string()
}

/// 证据句柄：`ccr:<hash>`。与源产品 `marker_for`（`<<ccr:hash>>`）同形但改为 UI 徽章。
pub fn handle_for(hash: &str) -> String {
    format!("ccr:{hash}")
}

/// 从句柄还原内容键；句柄格式不对时返回 `None`。
pub fn key_of(handle: &str) -> Option<&str> {
    handle.strip_prefix("ccr:")
}

/// 绝对上限倍数（源产品 `DEFAULT_MAX_LIFETIME_MULTIPLIER=8` 保留）：
/// 空闲窗口 TTL 的 8 倍是从插入起算的绝对寿命上限，防止 constant access 把条目永久钉住。
pub const DEFAULT_MAX_LIFETIME_MULTIPLIER: u32 = 8;

/// 默认容量（行数）：源产品按 payload 条数 1000，本产品按行数 100000。
pub const DEFAULT_MAX_ROWS: usize = 100_000;

/// 默认 TTL：以天计（30 天），源产品 1800s 会话滑窗拉长到院内复盘留存期。
pub const DEFAULT_TTL_DAYS: u64 = 30;

/// 空闲窗口 TTL 的绝对寿命上限 = `multiplier × idle_ttl`（从插入起算）。
pub fn max_lifetime_for(idle_ttl: Duration, multiplier: u32) -> Duration {
    idle_ttl.saturating_mul(multiplier)
}

/// 原文库容量与滑窗配置（对应 `config/pipeline.toml` 的 `[ccr]` 节）。
#[derive(Debug, Clone)]
pub struct StoreConfig {
    /// 容量上限（行数）。
    pub max_rows: usize,
    /// 空闲窗口 TTL（以天计配置，这里存 Duration）。
    pub idle_ttl: Duration,
    /// 绝对上限倍数。
    pub max_lifetime_multiplier: u32,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            max_rows: DEFAULT_MAX_ROWS,
            idle_ttl: Duration::from_secs(DEFAULT_TTL_DAYS * 86400),
            max_lifetime_multiplier: DEFAULT_MAX_LIFETIME_MULTIPLIER,
        }
    }
}

impl StoreConfig {
    /// 从 `config/pipeline.toml` 的 `[ccr]` 节字段构造（天 → Duration）。
    pub fn from_ccr_section(max_rows: usize, ttl_days: u64, max_lifetime_multiplier: u32) -> Self {
        Self {
            max_rows,
            idle_ttl: Duration::from_secs(ttl_days.saturating_mul(86400)),
            max_lifetime_multiplier,
        }
    }

    /// 绝对寿命上限。
    pub fn max_lifetime(&self) -> Duration {
        max_lifetime_for(self.idle_ttl, self.max_lifetime_multiplier)
    }
}

/// 库中的一条原文（公开回取类型：行级 payload + 行号区间）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRow {
    /// 内容键（hash 前 24 位十六进制）。
    pub hash: String,
    /// 原始明细行全文（逐字节保留）。
    pub payload: String,
    /// 来源标识。
    pub source_ref: String,
    /// 同一内容出现过的行号（重复行不互相覆盖，只追加行号）。
    pub line_nos: Vec<usize>,
}

impl StoredRow {
    /// 在原文里定位命中片段（按字节偏移），找不到时返回 `None`。
    pub fn locate(&self, needle: &str) -> Option<(usize, usize)> {
        if needle.is_empty() {
            return None;
        }
        self.payload.find(needle).map(|start| (start, needle.len()))
    }
}

/// 内部条目：原文 + 插入时间 + 最近访问时间（空闲窗口滑窗用）。
#[derive(Debug, Clone)]
struct Entry {
    row: StoredRow,
    inserted_at: SystemTime,
    last_accessed_at: SystemTime,
}

#[derive(Debug, Default)]
struct StoreInner {
    map: HashMap<String, Entry>,
    /// 插入顺序（FIFO 滑窗淘汰最旧用）。
    order: Vec<String>,
}

/// 可插拔原文库接口（源产品 `CcrStore` trait 的院内改写）。
///
/// `Send + Sync` 以便置于 `Arc` 后跨线程共享（投递监听 worker 与窗口 IPC 共用）。
pub trait CcrStore: Send + Sync {
    /// 幂等写入：内容相同即同一份原文，重复投递只补记行号。返回内容键。
    fn put(&self, payload: &str, source_ref: &str, line_no: usize) -> String;

    /// 按内容键取回原文（payload）。缺失或已过期返回 `None`（过期条目顺手 lazy purge）。
    fn get(&self, hash: &str) -> Option<String>;

    /// 按句柄取回原文行 + 行号 + 来源。取不回返回 `None`（调用方据此硬闸门拦截，task 23）。
    fn get_by_handle(&self, handle: &str) -> Option<StoredRow>;

    /// 库中原文条数（按内容去重后）。
    fn len(&self) -> usize;

    /// 库是否为空。
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 行级原文库（进程内默认实现）。线程安全。
#[derive(Debug)]
pub struct RowStore {
    config: StoreConfig,
    inner: Mutex<StoreInner>,
    /// 测试注入的固定当前时间；`None` 表示用 `SystemTime::now()`。
    fixed_now: Mutex<Option<SystemTime>>,
}

impl RowStore {
    /// 新建一个空库（默认配置：10 万行、30 天空闲窗口、8× 绝对上限）。
    pub fn new() -> Self {
        Self::with_config(StoreConfig::default())
    }

    /// 以指定配置新建（容量/TTL 由 `config/pipeline.toml` 的 `[ccr]` 节驱动）。
    pub fn with_config(config: StoreConfig) -> Self {
        Self {
            config,
            inner: Mutex::new(StoreInner::default()),
            fixed_now: Mutex::new(None),
        }
    }

    /// 当前库配置。
    pub fn config(&self) -> &StoreConfig {
        &self.config
    }

    fn now(&self) -> SystemTime {
        self.fixed_now
            .lock()
            .expect("fixed_now 锁中毒")
            .unwrap_or_else(SystemTime::now)
    }

    /// 测试注入固定当前时间（确定性 TTL/滑窗测试用，免 sleep 免抖动）。
    #[cfg(test)]
    fn set_fixed_now(&self, t: SystemTime) {
        *self.fixed_now.lock().expect("fixed_now 锁中毒") = Some(t);
    }

    /// 条目是否已过期：空闲窗口（距最近访问 > idle_ttl）或绝对寿命（距插入 > multiplier×idle_ttl）。
    fn is_expired(entry: &Entry, now: SystemTime, cfg: &StoreConfig) -> bool {
        let idle_expired = now
            .duration_since(entry.last_accessed_at)
            .map(|d| d > cfg.idle_ttl)
            .unwrap_or(true);
        let absolute_expired = now
            .duration_since(entry.inserted_at)
            .map(|d| d > cfg.max_lifetime())
            .unwrap_or(true);
        idle_expired || absolute_expired
    }

    /// 取回条目（带过期检查 + lazy purge + 空闲窗口重启）。调用方需已持有 inner 锁。
    fn access_locked(
        inner: &mut StoreInner,
        hash: &str,
        now: SystemTime,
        cfg: &StoreConfig,
    ) -> Option<StoredRow> {
        // 过期 → lazy purge（源产品 SqliteCcrStore 的 read-time TTL purge 语义）。
        if let Some(entry) = inner.map.get(hash) {
            if Self::is_expired(entry, now, cfg) {
                inner.map.remove(hash);
                inner.order.retain(|h| h != hash);
                return None;
            }
        }
        let entry = inner.map.get_mut(hash)?;
        // 空闲窗口：成功访问重启计时。
        entry.last_accessed_at = now;
        Some(entry.row.clone())
    }

    /// 容量滑窗淘汰：超出 max_rows 时按插入顺序淘汰最旧（调用方需已持有 inner 锁）。
    fn evict_locked(inner: &mut StoreInner, cfg: &StoreConfig) {
        while inner.order.len() > cfg.max_rows {
            // order 头部是最旧插入；从 map 与 order 同步移除。
            if let Some(oldest) = inner.order.first().cloned() {
                inner.order.remove(0);
                inner.map.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

impl Default for RowStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CcrStore for RowStore {
    fn put(&self, payload: &str, source_ref: &str, line_no: usize) -> String {
        let hash = compute_key(payload.as_bytes());
        let now = self.now();
        let mut inner = self.inner.lock().expect("原文库锁中毒");
        match inner.map.get_mut(&hash) {
            Some(entry) => {
                // 幂等：同内容只补记行号，不产生第二份原文，不改动插入时间。
                if !entry.row.line_nos.contains(&line_no) {
                    entry.row.line_nos.push(line_no);
                }
            }
            None => {
                inner.map.insert(
                    hash.clone(),
                    Entry {
                        row: StoredRow {
                            hash: hash.clone(),
                            payload: payload.to_string(),
                            source_ref: source_ref.to_string(),
                            line_nos: vec![line_no],
                        },
                        inserted_at: now,
                        last_accessed_at: now,
                    },
                );
                inner.order.push(hash.clone());
                Self::evict_locked(&mut inner, &self.config);
            }
        }
        hash
    }

    fn get(&self, hash: &str) -> Option<String> {
        let now = self.now();
        let mut inner = self.inner.lock().expect("原文库锁中毒");
        Self::access_locked(&mut inner, hash, now, &self.config).map(|row| row.payload)
    }

    fn get_by_handle(&self, handle: &str) -> Option<StoredRow> {
        let key = key_of(handle)?;
        let now = self.now();
        let mut inner = self.inner.lock().expect("原文库锁中毒");
        Self::access_locked(&mut inner, key, now, &self.config)
    }

    fn len(&self) -> usize {
        self.inner.lock().expect("原文库锁中毒").map.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_key_is_24_lowercase_hex() {
        let payload = "CC-1001,心血管内科,床位费,固定成本,2026-03,12500.00,AR-01";
        let key = compute_key(payload.as_bytes());
        assert_eq!(key.len(), 24);
        assert!(key.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn handle_round_trip_returns_original_line() {
        let store = RowStore::new();
        let payload = "CC-1001,心血管内科,床位费,固定成本,2026-03,12500.00,AR-01";
        let hash = store.put(payload, "cost_detail.csv", 4);
        let stored = store
            .get_by_handle(&handle_for(&hash))
            .expect("句柄应当能取回原文");
        assert_eq!(stored.payload, payload);
        assert_eq!(stored.line_nos, vec![4]);
        // 命中片段按字节偏移给出（界面高亮直接按字节切片）：「CC-1001,」8 字节 + 「心血管内科,」16 字节
        assert_eq!(stored.locate("床位费"), Some((24, 9)));
    }

    #[test]
    fn repeated_put_is_idempotent() {
        let store = RowStore::new();
        let payload = "CC-1001,心血管内科,床位费,固定成本,2026-03,12500.00,AR-01";
        let first = store.put(payload, "cost_detail.csv", 4);
        let second = store.put(payload, "cost_detail.csv", 4);
        assert_eq!(first, second);
        assert_eq!(store.len(), 1, "同一内容重复投递不产生第二份原文");
    }

    #[test]
    fn same_content_on_two_lines_keeps_both_line_numbers() {
        let store = RowStore::new();
        let payload = "CC-1001,心血管内科,床位费,固定成本,2026-03,12500.00,AR-01";
        let hash = store.put(payload, "cost_detail.csv", 4);
        store.put(payload, "cost_detail.csv", 9);
        let stored = store.get_by_handle(&handle_for(&hash)).unwrap();
        assert_eq!(stored.line_nos, vec![4, 9]);
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn unknown_handle_resolves_to_none() {
        let store = RowStore::new();
        assert!(store.get_by_handle("ccr:0123456789abcdef01234567").is_none());
        assert!(store.get_by_handle("not-a-handle").is_none());
    }

    /// 容量滑窗：超 max_rows 后淘汰最旧插入，库内行数不超上限。
    #[test]
    fn capacity_evicts_oldest_row() {
        let cfg = StoreConfig {
            max_rows: 3,
            ..StoreConfig::default()
        };
        let store = RowStore::with_config(cfg);
        let h1 = store.put("行一", "d.csv", 1);
        let h2 = store.put("行二", "d.csv", 2);
        let h3 = store.put("行三", "d.csv", 3);
        let _h4 = store.put("行四", "d.csv", 4); // 超容量 → 淘汰最旧 h1
        assert_eq!(store.len(), 3, "库内行数应封顶在 max_rows=3");
        assert!(store.get_by_handle(&handle_for(&h1)).is_none(), "最旧插入应被滑窗淘汰");
        assert!(store.get_by_handle(&handle_for(&h2)).is_some());
        assert!(store.get_by_handle(&handle_for(&h3)).is_some());
        assert!(store.get(&h1).is_none(), "已淘汰条目的 get 应返回 None");
    }

    /// 空闲窗口 TTL：距最近访问超过 idle_ttl 即过期（lazy purge），get 重启计时。
    #[test]
    fn idle_ttl_expires_and_get_restarts_window() {
        let cfg = StoreConfig {
            max_rows: 100,
            idle_ttl: Duration::from_secs(100),
            max_lifetime_multiplier: 1000, // 绝对上限拉高，只测空闲窗口
        };
        let store = RowStore::with_config(cfg);
        let t0 = SystemTime::now();
        store.set_fixed_now(t0);
        let hash = store.put("行A", "d.csv", 1);
        let handle = handle_for(&hash);

        // t0+50s 访问：空闲窗口内（50<100），有效，且重启计时到 t0+50
        store.set_fixed_now(t0 + Duration::from_secs(50));
        assert!(store.get_by_handle(&handle).is_some(), "窗口内应可取回");

        // t0+140s 访问：距最近访问（t0+50）90s < 100s → 仍有效（窗口被重启过）
        store.set_fixed_now(t0 + Duration::from_secs(140));
        assert!(store.get_by_handle(&handle).is_some(), "get 重启空闲窗口后应仍有效");

        // t0+250s：距最近访问（t0+140）110s > 100s → 过期，取不回
        store.set_fixed_now(t0 + Duration::from_secs(250));
        assert!(store.get_by_handle(&handle).is_none(), "超空闲窗口应过期");
        assert_eq!(store.len(), 0, "过期条目应被 lazy purge");
    }

    /// 绝对上限：constant access 钉不住条目——距插入超过 multiplier×idle_ttl 即过期。
    #[test]
    fn absolute_lifetime_caps_sliding_window() {
        let cfg = StoreConfig {
            max_rows: 100,
            idle_ttl: Duration::from_secs(1000),
            max_lifetime_multiplier: 2, // 绝对上限 = 2000s
        };
        let store = RowStore::with_config(cfg);
        let t0 = SystemTime::now();
        store.set_fixed_now(t0);
        let hash = store.put("行B", "d.csv", 1);
        let handle = handle_for(&hash);

        // 频繁访问（每 500s 一次），空闲窗口（1000s）始终不过期
        for secs in [500u64, 1000, 1500] {
            store.set_fixed_now(t0 + Duration::from_secs(secs));
            assert!(
                store.get_by_handle(&handle).is_some(),
                "t0+{secs}s 距最近访问 <1000s，空闲窗口内应有效"
            );
        }
        // t0+2100s：距最近访问（t0+1500）600s < 1000s（空闲窗口本应有效），
        // 但距插入 2100s > 绝对上限 2000s → 过期（绝对上限封顶滑窗）。
        store.set_fixed_now(t0 + Duration::from_secs(2100));
        assert!(
            store.get_by_handle(&handle).is_none(),
            "超过 multiplier×idle_ttl 绝对上限应过期，即使空闲窗口未到期"
        );
    }

    /// max_lifetime_for 公式：= multiplier × idle_ttl（饱和乘，不溢出不 panic）。
    #[test]
    fn max_lifetime_formula() {
        // 正常公式精确
        assert_eq!(
            max_lifetime_for(Duration::from_secs(100), 8),
            Duration::from_secs(800)
        );
        assert_eq!(
            max_lifetime_for(Duration::from_secs(30 * 86400), 8),
            Duration::from_secs(30 * 86400 * 8)
        );
        // 巨大 TTL × 8 饱和到 u64::MAX 秒，不溢出、不 panic
        let huge = max_lifetime_for(Duration::from_secs(u64::MAX), 8);
        assert_eq!(huge.as_secs(), u64::MAX, "饱和乘封顶在 u64::MAX 秒");
    }

    /// StoreConfig 默认值与 config/pipeline.toml [ccr] 节一致（10 万行 / 30 天 / 8×）。
    #[test]
    fn default_config_matches_pipeline_toml() {
        let cfg = StoreConfig::default();
        assert_eq!(cfg.max_rows, 100_000);
        assert_eq!(cfg.idle_ttl, Duration::from_secs(30 * 86400));
        assert_eq!(cfg.max_lifetime_multiplier, 8);
        let from_toml = StoreConfig::from_ccr_section(100_000, 30, 8);
        assert_eq!(from_toml.max_rows, cfg.max_rows);
        assert_eq!(from_toml.idle_ttl, cfg.idle_ttl);
    }

    /// CcrStore trait 对象安全 + dyn 分发（生产持久化后端可替换）。
    #[test]
    fn ccr_store_trait_is_object_safe() {
        let store = RowStore::new();
        let dyn_store: &dyn CcrStore = &store;
        let hash = dyn_store.put("行C", "d.csv", 1);
        assert!(dyn_store.get(&hash).is_some());
        assert!(dyn_store.get_by_handle(&handle_for(&hash)).is_some());
        assert_eq!(dyn_store.len(), 1);
        assert!(!dyn_store.is_empty());
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// task id 23 · 证据句柄回查与取回失败硬闸门
//
// 「句柄取不回 ⇒ 该条不得进入提要与提交」的硬闸门落在这里：判定结论落库前逐条校验
// 其证据句柄能否从原文库取回原始明细行 + 行号 + 命中片段；取不回即剔除该结论并记
// `reports/unresolvable.csv`（结论 id + 句柄 + 失败原因），不得静默吞掉。
// 依据：国务院令第 735 号第十六条（费用明细须可回查）、医保局 2 号令第二十一条
// （提交前每个金额必须挂 ≥1 个可回查明细引用，无引用 ⇒ 拦截）。
// ─────────────────────────────────────────────────────────────────────────────

/// 一条须过硬闸门的结论所携的最小证据。
#[derive(Debug, Clone)]
pub struct GatedVerdict {
    /// 结论 id（台账与剔除记录用）。
    pub verdict_id: String,
    /// 证据句柄列表（`ccr:<hash>`）。
    pub evidence_handles: Vec<String>,
    /// 命中片段的定位词（在原始行里找的关键串，如收费项目名；供回查展示命中片段）。
    pub needle: String,
}

/// 一条取回失败剔除记录（落 `reports/unresolvable.csv`，不静默吞掉）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvableRecord {
    /// 结论 id。
    pub verdict_id: String,
    /// 取不回的句柄（空句柄结论记空串）。
    pub handle: String,
    /// 失败原因（人可读，可回告）。
    pub reason: String,
}

/// 一次硬闸门校验的结果。
#[derive(Debug, Default)]
pub struct GateOutcome {
    /// 通过闸门的结论 id（全部证据句柄可取回且非空）——可进入提要与提交。
    pub retained: Vec<String>,
    /// 因取不回 / 无句柄被剔除的记录。
    pub unresolvable: Vec<UnresolvableRecord>,
}

/// 硬闸门：结论落库前逐条校验证据句柄可回查。
///
/// 任一句柄取不回原始行，或结论无任何证据句柄（R2：每个金额须挂 ≥1 个可回查引用），
/// 该结论被剔除并记入 `unresolvable`；全部句柄可取回的结论进 `retained`。
pub fn gate_verdicts(store: &dyn CcrStore, verdicts: &[GatedVerdict]) -> GateOutcome {
    let mut outcome = GateOutcome::default();
    for v in verdicts {
        if v.evidence_handles.is_empty() {
            outcome.unresolvable.push(UnresolvableRecord {
                verdict_id: v.verdict_id.clone(),
                handle: String::new(),
                reason: "结论无证据句柄（医保局 2 号令第二十一条：每个金额须挂 ≥1 个可回查明细引用，无引用拦截）".to_string(),
            });
            continue;
        }
        let mut all_ok = true;
        for handle in &v.evidence_handles {
            if store.get_by_handle(handle).is_none() {
                outcome.unresolvable.push(UnresolvableRecord {
                    verdict_id: v.verdict_id.clone(),
                    handle: handle.clone(),
                    reason: "证据句柄取不回原始明细行（国务院令第 735 号第十六条：费用明细须可回查；取不回 ⇒ 不得进入提要与提交）".to_string(),
                });
                all_ok = false;
            }
        }
        if all_ok {
            outcome.retained.push(v.verdict_id.clone());
        }
    }
    outcome
}

/// 回查结果：句柄 → 原始行 + 行号 + 命中片段（字节偏移）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEvidence {
    /// 句柄。
    pub handle: String,
    /// 原始明细行全文（与原文逐字节相等）。
    pub payload: String,
    /// 来源标识。
    pub source_ref: String,
    /// 同一内容出现过的行号。
    pub line_nos: Vec<usize>,
    /// 命中片段字节偏移 (start, len)；定位词不在原文里时为 None。
    pub fragment: Option<(usize, usize)>,
    /// 命中片段文本。
    pub fragment_text: Option<String>,
}

/// 回查：句柄 → 原始行 + 行号 + 命中片段。取不回返回 None。
///
/// 供对照测试（存取后回查行内容与原文逐字节相等）与证据抽屉展示（点句柄回原始行）。
pub fn lookup_evidence(
    store: &dyn CcrStore,
    handle: &str,
    needle: &str,
) -> Option<ResolvedEvidence> {
    let row = store.get_by_handle(handle)?;
    let fragment = row.locate(needle);
    let fragment_text = fragment
        .map(|(start, len)| row.payload.get(start..start + len).unwrap_or_default().to_string());
    Some(ResolvedEvidence {
        handle: handle.to_string(),
        payload: row.payload.clone(),
        source_ref: row.source_ref.clone(),
        line_nos: row.line_nos.clone(),
        fragment,
        fragment_text,
    })
}

/// 把剔除记录写进 `reports/unresolvable.csv`（列：verdict_id / handle / reason）。
pub fn write_unresolvable_csv(path: &Path, records: &[UnresolvableRecord]) -> Result<usize> {
    let mut wtr = csv::Writer::from_path(path).map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    wtr.write_record(["verdict_id", "handle", "reason"])
        .map_err(|e| CostReviewError::Io {
            path: path.display().to_string(),
            source: e.into(),
        })?;
    for r in records {
        wtr.write_record([&r.verdict_id, &r.handle, &r.reason])
            .map_err(|e| CostReviewError::Io {
                path: path.display().to_string(),
                source: e.into(),
            })?;
    }
    wtr.flush().map_err(|e| CostReviewError::Io {
        path: path.display().to_string(),
        source: e.into(),
    })?;
    Ok(records.len())
}

#[cfg(test)]
mod handle_gate {
    use super::*;

    /// 正常句柄：put 后 gate 通过（retained），lookup 回查行号与命中片段。
    #[test]
    fn valid_handle_passes_gate_and_resolves() {
        let store = RowStore::new();
        let original = "CC-1001,心血管内科,床位费,固定成本,2026-03,12500.00,AR-01";
        let hash = store.put(original, "cost_detail.csv", 4);
        let handle = handle_for(&hash);

        let verdicts = vec![GatedVerdict {
            verdict_id: "V-001".to_string(),
            evidence_handles: vec![handle.clone()],
            needle: "床位费".to_string(),
        }];
        let outcome = gate_verdicts(&store, &verdicts);
        assert_eq!(outcome.retained, vec!["V-001"], "句柄可取回应通过闸门");
        assert!(outcome.unresolvable.is_empty());

        // 回查：行内容逐字节相等 + 行号 + 命中片段
        let resolved = lookup_evidence(&store, &handle, "床位费").expect("应可回查");
        assert_eq!(resolved.payload, original, "回查行内容应与原文逐字节相等");
        assert_eq!(resolved.line_nos, vec![4]);
        assert_eq!(resolved.source_ref, "cost_detail.csv");
        // 「床位费」在原文的字节偏移：CC-1001,(8) + 心血管内科,(16) = 24 起，9 字节长
        assert_eq!(resolved.fragment, Some((24, 9)));
        assert_eq!(resolved.fragment_text.as_deref(), Some("床位费"));
    }

    /// 伪造失效句柄：触发剔除并记 unresolvable（结论 id + 句柄 + 原因），不静默吞掉。
    #[test]
    fn forged_stale_handle_is_rejected_and_recorded() {
        let store = RowStore::new();
        // 一个合法句柄 + 一个伪造失效句柄（库里没有的 24 hex）
        let good_hash = store.put("CC-1,诊疗费,2026-03,100.00", "d.csv", 1);
        let forged = "ccr:000000000000000000000000"; // 不在库里的伪造句柄
        let verdicts = vec![
            GatedVerdict {
                verdict_id: "V-GOOD".to_string(),
                evidence_handles: vec![handle_for(&good_hash)],
                needle: "诊疗费".to_string(),
            },
            GatedVerdict {
                verdict_id: "V-BAD".to_string(),
                evidence_handles: vec![forged.to_string()],
                needle: "卫生材料".to_string(),
            },
        ];
        let outcome = gate_verdicts(&store, &verdicts);
        assert_eq!(outcome.retained, vec!["V-GOOD"], "合法句柄结论应保留");
        assert_eq!(outcome.unresolvable.len(), 1, "伪造句柄结论应被剔除");
        let rec = &outcome.unresolvable[0];
        assert_eq!(rec.verdict_id, "V-BAD");
        assert_eq!(rec.handle, forged);
        assert!(rec.reason.contains("取不回"), "原因应说明取不回：{}", rec.reason);

        // 剔除记录落盘 unresolvable.csv，三列齐全
        let dir = std::env::temp_dir().join("costreview-task23-unresolvable");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("unresolvable.csv");
        let n = write_unresolvable_csv(&path, &outcome.unresolvable).expect("应可写");
        assert_eq!(n, 1);
        let text = std::fs::read_to_string(&path).expect("应可读回");
        assert!(text.contains("verdict_id,handle,reason"));
        assert!(text.contains("V-BAD"));
        assert!(text.contains(forged));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 无证据句柄的结论也剔除（R2：每个金额须挂 ≥1 个可回查引用）。
    #[test]
    fn verdict_without_evidence_is_rejected() {
        let store = RowStore::new();
        let verdicts = vec![GatedVerdict {
            verdict_id: "V-EMPTY".to_string(),
            evidence_handles: vec![],
            needle: "床位费".to_string(),
        }];
        let outcome = gate_verdicts(&store, &verdicts);
        assert!(outcome.retained.is_empty(), "无句柄结论不得保留");
        assert_eq!(outcome.unresolvable.len(), 1);
        assert!(outcome.unresolvable[0].reason.contains("无证据句柄"));
    }

    /// 对照测试：同一份样例（task 1 真实形态明细）走 CCR 存取后，句柄回查行内容与原文逐字节相等。
    #[test]
    fn roundtrip_sample_matches_byte_for_byte() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/samples/cost_detail_2026-03.csv");
        let bytes = std::fs::read(&path).expect("样例应可读");
        let (_enc, text) = crate::ingest::file_drop::decode_bytes(&bytes, "sample").expect("应可解码");
        let store = RowStore::new();
        // 取样例里一条真实数据行原文，入库再回查
        let data_line = text
            .lines()
            .find(|l| l.starts_with("CC-") && l.contains("床位费"))
            .expect("样例应含一条床位费数据行")
            .to_string();
        let hash = store.put(&data_line, "cost_detail_2026-03.csv", 5);
        let resolved = lookup_evidence(&store, &handle_for(&hash), "床位费").expect("应可回查");
        assert_eq!(
            resolved.payload, data_line,
            "存取后回查行内容应与原文逐字节相等"
        );
        assert_eq!(resolved.line_nos, vec![5]);
        assert!(resolved.fragment.is_some(), "命中片段应可定位");
    }

    /// lookup 不存在的句柄 / 错误格式句柄 → None（硬闸门据此拦截）。
    #[test]
    fn lookup_unknown_or_malformed_handle_returns_none() {
        let store = RowStore::new();
        assert!(lookup_evidence(&store, "ccr:ffffffffffffffffffffffff", "x").is_none());
        assert!(lookup_evidence(&store, "not-a-handle", "x").is_none());
    }
}