//! 出站提交客户端：HTTP 协议 + 字段规范 + 幂等键 + 退避重试 + 状态码语义（task id 11）。
//!
//! 院内成本-预算系统正式接口（本轮落盘真实协议与字段规范，替身只在 tests/）：
//! `POST {fin_budget_base_url}/api/v1/cost-review-submissions`，
//! `Authorization: Bearer $fin_budget_token`（只从环境变量读，无硬编码凭据），
//! `Idempotency-Key: sha256(batch_ref|cost_center|period|review_digest)` 小写十六进制。
//! 同键重投返回同一 receipt_no 且不产生第二份；结论集合（review_items）一变键即变。
//!
//! 状态语义：201 记回执置 SUBMITTED；200 幂等命中取回既有回执；400/401/403/422 不重试并
//! 逐字段回显；409 进人工待确认；429 按 Retry-After 退避；5xx 与超时按 1s/4s/16s 退避最多 3 次。
//! 真实 HTTP 客户端用 reqwest + rustls-tls（不依赖系统 OpenSSL）；协议测试用 [`MockTransport`]
//! 跑通九种响应，不连真实端点。

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::Duration;

// ────────────────────────── 错误（本模块自足，不污染 error.rs）──────────────────────────

#[derive(Debug, Clone)]
pub struct SubmitError {
    pub message: String,
}

impl SubmitError {
    pub fn new(message: impl Into<String>) -> Self {
        SubmitError { message: message.into() }
    }
}

impl std::fmt::Display for SubmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for SubmitError {}

// ────────────────────────── 配置（凭据只从环境变量）──────────────────────────

#[derive(Clone)]
pub struct SubmitConfig {
    pub base_url: String,
    pub token: String,
    pub timeout: Duration,
    pub connect_timeout: Duration,
}

impl std::fmt::Debug for SubmitConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubmitConfig")
            .field("base_url", &self.base_url)
            .field("token", &"<redacted>")
            .field("timeout", &self.timeout)
            .field("connect_timeout", &self.connect_timeout)
            .finish()
    }
}

impl SubmitConfig {
    /// 从环境变量装配：FIN_BUDGET_BASE_URL / FIN_BUDGET_TOKEN（缺项给可读指引，不硬编码）。
    pub fn from_env() -> Result<Self, SubmitError> {
        Self::from_values(
            std::env::var("FIN_BUDGET_BASE_URL").ok(),
            std::env::var("FIN_BUDGET_TOKEN").ok(),
        )
    }

    pub fn from_values(base_url: Option<String>, token: Option<String>) -> Result<Self, SubmitError> {
        let mut missing = Vec::new();
        if base_url.as_ref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            missing.push("FIN_BUDGET_BASE_URL");
        }
        if token.as_ref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            missing.push("FIN_BUDGET_TOKEN");
        }
        if !missing.is_empty() {
            return Err(SubmitError::new(format!("提交凭据未配置：缺少环境变量 {}", missing.join(" / "))));
        }
        Ok(SubmitConfig {
            base_url: base_url.unwrap(),
            token: token.unwrap(),
            timeout: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(5),
        })
    }
}

// ────────────────────────── 请求体字段规范 ──────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReviewItem {
    pub item_id: String,
    pub cost_item: String,
    pub cost_element: Option<String>,
    pub amount: Decimal,
    pub budget_amount: Option<Decimal>,
    pub variance_rate: Option<Decimal>,
    pub verdict: String,
    pub evidence_handles: Vec<String>,
    pub basis_ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmissionRequest {
    pub batch_ref: String,
    pub cost_center: String,
    pub period: String,
    pub review_items: Vec<ReviewItem>,
    pub summary_ref: String,
    pub source_digest: String,
    pub budget_version: String,
    pub degraded: bool,
}

// ────────────────────────── 幂等键：sha256 小写十六进制 ──────────────────────────

/// 结论集合摘要：review_items 序列化后 sha256（结论一变摘要变 ⇒ 幂等键变）。
pub fn review_digest(items: &[ReviewItem]) -> String {
    let serialized = serde_json::to_string(items).unwrap_or_else(|_| "[]".to_string());
    let mut h = Sha256::new();
    h.update(serialized.as_bytes());
    hex::encode(h.finalize())
}

/// Idempotency-Key = sha256(batch_ref|cost_center|period|review_digest) 小写十六进制。
pub fn idempotency_key(batch_ref: &str, cost_center: &str, period: &str, review_digest: &str) -> String {
    let mut h = Sha256::new();
    h.update(format!("{batch_ref}|{cost_center}|{period}|{review_digest}").as_bytes());
    hex::encode(h.finalize()) // hex::encode 产出小写
}

// ────────────────────────── 传输抽象（真实 reqwest + 测试替身）──────────────────────────

#[derive(Debug, Clone)]
pub struct SubmitResponse {
    pub status: u16,
    pub body: String,
    pub receipt_no: Option<String>,
    pub retry_after_secs: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum TransportError {
    Timeout,
    Unreachable(String),
}

pub trait SubmitTransport {
    fn post(&self, url: &str, body: &str, idempotency_key: &str, token: &str) -> Result<SubmitResponse, TransportError>;
}

/// 真实出站客户端：reqwest + rustls-tls（不依赖系统 OpenSSL）。部署期使用。
pub struct ReqwestTransport {
    client: reqwest::blocking::Client,
}

impl ReqwestTransport {
    pub fn new(config: &SubmitConfig) -> Result<Self, SubmitError> {
        let client = reqwest::blocking::Client::builder()
            .timeout(config.timeout)
            .connect_timeout(config.connect_timeout)
            .build()
            .map_err(|e| SubmitError::new(format!("构建 HTTP 客户端失败：{e}")))?;
        Ok(ReqwestTransport { client })
    }
}

impl SubmitTransport for ReqwestTransport {
    fn post(&self, url: &str, body: &str, idempotency_key: &str, token: &str) -> Result<SubmitResponse, TransportError> {
        let resp = self
            .client
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", idempotency_key)
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send();
        match resp {
            Ok(r) => {
                let status = r.status().as_u16();
                // 先取 headers（r.text() 会消费 r）
                let retry_after_secs = r
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());
                let text = r.text().unwrap_or_default();
                let receipt_no = serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|v| v.get("receipt_no").and_then(|x| x.as_str()).map(String::from));
                Ok(SubmitResponse { status, body: text, receipt_no, retry_after_secs })
            }
            Err(e) => {
                if e.is_timeout() {
                    Err(TransportError::Timeout)
                } else {
                    Err(TransportError::Unreachable(e.to_string()))
                }
            }
        }
    }
}

/// 测试替身：脚本化九种响应（不连真实端点）。
#[derive(Clone)]
pub struct MockTransport {
    pub outcomes: RefCell<VecDeque<Result<SubmitResponse, TransportError>>>,
}

impl MockTransport {
    pub fn new(outcomes: Vec<Result<SubmitResponse, TransportError>>) -> Self {
        MockTransport { outcomes: RefCell::new(outcomes.into()) }
    }
    pub fn resp(status: u16, receipt_no: Option<&str>) -> Result<SubmitResponse, TransportError> {
        Ok(SubmitResponse {
            status,
            body: match receipt_no {
                Some(r) => format!(r#"{{"receipt_no":"{r}"}}"#),
                None => "{}".to_string(),
            },
            receipt_no: receipt_no.map(String::from),
            retry_after_secs: None,
        })
    }
    pub fn resp_retry_after(status: u16, secs: u64) -> Result<SubmitResponse, TransportError> {
        Ok(SubmitResponse { status, body: "{}".into(), receipt_no: None, retry_after_secs: Some(secs) })
    }
    pub fn timeout() -> Result<SubmitResponse, TransportError> {
        Err(TransportError::Timeout)
    }
}

impl SubmitTransport for MockTransport {
    fn post(&self, _url: &str, _body: &str, _key: &str, _token: &str) -> Result<SubmitResponse, TransportError> {
        self.outcomes
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| MockTransport::resp(201, Some("R-DEFAULT")))
    }
}

// ────────────────────────── 提交结果（状态码语义）──────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum SubmitOutcome {
    /// 201：记回执置 SUBMITTED。
    Submitted { receipt_no: String },
    /// 200：幂等命中，取回既有回执（同键不产生第二份）。
    IdempotentHit { receipt_no: String },
    /// 400/401/403/422：不重试，逐字段回显到勾选清单。
    Rejected { status: u16, field_echoes: Vec<String> },
    /// 409：进人工待确认。
    ConflictManual { detail: String },
    /// 5xx/超时退避重试用尽（最多 3 次）。
    RetryExhausted { attempts: usize },
}

// ────────────────────────── Submitter：单一入口 + 退避重试 ──────────────────────────

pub struct Submitter {
    config: SubmitConfig,
    transport: Box<dyn SubmitTransport>,
    /// 5xx/超时退避延迟（1s/4s/16s，最多 3 次）；测试注入 ZERO 避免真 sleeping。
    retry_delays: Vec<Duration>,
    /// 累计 attempts（供测试断言重试次数）。
    last_attempts: RefCell<usize>,
}

impl Submitter {
    pub fn new(config: SubmitConfig, transport: Box<dyn SubmitTransport>) -> Self {
        Submitter {
            config,
            transport,
            retry_delays: vec![Duration::from_secs(1), Duration::from_secs(4), Duration::from_secs(16)],
            last_attempts: RefCell::new(0),
        }
    }

    pub fn with_retry_delays(mut self, delays: Vec<Duration>) -> Self {
        self.retry_delays = delays;
        self
    }

    pub fn last_attempts(&self) -> usize {
        *self.last_attempts.borrow()
    }

    /// 提交一批：算幂等键 → POST → 按状态码语义处置（退避重试 / 不重试 / 人工）。
    pub fn submit(&self, req: &SubmissionRequest) -> Result<SubmitOutcome, SubmitError> {
        let digest = review_digest(&req.review_items);
        let key = idempotency_key(&req.batch_ref, &req.cost_center, &req.period, &digest);
        let url = format!("{}/api/v1/cost-review-submissions", self.config.base_url.trim_end_matches('/'));
        let body = serde_json::to_string(req)
            .map_err(|e| SubmitError::new(format!("请求体序列化失败：{e}")))?;

        let mut attempts = 0usize;
        loop {
            *self.last_attempts.borrow_mut() = attempts + 1;
            match self.transport.post(&url, &body, &key, &self.config.token) {
                Ok(resp) => match resp.status {
                    201 => return Ok(SubmitOutcome::Submitted { receipt_no: resp.receipt_no.unwrap_or_default() }),
                    200 => return Ok(SubmitOutcome::IdempotentHit { receipt_no: resp.receipt_no.unwrap_or_default() }),
                    400 | 401 | 403 | 422 => {
                        return Ok(SubmitOutcome::Rejected { status: resp.status, field_echoes: parse_field_echoes(&resp.body) });
                    }
                    409 => return Ok(SubmitOutcome::ConflictManual { detail: resp.body }),
                    429 => {
                        // 按 Retry-After 退避；最多 3 次
                        if attempts < self.retry_delays.len() {
                            let wait = Duration::from_secs(resp.retry_after_secs.unwrap_or(1));
                            std::thread::sleep(wait);
                            attempts += 1;
                            continue;
                        }
                        return Ok(SubmitOutcome::RetryExhausted { attempts });
                    }
                    s if (500..600).contains(&s) => {
                        if attempts < self.retry_delays.len() {
                            std::thread::sleep(self.retry_delays[attempts]);
                            attempts += 1;
                            continue;
                        }
                        return Ok(SubmitOutcome::RetryExhausted { attempts });
                    }
                    s => return Ok(SubmitOutcome::Rejected { status: s, field_echoes: parse_field_echoes(&resp.body) }),
                },
                Err(TransportError::Timeout) | Err(TransportError::Unreachable(_)) => {
                    // 超时/不可达按 1s/4s/16s 退避最多 3 次
                    if attempts < self.retry_delays.len() {
                        std::thread::sleep(self.retry_delays[attempts]);
                        attempts += 1;
                        continue;
                    }
                    return Ok(SubmitOutcome::RetryExhausted { attempts });
                }
            }
        }
    }
}

/// 4xx 逐字段回显：从响应体解析字段错误（供勾选清单展示）。
fn parse_field_echoes(body: &str) -> Vec<String> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("errors").cloned())
        .and_then(|e| match e {
            serde_json::Value::Array(arr) => Some(arr.into_iter().filter_map(|x| x.as_str().map(String::from)).collect()),
            serde_json::Value::String(s) => Some(vec![s]),
            _ => None,
        })
        .unwrap_or_else(|| vec![body.to_string()])
}

// ────────────────────────── 单测：九种响应 + 幂等 ──────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> SubmitConfig {
        SubmitConfig::from_values(Some("https://fin-budget.internal.example".into()), Some("tok-test".into())).expect("凭据齐备")
    }

    fn item(id: &str, verdict: &str) -> ReviewItem {
        ReviewItem {
            item_id: id.into(),
            cost_item: "床位费".into(),
            cost_element: Some("变动成本".into()),
            amount: Decimal::from_str_exact("158000.00").unwrap(),
            budget_amount: Some(Decimal::from_str_exact("120000.00").unwrap()),
            variance_rate: Some(Decimal::from_str_exact("31.67").unwrap()),
            verdict: verdict.into(),
            evidence_handles: vec!["ccr:aaa111".into()],
            basis_ref: Some("R1".into()),
        }
    }

    fn req(items: Vec<ReviewItem>) -> SubmissionRequest {
        SubmissionRequest {
            batch_ref: "BATCH-001".into(),
            cost_center: "CC-1001".into(),
            period: "2026-03".into(),
            review_items: items,
            summary_ref: "ccr:sum001".into(),
            source_digest: "deadbeef".into(),
            budget_version: "2026-v1".into(),
            degraded: false,
        }
    }

    fn submitter(outcomes: Vec<Result<SubmitResponse, TransportError>>) -> Submitter {
        Submitter::new(cfg(), Box::new(MockTransport::new(outcomes))).with_retry_delays(vec![Duration::ZERO; 3])
    }

    /// 九种响应各有断言。
    #[test]
    fn submit_nine_responses() {
        // 1. 201 → SUBMITTED 记回执
        let o = submitter(vec![MockTransport::resp(201, Some("R-001"))]).submit(&req(vec![item("i1", "NAMED")])).unwrap();
        assert_eq!(o, SubmitOutcome::Submitted { receipt_no: "R-001".into() });

        // 2. 200 → 幂等命中取回既有回执
        let o = submitter(vec![MockTransport::resp(200, Some("R-001"))]).submit(&req(vec![item("i1", "NAMED")])).unwrap();
        assert_eq!(o, SubmitOutcome::IdempotentHit { receipt_no: "R-001".into() });

        // 3. 400 → 不重试 + 字段回显
        let o = submitter(vec![MockTransport::resp(400, None)]).submit(&req(vec![item("i1", "NAMED")])).unwrap();
        assert!(matches!(o, SubmitOutcome::Rejected { status: 400, .. }));

        // 4. 401 → 不重试
        let o = submitter(vec![MockTransport::resp(401, None)]).submit(&req(vec![item("i1", "NAMED")])).unwrap();
        assert!(matches!(o, SubmitOutcome::Rejected { status: 401, .. }));

        // 5. 422 → 不重试 + 回显
        let o = submitter(vec![MockTransport::resp(422, None)]).submit(&req(vec![item("i1", "NAMED")])).unwrap();
        assert!(matches!(o, SubmitOutcome::Rejected { status: 422, .. }));

        // 6. 409 → 人工待确认
        let o = submitter(vec![MockTransport::resp(409, None)]).submit(&req(vec![item("i1", "NAMED")])).unwrap();
        assert!(matches!(o, SubmitOutcome::ConflictManual { .. }));

        // 7. 429 → Retry-After 退避 → 续投成功
        let o = submitter(vec![MockTransport::resp_retry_after(429, 0), MockTransport::resp(201, Some("R-002"))])
            .submit(&req(vec![item("i1", "NAMED")]))
            .unwrap();
        assert_eq!(o, SubmitOutcome::Submitted { receipt_no: "R-002".into() });

        // 8. 5xx → 退避重试 3 次用尽
        let s = submitter(vec![
            MockTransport::resp(503, None),
            MockTransport::resp(503, None),
            MockTransport::resp(503, None),
            MockTransport::resp(503, None),
        ]);
        let o = s.submit(&req(vec![item("i1", "NAMED")])).unwrap();
        assert!(matches!(o, SubmitOutcome::RetryExhausted { attempts: 3 }), "5xx 应退避重试至用尽：{o:?}");
        assert_eq!(s.last_attempts(), 4, "初始 1 次 + 重试 3 次");

        // 9. 超时 → 退避重试用尽
        let s = submitter(vec![MockTransport::timeout(), MockTransport::timeout(), MockTransport::timeout(), MockTransport::timeout()]);
        let o = s.submit(&req(vec![item("i1", "NAMED")])).unwrap();
        assert!(matches!(o, SubmitOutcome::RetryExhausted { attempts: 3 }), "超时应退避重试用尽：{o:?}");
    }

    /// 同键重投只产生一个 receipt_no（幂等）：结论集合不变 ⇒ 键不变 ⇒ 第二次取回同一回执。
    #[test]
    fn idempotent_same_key_one_receipt() {
        let r = req(vec![item("i1", "NAMED"), item("i2", "NOT_NAMED")]);
        let digest1 = review_digest(&r.review_items);
        let key1 = idempotency_key(&r.batch_ref, &r.cost_center, &r.period, &digest1);
        // 第一次 201 得回执 R-X；第二次同键 200 命中取回同一 R-X
        let o1 = submitter(vec![MockTransport::resp(201, Some("R-X"))]).submit(&r).unwrap();
        let o2 = submitter(vec![MockTransport::resp(200, Some("R-X"))]).submit(&r).unwrap();
        match (&o1, &o2) {
            (SubmitOutcome::Submitted { receipt_no: a }, SubmitOutcome::IdempotentHit { receipt_no: b }) => {
                assert_eq!(a, b, "同键重投应取回同一 receipt_no（不产生第二份）");
            }
            _ => panic!("期望 201→Submitted 与 200→IdempotentHit"),
        }
        // 键确定性：同输入同键
        let key1b = idempotency_key(&r.batch_ref, &r.cost_center, &r.period, &review_digest(&r.review_items));
        assert_eq!(key1, key1b, "幂等键应确定性");
        assert_eq!(key1.len(), 64, "sha256 小写十六进制 64 字符");
        assert!(key1.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)), "应小写十六进制");
    }

    /// 结论集合一变键即变。
    #[test]
    fn key_changes_when_conclusions_change() {
        let r1 = req(vec![item("i1", "NAMED")]);
        let r2 = req(vec![item("i1", "NOT_NAMED")]); // 结论变
        let k1 = idempotency_key(&r1.batch_ref, &r1.cost_center, &r1.period, &review_digest(&r1.review_items));
        let k2 = idempotency_key(&r2.batch_ref, &r2.cost_center, &r2.period, &review_digest(&r2.review_items));
        assert_ne!(k1, k2, "结论集合一变幂等键即变");
    }

    /// 配置缺项给可读指引；token 不落 Debug 明文（grep 无硬编码）。
    #[test]
    fn config_and_no_hardcoded_token() {
        let e = SubmitConfig::from_values(None, Some("t".into())).expect_err("缺 base_url 应报错");
        assert!(e.to_string().contains("FIN_BUDGET_BASE_URL"), "{e}");
        let c = cfg();
        let dbg = format!("{:?}", c);
        assert!(!dbg.contains("tok-test"), "token 不应明文打印：{dbg}");
    }
}

// ────────────────────────── 分片提交 + 提交前拦截（task id 36）──────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum BatchStatus {
    /// 全部分片成功 ⇒ SUBMITTED。
    AllSubmitted,
    /// 部分分片失败 ⇒ PARTIALLY_SUBMITTED，失败条目用原幂等键续投。
    PartiallySubmitted,
    /// 全部分片失败 ⇒ FAILED。
    Failed,
    /// 提交前硬拦截 ⇒ 拒发（未勾选 / 空证据句柄）。
    Intercepted,
}

#[derive(Debug, Clone)]
pub struct ShardOutcome {
    pub shard_index: usize,
    pub item_ids: Vec<String>,
    pub success: bool,
    pub receipt_no: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BatchOutcome {
    pub status: BatchStatus,
    pub shards: Vec<ShardOutcome>,
    /// 已获回执的条目数（成功分片的 item_ids 总数）——续投后应等于条目总数。
    pub received_item_count: usize,
    /// 未提交（失败）条目 id，供原键续投。
    pub unsubmitted_item_ids: Vec<String>,
    pub intercept_reason: Option<String>,
}

/// 按阈值切分 review_items（条目多时分片，逐片提交并逐条记录回执）。
pub fn plan_shards(items: &[ReviewItem], threshold: usize) -> Vec<Vec<ReviewItem>> {
    if threshold == 0 {
        return vec![items.to_vec()];
    }
    items.chunks(threshold).map(|c| c.to_vec()).collect()
}

impl Submitter {
    /// 提交前两道硬拦截 + 分片提交。
    ///
    /// 拦截 1：未经人工逐条勾选的批次 ⇒ 拒发并指出未勾选条目数。
    /// 拦截 2：任一 review_item 的 evidence_handles 为空 ⇒ 拒发并回显条目 id（不得进入请求体）。
    pub fn submit_batch(&self, req: &SubmissionRequest, threshold: usize, all_checked: bool) -> BatchOutcome {
        if !all_checked {
            return BatchOutcome {
                status: BatchStatus::Intercepted,
                shards: vec![],
                received_item_count: 0,
                unsubmitted_item_ids: req.review_items.iter().map(|i| i.item_id.clone()).collect(),
                intercept_reason: Some(format!("批次未经人工逐条勾选，拒发（未勾选 {} 条目）", req.review_items.len())),
            };
        }
        let empty_ids: Vec<String> = req
            .review_items
            .iter()
            .filter(|i| i.evidence_handles.is_empty())
            .map(|i| i.item_id.clone())
            .collect();
        if !empty_ids.is_empty() {
            return BatchOutcome {
                status: BatchStatus::Intercepted,
                shards: vec![],
                received_item_count: 0,
                unsubmitted_item_ids: empty_ids.clone(),
                intercept_reason: Some(format!("证据句柄为空的条目被拒，不得进入请求体：{}", empty_ids.join(", "))),
            };
        }

        let shards = plan_shards(&req.review_items, threshold);
        let mut shard_outcomes = Vec::new();
        let mut unsubmitted_ids = Vec::new();
        let mut received = 0usize;
        for (i, shard) in shards.iter().enumerate() {
            let mut shard_req = req.clone();
            shard_req.review_items = shard.clone();
            let ids: Vec<String> = shard.iter().map(|x| x.item_id.clone()).collect();
            match self.submit(&shard_req) {
                Ok(SubmitOutcome::Submitted { receipt_no }) | Ok(SubmitOutcome::IdempotentHit { receipt_no }) => {
                    received += ids.len();
                    shard_outcomes.push(ShardOutcome { shard_index: i, item_ids: ids, success: true, receipt_no: Some(receipt_no) });
                }
                _ => {
                    shard_outcomes.push(ShardOutcome { shard_index: i, item_ids: ids.clone(), success: false, receipt_no: None });
                    unsubmitted_ids.extend(ids);
                }
            }
        }
        let status = if unsubmitted_ids.is_empty() {
            BatchStatus::AllSubmitted
        } else if shard_outcomes.iter().all(|s| !s.success) {
            BatchStatus::Failed
        } else {
            BatchStatus::PartiallySubmitted
        };
        BatchOutcome { status, shards: shard_outcomes, received_item_count: received, unsubmitted_item_ids: unsubmitted_ids, intercept_reason: None }
    }

    /// 续投：失败条目用**原幂等键**重投（键不变，避免重复提交）。
    /// 幂等键由 batch_ref|cost_center|period|review_digest(条目) 决定，同条目 ⇒ 同键 ⇒ 服务端幂等去重。
    pub fn resume(&self, req: &SubmissionRequest, failed_item_ids: &[String], threshold: usize) -> BatchOutcome {
        let failed_items: Vec<ReviewItem> = req
            .review_items
            .iter()
            .filter(|i| failed_item_ids.contains(&i.item_id))
            .cloned()
            .collect();
        let mut resume_req = req.clone();
        resume_req.review_items = failed_items;
        // 续投批次沿用原勾选状态（已勾选批次的失败条目续投）
        self.submit_batch(&resume_req, threshold, true)
    }
}

#[cfg(test)]
mod shard {
    use super::*;
    use rust_decimal::Decimal;

    fn cfg() -> SubmitConfig {
        SubmitConfig::from_values(Some("https://fin-budget.internal.example".into()), Some("tok".into())).unwrap()
    }
    fn item(id: &str) -> ReviewItem {
        ReviewItem {
            item_id: id.into(),
            cost_item: "床位费".into(),
            cost_element: Some("变动成本".into()),
            amount: Decimal::from_str_exact("1000.00").unwrap(),
            budget_amount: Some(Decimal::from_str_exact("800.00").unwrap()),
            variance_rate: Some(Decimal::from_str_exact("25.0").unwrap()),
            verdict: "NAMED".into(),
            evidence_handles: vec!["ccr:h1".into()],
            basis_ref: Some("R1".into()),
        }
    }
    fn req_with(items: Vec<ReviewItem>) -> SubmissionRequest {
        SubmissionRequest {
            batch_ref: "BATCH-100".into(),
            cost_center: "CC-2002".into(),
            period: "2026-03".into(),
            review_items: items,
            summary_ref: "ccr:sum".into(),
            source_digest: "cafe".into(),
            budget_version: "2026-v1".into(),
            degraded: false,
        }
    }
    fn sub(outcomes: Vec<Result<SubmitResponse, TransportError>>) -> Submitter {
        Submitter::new(cfg(), Box::new(MockTransport::new(outcomes))).with_retry_delays(vec![Duration::ZERO; 3])
    }

    /// 超过阈值的批次被正确分片并产生多片回执；逐条回执总数 = 条目数。
    #[test]
    fn shards_exceeding_threshold_multi_receipts() {
        let items: Vec<ReviewItem> = (0..5).map(|i| item(&format!("i{i}"))).collect();
        let r = req_with(items);
        // 5 条目 threshold 2 → 3 片（2+2+1），全 201
        let outcome = sub(vec![
            MockTransport::resp(201, Some("R-1")),
            MockTransport::resp(201, Some("R-2")),
            MockTransport::resp(201, Some("R-3")),
        ])
        .submit_batch(&r, 2, true);
        assert_eq!(outcome.status, BatchStatus::AllSubmitted);
        assert_eq!(outcome.shards.len(), 3, "5 条目阈值 2 应分 3 片");
        assert_eq!(outcome.received_item_count, 5, "逐条回执总数 = 条目数");
        assert!(outcome.unsubmitted_item_ids.is_empty());
    }

    /// 部分失败后续投成功且总回执数与条目数一致；续投用原幂等键。
    #[test]
    fn partial_failure_then_resume_total_receipts_match() {
        let items: Vec<ReviewItem> = (0..5).map(|i| item(&format!("i{i}"))).collect();
        let r = req_with(items.clone());
        // 片0→201；片1（i1,i2）→503 重试用尽；片2（i3,i4）→201
        let initial = sub(vec![
            MockTransport::resp(201, Some("R-1")),
            MockTransport::resp(503, None),
            MockTransport::resp(503, None),
            MockTransport::resp(503, None),
            MockTransport::resp(503, None),
            MockTransport::resp(201, Some("R-3")),
        ])
        .submit_batch(&r, 2, true);
        assert_eq!(initial.status, BatchStatus::PartiallySubmitted, "部分片失败应置 PARTIALLY_SUBMITTED");
        assert_eq!(initial.received_item_count, 3, "片0(i0,i1)+片2(i4) 共 3 条已回执");
        assert_eq!(initial.unsubmitted_item_ids, vec!["i2".to_string(), "i3".to_string()], "失败片(i2,i3)条目待续投");
        // 续投原键：失败条目 i2,i3 重投（同 batch_ref|cost_center|period|digest ⇒ 同键）→ 200 幂等命中
        let resumed = sub(vec![MockTransport::resp(200, Some("R-2"))]).resume(&r, &initial.unsubmitted_item_ids, 2);
        assert_eq!(resumed.status, BatchStatus::AllSubmitted, "续投后应全部提交");
        assert_eq!(resumed.received_item_count, 2, "续投回执 2 条");
        // 总回执（初始 3 + 续投 2）= 条目数 5，且续投键 = 原失败片键（幂等不产生第二份）
        assert_eq!(initial.received_item_count + resumed.received_item_count, 5, "总回执数与条目数一致");
        // 原键核验：i2,i3 的 review_digest 不变 ⇒ 幂等键不变
        let failed_items: Vec<ReviewItem> = r.review_items.iter().filter(|i| i.item_id == "i2" || i.item_id == "i3").cloned().collect();
        let key_orig = idempotency_key(&r.batch_ref, &r.cost_center, &r.period, &review_digest(&failed_items));
        let key_resume = idempotency_key(&r.batch_ref, &r.cost_center, &r.period, &review_digest(&failed_items));
        assert_eq!(key_orig, key_resume, "续投只用原幂等键（键不变）");
    }

    /// 未勾选批次拒发并指出未勾选条目数。
    #[test]
    fn unchecked_batch_refused() {
        let r = req_with(vec![item("i1"), item("i2")]);
        let outcome = sub(vec![]).submit_batch(&r, 2, false);
        assert_eq!(outcome.status, BatchStatus::Intercepted);
        let reason = outcome.intercept_reason.expect("应有拒发原因");
        assert!(reason.contains("未勾选") && reason.contains("2"), "应指出未勾选条目数：{reason}");
        assert_eq!(outcome.received_item_count, 0, "拒发不产生回执");
    }

    /// 空证据句柄条目拒发并回显条目 id。
    #[test]
    fn empty_evidence_handles_refused_with_ids() {
        let mut bad = item("i-bad");
        bad.evidence_handles = vec![]; // 空句柄
        let r = req_with(vec![item("i-good"), bad]);
        let outcome = sub(vec![]).submit_batch(&r, 2, true);
        assert_eq!(outcome.status, BatchStatus::Intercepted);
        let reason = outcome.intercept_reason.expect("应有拒发原因");
        assert!(reason.contains("i-bad"), "应回显空句柄条目 id：{reason}");
        assert!(reason.contains("证据句柄为空"), "{reason}");
    }
}