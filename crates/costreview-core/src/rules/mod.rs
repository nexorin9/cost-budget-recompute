//! 规则层 rules：把 spec.md 的 R 系列依据落成可判定算子。
//!
//! 本层是确定性规则（模型不参与）；判定内核 `verdict`（task id 28）在此之上出
//! NAMED / NOT_NAMED / UNDECIDABLE 裁定。规则引擎骨架与依据导出、院内制度输入
//! 分离由 `engine`（task id 27）承接；已落分区互斥判定（`partition`，task id 24）、
//! 正交性校验（`orthogonality`，task id 25）、版本可比性（`versioning`，task id 26）、
//! cost_center 编码歧义拒绝（`entity`，task id 26）与判定内核（`verdict`，task id 28）。

pub mod engine;
pub mod entity;
pub mod orthogonality;
pub mod partition;
pub mod verdict;
pub mod versioning;
pub mod vocab;