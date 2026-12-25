//! 批次状态机：合法迁移表 + 模型永不推进状态（task id 37）。
//!
//! 迁移链：RECEIVED → ROUTED → COMPRESSED → RECOMPUTED → REVIEWED →
//! SUBMITTED / DEGRADED_SUBMITTED / PARTIALLY_SUBMITTED / FAILED。
//! 非法迁移显式报错（含当前态与目标态）。状态推进唯一入口：**人工逐条勾选完成才可
//! REVIEWED，提交成功才可 SUBMITTED / DEGRADED_SUBMITTED / PARTIALLY_SUBMITTED**。
//! 模型调用（含降级）只写调用审计与 degraded 标记，**永不写状态迁移**——这是「模型不许
//! 替人推进业务状态」的落点。FAILED 可原键重投回到 REVIEWED，迁移须带操作者与原因，记入台账。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BatchState {
    Received,
    Routed,
    Compressed,
    Recomputed,
    Reviewed,
    Submitted,
    DegradedSubmitted,
    PartiallySubmitted,
    Failed,
}

impl BatchState {
    pub fn as_str(&self) -> &'static str {
        match self {
            BatchState::Received => "RECEIVED",
            BatchState::Routed => "ROUTED",
            BatchState::Compressed => "COMPRESSED",
            BatchState::Recomputed => "RECOMPUTED",
            BatchState::Reviewed => "REVIEWED",
            BatchState::Submitted => "SUBMITTED",
            BatchState::DegradedSubmitted => "DEGRADED_SUBMITTED",
            BatchState::PartiallySubmitted => "PARTIALLY_SUBMITTED",
            BatchState::Failed => "FAILED",
        }
    }
}

/// 合法迁移表：每个状态的合法目标态。
fn legal_targets(from: BatchState) -> &'static [BatchState] {
    match from {
        BatchState::Received => &[BatchState::Routed],
        BatchState::Routed => &[BatchState::Compressed],
        BatchState::Compressed => &[BatchState::Recomputed],
        BatchState::Recomputed => &[BatchState::Reviewed],
        // 提交结果：仅从 REVIEWED（人工勾选完成）出发
        BatchState::Reviewed => &[
            BatchState::Submitted,
            BatchState::DegradedSubmitted,
            BatchState::PartiallySubmitted,
            BatchState::Failed,
        ],
        // 终态（成功提交）
        BatchState::Submitted => &[],
        BatchState::DegradedSubmitted => &[],
        BatchState::PartiallySubmitted => &[],
        // FAILED 可原键重投回到 REVIEWED
        BatchState::Failed => &[BatchState::Reviewed],
    }
}

/// 是否合法迁移。
pub fn can_transition(from: BatchState, to: BatchState) -> bool {
    legal_targets(from).contains(&to)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IllegalTransition {
    pub from: BatchState,
    pub to: BatchState,
}

impl std::fmt::Display for IllegalTransition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "非法状态迁移：{} → {}（当前态 {} 不允许到目标态 {}；合法目标：{}）",
            self.from.as_str(),
            self.to.as_str(),
            self.from.as_str(),
            self.to.as_str(),
            if legal_targets(self.from).is_empty() {
                "（终态）".to_string()
            } else {
                legal_targets(self.from)
                    .iter()
                    .map(|s| s.as_str().to_string())
                    .collect::<Vec<_>>()
                    .join("/")
            }
        )
    }
}

impl std::error::Error for IllegalTransition {}

/// 迁移台账记录：操作者 + 原因 + 时间戳（迁移须带操作者与原因，记入台账）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransitionRecord {
    pub from: BatchState,
    pub to: BatchState,
    pub operator: String,
    pub reason: String,
    pub at_unix_secs: i64,
}

/// 批次状态机：持有当前态 + 迁移台账。
#[derive(Debug, Clone)]
pub struct StateMachine {
    pub state: BatchState,
    pub ledger: Vec<TransitionRecord>,
    /// 模型调用审计（degraded 标记等），**不写状态迁移**。
    pub model_calls: Vec<ModelCallRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCallRecord {
    pub degraded: bool,
    pub schema_valid: bool,
    pub rejected_sentence_count: usize,
}

impl StateMachine {
    pub fn new(state: BatchState) -> Self {
        StateMachine { state, ledger: Vec::new(), model_calls: Vec::new() }
    }

    /// 推进状态：非法迁移显式报错（含当前态与目标态）；合法迁移记台账（操作者 + 原因）。
    ///
    /// `operator`/`reason` 必填——状态推进是人工或提交系统的责任行为，须可追溯。
    pub fn transition(&mut self, to: BatchState, operator: &str, reason: &str) -> Result<(), IllegalTransition> {
        if !can_transition(self.state, to) {
            return Err(IllegalTransition { from: self.state, to });
        }
        self.ledger.push(TransitionRecord {
            from: self.state,
            to,
            operator: operator.to_string(),
            reason: reason.to_string(),
            at_unix_secs: now_unix_secs(),
        });
        self.state = to;
        Ok(())
    }

    /// 记录一次模型调用（含降级）：**只写调用审计，永不推进状态**。
    /// 模型不可达降级时标 degraded=true，批次状态保持原样（仍须人工逐条勾选后才能提交）。
    pub fn record_model_call(&mut self, degraded: bool, schema_valid: bool, rejected_sentence_count: usize) {
        self.model_calls.push(ModelCallRecord { degraded, schema_valid, rejected_sentence_count });
        // 注意：此处绝不改 self.state——模型不许替人推进业务状态。
    }

    /// 人工逐条勾选完成 ⇒ REVIEWED（唯一入口之一）。
    pub fn mark_reviewed(&mut self, operator: &str) -> Result<(), IllegalTransition> {
        self.transition(BatchState::Reviewed, operator, "人工逐条勾选完成")
    }

    /// 提交成功 ⇒ 对应终态（唯一入口之一）。
    pub fn mark_submitted(&mut self, to: BatchState, operator: &str, reason: &str) -> Result<(), IllegalTransition> {
        assert!(
            matches!(to, BatchState::Submitted | BatchState::DegradedSubmitted | BatchState::PartiallySubmitted | BatchState::Failed),
            "提交结果态非法：{}",
            to.as_str()
        );
        self.transition(to, operator, reason)
    }
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 路径 1：完整成功路径 RECEIVED→…→REVIEWED→SUBMITTED 全合法，台账留痕。
    #[test]
    fn path_full_success() {
        let mut sm = StateMachine::new(BatchState::Received);
        sm.transition(BatchState::Routed, "router", "分派完成").unwrap();
        sm.transition(BatchState::Compressed, "aggregate", "压缩完成").unwrap();
        sm.transition(BatchState::Recomputed, "recompute", "复算一致").unwrap();
        sm.mark_reviewed("finance-01").unwrap(); // 人工勾选 → REVIEWED
        sm.mark_submitted(BatchState::Submitted, "submitter", "提交成功 201").unwrap();
        assert_eq!(sm.state, BatchState::Submitted);
        assert_eq!(sm.ledger.len(), 5, "每次合法迁移记一条台账");
        assert!(sm.ledger.iter().all(|r| !r.operator.is_empty() && !r.reason.is_empty()), "迁移带操作者与原因");
    }

    /// 路径 2：降级提交路径 …→REVIEWED→DEGRADED_SUBMITTED（模型降级不推进状态，提交后才标降级态）。
    #[test]
    fn path_degraded_submission() {
        let mut sm = StateMachine::new(BatchState::Recomputed);
        // 模型调用降级：只写审计，状态保持 RECOMPUTED（未勾选不可提交）
        sm.record_model_call(true, false, 0);
        assert_eq!(sm.state, BatchState::Recomputed, "模型降级不推进状态");
        assert_eq!(sm.model_calls.len(), 1);
        assert!(sm.model_calls[0].degraded);
        // 人工勾选 → REVIEWED → 降级提交
        sm.mark_reviewed("finance-01").unwrap();
        sm.mark_submitted(BatchState::DegradedSubmitted, "submitter", "模型不可达，规则模板降级提交").unwrap();
        assert_eq!(sm.state, BatchState::DegradedSubmitted);
    }

    /// 路径 3：部分成功路径 …→REVIEWED→PARTIALLY_SUBMITTED（失败条目原键续投回 REVIEWED 再提交）。
    #[test]
    fn path_partial_success_then_resume() {
        let mut sm = StateMachine::new(BatchState::Reviewed);
        sm.mark_submitted(BatchState::PartiallySubmitted, "submitter", "部分片失败").unwrap();
        assert_eq!(sm.state, BatchState::PartiallySubmitted);
        // PARTIALLY_SUBMITTED 是终态表里的结果态；续投经 FAILED→REVIEWED 路径重提
        // （此处演示 FAILED 原键重投回 REVIEWED）
        let mut sm2 = StateMachine::new(BatchState::Failed);
        sm2.transition(BatchState::Reviewed, "submitter", "原键续投").unwrap();
        assert_eq!(sm2.state, BatchState::Reviewed, "FAILED 可原键重投回 REVIEWED");
    }

    /// 路径 4：非法迁移显式报错（含当前态与目标态）。
    #[test]
    fn illegal_transition_errors_with_states() {
        let mut sm = StateMachine::new(BatchState::Received);
        // RECEIVED 直接 → SUBMITTED（跳级）非法
        let err = sm.transition(BatchState::Submitted, "x", "y").expect_err("跳级应非法");
        assert_eq!(err.from, BatchState::Received);
        assert_eq!(err.to, BatchState::Submitted);
        let msg = err.to_string();
        assert!(msg.contains("RECEIVED") && msg.contains("SUBMITTED"), "报错含当前态与目标态：{msg}");
        assert!(msg.contains("非法状态迁移"), "{msg}");
        // 状态未被非法迁移改变
        assert_eq!(sm.state, BatchState::Received);
        // 终态不可再迁移
        let mut sm3 = StateMachine::new(BatchState::Submitted);
        assert!(sm3.transition(BatchState::Reviewed, "x", "y").is_err(), "SUBMITTED 是终态");
    }

    /// 模型调用前后状态不变（模型永不推进状态）。
    #[test]
    fn model_call_never_advances_state() {
        for state in [BatchState::Recomputed, BatchState::Reviewed] {
            let mut sm = StateMachine::new(state);
            let before = sm.state;
            sm.record_model_call(false, true, 0);
            sm.record_model_call(true, false, 3);
            assert_eq!(sm.state, before, "模型调用（含降级）前后状态不变：{}", before.as_str());
            assert_eq!(sm.model_calls.len(), 2, "模型调用只写审计");
            assert!(sm.ledger.is_empty(), "模型调用不写状态迁移台账");
        }
    }
}