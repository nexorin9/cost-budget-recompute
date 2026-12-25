//! 内容分派器 router：材料形态 → 处理链注册表。
//!
//! 源产品主路径第一段（`github_ref/headroom/crates/headroom-core/src/transforms/
//! pipeline/orchestrator.rs` 的 `CompressionPipeline` 用 `offloads_by_type:
//! HashMap<ContentType, Vec<Arc<dyn OffloadTransform>>>` 按内容类型分派，链用
//! `applies_to()` 声明自己吃哪些类型，见该文件 :83-87、:280-330）改写成院内材料语义：
//!
//! - 明细 CSV / 预算表 xlsx / 差异说明 txt·docx 各走各的链；
//! - **结构照搬**：一形态一链、注册式扩展（`with_chain` 按 `applies_to()` 入表）、
//!   未知形态显式报错**不静默走默认链**；
//! - 材料类型错配（拿预算 xlsx 当明细链）显式报错，报错文案给出实际表头前 5 列。
//!
//! 分形态冗余估计器与门控拆到 task id 19–22；本模块只落「分派」这一段的注册表与
//! 判定入口，每条链声明自己吃的字段集、产出的内部结构与冗余估计器句柄。

use crate::error::{CostReviewError, Result};
use crate::ingest::header::map_header;
use std::collections::HashMap;
use std::sync::Arc;

/// 院内材料形态。源产品的 `ContentType` 在这里换成医院侧的三类材料。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MaterialForm {
    /// 成本分摊明细（CSV）。
    CostDetail,
    /// 预算表（xlsx）。
    BudgetSheet,
    /// 科室差异说明（txt / docx，自由文本，非权威输入）。
    VarianceNote,
}

impl MaterialForm {
    /// 人可读名（报错与台账用）。
    pub fn label(self) -> &'static str {
        match self {
            MaterialForm::CostDetail => "成本明细 CSV",
            MaterialForm::BudgetSheet => "预算表 xlsx",
            MaterialForm::VarianceNote => "科室差异说明",
        }
    }
}

/// 一份待分派的材料：路径 + 实际读到的表头 + 可选的显式声明形态。
///
/// `declared` 是「显式声明的扩展形态」：调用方（投递目录的命名约定、配置里的
/// 形态映射）可以指定某文件就是某形态；不指定时由 `detect_form` 按扩展名与表头探测。
#[derive(Debug, Clone)]
pub struct Material {
    /// 文件路径（或视图名 / 接口回执标识）。
    pub path: String,
    /// 实际读到的表头 / 列名（用于未知形态与错配报错回显）。
    pub header: Vec<String>,
    /// 显式声明的形态；`None` 表示交给探测。
    pub declared: Option<MaterialForm>,
}

impl Material {
    /// 便捷构造：只给路径与表头，形态交给探测。
    pub fn new(path: impl Into<String>, header: Vec<String>) -> Self {
        Self {
            path: path.into(),
            header,
            declared: None,
        }
    }

    /// 便捷构造：显式声明形态。
    pub fn with_form(path: impl Into<String>, header: Vec<String>, form: MaterialForm) -> Self {
        Self {
            path: path.into(),
            header,
            declared: Some(form),
        }
    }

    /// 表头前 5 列（错配报错回显用）。
    pub fn head5(&self) -> Vec<String> {
        self.header.iter().take(5).cloned().collect()
    }
}

/// 按扩展名与表头探测材料形态。探测不出（既非三种也不是显式声明）返回
/// [`CostReviewError::UnknownMaterial`]，附实际表头，不静默走默认链。
pub fn detect_form(material: &Material) -> Result<MaterialForm> {
    if let Some(form) = material.declared {
        return Ok(form);
    }
    let ext = material
        .path
        .rsplit('.')
        .next()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    // 表头先经词表归一（中英文写法都映射到内部字段名），再按内部字段判断形态。
    let map = map_header(&material.header);
    let has = |name: &str| map.contains_key(name);
    match ext.as_str() {
        "csv" | "tsv" => {
            // CSV 既可能是明细也可能是预算铺开表，用表头区分。
            if has("budget_amount") || has("budget_version") {
                Ok(MaterialForm::BudgetSheet)
            } else if has("cost_center") || has("cost_item") || has("amount") || has("period") {
                Ok(MaterialForm::CostDetail)
            } else {
                Err(CostReviewError::UnknownMaterial {
                    path: material.path.clone(),
                    header: material.head5(),
                })
            }
        }
        "xlsx" | "xls" => Ok(MaterialForm::BudgetSheet),
        "txt" | "docx" | "md" => Ok(MaterialForm::VarianceNote),
        _ => Err(CostReviewError::UnknownMaterial {
            path: material.path.clone(),
            header: material.head5(),
        }),
    }
}

/// 一条处理链的产出（本任务只落分派与字段契约校验，重活由后续 adapter / 估计器接）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainOutput {
    /// 链名。
    pub chain: &'static str,
    /// 命中的材料形态。
    pub form: MaterialForm,
    /// 在表头中命中的消费字段（内部字段名）。
    pub matched_fields: Vec<String>,
    /// 产出的内部结构名。
    pub produced_structure: &'static str,
}

/// 处理链接口：每条链声明自己吃的字段集、产出的内部结构、自己的冗余估计器句柄。
///
/// 对应源产品 `traits::OffloadTransform` 的 `applies_to()` / `name()` /
/// `estimate_bloat()` 三件套（见 `github_ref/.../pipeline/orchestrator.rs:408-417`）。
pub trait ProcessingChain: Send + Sync + std::fmt::Debug {
    /// 链名（台账与报错用）。
    fn name(&self) -> &'static str;
    /// 本链适用的材料形态（注册表据此入表）。
    fn applies_to(&self) -> &'static [MaterialForm];
    /// 本链吃的内部字段集。
    fn consumed_fields(&self) -> &'static [&'static str];
    /// 本链产出的内部结构。
    fn produced_structure(&self) -> &'static str;
    /// 冗余估计器句柄（task id 19–21 落实现，这里先声明指向）。
    fn bloat_estimator(&self) -> &'static str;
    /// 校验材料表头满足本链字段契约，返回产出描述。
    ///
    /// 这是分派后的第一道真实动作：字段对不上即显式失败，不静默放行。
    fn process(&self, material: &Material, form: MaterialForm) -> Result<ChainOutput> {
        let map = map_header(&material.header);
        let consumed = self.consumed_fields();
        let mut matched: Vec<String> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        for field in consumed {
            if map.contains_key(*field) {
                matched.push((*field).to_string());
            } else {
                missing.push((*field).to_string());
            }
        }
        // 自由文本（差异说明）没有字段契约，consumed 为空即视为通过。
        if !consumed.is_empty() && !missing.is_empty() {
            return Err(CostReviewError::MissingColumns {
                missing,
                actual: material.head5(),
            });
        }
        Ok(ChainOutput {
            chain: self.name(),
            form,
            matched_fields: matched,
            produced_structure: self.produced_structure(),
        })
    }
}

/// 明细 CSV 链。
#[derive(Debug, Default)]
pub struct DetailCsvChain;

impl ProcessingChain for DetailCsvChain {
    fn name(&self) -> &'static str {
        "detail_csv"
    }
    fn applies_to(&self) -> &'static [MaterialForm] {
        &[MaterialForm::CostDetail]
    }
    fn consumed_fields(&self) -> &'static [&'static str] {
        &["cost_center", "cost_item", "period", "amount"]
    }
    fn produced_structure(&self) -> &'static str {
        "Vec<IngestedRow>（内部统一结构 CostRow + 原文锚点）"
    }
    fn bloat_estimator(&self) -> &'static str {
        "bloat::detail_csv"
    }
}

/// 预算表 xlsx 链。
#[derive(Debug, Default)]
pub struct BudgetSheetChain;

impl ProcessingChain for BudgetSheetChain {
    fn name(&self) -> &'static str {
        "budget_xlsx"
    }
    fn applies_to(&self) -> &'static [MaterialForm] {
        &[MaterialForm::BudgetSheet]
    }
    fn consumed_fields(&self) -> &'static [&'static str] {
        &["cost_center", "cost_item", "period", "budget_amount"]
    }
    fn produced_structure(&self) -> &'static str {
        "Vec<BudgetRow>（带预算版本）"
    }
    fn bloat_estimator(&self) -> &'static str {
        "bloat::budget_xlsx"
    }
}

/// 科室差异说明链（非权威输入，只作解释线索，不得作为数字来源）。
#[derive(Debug, Default)]
pub struct VarianceNoteChain;

impl ProcessingChain for VarianceNoteChain {
    fn name(&self) -> &'static str {
        "variance_note"
    }
    fn applies_to(&self) -> &'static [MaterialForm] {
        &[MaterialForm::VarianceNote]
    }
    fn consumed_fields(&self) -> &'static [&'static str] {
        &[] // 自由文本，无字段契约
    }
    fn produced_structure(&self) -> &'static str {
        "String（说明正文，仅供语义对齐，不参与金额计算）"
    }
    fn bloat_estimator(&self) -> &'static str {
        "bloat::variance_note"
    }
}

/// 材料形态 → 处理链注册表。源产品 `CompressionPipeline.offloads_by_type` 的院内改写。
#[derive(Debug, Default)]
pub struct Router {
    chains_by_form: HashMap<MaterialForm, Vec<Arc<dyn ProcessingChain>>>,
}

impl Router {
    pub fn builder() -> RouterBuilder {
        RouterBuilder::default()
    }

    /// 注册一条链：按 `applies_to()` 语义入表（对应源产品 `with_offload`）。
    pub fn register(&mut self, chain: Arc<dyn ProcessingChain>) {
        for form in chain.applies_to() {
            self.chains_by_form.entry(*form).or_default().push(chain.clone());
        }
    }

    /// 分派：探测形态 → 返回适用该形态的处理链。
    ///
    /// 未知形态显式报错（附实际表头），不静默走默认链；已知形态但没注册任何链
    /// 同样显式报错（分派表为空说明配置缺失，不能当成功）。
    pub fn route(&self, material: &Material) -> Result<Vec<Arc<dyn ProcessingChain>>> {
        let form = detect_form(material)?;
        self.chains_for(material, form)
    }

    /// 分派并校验错配：调用方指定目标形态 `target`，若材料探测出的实际形态与之
    /// 不符（拿预算 xlsx 当明细链），显式报错并回显实际表头前 5 列。
    pub fn route_as(&self, material: &Material, target: MaterialForm) -> Result<ChainOutput> {
        let actual = detect_form(material)?;
        if actual != target {
            return Err(CostReviewError::ShapeMismatch {
                path: material.path.clone(),
                expected: target.label().to_string(),
                actual: material.head5(),
            });
        }
        let chains = self.chains_for(material, actual)?;
        let chain = chains
            .first()
            .ok_or_else(|| CostReviewError::UnknownMaterial {
                path: material.path.clone(),
                header: material.head5(),
            })?;
        chain.process(material, actual)
    }

    fn chains_for(&self, material: &Material, form: MaterialForm) -> Result<Vec<Arc<dyn ProcessingChain>>> {
        match self.chains_by_form.get(&form) {
            Some(chains) if !chains.is_empty() => Ok(chains.clone()),
            _ => Err(CostReviewError::UnknownMaterial {
                path: material.path.clone(),
                header: material.head5(),
            }),
        }
    }

    /// 某形态已注册的链名（测试与台账用）。
    pub fn chain_names(&self, form: MaterialForm) -> Vec<&'static str> {
        self.chains_by_form
            .get(&form)
            .map(|v| v.iter().map(|c| c.name()).collect())
            .unwrap_or_default()
    }
}

/// 注册式构造器（对应源产品 `CompressionPipelineBuilder`）。
#[derive(Debug, Default)]
pub struct RouterBuilder {
    router: Router,
}

impl RouterBuilder {
    /// 注册一条处理链。
    pub fn with_chain(mut self, chain: impl ProcessingChain + 'static) -> Self {
        self.router.register(Arc::new(chain));
        self
    }

    /// 落入默认的三条链（明细 / 预算 / 差异说明）。
    pub fn with_builtin_chains(self) -> Self {
        self.with_chain(DetailCsvChain)
            .with_chain(BudgetSheetChain)
            .with_chain(VarianceNoteChain)
    }

    pub fn build(self) -> Router {
        self.router
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin() -> Router {
        Router::builder().with_builtin_chains().build()
    }

    fn csv(path: &str, header: &[&str]) -> Material {
        Material::new(path, header.iter().map(|s| s.to_string()).collect())
    }

    /// 三种材料各自命中不同链，且断言调用序列（每条链只吃自己的形态）。
    #[test]
    fn three_materials_dispatch_to_distinct_chains() {
        let router = builtin();

        let detail = csv(
            "cost_detail_2026-03.csv",
            &["成本中心编码", "收费项目", "所属期间", "发生金额"],
        );
        let budget = csv(
            "budget_2026-03.xlsx",
            &["成本中心编码", "收费项目", "所属期间", "预算金额", "预算版本"],
        );
        let note = Material::new("科室差异说明.txt", vec![]);

        let d_chains = router.route(&detail).expect("明细应可分派");
        let b_chains = router.route(&budget).expect("预算应可分派");
        let n_chains = router.route(&note).expect("说明应可分派");

        // 各自命中不同的链名
        assert_eq!(d_chains[0].name(), "detail_csv");
        assert_eq!(b_chains[0].name(), "budget_xlsx");
        assert_eq!(n_chains[0].name(), "variance_note");

        // 调用序列：route_as 逐条产出，形态与链一一对应
        let d_out = router
            .route_as(&detail, MaterialForm::CostDetail)
            .expect("明细走明细链");
        let b_out = router
            .route_as(&budget, MaterialForm::BudgetSheet)
            .expect("预算走预算链");
        let n_out = router
            .route_as(&note, MaterialForm::VarianceNote)
            .expect("说明走说明链");
        assert_eq!(
            vec![d_out.chain, b_out.chain, n_out.chain],
            vec!["detail_csv", "budget_xlsx", "variance_note"]
        );
        assert_eq!(d_out.form, MaterialForm::CostDetail);
        assert_eq!(b_out.form, MaterialForm::BudgetSheet);
        assert_eq!(n_out.form, MaterialForm::VarianceNote);
        // 明细链吃满 4 个字段
        assert_eq!(d_out.matched_fields.len(), 4);
        assert_eq!(b_out.matched_fields.len(), 4);
        assert!(n_out.matched_fields.is_empty());
    }

    /// 未知形态（既非三种也不是显式声明的扩展）显式报错，报错含实际表头。
    #[test]
    fn unknown_material_form_errors_with_actual_header() {
        let router = builtin();
        let weird = csv("mystery.pdf", &["未知列甲", "未知列乙"]);
        let err = router.route(&weird).expect_err("未知形态应显式报错");
        let msg = err.to_string();
        assert!(msg.contains("未知材料形态"), "错误信息：{msg}");
        assert!(msg.contains("mystery.pdf"), "错误应含路径：{msg}");
        assert!(msg.contains("未知列甲"), "错误应回显实际表头：{msg}");
    }

    /// 材料类型错配（拿预算 xlsx 当明细链）显式报错，报错含实际表头前 5 列。
    #[test]
    fn type_mismatch_errors_with_actual_header() {
        let router = builtin();
        // 一个 .xlsx 预算表（未声明形态，探测为 BudgetSheet），却被要求走明细链
        let undeclared = csv(
            "budget_2026-03.xlsx",
            &["成本中心编码", "收费项目", "所属期间", "预算金额", "预算版本", "第6列"],
        );
        let err = router
            .route_as(&undeclared, MaterialForm::CostDetail)
            .expect_err("预算表走明细链应错配报错");
        let msg = err.to_string();
        assert!(msg.contains("材料形态错配"), "错误信息：{msg}");
        assert!(msg.contains("成本明细 CSV"), "错误应含目标形态：{msg}");
        // 前 5 列回显，第 6 列不应出现
        assert!(msg.contains("成本中心编码"), "错误应回显前 5 列：{msg}");
        assert!(msg.contains("预算版本"), "错误应回显前 5 列：{msg}");
        assert!(!msg.contains("第6列"), "错误只回显前 5 列：{msg}");
    }

    /// 显式声明的扩展形态：declared 优先于探测，未知扩展名也能被声明放行。
    #[test]
    fn declared_form_overrides_detection() {
        let router = builtin();
        // 一个 .dat 文件本探测不出，但调用方显式声明它是明细
        let declared = Material::with_form(
            "export.dat",
            vec!["成本中心编码".to_string(), "收费项目".to_string()],
            MaterialForm::CostDetail,
        );
        let form = detect_form(&declared).expect("显式声明应被采信");
        assert_eq!(form, MaterialForm::CostDetail);
        // 但字段契约仍要校验：缺 period/amount 应报缺列
        let err = router
            .route_as(&declared, MaterialForm::CostDetail)
            .expect_err("缺字段应报错");
        assert!(err.to_string().contains("缺少必需列"), "错误信息：{err}");
    }

    /// 链的注册表按 applies_to 入表：自定义链也能注册到同一形态。
    #[test]
    fn custom_chain_registers_by_applies_to() {
        #[derive(Debug)]
        struct AuditedDetailChain;
        impl ProcessingChain for AuditedDetailChain {
            fn name(&self) -> &'static str {
                "audited_detail"
            }
            fn applies_to(&self) -> &'static [MaterialForm] {
                &[MaterialForm::CostDetail]
            }
            fn consumed_fields(&self) -> &'static [&'static str] {
                &["cost_center"]
            }
            fn produced_structure(&self) -> &'static str {
                "审计版明细"
            }
            fn bloat_estimator(&self) -> &'static str {
                "bloat::detail_csv"
            }
        }

        let mut router = Router::builder().with_chain(AuditedDetailChain).build();
        router.register(Arc::new(DetailCsvChain));
        // 明细形态下现在两条链，注册顺序即调用顺序
        let names = router.chain_names(MaterialForm::CostDetail);
        assert_eq!(names, vec!["audited_detail", "detail_csv"]);
    }
}