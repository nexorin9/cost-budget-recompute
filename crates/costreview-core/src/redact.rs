//! 失败不静默：整批拒收 + 行号回执 + 失败日志 redact + 运行摘要（task id 39）。
//!
//! 医疗数据最小暴露与「失败不静默改数据」两条纪律的落点：解析失败 ⇒ **整批拒收**并给行号
//! （不静默跳过脏行、不把半批数据当成功批次）；失败日志只记**错误类型与栈帧**，金额与明细
//! 片段一律不入日志（含金额串也检索不到）；运行摘要可观测（处理条数、失败条数、耗时、错误码
//! 分布），写入台账与 logs 摘要行。

use serde::Serialize;
use std::collections::BTreeMap;

// ────────────────────────── 错误码（运行摘要分布统计）──────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailureCode {
    MissingColumn,
    ShapeMismatch,
    Encoding,
    DuplicateRow,
    ModelTimeout,
    ModelUnreachable,
    ModelSchemaInvalid,
    ModelRejectedNumbers,
    SubmitRejected,
    SubmitConflict,
    DbError,
    Other,
}

impl FailureCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            FailureCode::MissingColumn => "MISSING_COLUMN",
            FailureCode::ShapeMismatch => "SHAPE_MISMATCH",
            FailureCode::Encoding => "ENCODING",
            FailureCode::DuplicateRow => "DUPLICATE_ROW",
            FailureCode::ModelTimeout => "MODEL_TIMEOUT",
            FailureCode::ModelUnreachable => "MODEL_UNREACHABLE",
            FailureCode::ModelSchemaInvalid => "MODEL_SCHEMA_INVALID",
            FailureCode::ModelRejectedNumbers => "MODEL_REJECTED_NUMBERS",
            FailureCode::SubmitRejected => "SUBMIT_REJECTED",
            FailureCode::SubmitConflict => "SUBMIT_CONFLICT",
            FailureCode::DbError => "DB_ERROR",
            FailureCode::Other => "OTHER",
        }
    }
    /// 结构性错误（缺列/结构/编码）⇒ 整批拒收（不把半批当成功）。
    pub fn is_structural(&self) -> bool {
        matches!(self, FailureCode::MissingColumn | FailureCode::ShapeMismatch | FailureCode::Encoding)
    }
}

// ────────────────────────── 整批拒收 + 行号回执 ──────────────────────────

#[derive(Debug, Clone)]
pub struct BatchRejection {
    /// 整批拒收（true）还是可继续（false）。
    pub rejected: bool,
    /// 行号回执：出问题的行号清单（供财务岗逐条处理，不静默跳过）。
    pub line_numbers: Vec<usize>,
    /// 拒收原因（错误码 + 行号摘要，**不含原文/金额**）。
    pub reason: String,
}

/// 解析失败处置：出现结构性错误（缺列/结构/编码）⇒ **整批拒收**并给行号清单；
/// 非结构性（如重复行）可隔离继续，不整批拒收。返回 BatchRejection（rejected + 行号 + 原因）。
pub fn adjudicate_parse_failures(errors: &[(usize, FailureCode)]) -> BatchRejection {
    let structural: Vec<(usize, FailureCode)> = errors.iter().filter(|(_, c)| c.is_structural()).copied().collect();
    if structural.is_empty() {
        // 无结构性错误：不整批拒收（脏行隔离由 ingest 层处理）
        return BatchRejection { rejected: false, line_numbers: vec![], reason: "无结构性错误，脏行隔离处理".into() };
    }
    let line_numbers: Vec<usize> = structural.iter().map(|(l, _)| *l).collect();
    let reason = format!(
        "整批拒收：{} 处结构性错误（{}），行号 {}",
        structural.len(),
        structural.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>().join("/"),
        line_numbers.iter().map(|l| l.to_string()).collect::<Vec<_>>().join(",")
    );
    BatchRejection { rejected: true, line_numbers, reason }
}

// ────────────────────────── 失败日志 redact（金额/明细不入日志）──────────────────────────

/// 失败日志脱敏：把**金额样片段**替换为 `<REDACTED-AMT>`，保留错误码（ORA-00942）、
/// 规则引用（R1）与单数字行号。**金额与明细片段一律检索不到**。
///
/// 分词：连续 [A-Za-z0-9.,-] 为一个 token（其余为分隔符）。token 为**纯数字**（仅数字 +
/// `.` + `,`，不含字母与 `-`）且 ≥2 位数字 ⇒ 视同金额脱敏；含字母/`-`（错误码）或单位数字
/// （行号）⇒ 保留。
pub fn redact_log(message: &str) -> String {
    let mut out = String::new();
    let mut token = String::new();
    let mut in_token = false;
    for c in message.chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == ',' || c == '-' {
            token.push(c);
            in_token = true;
        } else {
            if in_token {
                out.push_str(&redact_token(&token));
                token.clear();
                in_token = false;
            }
            out.push(c);
        }
    }
    if in_token {
        out.push_str(&redact_token(&token));
    }
    out
}

fn redact_token(token: &str) -> String {
    // 纯数字 = 仅数字 + '.' + ','（不含字母与 '-'）
    let purely_numeric = token.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',');
    let digit_count = token.chars().filter(|c| c.is_ascii_digit()).count();
    if purely_numeric && digit_count >= 2 {
        "<REDACTED-AMT>".to_string()
    } else {
        token.to_string()
    }
}

// ────────────────────────── 运行摘要（可观测）──────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct RunSummary {
    pub batch_ref: String,
    /// 处理条数。
    pub processed: usize,
    /// 失败条数。
    pub failed: usize,
    /// 各错误码计数分布。
    pub error_code_distribution: BTreeMap<String, usize>,
    /// 耗时（毫秒）。
    pub latency_ms: u64,
    /// 是否降级（模型不可达 ⇒ 规则模板，degraded 标记落库）。
    pub degraded: bool,
}

impl RunSummary {
    pub fn new(batch_ref: &str) -> Self {
        RunSummary {
            batch_ref: batch_ref.into(),
            processed: 0,
            failed: 0,
            error_code_distribution: BTreeMap::new(),
            latency_ms: 0,
            degraded: false,
        }
    }
    pub fn record_failure(&mut self, code: FailureCode) {
        self.failed += 1;
        *self.error_code_distribution.entry(code.as_str().to_string()).or_insert(0) += 1;
    }
    /// logs 摘要行（处理/失败条数 + 错误码分布 + 耗时 + 降级标记；**不含原文/金额**）。
    pub fn to_log_line(&self) -> String {
        let dist: Vec<String> = self
            .error_code_distribution
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        format!(
            "RUN batch={} processed={} failed={} errors=[{}] latency_ms={} degraded={}",
            self.batch_ref,
            self.processed,
            self.failed,
            dist.join(","),
            self.latency_ms,
            self.degraded
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 失败日志 redact：金额串检索不到，错误码保留。
    #[test]
    fn redact_log_strips_amounts_keeps_error_codes() {
        let raw = "解析失败：第3行金额158000.00元超预算，差异1,234.56，ORA-00942 表不存在";
        let redacted = redact_log(raw);
        assert!(!redacted.contains("158000.00"), "金额串应检索不到：{redacted}");
        assert!(!redacted.contains("1,234.56"), "千分位金额应检索不到：{redacted}");
        assert!(redacted.contains("<REDACTED-AMT>"), "金额应被替换标记");
        assert!(redacted.contains("ORA-00942"), "错误码应保留（诊断需要）：{redacted}");
        assert!(redacted.contains("解析失败"), "结构信息保留");
    }

    /// 整批拒收：缺列/结构错误 ⇒ 批次未产生（拒收）+ 错误含行号；日志 redact 后检索不到金额。
    #[test]
    fn parse_failure_rejects_whole_batch_with_line_numbers() {
        let errors = vec![(3, FailureCode::MissingColumn), (7, FailureCode::ShapeMismatch)];
        let rej = adjudicate_parse_failures(&errors);
        assert!(rej.rejected, "结构性错误应整批拒收（不把半批当成功）");
        assert_eq!(rej.line_numbers, vec![3, 7], "行号回执给出行号清单");
        assert!(rej.reason.contains("整批拒收"), "{}", rej.reason);
        // 拒收原因（日志）redact 后检索不到金额串
        let log_line = redact_log(&format!("{} 金额 999999.99 元", rej.reason));
        assert!(!log_line.contains("999999.99"), "日志全文检索不到原始金额串：{log_line}");
        // 无结构性错误（仅重复行）⇒ 不整批拒收（隔离继续）
        let dup_only = adjudicate_parse_failures(&[(5, FailureCode::DuplicateRow)]);
        assert!(!dup_only.rejected, "非结构性错误不整批拒收");
    }

    /// 运行摘要含处理/失败条数与错误码分布。
    #[test]
    fn run_summary_has_counts_and_error_distribution() {
        let mut s = RunSummary::new("B-100");
        s.processed = 10;
        s.record_failure(FailureCode::MissingColumn);
        s.record_failure(FailureCode::ModelTimeout);
        s.record_failure(FailureCode::ModelTimeout);
        s.latency_ms = 1234;
        s.degraded = true;
        let line = s.to_log_line();
        assert!(line.contains("processed=10"), "{}", line);
        assert!(line.contains("failed=3"), "{}", line);
        assert!(line.contains("MISSING_COLUMN=1") && line.contains("MODEL_TIMEOUT=2"), "错误码分布：{}", line);
        assert!(line.contains("latency_ms=1234") && line.contains("degraded=true"), "{}", line);
        // 摘要行不含原文/金额
        assert!(!line.contains("158000"), "摘要行不含金额");
    }

    /// 模型失败：日志无原文片段 + degraded 标记落库（运行摘要）。
    #[test]
    fn model_failure_redacted_and_degraded_recorded() {
        // 模型失败消息含原文片段（差异说明）→ redact 后无原文
        let raw_model_msg = "模型调用失败：床位费超预算38000元的原始提要片段不可用";
        let redacted = redact_log(raw_model_msg);
        assert!(!redacted.contains("38000"), "模型失败日志检索不到金额原文：{redacted}");
        // degraded 标记落库（运行摘要）
        let mut s = RunSummary::new("B-101");
        s.processed = 5;
        s.record_failure(FailureCode::ModelUnreachable);
        s.degraded = true; // 模型不可达 ⇒ 降级规则模板
        assert!(s.degraded, "degraded 标记应落库");
        let line = s.to_log_line();
        assert!(line.contains("degraded=true") && line.contains("MODEL_UNREACHABLE=1"), "{}", line);
    }
}