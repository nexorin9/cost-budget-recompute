# tests/stress/ 压力集（不参与通过判定）

本目录放**规则生成器合成的压力数据**：脏行、极端金额、10 万行级明细与预算表，
用于压测 ingest/aggregate/slice 链路的健壮性与性能。

- 压力集由 `python/costreview/synth.py`（固定种子 seed=20260301，产物标 synthetic=true）生成，
  数据文件由另一任务落盘，本目录当前只有本说明。
- **压力集不参与通过判定**：金标准对拍（precision/recall/拒判率）只认 `tests/gold/cases.json`
  的人工标注案例；合成数据只固化取数与聚合的结构契约，不冒充准确率来源。
- 目录物理分离约定：
  - `tests/gold/` —— 金标准（人工标注，判得对的唯一证据）；
  - `tests/samples/` —— 真实形态样例（明细 CSV + 预算表 xlsx + 生成脚本，勿动）；
  - `tests/stress/` —— 合成压力集（本目录）。