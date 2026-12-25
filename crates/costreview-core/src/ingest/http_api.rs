//! 取数 adapter · 正式接口 HTTP（读侧）。
//!
//! 院内成本-预算系统的正式接口走这一支。纪律：
//! - **凭据只从环境变量读**（`FIN_API_BASE_URL` / `FIN_API_TOKEN` / `FIN_API_REFRESH_TOKEN`），代码里无凭据字面量；
//! - **分页拉取**：跟随接口返回的 `total` 判断终止，不静默丢页；
//! - **令牌轮换**：401 时用刷新凭据换新令牌**重试一次**，仍失败即报可操作错误，不无限重试；
//! - **回执错误码分类**：对端业务错误码映射为本地错误类型（缺字段/参数非法/权限/限流），逐条回显；
//! - **超时与部分成功**：读超时按配置上限处理，超时或部分失败时重试未完成页并记录已取页数。
//!
//! 真实 HTTP 客户端（reqwest）在部署期接入 [`HttpTransport`] trait；本模块交付分页/轮换/错误分类/
//! 部分成功逻辑与 CostRow 映射，失败路径以模拟传输对拍（不连真实生产接口）。

use crate::error::{CostReviewError, Result};
use crate::ingest::file_drop::normalize_period;
use crate::types::CostRow;
use rust_decimal::Decimal;
use std::str::FromStr;
use std::time::Duration;

/// 接口错误分类（各类独立错误码 + 指引）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiErrorKind {
    /// 401 令牌过期（刷新一次后仍失败）。
    TokenExpired,
    /// 403 无权限。
    Forbidden,
    /// 业务错误码：缺字段。
    MissingField,
    /// 业务错误码：参数非法。
    InvalidParam,
    /// 业务错误码 / 429：限流。
    RateLimited,
    /// 读超时。
    Timeout,
    /// 分页中途失败（已取部分页，不静默丢页）。
    PartialFailure,
    /// 凭据位未配置。
    ConfigMissing,
}

impl ApiErrorKind {
    pub fn code(&self) -> &'static str {
        match self {
            ApiErrorKind::TokenExpired => "API_TOKEN_EXPIRED",
            ApiErrorKind::Forbidden => "API_FORBIDDEN",
            ApiErrorKind::MissingField => "API_MISSING_FIELD",
            ApiErrorKind::InvalidParam => "API_INVALID_PARAM",
            ApiErrorKind::RateLimited => "API_RATE_LIMITED",
            ApiErrorKind::Timeout => "API_TIMEOUT",
            ApiErrorKind::PartialFailure => "API_PARTIAL_FAILURE",
            ApiErrorKind::ConfigMissing => "API_CONFIG_MISSING",
        }
    }
    pub fn guidance(&self) -> &'static str {
        match self {
            ApiErrorKind::TokenExpired => "令牌过期：已用 FIN_API_REFRESH_TOKEN 刷新一次仍 401，请核对接口账号令牌与刷新凭据是否有效。",
            ApiErrorKind::Forbidden => "无权限（403）：请核对接口账号对成本-预算读侧接口的授权范围。",
            ApiErrorKind::MissingField => "回执缺字段：对端返回结构缺必需字段（cost_center/cost_item/period/amount），请核对接口字段规范版本。",
            ApiErrorKind::InvalidParam => "参数非法：分页/过滤参数不被对端接受，请核对接口入参规范。",
            ApiErrorKind::RateLimited => "限流（429）：请按对端 Retry-After 退避后重试，勿无限快重试。",
            ApiErrorKind::Timeout => "读超时：已按配置上限重试未完成页，请调大超时上限或核对网络；已取页数会回显，不静默丢页。",
            ApiErrorKind::PartialFailure => "分页中途失败：已取部分页（见错误信息中的已取页数），需重试或人工补取剩余页，不静默丢页。",
            ApiErrorKind::ConfigMissing => "接口凭据未配置：请设置环境变量 FIN_API_BASE_URL / FIN_API_TOKEN / FIN_API_REFRESH_TOKEN（凭据只从环境变量读）。",
        }
    }
}

fn api_err(kind: ApiErrorKind, detail: &str) -> CostReviewError {
    CostReviewError::Api {
        code: kind.code().to_string(),
        message: format!("{detail}｜指引：{}", kind.guidance()),
    }
}

/// 一次 HTTP 响应（状态码 + 回执体）。
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// HTTP 传输抽象（真实 reqwest 客户端部署期接入；测试用模拟传输）。
pub trait HttpTransport {
    /// GET 一个分页；Err 为传输层错误（超时等），交给分页逻辑处理。
    fn get(&self, url: &str, token: &str, timeout: Duration) -> std::result::Result<HttpResponse, ApiErrorKind>;
    /// 用刷新凭据换新令牌（401 时调用一次）。
    fn refresh_token(&self, refresh_creds: &str) -> std::result::Result<String, ApiErrorKind>;
}

/// 接口配置（凭据只从环境变量读；token/refresh_token 不落 Debug 明文）。
pub struct ApiConfig {
    pub base_url: String,
    pub token: String,
    pub refresh_token: String,
    pub timeout: Duration,
    pub page_size: usize,
}

impl std::fmt::Debug for ApiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiConfig")
            .field("base_url", &self.base_url)
            .field("token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("timeout", &self.timeout)
            .field("page_size", &self.page_size)
            .finish()
    }
}

impl ApiConfig {
    pub fn from_env() -> Result<Self> {
        Self::from_values(
            std::env::var("FIN_API_BASE_URL").ok(),
            std::env::var("FIN_API_TOKEN").ok(),
            std::env::var("FIN_API_REFRESH_TOKEN").ok(),
        )
    }

    /// 纯函数装配（供测试，避开进程级环境变量并发竞争）。
    pub fn from_values(
        base_url: Option<String>,
        token: Option<String>,
        refresh_token: Option<String>,
    ) -> Result<Self> {
        let mut missing: Vec<&str> = Vec::new();
        if base_url.as_ref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            missing.push("FIN_API_BASE_URL");
        }
        if token.as_ref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            missing.push("FIN_API_TOKEN");
        }
        if refresh_token.as_ref().map(|s| s.trim().is_empty()).unwrap_or(true) {
            missing.push("FIN_API_REFRESH_TOKEN");
        }
        if !missing.is_empty() {
            return Err(api_err(
                ApiErrorKind::ConfigMissing,
                &format!("缺少环境变量：{}", missing.join(" / ")),
            ));
        }
        Ok(ApiConfig {
            base_url: base_url.unwrap(),
            token: token.unwrap(),
            refresh_token: refresh_token.unwrap(),
            timeout: Duration::from_secs(30),
            page_size: 500,
        })
    }
}

fn is_success_code(code: &str) -> bool {
    matches!(code, "0" | "OK" | "200" | "SUCCESS" | "success")
}

/// 对端业务错误码 → 本地错误类型。
fn classify_biz_code(code: &str) -> ApiErrorKind {
    match code {
        "MISSING_FIELD" | "PARAM_MISSING" | "FIELD_REQUIRED" => ApiErrorKind::MissingField,
        "INVALID_PARAM" | "BAD_REQUEST" | "PARAM_INVALID" => ApiErrorKind::InvalidParam,
        "RATE_LIMIT" | "THROTTLED" | "TOO_MANY_REQUESTS" => ApiErrorKind::RateLimited,
        "NO_PERMISSION" | "UNAUTHORIZED" | "FORBIDDEN" | "PERMISSION_DENIED" => ApiErrorKind::Forbidden,
        _ => ApiErrorKind::PartialFailure,
    }
}

/// JSON 金额 → Decimal（字符串或数字都收口，不经 f64 丢失精度）。
fn json_to_decimal(v: &serde_json::Value) -> Option<Decimal> {
    if let Some(s) = v.as_str() {
        let cleaned: String = s
            .chars()
            .filter(|c| !c.is_whitespace() && *c != ',' && *c != '¥' && *c != '￥')
            .collect();
        return Decimal::from_str(&cleaned).ok();
    }
    if let Some(f) = v.as_f64() {
        return Decimal::from_f64_retain(f).map(|d| d.round_dp(2));
    }
    None
}

/// 回执 data 项 → CostRow（与文件投递/只读 SQL 同结构）。
fn map_item_to_costrow(item: &serde_json::Value, line_no: usize) -> Result<CostRow> {
    let get_str = |k: &str| item.get(k).and_then(|v| v.as_str()).map(|s| s.trim().to_string());
    let cost_center = get_str("cost_center")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| api_err(ApiErrorKind::MissingField, "回执缺 cost_center 字段"))?;
    let cost_item = get_str("cost_item")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| api_err(ApiErrorKind::MissingField, "回执缺 cost_item 字段"))?;
    let period_raw = get_str("period")
        .ok_or_else(|| api_err(ApiErrorKind::MissingField, "回执缺 period 字段"))?;
    let period = normalize_period(&period_raw)
        .ok_or_else(|| api_err(ApiErrorKind::MissingField, &format!("期间不可归一：{period_raw}")))?;
    let amount = item
        .get("amount")
        .and_then(json_to_decimal)
        .ok_or_else(|| api_err(ApiErrorKind::MissingField, "回执缺 amount 字段或金额非数"))?;
    let cost_element = get_str("cost_element").filter(|s| !s.is_empty());
    let allocation_rule_id = get_str("allocation_rule_id").filter(|s| !s.is_empty());
    let cost_center_name = get_str("cost_center_name").filter(|s| !s.is_empty());
    Ok(CostRow {
        cost_center,
        cost_center_name,
        cost_item,
        cost_element,
        period,
        amount,
        allocation_rule_id,
        source_ref: "http_api".to_string(),
        source_line_no: line_no,
    })
}

/// 分页拉取上限重试次数（超时未完成页重试一次；不无限重试）。
const MAX_PAGE_RETRIES: usize = 1;

/// 走正式接口分页拉取成本明细，产出与另两支逐字段相等的 CostRow。
///
/// 失败路径：401 刷新一次再试（仍失败 → TokenExpired）/ 403 → Forbidden / 429 → RateLimited /
/// 业务错误码 → 分类回显 / 超时 → 重试未完成页（仍失败 → 报已取页数，不静默丢页）。
pub fn fetch_cost_rows_http(
    transport: &dyn HttpTransport,
    config: &ApiConfig,
) -> Result<Vec<CostRow>> {
    let mut rows: Vec<CostRow> = Vec::new();
    let mut token = config.token.clone();
    let mut page = 1usize;
    let mut total_pages: Option<usize> = None;
    let mut fetched_pages = 0usize;
    let mut refreshed = false;

    loop {
        let url = format!("{}?page={}&page_size={}", config.base_url, page, config.page_size);

        // 发送请求；超时按上限重试未完成页（只在本页成功时计入行，不重复计数）
        let mut attempt = 0usize;
        let resp = loop {
            match transport.get(&url, &token, config.timeout) {
                Ok(r) => break Ok(r),
                Err(ApiErrorKind::Timeout) => {
                    attempt += 1;
                    if attempt > MAX_PAGE_RETRIES {
                        break Err(ApiErrorKind::Timeout);
                    }
                }
                Err(kind) => break Err(kind),
            }
        };
        let resp = match resp {
            Ok(r) => r,
            Err(ApiErrorKind::Timeout) => {
                return Err(api_err(
                    ApiErrorKind::Timeout,
                    &format!("第 {page} 页读取超时（已重试 {MAX_PAGE_RETRIES} 次）；已取 {fetched_pages} 页，不静默丢页"),
                ));
            }
            Err(kind) => {
                return Err(api_err(
                    kind,
                    &format!("第 {page} 页取数失败；已取 {fetched_pages} 页，不静默丢页"),
                ));
            }
        };

        // HTTP 状态码分类
        match resp.status {
            200 => {}
            401 => {
                if refreshed {
                    return Err(api_err(
                        ApiErrorKind::TokenExpired,
                        "401 令牌过期，用刷新凭据重试一次后仍失败",
                    ));
                }
                token = transport
                    .refresh_token(&config.refresh_token)
                    .map_err(|k| api_err(k, "令牌刷新失败"))?;
                refreshed = true;
                continue; // 换新令牌重试同一页（不计入已取页数）
            }
            403 => return Err(api_err(ApiErrorKind::Forbidden, "403 无权限")),
            429 => return Err(api_err(ApiErrorKind::RateLimited, "429 限流")),
            other => {
                return Err(api_err(
                    ApiErrorKind::PartialFailure,
                    &format!("HTTP {other}；已取 {fetched_pages} 页"),
                ))
            }
        }

        // 解析回执 JSON + 业务错误码分类
        let receipt: serde_json::Value = serde_json::from_str(&resp.body).map_err(|e| {
            api_err(
                ApiErrorKind::PartialFailure,
                &format!("回执 JSON 解析失败：{e}；已取 {fetched_pages} 页"),
            )
        })?;
        if let Some(code) = receipt.get("code").and_then(|c| c.as_str()) {
            if !is_success_code(code) {
                let kind = classify_biz_code(code);
                let msg = receipt.get("message").and_then(|m| m.as_str()).unwrap_or("");
                return Err(api_err(
                    kind,
                    &format!("业务错误码 {code}：{msg}；已取 {fetched_pages} 页"),
                ));
            }
        }
        let data = receipt
            .get("data")
            .and_then(|d| d.as_array())
            .cloned()
            .unwrap_or_default();
        if let Some(total) = receipt.get("total").and_then(|t| t.as_u64()) {
            total_pages = Some((total as usize).div_ceil(config.page_size));
        }
        for item in &data {
            rows.push(map_item_to_costrow(item, rows.len() + 1)?);
        }
        fetched_pages += 1;

        // 终止判定：跟随 total；无 total 时空页即结束
        let done = match total_pages {
            Some(tp) => page >= tp,
            None => data.is_empty(),
        };
        if done {
            break;
        }
        page += 1;
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    /// 模拟传输：按脚本顺序返回响应（分页/轮换/中途失败可对拍），记录刷新次数。
    struct MockTransport {
        gets: RefCell<VecDeque<std::result::Result<HttpResponse, ApiErrorKind>>>,
        refreshes: RefCell<VecDeque<std::result::Result<String, ApiErrorKind>>>,
        refresh_calls: Cell<usize>,
    }
    impl MockTransport {
        fn new(
            gets: Vec<std::result::Result<HttpResponse, ApiErrorKind>>,
            refreshes: Vec<std::result::Result<String, ApiErrorKind>>,
        ) -> Self {
            MockTransport {
                gets: RefCell::new(gets.into()),
                refreshes: RefCell::new(refreshes.into()),
                refresh_calls: Cell::new(0),
            }
        }
    }
    impl HttpTransport for MockTransport {
        fn get(&self, _url: &str, _token: &str, _timeout: Duration) -> std::result::Result<HttpResponse, ApiErrorKind> {
            self.gets.borrow_mut().pop_front().unwrap_or(Err(ApiErrorKind::PartialFailure))
        }
        fn refresh_token(&self, _creds: &str) -> std::result::Result<String, ApiErrorKind> {
            self.refresh_calls.set(self.refresh_calls.get() + 1);
            self.refreshes.borrow_mut().pop_front().unwrap_or(Err(ApiErrorKind::TokenExpired))
        }
    }

    fn cfg() -> ApiConfig {
        ApiConfig::from_values(
            Some("http://internal/cost".into()),
            Some("tok".into()),
            Some("ref".into()),
        )
        .expect("凭据齐备")
    }

    fn ok(status: u16, body: &str) -> std::result::Result<HttpResponse, ApiErrorKind> {
        Ok(HttpResponse { status, body: body.to_string() })
    }
    fn timeout() -> std::result::Result<HttpResponse, ApiErrorKind> {
        Err(ApiErrorKind::Timeout)
    }

    fn page_body(items: &[String], total: u64) -> String {
        format!(r#"{{"code":"0","total":{total},"data":[{}]}}"#, items.join(","))
    }
    fn item(cc: &str, item_name: &str, period: &str, amount: &str) -> String {
        format!(r#"{{"cost_center":"{cc}","cost_item":"{item_name}","cost_element":"变动成本","period":"{period}","amount":"{amount}"}}"#)
    }

    // ── 五种失败路径：错误码互不相同 ──

    #[test]
    fn failure_401_token_expired_no_infinite_retry() {
        // get→401，刷新→新令牌，重试同页→仍 401 → TokenExpired（刷新只一次）
        let t = MockTransport::new(
            vec![ok(401, ""), ok(401, "")],
            vec![Ok("newtok".into())],
        );
        let err = fetch_cost_rows_http(&t, &cfg()).expect_err("应失败");
        assert!(err.to_string().contains("API_TOKEN_EXPIRED"), "{err}");
        assert_eq!(t.refresh_calls.get(), 1, "令牌刷新只应一次（不无限重试）");
    }

    #[test]
    fn failure_403_forbidden_has_distinct_code() {
        let t = MockTransport::new(vec![ok(403, "")], vec![]);
        let err = fetch_cost_rows_http(&t, &cfg()).expect_err("应失败");
        assert!(err.to_string().contains("API_FORBIDDEN"), "{err}");
    }

    #[test]
    fn failure_business_error_code_classified() {
        let t = MockTransport::new(
            vec![ok(200, r#"{"code":"MISSING_FIELD","message":"缺 cost_center"}"#)],
            vec![],
        );
        let err = fetch_cost_rows_http(&t, &cfg()).expect_err("应失败");
        assert!(err.to_string().contains("API_MISSING_FIELD"), "{err}");
        assert!(err.to_string().contains("缺 cost_center"), "应逐条回显对端消息：{err}");
    }

    #[test]
    fn failure_pagination_midway_reports_fetched_pages() {
        // 第 1 页成功，第 2 页超时（重试一次仍超时）→ 报已取 1 页，不静默丢页
        let mut c = cfg();
        c.page_size = 1; // total=2 → 需两页，才会走到第 2 页超时
        let t = MockTransport::new(
            vec![
                ok(200, &page_body(&[item("CC-1", "床位费", "2026-03", "100")], 2)),
                timeout(),
                timeout(),
            ],
            vec![],
        );
        let err = fetch_cost_rows_http(&t, &c).expect_err("应失败");
        assert!(err.to_string().contains("API_TIMEOUT"), "{err}");
        assert!(err.to_string().contains("已取 1 页"), "应记录已取页数：{err}");
    }

    #[test]
    fn failure_timeout_single_page() {
        let t = MockTransport::new(vec![timeout(), timeout()], vec![]);
        let err = fetch_cost_rows_http(&t, &cfg()).expect_err("应失败");
        assert!(err.to_string().contains("API_TIMEOUT"), "{err}");
    }

    #[test]
    fn five_failure_codes_are_all_distinct() {
        let kinds = [
            ApiErrorKind::TokenExpired,
            ApiErrorKind::Forbidden,
            ApiErrorKind::MissingField,
            ApiErrorKind::RateLimited,
            ApiErrorKind::Timeout,
        ];
        let codes: Vec<&str> = kinds.iter().map(|k| k.code()).collect();
        let mut uniq = codes.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), 5, "五种失败路径错误码应互不相同：{codes:?}");
    }

    // ── 令牌轮换成功 + 分页 + 重试不重复计入 ──

    #[test]
    fn token_rotation_then_success() {
        // get→401，刷新→新令牌，重试→200 成功
        let t = MockTransport::new(
            vec![ok(401, ""), ok(200, &page_body(&[item("CC-1", "床位费", "2026-03", "100")], 1))],
            vec![Ok("newtok".into())],
        );
        let rows = fetch_cost_rows_http(&t, &cfg()).expect("轮换后应成功");
        assert_eq!(rows.len(), 1);
        assert_eq!(t.refresh_calls.get(), 1);
    }

    #[test]
    fn pagination_follows_total_across_pages() {
        // page_size=1，total=2 → 两页
        let mut c = cfg();
        c.page_size = 1;
        let t = MockTransport::new(
            vec![
                ok(200, &page_body(&[item("CC-1", "床位费", "2026-03", "100")], 2)),
                ok(200, &page_body(&[item("CC-2", "西药费", "2026-03", "200")], 2)),
            ],
            vec![],
        );
        let rows = fetch_cost_rows_http(&t, &c).expect("应成功");
        assert_eq!(rows.len(), 2, "应跟随 total 拉完两页");
        assert_eq!(rows[0].cost_center, "CC-1");
        assert_eq!(rows[1].cost_center, "CC-2");
    }

    #[test]
    fn retry_does_not_double_count_rows() {
        // 第 2 页首次超时、重试成功 → 三页行齐全，第 2 页不重复计入
        let mut c = cfg();
        c.page_size = 1;
        let t = MockTransport::new(
            vec![
                ok(200, &page_body(&[item("CC-1", "床位费", "2026-03", "100")], 3)),
                timeout(),
                ok(200, &page_body(&[item("CC-2", "西药费", "2026-03", "200")], 3)),
                ok(200, &page_body(&[item("CC-3", "检查费", "2026-03", "300")], 3)),
            ],
            vec![],
        );
        let rows = fetch_cost_rows_http(&t, &c).expect("重试后应成功");
        assert_eq!(rows.len(), 3, "重试不重复计入行数");
        let centers: Vec<&str> = rows.iter().map(|r| r.cost_center.as_str()).collect();
        assert_eq!(centers, vec!["CC-1", "CC-2", "CC-3"], "各页恰好一次");
    }

    // ── 凭据 + 成功映射 ──

    #[test]
    fn config_missing_env_gives_actionable_guidance() {
        let err = ApiConfig::from_values(None, Some("t".into()), None).expect_err("缺凭据应报错");
        assert!(err.to_string().contains("API_CONFIG_MISSING"), "{err}");
        assert!(err.to_string().contains("FIN_API_BASE_URL") && err.to_string().contains("FIN_API_REFRESH_TOKEN"), "应指明缺哪些：{err}");
        let c = ApiConfig::from_values(Some("u".into()), Some("t".into()), Some("r".into())).expect("应可装配");
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("\"t\"") && !dbg.contains("\"r\""), "Debug 不含凭据原文：{dbg}");
    }

    #[test]
    fn success_maps_receipt_items_to_costrow() {
        let t = MockTransport::new(
            vec![ok(200, &page_body(&[item("CC-9", "治疗费", "202603", "1,234.50")], 1))],
            vec![],
        );
        let rows = fetch_cost_rows_http(&t, &cfg()).expect("应成功");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cost_center, "CC-9");
        assert_eq!(rows[0].period, "2026-03", "期间写法 202603 应归一");
        assert_eq!(rows[0].amount, Decimal::new(123450, 2), "千分位金额应解析");
        assert_eq!(rows[0].source_ref, "http_api");
    }
}
