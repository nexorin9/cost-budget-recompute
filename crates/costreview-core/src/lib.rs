//! 成本预算复算系统 · 机制内核。
//!
//! 源产品的主路径是「按材料形态分派 → 分形态冗余门控 → 原文按内容 hash 存取可回取 →
//! 压缩前后答案一致 → 常驻部署与运行期热更新」。本 crate 把这条主路径改写成院内成本
//! 预算复算的业务语义：明细 / 预算表 / 差异说明各走各的链，原文行按内容 hash 存进
//! 行级原文库并以 `ccr:<hash>` 句柄回取，压缩视图与原文重算逐项相等。
//!
//! 本文件（task 1）先落最窄一条竖切：明细 CSV → 四元组聚合 → 与预算表比对 →
//! 第一条带原文锚点的偏差候选 → `out/verdicts.csv` 与 `out/handle_check.txt`。

pub mod aggregate;
pub mod audit;
pub mod batchops;
pub mod bloat;
pub mod budget;
pub mod ccr;
pub mod cli;
pub mod error;
pub mod inbox;
pub mod ingest;
pub mod modelgw;
pub mod router;
pub mod rules;
pub mod recompute;
pub mod redact;
pub mod runtime_config;
pub mod slice;
pub mod state;
pub mod submit;
pub mod types;
