//! 运行期阈值热更新（task id 41）：配置存储 + 原子替换 + 变更留痕台账 + 批次快照并发保护。
//!
//! 门控阈值、提交分片阈值、绝对金额阈值可在托盘菜单与设置面板直接改，改完立即生效于后续
//! 批次并落台账——这是财务岗每月调口径时的刚需：口径变了不该要求重启应用。并发保护：批次
//! 处理中改阈值不改本批口径，只影响下一批（批次起批时取配置快照，全程用快照）。
//! 门控判定是确定性规则（不交给模型），阈值来自 [`RuntimeConfig`]。

use crate::audit;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::str::FromStr;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeConfig {
    /// 门控阈值：偏差点名的差异率下限（百分数，默认 5）。
    pub gate_variance_rate_pct: Decimal,
    /// 绝对金额阈值：偏差点名的绝对额下限（元，默认 1000）。
    pub absolute_amount_threshold: Decimal,
    /// 提交分片阈值：每片最大条目数（默认 50）。
    pub shard_threshold: usize,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        RuntimeConfig {
            gate_variance_rate_pct: Decimal::from_str("5").unwrap(),
            absolute_amount_threshold: Decimal::from_str("1000").unwrap(),
            shard_threshold: 50,
        }
    }
}

impl RuntimeConfig {
    /// 默认配置路径（config/runtime.json，相对运行目录）。
    pub fn default_path() -> PathBuf {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("config")
            .join("runtime.json")
    }

    /// 加载配置（文件不存在 ⇒ 返回默认配置——热更新不要求预置文件）。
    pub fn load(path: &Path) -> std::io::Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path)?;
        serde_json::from_str(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// 原子替换写：先写临时文件再 rename 到目标（避免断电/中断留下半份配置）。
    pub fn save_atomic(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)?; // Windows 上 std::fs::rename 替换目标
        Ok(())
    }
}

/// 门控判定：差异率 ≥ 门控阈值 且 绝对额 ≥ 绝对金额阈值 ⇒ NAMED（点名），否则 NOT_NAMED。
/// 确定性规则（不交给模型），阈值来自 RuntimeConfig（热更新）。
pub fn gate_decision(variance_rate_pct: Decimal, absolute_amount: Decimal, cfg: &RuntimeConfig) -> &'static str {
    if variance_rate_pct >= cfg.gate_variance_rate_pct && absolute_amount >= cfg.absolute_amount_threshold {
        "NAMED"
    } else {
        "NOT_NAMED"
    }
}

/// 阈值变更：记台账（旧值/新值/时间/操作者）+ 原子写新配置。
/// 立即生效于后续批次（下一批 load 读到新配置）；本批用起批快照（口径不变）。
pub fn apply_change(
    conn: &rusqlite::Connection,
    path: &Path,
    config_key: &str,
    old_value: &str,
    new_value: &str,
    new_cfg: &RuntimeConfig,
    operator: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    audit::insert_config_change(conn, config_key, old_value, new_value, operator)?; // 变更留痕
    new_cfg.save_atomic(path)?; // 原子替换写（立即生效于后续批次）
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PROOF 1：改阈值后下一次门控决策随之变化。
    #[test]
    fn gate_decision_changes_with_threshold() {
        let cfg = RuntimeConfig::default(); // 门控 5%、绝对额 1000
        let v6 = Decimal::from_str("6").unwrap();
        let a2000 = Decimal::from_str("2000").unwrap();
        // 6% ≥ 5% 且 2000 ≥ 1000 → NAMED
        assert_eq!(gate_decision(v6, a2000, &cfg), "NAMED");
        // 门控阈值升到 7%：6% < 7% → NOT_NAMED（下一次门控决策随之变化）
        let cfg2 = RuntimeConfig { gate_variance_rate_pct: Decimal::from_str("7").unwrap(), ..cfg.clone() };
        assert_eq!(gate_decision(v6, a2000, &cfg2), "NOT_NAMED");
        // 绝对额阈值升到 3000：2000 < 3000 → NOT_NAMED
        let cfg3 = RuntimeConfig { absolute_amount_threshold: Decimal::from_str("3000").unwrap(), ..cfg.clone() };
        assert_eq!(gate_decision(v6, a2000, &cfg3), "NOT_NAMED");
    }

    /// PROOF 2：批次处理中改阈值本批口径不变（批次起批取快照），只影响下一批。
    #[test]
    fn mid_batch_change_does_not_affect_current_batch() {
        let path = std::env::temp_dir().join("costreview-task41-mid.json");
        let _ = std::fs::remove_file(&path);
        // 批次起批：快照配置 A（默认门控 5%）
        let cfg_a = RuntimeConfig::default();
        cfg_a.save_atomic(&path).unwrap();
        let snapshot = RuntimeConfig::load(&path).unwrap(); // 批次取快照
        let v6 = Decimal::from_str("6").unwrap();
        let a2000 = Decimal::from_str("2000").unwrap();
        // 本批用快照判定：NAMED
        assert_eq!(gate_decision(v6, a2000, &snapshot), "NAMED");
        // 批次处理中改阈值：门控 5%→7%（留痕 + 原子写）
        let conn = audit::open_in_memory().unwrap();
        let cfg_b = RuntimeConfig { gate_variance_rate_pct: Decimal::from_str("7").unwrap(), ..snapshot.clone() };
        apply_change(&conn, &path, "gate_variance_rate_pct", "5", "7", &cfg_b, "finance-01").unwrap();
        // 本批（快照）口径不变：仍 NAMED
        assert_eq!(gate_decision(v6, a2000, &snapshot), "NAMED", "批次处理中改阈值，本批口径不变");
        // 下一批读新配置：NOT_NAMED
        let next = RuntimeConfig::load(&path).unwrap();
        assert_eq!(gate_decision(v6, a2000, &next), "NOT_NAMED", "改阈值后下一批门控决策随之变化");
        std::fs::remove_file(&path).ok();
    }

    /// PROOF 3：变更留痕在台账中可查到旧值与新值。
    #[test]
    fn change_audit_in_ledger() {
        let conn = audit::open_in_memory().unwrap();
        let path = std::env::temp_dir().join("costreview-task41-audit.json");
        let cfg = RuntimeConfig::default();
        apply_change(&conn, &path, "absolute_amount_threshold", "1000", "2000", &cfg, "finance-02").unwrap();
        let changes = audit::config_changes_for(&conn, "absolute_amount_threshold").unwrap();
        assert_eq!(changes.len(), 1, "变更留痕应入台账");
        assert_eq!(changes[0].old_value, "1000");
        assert_eq!(changes[0].new_value, "2000");
        assert_eq!(changes[0].operator, "finance-02");
        assert!(changes[0].changed_unix > 0, "变更记录带时间");
        std::fs::remove_file(&path).ok();
    }

    /// 原子替换写读回一致（热更新落盘可复现）。
    #[test]
    fn save_atomic_roundtrip() {
        let path = std::env::temp_dir().join("costreview-task41-roundtrip.json");
        let cfg = RuntimeConfig {
            gate_variance_rate_pct: Decimal::from_str("3").unwrap(),
            absolute_amount_threshold: Decimal::from_str("500").unwrap(),
            shard_threshold: 100,
        };
        cfg.save_atomic(&path).unwrap();
        let loaded = RuntimeConfig::load(&path).unwrap();
        assert_eq!(loaded, cfg, "原子写读回一致");
        std::fs::remove_file(&path).ok();
    }
}