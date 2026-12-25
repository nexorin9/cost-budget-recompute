# 最差三条规则（定位规则覆盖不足处）

> 按错例数（FP+FN）降序、precision 升序取最差三条。门槛未达标时列出未达标规则编号。

## 第 1 差：R6（错例 1，precision 0.0000，recall 1.0000）

- 例数 3：TP=0 FP=1 FN=0 TN=2
- 错例：gold-neg-b07
  - gold-neg-b07 expected=UNDECIDABLE kernel=NAMED｜差异率 45.45% ≥5% 且绝对差异额 25000 元 ≥1000 元，点名为偏差候选

## 第 2 差：R7b（错例 1，precision 0.0000，recall 1.0000）

- 例数 2：TP=0 FP=1 FN=0 TN=1
- 错例：gold-neg-b08
  - gold-neg-b08 expected=UNDECIDABLE kernel=NAMED｜差异率 16.67% ≥5% 且绝对差异额 30000 元 ≥1000 元，点名为偏差候选

## 第 3 差：R4（错例 1，precision 0.8571，recall 1.0000）

- 例数 11：TP=6 FP=1 FN=0 TN=4
- 错例：gold-neg-b09
  - gold-neg-b09 expected=UNDECIDABLE kernel=NAMED｜差异率 28.00% ≥5% 且绝对差异额 35000 元 ≥1000 元，点名为偏差候选

## 未达标项

- 规则R4, 规则R6, 规则R7b

