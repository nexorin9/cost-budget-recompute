# 金标准对拍 · 混淆矩阵与三数

> 判定内核：`crates/costreview-core/src/rules/verdict.rs`（parity mirror）。金标准：`tests/gold/cases.json`（68 例，财务科成本核算岗人工标注、财务主管复核仲裁）。

## 三数（门槛：precision ≥ 0.90、recall ≥ 0.85、拒判率 ≤ 0.15）

- **precision = 0.9143**（TP=32 / (TP+FP=35)）
- **recall = 1.0000**（TP=32 / (TP+FN=32)）
- **拒判率 = 0.0000**（应判案例 44 中被内核拒判 0）
- 混淆矩阵：TP=32 FP=3 FN=0 TN=27（正类=NAMED，disputed 6 例单列不进门槛）

**门槛判定：达标 ✓**

## 逐条规则分组（precision / recall / 错例）

| 规则 | 例数 | TP | FP | FN | TN | precision | recall | 错例 |
|---|---|---|---|---|---|---|---|---|
| R1 | 9 | 7 | 0 | 0 | 2 | 1.0000 | 1.0000 | — |
| R2 | 9 | 7 | 0 | 0 | 2 | 1.0000 | 1.0000 | — |
| R3 | 9 | 5 | 0 | 0 | 4 | 1.0000 | 1.0000 | — |
| R4 | 11 | 6 | 1 | 0 | 4 | 0.8571 | 1.0000 | gold-neg-b09 |
| R5 | 2 | 0 | 0 | 0 | 2 | 1.0000 | 1.0000 | — |
| R6 | 3 | 0 | 1 | 0 | 2 | 0.0000 | 1.0000 | gold-neg-b07 |
| R7 | 15 | 5 | 0 | 0 | 10 | 1.0000 | 1.0000 | — |
| R7b | 2 | 0 | 1 | 0 | 1 | 0.0000 | 1.0000 | gold-neg-b08 |
| R8 | 2 | 2 | 0 | 0 | 0 | 1.0000 | 1.0000 | — |

## 依据文件 + 文号 + 条款（审计核对）

- `domain/dictionaries/医保结算清单字段规范.md`（医保办发〔2021〕34号）§1 数据指标分区·医疗收费信息 —— 15 例
- `domain/corpus/regulation/hosp_fixed_mgmt_no2_医疗机构医疗保障定点管理暂行办法医保局2号令.txt`（国家医疗保障局令第2号）第二十一条 —— 9 例
- `domain/corpus/regulation/regulation_735_医疗保障基金使用监督管理条例.txt`（国务院令第735号）第十六条 —— 9 例
- `domain/corpus/regulation/hosp_fixed_mgmt_no2_医疗机构医疗保障定点管理暂行办法医保局2号令.txt`（国家医疗保障局令第2号）第十六条 —— 9 例
- `domain/corpus/grouper/case_payment_mgmt_2025_医疗保障按病种付费管理暂行办法.txt`（医保发〔2025〕18号）第六条 —— 8 例
- `domain/corpus/grouper/case_payment_mgmt_2025_医疗保障按病种付费管理暂行办法.txt`（医保发〔2025〕18号）第四条 —— 7 例
- `domain/corpus/regulation/hosp_fixed_mgmt_no2_医疗机构医疗保障定点管理暂行办法医保局2号令.txt`（国家医疗保障局令第2号）第二十二条 —— 2 例
- `domain/corpus/grouper/case_payment_mgmt_2025_医疗保障按病种付费管理暂行办法.txt`（医保发〔2025〕18号）第三十六条 —— 2 例
- `domain/dictionaries/医保结算清单字段规范.md`（医保办发〔2021〕34号）§3 填报硬规则·1 —— 2 例
- `domain/corpus/regulation/hosp_fixed_mgmt_no2_医疗机构医疗保障定点管理暂行办法医保局2号令.txt`（国家医疗保障局令第2号）第二十九条 —— 2 例
- `domain/dictionaries/医保结算清单字段规范.md`（医保办发〔2021〕34号）§3 填报硬规则·3 —— 1 例
- `domain/corpus/grouper/case_payment_mgmt_2025_医疗保障按病种付费管理暂行办法.txt`（医保发〔2025〕18号）第二十九条 —— 1 例
- `domain/corpus/grouper/case_payment_mgmt_2025_医疗保障按病种付费管理暂行办法.txt`（医保发〔2025〕18号）第二十六条 —— 1 例

## disputed 6 例（单列，待确认，不进门槛）

- gold-neg-a09：expected=UNDECIDABLE kernel=UNDECIDABLE correct=True｜预算基数为 0 或非数（无基数），差异率不可算，不猜不补
- gold-neg-b04：expected=UNDECIDABLE kernel=UNDECIDABLE correct=True｜预算版本年份（2025）与明细期间年份（2026）不一致，口径不可比不得直比点名
- gold-neg-b05：expected=UNDECIDABLE kernel=UNDECIDABLE correct=True｜同一四元组并存多个预算版本（未声明以哪版为准），择一直比都会引入版本偏差
- gold-neg-b06：expected=UNDECIDABLE kernel=UNDECIDABLE correct=True｜预算行缺 budget_version，无法确认口径版本与明细同版（不得默认同版直比）
- gold-neg-c08：expected=UNDECIDABLE kernel=UNDECIDABLE correct=True｜收费项目不一致（其他费 vs 治疗费），近义/兜底项不得互推比较（unmatched 不猜不合并）
- gold-neg-d05：expected=NOT_NAMED kernel=NOT_NAMED correct=True｜低于双阈值（差异率 5.05%、绝对差异额 960 元），正常波动只标不点名
