//! 门控 gate：阈值判定 + 命中/未命中台账 + 退回全量视图 + 阈值可改。
//!
//! 门控语义照搬源产品 `pipeline/mod.rs:142-155` 与 `orchestrator.rs:139-155`：
//! 估出冗余比 ≥ 阈值才压；命中与未命中都写进批次台账（可解释「这批为什么压了 /
//! 为什么没压」）；未命中退回全量视图并标 `compressed=false`——**压错比不压更危险**。
//!
//! 阈值与权重落 `config/pipeline.toml` 的不同小节（源产品 config 口径，估计器语义换
//! 院内域）。本模块只做「取估计器产出 → 与阈值比较 → 出决策 → 记台账」，真正的压缩链
//! 与 SQLite 台账分别由后续任务（40+ / 38）接入；这里的 `GateDecision` 是台账可直接
//! 消费的行结构。

use crate::bloat::{budget_xlsx, detail_csv, variance_note};
use crate::error::{CostReviewError, Result};
use crate::router::MaterialForm;
use serde::Deserialize;
use std::path::Path;

/// 门控与压缩链全局参数（源产品 config 口径）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GateParams {
    /// 重排目标比。
    pub reformat_target_ratio: f64,
    /// 冗余门控主阈值（分形态未单独配置时回退此值）。
    pub bloat_threshold: f64,
    /// 回退兜底比。
    pub offload_fallback_ratio: f64,
    /// 抽样规模（0 = 全量）。
    pub sample_size: usize,
    /// 唯一性权重。
    pub uniqueness_weight: f64,
    /// 优先级稀释权重。
    pub priority_dilution_weight: f64,
}

impl Default for GateParams {
    fn default() -> Self {
        Self {
            reformat_target_ratio: 0.5,
            bloat_threshold: 0.5,
            offload_fallback_ratio: 0.85,
            sample_size: 100,
            uniqueness_weight: 0.5,
            priority_dilution_weight: 0.5,
        }
    }
}

/// 单一材料形态的阈值。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct FormThreshold {
    pub threshold: f64,
}

impl Default for FormThreshold {
    fn default() -> Self {
        Self { threshold: 0.5 }
    }
}

/// 差异说明形态阈值（多一个长文本段字节阈值）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct VarianceNoteThreshold {
    pub threshold: f64,
    pub long_paragraph_bytes: usize,
}

impl Default for VarianceNoteThreshold {
    fn default() -> Self {
        Self {
            threshold: 0.5,
            long_paragraph_bytes: variance_note::DEFAULT_LONG_PARAGRAPH_BYTES,
        }
    }
}

/// 分形态估计器配置（判据相互独立，各占一个小节）。
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct BloatConfig {
    pub detail_csv: FormThreshold,
    pub budget_xlsx: FormThreshold,
    pub variance_note: VarianceNoteThreshold,
}

/// ccr 原文库容量与滑窗配置（task 5 消费；此处落配置位）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct CcrConfig {
    /// 容量按行数上限。
    pub max_rows: usize,
    /// TTL 以天计。
    pub ttl_days: u64,
    /// 绝对上限倍数（源 DEFAULT_MAX_LIFETIME_MULTIPLIER=8 保留）。
    pub max_lifetime_multiplier: u32,
}

impl Default for CcrConfig {
    fn default() -> Self {
        Self {
            max_rows: 100_000,
            ttl_days: 30,
            max_lifetime_multiplier: 8,
        }
    }
}

/// `config/pipeline.toml` 的完整结构。
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct PipelineConfig {
    pub gate: GateParams,
    pub bloat: BloatConfig,
    pub ccr: CcrConfig,
}

impl PipelineConfig {
    /// 某材料形态的命中阈值。
    pub fn threshold_for(&self, form: MaterialForm) -> f64 {
        match form {
            MaterialForm::CostDetail => self.bloat.detail_csv.threshold,
            MaterialForm::BudgetSheet => self.bloat.budget_xlsx.threshold,
            MaterialForm::VarianceNote => self.bloat.variance_note.threshold,
        }
    }

    /// 差异说明长文本段字节阈值。
    pub fn variance_long_bytes(&self) -> usize {
        self.bloat.variance_note.long_paragraph_bytes
    }
}

/// 从 TOML 路径加载配置。文件缺失/解析失败显式报错（不静默用默认值——阈值是财务口径）。
pub fn load_config(path: &Path) -> Result<PipelineConfig> {
    let text = std::fs::read_to_string(path).map_err(|source| CostReviewError::Io {
        path: path.display().to_string(),
        source,
    })?;
    toml::from_str::<PipelineConfig>(&text).map_err(|e| CostReviewError::ConfigParse {
        path: path.display().to_string(),
        reason: e.to_string(),
    })
}

/// 一次门控决策（台账可直接消费的行）。
#[derive(Debug, Clone, PartialEq)]
pub struct GateDecision {
    /// 材料形态。
    pub form: MaterialForm,
    /// 估计冗余比 0.0–1.0。
    pub ratio: f64,
    /// 采用的阈值。
    pub threshold: f64,
    /// 是否命中（ratio ≥ threshold）。
    pub hit: bool,
    /// 命中 → true 进压缩链；未命中 → false 退回全量视图。
    pub compressed: bool,
    /// 未命中时的退回原因（命中为 None）。
    pub fallback_reason: Option<String>,
    /// 估计耗时（毫秒）。
    pub elapsed_ms: u128,
    /// 估计器分项明细。
    pub estimate_detail: String,
    /// 台账行（人可读，含形态/冗余比/阈值/是否命中/耗时）。
    pub ledger_line: String,
}

impl GateDecision {
    /// 写成台账 CSV 的一行（表头见 [`write_ledger_csv`]）。
    fn to_csv_row(&self) -> Vec<String> {
        vec![
            format!("{:?}", self.form),
            format!("{:.6}", self.ratio),
            format!("{:.6}", self.threshold),
            if self.hit { "hit" } else { "miss" }.to_string(),
            if self.compressed { "true" } else { "false" }.to_string(),
            self.fallback_reason.clone().unwrap_or_default(),
            self.elapsed_ms.to_string(),
            self.estimate_detail.clone(),
        ]
    }
}

/// 核心门控：给定形态 + 估计冗余比 + 配置，出命中/未命中决策。
///
/// 未命中退回全量视图并标 `compressed=false` 与退回原因（压错比不压更危险）。
pub fn decide(
    form: MaterialForm,
    ratio: f64,
    elapsed_ms: u128,
    estimate_detail: impl Into<String>,
    cfg: &PipelineConfig,
) -> GateDecision {
    let threshold = cfg.threshold_for(form);
    let hit = ratio >= threshold;
    let fallback_reason = if hit {
        None
    } else {
        Some(format!(
            "冗余比 {:.4} 低于阈值 {:.4}，退回全量视图不压缩（压错比不压更安全）",
            ratio, threshold
        ))
    };
    let estimate_detail = estimate_detail.into();
    let ledger_line = format!(
        "gate[{:?}] ratio={:.4} threshold={:.4} → {}（compressed={}，耗时 {}ms）{}",
        form,
        ratio,
        threshold,
        if hit { "命中·进压缩链" } else { "未命中·退回全量" },
        hit,
        elapsed_ms,
        fallback_reason
            .as_ref()
            .map(|r| format!("；{r}"))
            .unwrap_or_default()
    );
    GateDecision {
        form,
        ratio,
        threshold,
        hit,
        compressed: hit,
        fallback_reason,
        elapsed_ms,
        estimate_detail,
        ledger_line,
    }
}

/// 便捷门控：跑明细 CSV 估计器再决策。
pub fn decide_detail_csv(rows: &[detail_csv::BloatRow], cfg: &PipelineConfig) -> GateDecision {
    let est = detail_csv::estimate(rows);
    decide(
        MaterialForm::CostDetail,
        est.ratio,
        est.elapsed_ms,
        est.detail,
        cfg,
    )
}

/// 便捷门控：跑预算表估计器再决策。
pub fn decide_budget_xlsx(grid: &budget_xlsx::BudgetGrid, cfg: &PipelineConfig) -> GateDecision {
    let est = budget_xlsx::estimate(grid);
    decide(
        MaterialForm::BudgetSheet,
        est.ratio,
        est.elapsed_ms,
        est.detail,
        cfg,
    )
}

/// 便捷门控：跑差异说明估计器再决策（用配置里的长文本段字节阈值）。
pub fn decide_variance_note(paragraphs: &[String], cfg: &PipelineConfig) -> GateDecision {
    let est = variance_note::estimate(paragraphs, cfg.variance_long_bytes());
    decide(
        MaterialForm::VarianceNote,
        est.ratio,
        est.elapsed_ms,
        est.detail,
        cfg,
    )
}

/// 把门控决策写进台账 CSV（主路径上任何一次门控决策都可回查）。
///
/// 列：form / ratio / threshold / hit_miss / compressed / fallback_reason / elapsed_ms / estimate_detail。
pub fn write_ledger_csv(path: &Path, decisions: &[GateDecision]) -> Result<usize> {
    let mut wtr = csv::Writer::from_path(path)
        .map_err(|e| CostReviewError::ConfigParse {
            path: path.display().to_string(),
            reason: format!("台账 CSV 创建失败：{e}"),
        })?;
    wtr.write_record([
        "form",
        "ratio",
        "threshold",
        "hit_miss",
        "compressed",
        "fallback_reason",
        "elapsed_ms",
        "estimate_detail",
    ])
    .map_err(|e| CostReviewError::ConfigParse {
        path: path.display().to_string(),
        reason: format!("台账表头写入失败：{e}"),
    })?;
    for d in decisions {
        wtr.write_record(d.to_csv_row()).map_err(|e| CostReviewError::ConfigParse {
            path: path.display().to_string(),
            reason: format!("台账行写入失败：{e}"),
        })?;
    }
    wtr.flush()
        .map_err(|e| CostReviewError::ConfigParse {
            path: path.display().to_string(),
            reason: format!("台账 flush 失败：{e}"),
        })?;
    Ok(decisions.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_with_thresholds(detail: f64, budget: f64, note: f64) -> PipelineConfig {
        PipelineConfig {
            gate: GateParams::default(),
            bloat: BloatConfig {
                detail_csv: FormThreshold { threshold: detail },
                budget_xlsx: FormThreshold { threshold: budget },
                variance_note: VarianceNoteThreshold {
                    threshold: note,
                    ..Default::default()
                },
            },
            ccr: CcrConfig::default(),
        }
    }

    /// 六组命中/未命中 fixture：三种材料各自的命中与未命中。
    #[test]
    fn six_gate_fixtures_hit_and_miss() {
        let cfg = cfg_with_thresholds(0.5, 0.5, 0.5);

        // 明细 CSV：命中（0.8 ≥ 0.5）与未命中（0.2 < 0.5）
        let d_hit = decide(MaterialForm::CostDetail, 0.8, 12, "明细 0.8", &cfg);
        assert!(d_hit.hit && d_hit.compressed, "明细 0.8 应命中");
        assert!(d_hit.fallback_reason.is_none());
        let d_miss = decide(MaterialForm::CostDetail, 0.2, 11, "明细 0.2", &cfg);
        assert!(!d_miss.hit && !d_miss.compressed, "明细 0.2 应未命中");
        assert!(d_miss.fallback_reason.is_some(), "未命中应带退回原因");

        // 预算表：命中（0.7 ≥ 0.5）与未命中（0.1 < 0.5）
        let b_hit = decide(MaterialForm::BudgetSheet, 0.7, 9, "预算 0.7", &cfg);
        assert!(b_hit.hit && b_hit.compressed);
        let b_miss = decide(MaterialForm::BudgetSheet, 0.1, 8, "预算 0.1", &cfg);
        assert!(!b_miss.hit && !b_miss.compressed);
        assert!(b_miss.fallback_reason.is_some());

        // 差异说明：命中（0.9 ≥ 0.5）与未命中（0.2 < 0.5）
        let n_hit = decide(MaterialForm::VarianceNote, 0.9, 5, "说明 0.9", &cfg);
        assert!(n_hit.hit && n_hit.compressed);
        let n_miss = decide(MaterialForm::VarianceNote, 0.2, 4, "说明 0.2", &cfg);
        assert!(!n_miss.hit && !n_miss.compressed);
        assert!(n_miss.fallback_reason.is_some());
    }

    /// 阈值从 0.9 调到 0.1 后，同一份样本（冗余比 0.5）的决策随之翻转。
    #[test]
    fn threshold_change_flips_decision() {
        let sample_ratio = 0.5;
        let cfg_high = cfg_with_thresholds(0.9, 0.9, 0.9);
        let cfg_low = cfg_with_thresholds(0.1, 0.1, 0.1);

        let d_high = decide(MaterialForm::CostDetail, sample_ratio, 10, "x", &cfg_high);
        assert!(!d_high.hit, "阈值 0.9 时冗余比 0.5 应未命中");

        let d_low = decide(MaterialForm::CostDetail, sample_ratio, 10, "x", &cfg_low);
        assert!(d_low.hit, "阈值调到 0.1 后同一份样本应命中（决策翻转）");

        // 预算表与差异说明同样翻转
        assert!(!decide(MaterialForm::BudgetSheet, sample_ratio, 10, "x", &cfg_high).hit);
        assert!(decide(MaterialForm::BudgetSheet, sample_ratio, 10, "x", &cfg_low).hit);
        assert!(!decide(MaterialForm::VarianceNote, sample_ratio, 10, "x", &cfg_high).hit);
        assert!(decide(MaterialForm::VarianceNote, sample_ratio, 10, "x", &cfg_low).hit);
    }

    /// 边界：冗余比恰好等于阈值 → 命中（≥ 语义）。
    #[test]
    fn ratio_equal_threshold_hits() {
        let cfg = cfg_with_thresholds(0.5, 0.5, 0.5);
        let d = decide(MaterialForm::CostDetail, 0.5, 10, "x", &cfg);
        assert!(d.hit, "ratio == threshold 应命中（≥）");
    }

    /// 配置加载：从真实 config/pipeline.toml 读取，阈值与源产品口径一致。
    #[test]
    fn load_real_pipeline_toml() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/pipeline.toml");
        let cfg = load_config(&path).expect("config/pipeline.toml 应可加载");
        assert!((cfg.gate.reformat_target_ratio - 0.5).abs() < 1e-9);
        assert!((cfg.gate.bloat_threshold - 0.5).abs() < 1e-9);
        assert!((cfg.gate.offload_fallback_ratio - 0.85).abs() < 1e-9);
        assert_eq!(cfg.gate.sample_size, 100);
        assert!((cfg.bloat.detail_csv.threshold - 0.5).abs() < 1e-9);
        assert!((cfg.bloat.budget_xlsx.threshold - 0.5).abs() < 1e-9);
        assert!((cfg.bloat.variance_note.threshold - 0.5).abs() < 1e-9);
        assert_eq!(cfg.bloat.variance_note.long_paragraph_bytes, 256);
        assert_eq!(cfg.ccr.max_rows, 100_000);
        assert_eq!(cfg.ccr.ttl_days, 30);
        assert_eq!(cfg.ccr.max_lifetime_multiplier, 8);
    }

    /// 配置缺失字段回退默认（serde default），不静默用 0 阈值。
    #[test]
    fn partial_config_falls_back_to_defaults() {
        let toml = "[gate]\nsample_size = 50\n";
        let cfg: PipelineConfig = toml::from_str(toml).expect("部分配置应可解析");
        assert_eq!(cfg.gate.sample_size, 50, "显式给的字段应生效");
        assert!(
            (cfg.gate.reformat_target_ratio - 0.5).abs() < 1e-9,
            "未给的字段应回退默认 0.5"
        );
        assert!(
            (cfg.bloat.detail_csv.threshold - 0.5).abs() < 1e-9,
            "未给的分形态阈值应回退默认"
        );
    }

    /// 便捷门控：跑真实估计器再决策（明细 CSV 高冗余样本 → 命中）。
    #[test]
    fn decide_detail_csv_runs_estimator() {
        let cfg = cfg_with_thresholds(0.5, 0.5, 0.5);
        // 10 行 2 唯一内容各 5 份 → 重复率 0.8 → 命中
        let mut rows = Vec::new();
        for _ in 0..5 {
            rows.push(detail_csv::BloatRow::new(
                "CC-A,床位费,2026-03,100.00",
                ["CC-A", "床位费", "2026-03", "100.00"],
            ));
        }
        for _ in 0..5 {
            rows.push(detail_csv::BloatRow::new(
                "CC-B,诊疗费,2026-03,200.00",
                ["CC-B", "诊疗费", "2026-03", "200.00"],
            ));
        }
        let d = decide_detail_csv(&rows, &cfg);
        assert!(d.hit, "明细 0.8 冗余比应命中：{}", d.ledger_line);
        assert!(d.compressed);
        assert!((d.ratio - 0.8).abs() < 1e-9);
        assert!(!d.estimate_detail.is_empty());
    }

    /// 便捷门控：预算表与差异说明估计器 → 决策。
    #[test]
    fn decide_budget_and_note_run_estimators() {
        let cfg = cfg_with_thresholds(0.5, 0.5, 0.5);
        // 预算表：10 数据行 3 唯一键 → 重复率 0.7 → 命中
        let mut brows = Vec::new();
        let keys = [("CC-1", "固定成本"), ("CC-2", "变动成本"), ("CC-3", "固定成本")];
        for (i, k) in keys.iter().enumerate() {
            for _ in 0..[4, 3, 3][i] {
                brows.push(vec![k.0.to_string(), k.1.to_string(), "2026-03".to_string(), "100".to_string()]);
            }
        }
        let grid = budget_xlsx::BudgetGrid {
            header: vec![
                "成本中心编码".into(),
                "成本要素".into(),
                "期间".into(),
                "预算金额".into(),
            ],
            rows: brows,
        };
        let b = decide_budget_xlsx(&grid, &cfg);
        assert!(b.hit, "预算 0.7 应命中：{}", b.ledger_line);

        // 差异说明：10 段 9 超长（阈值 10 字节）→ 长文本占比 0.9 → 命中
        let cfg2 = PipelineConfig {
            bloat: BloatConfig {
                variance_note: VarianceNoteThreshold {
                    threshold: 0.5,
                    long_paragraph_bytes: 10,
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let mut paras = Vec::new();
        for i in 0..9 {
            paras.push(format!("第{i}段内容超过阈值很多很多"));
        }
        paras.push("短。".to_string());
        let n = decide_variance_note(&paras, &cfg2);
        assert!(n.hit, "说明 0.9 应命中：{}", n.ledger_line);
    }

    /// 台账写出：决策写 CSV，行数与字段齐全。
    #[test]
    fn write_ledger_csv_roundtrip() {
        let cfg = cfg_with_thresholds(0.5, 0.5, 0.5);
        let decisions = vec![
            decide(MaterialForm::CostDetail, 0.8, 12, "明细 0.8", &cfg),
            decide(MaterialForm::BudgetSheet, 0.1, 8, "预算 0.1", &cfg),
        ];
        let dir = std::env::temp_dir().join("costreview-task22-ledger");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("gate-ledger.csv");
        let n = write_ledger_csv(&path, &decisions).expect("台账应可写");
        assert_eq!(n, 2);
        let text = std::fs::read_to_string(&path).expect("台账应可读回");
        assert!(text.contains("form,ratio,threshold,hit_miss,compressed"));
        assert!(text.contains("CostDetail"));
        assert!(text.contains("hit"));
        assert!(text.contains("miss"));
        assert!(text.contains("退回全量视图"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 配置解析失败显式报错（不静默用默认值）。
    #[test]
    fn broken_config_errors() {
        let dir = std::env::temp_dir().join("costreview-task22-broken");
        std::fs::create_dir_all(&dir).expect("临时目录应可建");
        let path = dir.join("bad.toml");
        std::fs::write(&path, "this is not valid toml [[[ ").expect("写入应成功");
        let err = load_config(&path).expect_err("非法 TOML 应显式报错");
        assert!(
            err.to_string().contains("配置解析失败") || err.to_string().contains("TOML"),
            "错误信息：{err}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}