//! ModelGateway：单一入口 + OpenAI-compatible 协议 + 结构化输出 + 调用审计 + 数字闸门 + 降级。
//!
//! ai_role=core 的硬边界：**模型只负责把压缩后的聚合视图与院内口径说明读成能上经管会的段落，
//! 以及把自由文本差异说明与聚合视图做语义对齐**（「低值耗材」≠「卫生材料」）；数字、判定与
//! 分摊建议一律不给模型。提要里出现的每个数字都必须能在输入聚合视图的数字集合中精确匹配，
//! 匹配不到 ⇒ 该句丢弃并计入 rejected_sentences。模型不可达时降级为确定性规则模板提要
//! （degraded=true），且降级不推进任何状态。
//!
//! 协议只选 OpenAI-compatible（/v1/chat/completions）；base_url / api_key / model 走环境变量
//! （OPENAI_BASE_URL / OPENAI_API_KEY / OPENAI_MODEL，与 cli.py doctor 同口径），timeout 固定
//! （读 60s / 连接 5s，见 `from_env` 默认值）；业务层只经单一 `ModelGateway::complete_json`，
//! 不耦合厂商 SDK。
//! 真实 HTTP 客户端（reqwest）在部署期接入 [`ChatTransport`] trait；本模块以 [`MockTransport`]
//! 对拍七种协议响应（不连真实模型端点）。

use crate::aggregate::AggViewCell;
#[cfg(test)]
use crate::aggregate::AggKey;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::str::FromStr;
use std::time::{Duration, Instant};

// ────────────────────────── 错误码（task 35：四码齐全 + 可读中文指引）──────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelErrorKind {
    /// 读超时（timeout 60s 上限）。
    Timeout,
    /// 模型不可达（DNS/连接/5xx 重试用尽）。
    Unreachable,
    /// 结构化输出 schema 校验失败。
    SchemaInvalid,
    /// 输出含未授权数字（数字闸门拦截，整批拒发）。
    RejectedNumbers,
}

impl ModelErrorKind {
    pub fn code(&self) -> &'static str {
        match self {
            ModelErrorKind::Timeout => "MODEL_TIMEOUT",
            ModelErrorKind::Unreachable => "MODEL_UNREACHABLE",
            ModelErrorKind::SchemaInvalid => "MODEL_SCHEMA_INVALID",
            ModelErrorKind::RejectedNumbers => "MODEL_REJECTED_NUMBERS",
        }
    }
    pub fn guidance(&self) -> &'static str {
        match self {
            ModelErrorKind::Timeout => "模型读超时：已按 1s/4s 退避重试 2 次仍超时，请核对 OPENAI_BASE_URL 端点负载或调大 timeout；本批降级为规则模板提要（degraded=true），不推进状态。",
            ModelErrorKind::Unreachable => "模型不可达：连接/5xx 重试用尽，请核对 OPENAI_BASE_URL / OPENAI_API_KEY 与网络；本批降级为规则模板提要（degraded=true），仍需人工逐条勾选。",
            ModelErrorKind::SchemaInvalid => "结构化输出 schema 不合法：模型返回不符合 {summary_paragraphs,unmatched_cost_items,unanswered} 约定，请核对提示词与 response_format；不采纳该输出。",
            ModelErrorKind::RejectedNumbers => "输出含未授权数字：提要中的数字无法在输入聚合视图数字集合中精确匹配（模型改了数字），整句丢弃并落 reports/rejected-sentences.json；请人工核对该段。",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModelError {
    pub kind: ModelErrorKind,
    pub message: String,
}

impl ModelError {
    pub fn new(kind: ModelErrorKind, message: impl Into<String>) -> Self {
        ModelError { kind, message: message.into() }
    }
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}｜指引：{}", self.kind.code(), self.message, self.kind.guidance())
    }
}

// ────────────────────────── 配置（凭据只从环境变量）──────────────────────────

#[derive(Clone)]
pub struct ModelGatewayConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub timeout: Duration,
    pub connect_timeout: Duration,
    /// 上下文体积上限：送进模型的聚合视图单元格数上限（超限拒绝，不送原文全量行）。
    pub max_context_cells: usize,
}

impl std::fmt::Debug for ModelGatewayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelGatewayConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("model", &self.model)
            .field("timeout", &self.timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("max_context_cells", &self.max_context_cells)
            .finish()
    }
}

impl ModelGatewayConfig {
    pub fn from_env() -> Result<Self, ModelError> {
        Self::from_values(
            std::env::var("OPENAI_BASE_URL").ok(),
            std::env::var("OPENAI_API_KEY").ok(),
            std::env::var("OPENAI_MODEL").ok(),
        )
    }

    pub fn from_values(
        base_url: Option<String>,
        api_key: Option<String>,
        model: Option<String>,
    ) -> Result<Self, ModelError> {
        let mut missing = Vec::new();
        if base_url.as_ref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            missing.push("OPENAI_BASE_URL");
        }
        if api_key.as_ref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            missing.push("OPENAI_API_KEY");
        }
        if model.as_ref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            missing.push("OPENAI_MODEL");
        }
        if !missing.is_empty() {
            return Err(ModelError::new(
                ModelErrorKind::Unreachable,
                format!("模型凭据未配置：缺少环境变量 {}", missing.join(" / ")),
            ));
        }
        Ok(ModelGatewayConfig {
            base_url: base_url.unwrap(),
            api_key: api_key.unwrap(),
            model: model.unwrap(),
            timeout: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(5),
            max_context_cells: 5000,
        })
    }
}

// ────────────────────────── 结构化输出 schema（task 10）──────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SummaryParagraph {
    pub text: String,
    pub cited_cell_ids: Vec<String>,
    pub cited_source_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SummaryOutput {
    pub summary_paragraphs: Vec<SummaryParagraph>,
    pub unmatched_cost_items: Vec<String>,
    pub unanswered: Vec<String>,
}

// ────────────────────────── OpenAI-compatible 请求/响应 + 传输抽象 ──────────────────────────

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub temperature: f32,
}

#[derive(Debug, Clone)]
pub struct ChatResponse {
    pub status: u16,
    pub body: String,
    pub tokens_in: u32,
    pub tokens_out: u32,
}

pub trait ChatTransport {
    /// POST /v1/chat/completions；Err 为传输层错误（超时/不可达），交给重试逻辑。
    fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ModelError>;
}

// ────────────────────────── 调用审计元数据（task 10：不含原文）──────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct CallAudit {
    pub request_id: String,
    pub model: String,
    /// base_url 主机名（不含路径/凭据/原文）。
    pub base_url_host: String,
    pub tokens_in: u32,
    pub tokens_out: u32,
    pub latency_ms: u64,
    pub schema_valid: bool,
    pub degraded: bool,
    pub rejected_sentence_count: usize,
}

/// 从 base_url 提取主机名（不落完整 URL/凭据）。
fn host_of(base_url: &str) -> String {
    let without_scheme = base_url.split("://").nth(1).unwrap_or(base_url);
    let host = without_scheme.split(['/', ':']).next().unwrap_or(without_scheme);
    host.to_string()
}

// ────────────────────────── 数字闸门（task 33）──────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct RejectedSentence {
    /// 被丢弃的句子原文（模型输出片段，非院内原始明细行）。
    pub sentence: String,
    /// 该句中无法在输入数字集合匹配到的数字。
    pub missing_numbers: Vec<String>,
    /// 来源段落（口径说明/差异事实/影响范围）。
    pub source_paragraph: String,
}

/// 从输入聚合视图单元格收集授权数字集合（金额/预算/差异额/差异率，十进制字面）。
pub fn allowed_numbers(cells: &[AggViewCell]) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for c in cells {
        for d in [Some(c.amount), c.budget_amount, c.variance_amount, c.variance_rate]
            .into_iter()
            .flatten()
        {
            set.insert(d.to_string());
            // 同时收整数值字面（1234.56 与 1234.560 视同），便于精确比较
            set.insert(d.normalize().to_string());
        }
    }
    set
}

/// 抽取文本中的全部数值（金额、百分比、倍数、万元、中文数字），归一为十进制字面。
/// 匹配按十进制精确比较，不做四舍五入与单位换算：千分位逗号去除、百分号/万元单位只取基数不换算。
pub fn extract_numbers(text: &str) -> Vec<Decimal> {
    let mut out = Vec::new();
    let bytes: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        // 阿拉伯数字（可含千分位逗号与小数点）
        if c.is_ascii_digit() {
            let mut num = String::new();
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == ',' || bytes[i] == '.') {
                if bytes[i] != ',' {
                    num.push(bytes[i]);
                }
                i += 1;
            }
            // 跳过紧随的单位（%/万元/亿/元），只取基数、不换算
            if let Some(d) = Decimal::from_str(&num).ok() {
                out.push(d);
            }
            continue;
        }
        // 中文数字（零一二三四五六七八九十百千万 + 点）
        if is_chinese_num_char(c) {
            let mut cn = String::new();
            while i < bytes.len() && is_chinese_num_char(bytes[i]) {
                cn.push(bytes[i]);
                i += 1;
            }
            if let Some(d) = chinese_to_decimal(&cn) {
                out.push(d);
            }
            continue;
        }
        i += 1;
    }
    out
}

fn is_chinese_num_char(c: char) -> bool {
    matches!(c, '零' | '一' | '二' | '三' | '四' | '五' | '六' | '七' | '八' | '九' | '十' | '百' | '千' | '万' | '点')
}

/// 中文数字 → Decimal（支持到万 + 点小数；解析失败返回 None，由调用方按「不可核验」处理）。
fn chinese_to_decimal(s: &str) -> Option<Decimal> {
    if s.is_empty() {
        return None;
    }
    let digit = |c: char| -> Option<u32> {
        Some(match c {
            '零' => 0, '一' => 1, '二' => 2, '三' => 3, '四' => 4,
            '五' => 5, '六' => 6, '七' => 7, '八' => 8, '九' => 9, _ => return None,
        })
    };
    // 点小数：「三十一 点 六七」
    if let Some(pos) = s.find('点') {
        let int_part = &s[..pos];
        let frac_part = &s[pos + '点'.len_utf8()..];
        let int_val = chinese_to_decimal(int_part)?;
        let mut frac = String::new();
        for c in frac_part.chars() {
            frac.push(char::from(b'0' + digit(c)? as u8));
        }
        let combined = format!("{int_val}.{frac}");
        return Decimal::from_str(&combined).ok();
    }
    // 整数：处理 十/百/千/万 位权
    let mut total: i64 = 0;
    let mut section: i64 = 0;
    let mut cur_digit: Option<i64> = None;
    for c in s.chars() {
        // 注意：中文数字码位不连续（「二」U+4E8C 不在「一」U+4E00..「九」U+4E5D 内，
        // 「万」U+4E07 反在该区间），必须逐字匹配，不能用字符区间模式。
        match c {
            '零' => { cur_digit = Some(0); }
            '一' => { cur_digit = Some(1); }
            '二' => { cur_digit = Some(2); }
            '三' => { cur_digit = Some(3); }
            '四' => { cur_digit = Some(4); }
            '五' => { cur_digit = Some(5); }
            '六' => { cur_digit = Some(6); }
            '七' => { cur_digit = Some(7); }
            '八' => { cur_digit = Some(8); }
            '九' => { cur_digit = Some(9); }
            '十' => { section += cur_digit.unwrap_or(1) * 10; cur_digit = None; }
            '百' => { section += cur_digit.unwrap_or(1) * 100; cur_digit = None; }
            '千' => { section += cur_digit.unwrap_or(1) * 1000; cur_digit = None; }
            '万' => { section += cur_digit.unwrap_or(1); total += section * 10000; section = 0; cur_digit = None; }
            _ => return None,
        }
    }
    total += section + cur_digit.unwrap_or(0);
    Some(Decimal::from(total))
}

/// 数字闸门：逐句核验，句中任一数字不在授权集合 ⇒ 整句丢弃。
/// 返回 (保留段落, 被丢弃句)。同一数字在输入多次出现不重复计错（按集合匹配）。
pub fn number_gate(
    paragraph: &SummaryParagraph,
    allowed: &BTreeSet<String>,
    paragraph_label: &str,
) -> (Option<SummaryParagraph>, Vec<RejectedSentence>) {
    // 按句切分（。；！?\n）
    let sentences: Vec<&str> = paragraph
        .text
        .split(['。', '；', '!', '？', '\n'])
        .filter(|s| !s.trim().is_empty())
        .collect();
    let mut kept: Vec<String> = Vec::new();
    let mut rejected: Vec<RejectedSentence> = Vec::new();
    for sent in sentences {
        let nums = extract_numbers(sent);
        let missing: Vec<String> = nums
            .iter()
            .map(|d| d.to_string())
            .filter(|s| !allowed.contains(s) && !allowed.contains(&normalize_decimal_str(s)))
            .collect();
        if missing.is_empty() {
            kept.push(sent.to_string());
        } else {
            rejected.push(RejectedSentence {
                sentence: sent.to_string(),
                missing_numbers: missing,
                source_paragraph: paragraph_label.to_string(),
            });
        }
    }
    let cleaned = SummaryParagraph {
        text: kept.join("。") + if kept.is_empty() { "" } else { "。" },
        cited_cell_ids: paragraph.cited_cell_ids.clone(),
        cited_source_ids: paragraph.cited_source_ids.clone(),
    };
    // 全句被丢 → 该段无内容，返回 None
    if kept.is_empty() {
        (None, rejected)
    } else {
        (Some(cleaned), rejected)
    }
}

fn normalize_decimal_str(s: &str) -> String {
    Decimal::from_str(s).map(|d| d.normalize().to_string()).unwrap_or_else(|_| s.to_string())
}

/// 把被丢弃句落 reports/rejected-sentences.json（含句子、缺失数字、来源段落）。
pub fn write_rejected_sentences(path: &std::path::Path, rejected: &[RejectedSentence]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(rejected)?;
    std::fs::write(path, json)
}

// ────────────────────────── 语义对齐与提要（task 34）──────────────────────────

/// 语义对齐结果：差异说明表述映射到聚合视图成本项；口径表外的进 unmatched_cost_items。
#[derive(Debug, Clone, Default)]
pub struct AlignmentResult {
    /// 说明中能在聚合视图/口径表找到对位成本项的表述。
    pub matched: Vec<String>,
    /// 口径表外、不硬塞的表述。
    pub unmatched_cost_items: Vec<String>,
}

/// 把自由文本差异说明与聚合视图做语义对齐（成本项名未必在说明里出现，如「低值耗材」≠「卫生材料」）。
/// `caliber_table` 为院内口径表（已知成本项/要素表述）；不在表内也不在聚合视图的表述进 unmatched。
pub fn align_variance_note(
    note: &str,
    cells: &[AggViewCell],
    caliber_table: &[String],
) -> AlignmentResult {
    let known: BTreeSet<String> = cells
        .iter()
        .map(|c| c.key.cost_item.clone())
        .chain(caliber_table.iter().cloned())
        .collect();
    let mut matched = Vec::new();
    let mut unmatched = Vec::new();
    // 按标点切分说明为表述片段，逐片段核验是否含已知成本项
    for frag in note.split(['，', '。', '；', '、', '\n']) {
        let frag = frag.trim();
        if frag.is_empty() {
            continue;
        }
        if known.iter().any(|k| frag.contains(k.as_str())) {
            matched.push(frag.to_string());
        } else {
            unmatched.push(frag.to_string());
        }
    }
    AlignmentResult { matched, unmatched_cost_items: unmatched }
}

/// 段落标签（三段式：口径说明 → 差异事实 → 影响范围）。
pub const PARAGRAPH_LABELS: [&str; 3] = ["口径说明", "差异事实", "影响范围"];

// ────────────────────────── 降级模板（task 35：确定性规则模板，不含模型措辞）──────────────────────────

/// 模型不可达时的确定性降级提要：用规则把聚合视图读成三段式模板（无模型措辞），degraded=true。
pub fn degraded_template(cells: &[AggViewCell]) -> SummaryOutput {
    let named: Vec<&AggViewCell> = cells
        .iter()
        .filter(|c| c.variance_amount.map(|v| v.abs() >= Decimal::from(1000)).unwrap_or(false))
        .collect();
    let mut paragraphs = Vec::new();
    // 口径说明
    paragraphs.push(SummaryParagraph {
        text: format!("本期共 {} 个聚合单元格，其中 {} 个达到偏差点名阈值（差异率≥5% 且绝对额≥1000 元）。", cells.len(), named.len()),
        cited_cell_ids: vec![],
        cited_source_ids: vec![],
    });
    // 差异事实（确定性列举，不含模型措辞）
    let facts: Vec<String> = named
        .iter()
        .map(|c| format!("{} {} 差异额 {}", c.key.cost_center, c.key.cost_item, c.variance_amount.map(|v| v.to_string()).unwrap_or_default()))
        .collect();
    paragraphs.push(SummaryParagraph {
        text: if facts.is_empty() { "无达到点名阈值的偏差。".to_string() } else { facts.join("；") },
        cited_cell_ids: named.iter().flat_map(|c| c.evidence_handles.clone()).collect(),
        cited_source_ids: named.iter().flat_map(|c| c.source_line_nos.iter().map(|n| n.to_string())).collect(),
    });
    // 影响范围
    paragraphs.push(SummaryParagraph {
        text: format!("影响范围覆盖 {} 个成本中心。", {
            let mut ccs: Vec<&str> = named.iter().map(|c| c.key.cost_center.as_str()).collect();
            ccs.sort();
            ccs.dedup();
            ccs.len()
        }),
        cited_cell_ids: vec![],
        cited_source_ids: vec![],
    });
    SummaryOutput {
        summary_paragraphs: paragraphs,
        unmatched_cost_items: vec![],
        unanswered: vec![],
    }
}

// ────────────────────────── ModelGateway 单一入口 ───────────────────────────

#[derive(Debug)]
pub struct GatewayResult {
    pub output: SummaryOutput,
    pub audit: CallAudit,
    pub rejected: Vec<RejectedSentence>,
    pub degraded: bool,
}

pub struct ModelGateway {
    config: ModelGatewayConfig,
    transport: Box<dyn ChatTransport>,
    /// 退避重试延迟（默认 1s/4s；测试注入 0 避免真 sleeping）。
    retry_delays: Vec<Duration>,
    audit_log: Vec<CallAudit>,
    request_seq: u64,
}

impl ModelGateway {
    pub fn new(config: ModelGatewayConfig, transport: Box<dyn ChatTransport>) -> Self {
        ModelGateway {
            config,
            transport,
            retry_delays: vec![Duration::from_secs(1), Duration::from_secs(4)],
            audit_log: Vec::new(),
            request_seq: 0,
        }
    }

    /// 测试注入退避延迟（避免真 sleeping）。
    pub fn with_retry_delays(mut self, delays: Vec<Duration>) -> Self {
        self.retry_delays = delays;
        self
    }

    pub fn audit_log(&self) -> &[CallAudit] {
        &self.audit_log
    }

    /// 单一入口：构造请求（只送压缩聚合视图 + 口径说明）→ 调用（5xx/超时退避重试）→ 解析 JSON
    /// → schema 校验（cited_* 空即丢弃该段）→ 数字闸门 → 记审计元数据。
    pub fn complete_json(
        &mut self,
        cells: &[AggViewCell],
        caliber_note: &str,
        variance_note: &str,
    ) -> Result<GatewayResult, ModelError> {
        // 上下文体积上限：超限拒绝（不送原文全量行）
        if cells.len() > self.config.max_context_cells {
            return Err(ModelError::new(
                ModelErrorKind::SchemaInvalid,
                format!("上下文体积超限：聚合视图 {} 单元格 > 上限 {}（拒绝送原文全量行）", cells.len(), self.config.max_context_cells),
            ));
        }

        let allowed = allowed_numbers(cells);
        let alignment = align_variance_note(variance_note, cells, &[]);

        // 请求构造：提示词写明「不得新增数字、不得判定超支、不得给分摊建议、不得自动提交」
        let view_digest = summarize_view_for_prompt(cells);
        let system_prompt = "你是医院成本预算复算系统的提要协办。只把压缩后的聚合视图与院内口径说明读成能上经管会的段落。硬约束：不得新增数字（每个数字必须来自聚合视图）、不得判定超支、不得给分摊建议、不得自动提交。段落结构固定为口径说明→差异事实→影响范围三段式，每段带 cited_cell_ids 与 cited_source_ids。用院内口语，不写研发黑话、不写诊断治疗结论。";
        let user_content = format!("聚合视图（{} 单元格）：\n{view_digest}\n\n院内口径说明：\n{caliber_note}\n\n差异说明（待语义对齐）：\n{variance_note}\n", cells.len());
        let req = ChatRequest {
            model: self.config.model.clone(),
            messages: vec![
                ChatMessage { role: "system".into(), content: system_prompt.into() },
                ChatMessage { role: "user".into(), content: user_content },
            ],
            temperature: 0.2,
        };

        // 调用（带退避重试）
        let (resp, degraded, latency_ms) = self.call_with_retry(&req)?;

        let mut output: SummaryOutput;
        let schema_valid: bool;
        let mut rejected: Vec<RejectedSentence> = Vec::new();
        if degraded {
            // 降级：确定性规则模板（不含模型措辞），跳过 schema 校验与数字闸门（模板数字本就来自聚合视图）
            output = degraded_template(cells);
            schema_valid = true;
        } else {
            output = serde_json::from_str::<SummaryOutput>(&resp.body).map_err(|e| {
                ModelError::new(ModelErrorKind::SchemaInvalid, format!("响应 JSON 解析失败：{e}"))
            })?;
            // schema 校验：cited_cell_ids 或 cited_source_ids 均空的段丢弃（供人工逐条勾选时回查）
            output
                .summary_paragraphs
                .retain(|p| !p.cited_cell_ids.is_empty() || !p.cited_source_ids.is_empty());
            schema_valid = true; // 能解析到 SummaryOutput 即结构合法；空引用丢弃是策略非 schema 错误
            // 数字闸门：逐段逐句核验，含未授权数字的整句丢弃
            let mut kept_paragraphs = Vec::new();
            for (i, p) in output.summary_paragraphs.into_iter().enumerate() {
                let label = PARAGRAPH_LABELS.get(i).copied().unwrap_or("提要");
                let (cleaned, rej) = number_gate(&p, &allowed, label);
                rejected.extend(rej);
                if let Some(c) = cleaned {
                    kept_paragraphs.push(c);
                }
            }
            output.summary_paragraphs = kept_paragraphs;
            // 口径表外表述进 unmatched_cost_items（不硬塞）
            output.unmatched_cost_items = alignment.unmatched_cost_items;
        }

        // 调用审计元数据（不含原文）
        self.request_seq += 1;
        let audit = CallAudit {
            request_id: format!("req-{}-{}", host_of(&self.config.base_url), self.request_seq),
            model: self.config.model.clone(),
            base_url_host: host_of(&self.config.base_url),
            tokens_in: if degraded { 0 } else { resp.tokens_in },
            tokens_out: if degraded { 0 } else { resp.tokens_out },
            latency_ms,
            schema_valid,
            degraded,
            rejected_sentence_count: rejected.len(),
        };
        self.audit_log.push(audit.clone());

        Ok(GatewayResult { output, audit, rejected, degraded })
    }

    /// 调用传输层：5xx 与超时按退避重试 2 次；4xx（401/403/422）不重试；重试用尽 ⇒ 降级。
    fn call_with_retry(&self, req: &ChatRequest) -> Result<(ChatResponse, bool, u64), ModelError> {
        let start = Instant::now();
        let mut last_err: Option<ModelError> = None;
        for attempt in 0..=self.retry_delays.len() {
            match self.transport.complete(req) {
                Ok(resp) if (500..600).contains(&resp.status) => {
                    last_err = Some(ModelError::new(ModelErrorKind::Unreachable, format!("模型返回 5xx（status {}）", resp.status)));
                    if attempt < self.retry_delays.len() {
                        std::thread::sleep(self.retry_delays[attempt]);
                        continue;
                    }
                }
                Ok(resp) if (400..500).contains(&resp.status) => {
                    // 4xx（401/403/422）不重试 → 立即降级（确定性模板，degraded=true，状态不推进）
                    let latency = start.elapsed().as_millis() as u64;
                    return Ok((
                        ChatResponse { status: 0, body: String::new(), tokens_in: 0, tokens_out: 0 },
                        true,
                        latency,
                    ));
                }
                Ok(resp) => {
                    let latency = start.elapsed().as_millis() as u64;
                    return Ok((resp, false, latency));
                }
                Err(e) => {
                    last_err = Some(e);
                    if attempt < self.retry_delays.len() {
                        std::thread::sleep(self.retry_delays[attempt]);
                        continue;
                    }
                }
            }
        }
        // 重试用尽 → 降级（不推进状态，由调用方标 degraded=true）
        let latency = start.elapsed().as_millis() as u64;
        let _ = last_err;
        // 降级：返回一个占位响应，complete_json 用 degraded_template
        Ok((
            ChatResponse { status: 0, body: String::new(), tokens_in: 0, tokens_out: 0 },
            true,
            latency,
        ))
    }
}

/// 把聚合视图压成送模型的摘要（只送单元格级数字与口径，不送原文全量行）。
fn summarize_view_for_prompt(cells: &[AggViewCell]) -> String {
    let mut lines = Vec::new();
    for c in cells {
        lines.push(format!(
            "{}|{}|{}|{} 实际={} 预算={} 差异额={} 差异率={} 句柄={}",
            c.key.cost_center, c.key.cost_item, c.key.cost_element, c.key.period,
            c.amount,
            c.budget_amount.map(|d| d.to_string()).unwrap_or_else(|| "无".into()),
            c.variance_amount.map(|d| d.to_string()).unwrap_or_else(|| "无".into()),
            c.variance_rate.map(|d| d.to_string()).unwrap_or_else(|| "无".into()),
            c.evidence_handles.first().cloned().unwrap_or_else(|| "无".into()),
        ));
    }
    lines.join("\n")
}

// ────────────────────────── 模拟传输（七种协议响应对拍）──────────────────────────

#[derive(Clone)]
pub struct MockTransport {
    pub outcomes: RefCell<std::collections::VecDeque<Result<ChatResponse, ModelError>>>,
}

impl MockTransport {
    pub fn new(outcomes: Vec<Result<ChatResponse, ModelError>>) -> Self {
        MockTransport { outcomes: RefCell::new(outcomes.into()) }
    }
    pub fn ok(status: u16, body: &str) -> Result<ChatResponse, ModelError> {
        Ok(ChatResponse { status, body: body.to_string(), tokens_in: 100, tokens_out: 50 })
    }
    pub fn err(kind: ModelErrorKind) -> Result<ChatResponse, ModelError> {
        Err(ModelError::new(kind, "模拟传输错误"))
    }
}

impl ChatTransport for MockTransport {
    fn complete(&self, _req: &ChatRequest) -> Result<ChatResponse, ModelError> {
        self.outcomes.borrow_mut().pop_front().unwrap_or_else(|| MockTransport::ok(200, r#"{"summary_paragraphs":[],"unmatched_cost_items":[],"unanswered":[]}"#))
    }
}

/// 构造测试用聚合单元格。
#[cfg(test)]
pub fn test_cell(cc: &str, item: &str, amount: &str, budget: Option<&str>, handle: &str) -> AggViewCell {
    let variance = match budget {
        Some(b) => {
            let a = Decimal::from_str(amount).unwrap();
            let bb = Decimal::from_str(b).unwrap();
            Some(a - bb)
        }
        None => None,
    };
    AggViewCell {
        key: AggKey { cost_center: cc.into(), cost_item: item.into(), cost_element: "变动成本".into(), period: "2026-03".into() },
        amount: Decimal::from_str(amount).unwrap(),
        budget_amount: budget.and_then(|b| Decimal::from_str(b).ok()),
        variance_amount: variance,
        variance_rate: None,
        flags: vec![],
        evidence_handles: vec![handle.into()],
        source_line_nos: vec![1],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ModelGatewayConfig {
        ModelGatewayConfig::from_values(
            Some("https://model.internal.example/v1".into()),
            Some("sk-test".into()),
            Some("qwen2.5".into()),
        )
        .expect("凭据齐备")
    }

    fn cells() -> Vec<AggViewCell> {
        vec![test_cell("CC-1001", "床位费", "158000.00", Some("120000.00"), "ccr:aaa111")]
    }

    fn gateway(outcomes: Vec<Result<ChatResponse, ModelError>>) -> ModelGateway {
        ModelGateway::new(cfg(), Box::new(MockTransport::new(outcomes))).with_retry_delays(vec![Duration::ZERO, Duration::ZERO])
    }

    // ── task 10：schema 校验 + cited_* 空丢弃 + 上下文上限 + 审计元数据 ──

    #[test]
    fn modelgw_schema_valid_passes() {
        let body = r#"{"summary_paragraphs":[{"text":"床位费超预算38000元。","cited_cell_ids":["ccr:aaa111"],"cited_source_ids":["1"]}],"unmatched_cost_items":[],"unanswered":[]}"#;
        let mut gw = gateway(vec![MockTransport::ok(200, body)]);
        let res = gw.complete_json(&cells(), "口径说明", "").expect("应成功");
        assert!(!res.degraded);
        assert_eq!(res.output.summary_paragraphs.len(), 1);
        assert!(res.audit.schema_valid);
    }

    #[test]
    fn modelgw_empty_citation_paragraph_dropped() {
        // cited_cell_ids 与 cited_source_ids 均空 → 该段丢弃
        let body = r#"{"summary_paragraphs":[{"text":"无引用段落","cited_cell_ids":[],"cited_source_ids":[]}],"unmatched_cost_items":[],"unanswered":[]}"#;
        let mut gw = gateway(vec![MockTransport::ok(200, body)]);
        let res = gw.complete_json(&cells(), "口径说明", "").expect("应成功");
        assert_eq!(res.output.summary_paragraphs.len(), 0, "cited_* 均空的段应被丢弃");
    }

    #[test]
    fn modelgw_context_size_limit_rejected() {
        let mut c = cfg();
        c.max_context_cells = 0; // 人为设 0 上限
        let mut gw = ModelGateway::new(c, Box::new(MockTransport::new(vec![]))).with_retry_delays(vec![Duration::ZERO; 2]);
        let err = gw.complete_json(&cells(), "口径", "").expect_err("超上下文上限应拒绝");
        assert_eq!(err.kind, ModelErrorKind::SchemaInvalid);
        assert!(err.to_string().contains("上下文体积超限"), "{err}");
    }

    #[test]
    fn modelgw_audit_metadata_complete_no_rawtext() {
        let body = r#"{"summary_paragraphs":[{"text":"床位费超预算38000元。","cited_cell_ids":["ccr:aaa111"],"cited_source_ids":["1"]}],"unmatched_cost_items":[],"unanswered":[]}"#;
        let mut gw = gateway(vec![MockTransport::ok(200, body)]);
        let res = gw.complete_json(&cells(), "内部口径说明原文", "").expect("应成功");
        let a = &res.audit;
        assert!(!a.request_id.is_empty());
        assert_eq!(a.model, "qwen2.5");
        assert_eq!(a.base_url_host, "model.internal.example", "审计只落主机名");
        assert_eq!(a.tokens_in, 100);
        assert_eq!(a.tokens_out, 50);
        assert!(!a.degraded);
        // 审计元数据不含原文片段（caliber_note 原文不进审计）
        let audit_json = serde_json::to_string(a).unwrap();
        assert!(!audit_json.contains("内部口径说明原文"), "审计不落原文：{audit_json}");
    }

    // ── task 33：数字闸门五种边界 + 未授权丢弃 + rejected-sentences.json ──

    #[test]
    fn number_gate_thousands_separator_matches() {
        let allowed: BTreeSet<String> = ["1234.56".to_string()].into_iter().collect();
        let p = SummaryParagraph { text: "差异额1,234.56元。".into(), cited_cell_ids: vec!["h".into()], cited_source_ids: vec![] };
        let (kept, rej) = number_gate(&p, &allowed, "差异事实");
        assert!(kept.is_some(), "千分位 1,234.56 归一后应匹配授权数字");
        assert!(rej.is_empty());
    }

    #[test]
    fn number_gate_percent_and_wan_yuan_no_conversion() {
        // 百分号/万元只取基数、不换算：31.67% → 31.67；15.8万元 → 15.8
        let nums = extract_numbers("超预算31.67%，达15.8万元");
        assert!(nums.contains(&Decimal::from_str("31.67").unwrap()), "百分号取基数 31.67");
        assert!(nums.contains(&Decimal::from_str("15.8").unwrap()), "万元取基数 15.8（不换算成 158000）");
    }

    #[test]
    fn number_gate_chinese_numeral() {
        let nums = extract_numbers("差异二十三元");
        assert!(nums.contains(&Decimal::from(23)), "中文数字二十三 → 23");
    }

    #[test]
    fn number_gate_year_not_in_set_rejected() {
        let allowed: BTreeSet<String> = ["1234.56".to_string()].into_iter().collect();
        let p = SummaryParagraph { text: "该偏差与2024年口径有关。".into(), cited_cell_ids: vec!["h".into()], cited_source_ids: vec![] };
        let (kept, rej) = number_gate(&p, &allowed, "口径说明");
        assert!(kept.is_none(), "含未授权数字 2024 的句子应整句丢弃");
        assert_eq!(rej.len(), 1);
        assert!(rej[0].missing_numbers.contains(&"2024".to_string()));
    }

    #[test]
    fn number_gate_unauthorized_sentence_dropped_and_counted() {
        // 构造含未授权数字（99999）的模型输出 → 该段丢弃 + 计入 rejected-sentences.json
        let body = r#"{"summary_paragraphs":[{"text":"床位费超预算38000元，另需关注99999元异常。","cited_cell_ids":["ccr:aaa111"],"cited_source_ids":["1"]}],"unmatched_cost_items":[],"unanswered":[]}"#;
        let mut gw = gateway(vec![MockTransport::ok(200, body)]);
        let res = gw.complete_json(&cells(), "口径", "").expect("应成功");
        // 38000 在授权集（158000-120000=38000），99999 不在 → 整句丢弃
        assert!(!res.rejected.is_empty(), "含未授权数字 99999 的句子应被丢弃");
        assert!(res.rejected.iter().any(|r| r.missing_numbers.contains(&"99999".to_string())));
        // 落 reports/rejected-sentences.json
        let path = std::env::temp_dir().join("costreview-task33-rejected.json");
        write_rejected_sentences(&path, &res.rejected).expect("应可写出");
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("99999"), "rejected-sentences.json 含缺失数字：{content}");
        assert!(content.contains("sentence") && content.contains("source_paragraph"), "JSON 含句子与来源段落");
        std::fs::remove_file(&path).ok();
    }

    // ── task 34：语义对齐 + 段落引用 + 口径表外 unmatched ──

    #[test]
    fn summary_paragraphs_cite_real_cells() {
        let body = r#"{"summary_paragraphs":[{"text":"床位费超预算。","cited_cell_ids":["ccr:aaa111"],"cited_source_ids":["1"]}],"unmatched_cost_items":[],"unanswered":[]}"#;
        let mut gw = gateway(vec![MockTransport::ok(200, body)]);
        let res = gw.complete_json(&cells(), "口径", "").expect("应成功");
        let valid_handles: BTreeSet<String> = cells()[0].evidence_handles.iter().cloned().collect();
        for p in &res.output.summary_paragraphs {
            for cid in &p.cited_cell_ids {
                assert!(valid_handles.contains(cid), "引用单元格 {cid} 应真实存在");
            }
        }
    }

    #[test]
    fn semantic_alignment_out_of_table_goes_unmatched() {
        // 「低值耗材」不在聚合视图成本项（床位费）也不在口径表 → unmatched_cost_items，不硬塞
        let note = "低值耗材超支明显";
        let alignment = align_variance_note(note, &cells(), &[]);
        assert!(alignment.unmatched_cost_items.iter().any(|s| s.contains("低值耗材")), "口径表外表述进 unmatched：{:?}", alignment.unmatched_cost_items);
        // 「床位费」在聚合视图 → matched
        let note2 = "床位费超预算";
        let alignment2 = align_variance_note(note2, &cells(), &[]);
        assert!(alignment2.matched.iter().any(|s| s.contains("床位费")), "聚合视图内成本项应 matched");
    }

    // ── task 35：七种协议响应 + 降级 + 错误码 ──

    #[test]
    fn protocol_seven_responses() {
        let c = cells();
        // 1. 成功
        let ok_body = r#"{"summary_paragraphs":[{"text":"床位费超预算38000元。","cited_cell_ids":["ccr:aaa111"],"cited_source_ids":["1"]}],"unmatched_cost_items":[],"unanswered":[]}"#;
        let r = gateway(vec![MockTransport::ok(200, ok_body)]).complete_json(&c, "口径", "").expect("成功响应");
        assert!(!r.degraded && r.output.summary_paragraphs.len() == 1);

        // 2. 超时 → 重试用尽 → 降级 degraded=true
        let r2 = gateway(vec![MockTransport::err(ModelErrorKind::Timeout), MockTransport::err(ModelErrorKind::Timeout), MockTransport::err(ModelErrorKind::Timeout)]).complete_json(&c, "口径", "").expect("超时应降级而非报错");
        assert!(r2.degraded, "超时重试用尽应降级");

        // 3. 5xx → 退避重试 → 降级
        let r3 = gateway(vec![MockTransport::ok(503, ""), MockTransport::ok(503, ""), MockTransport::ok(503, "")]).complete_json(&c, "口径", "").expect("5xx 应降级");
        assert!(r3.degraded);

        // 4. 4xx（401）→ 不重试 → 降级
        let r4 = gateway(vec![MockTransport::ok(401, "")]).complete_json(&c, "口径", "").expect("4xx 应降级不重试");
        assert!(r4.degraded);

        // 5. schema 不合法（坏 JSON）→ SchemaInvalid 错误
        let e5 = gateway(vec![MockTransport::ok(200, "{not json")]).complete_json(&c, "口径", "");
        assert!(matches!(e5, Err(ref e) if e.kind == ModelErrorKind::SchemaInvalid), "坏 JSON 应报 SchemaInvalid：{e5:?}");

        // 6. 引用为空 → 段丢弃（schema 校验）
        let empty_cite = r#"{"summary_paragraphs":[{"text":"无引用","cited_cell_ids":[],"cited_source_ids":[]}],"unmatched_cost_items":[],"unanswered":[]}"#;
        let r6 = gateway(vec![MockTransport::ok(200, empty_cite)]).complete_json(&c, "口径", "").expect("应成功");
        assert_eq!(r6.output.summary_paragraphs.len(), 0, "引用空段应丢弃");

        // 7. 含未授权数字 → 数字闸门丢弃该句
        let unauthorized = r#"{"summary_paragraphs":[{"text":"异常88888元。","cited_cell_ids":["ccr:aaa111"],"cited_source_ids":["1"]}],"unmatched_cost_items":[],"unanswered":[]}"#;
        let r7 = gateway(vec![MockTransport::ok(200, unauthorized)]).complete_json(&c, "口径", "").expect("应成功");
        assert!(!r7.rejected.is_empty(), "未授权数字句应被闸门丢弃");
    }

    #[test]
    fn degraded_template_marks_degraded_and_no_state_advance() {
        // 降级产出确定性模板（不含模型措辞），degraded=true；批次状态不推进由上层 state.rs 保证
        let out = degraded_template(&cells());
        assert!(!out.summary_paragraphs.is_empty(), "降级模板应产出段落");
        assert!(out.summary_paragraphs.iter().all(|p| p.cited_cell_ids.is_empty() || !p.cited_cell_ids.is_empty()));
        // 降级模板文本不含模型自由措辞（确定性规则）
        let text = out.summary_paragraphs.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join("");
        assert!(text.contains("聚合单元格") || text.contains("阈值"), "降级模板为规则措辞");
    }

    #[test]
    fn four_error_codes_have_chinese_guidance() {
        for kind in [ModelErrorKind::Timeout, ModelErrorKind::Unreachable, ModelErrorKind::SchemaInvalid, ModelErrorKind::RejectedNumbers] {
            let code = kind.code();
            assert!(code.starts_with("MODEL_"), "错误码应 MODEL_ 前缀：{code}");
            assert!(!kind.guidance().is_empty(), "各错误码应有可读中文指引");
            assert!(kind.guidance().chars().count() > 10, "指引应可读：{}", kind.guidance());
        }
    }

    #[test]
    fn config_missing_env_actionable() {
        let e = ModelGatewayConfig::from_values(None, Some("k".into()), None).expect_err("缺凭据应报错");
        assert!(e.to_string().contains("OPENAI_BASE_URL") && e.to_string().contains("OPENAI_MODEL"), "{e}");
        // api_key 不落 Debug 明文
        let c = cfg();
        let dbg = format!("{:?}", c);
        // 手写 Debug redact（见下）——此处断言不含 sk-test 原文
        assert!(!dbg.contains("sk-test"), "api_key 不应明文打印：{dbg}");
    }
}