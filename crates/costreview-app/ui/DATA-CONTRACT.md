# 前端数据接口约定 · mock → 真实 IPC

> 骨架期（task 17）先定**字段契约**，后续功能任务只换数据源、不改渲染层。
> 本文件是 `crates/costreview-app/ui/app.js` 里 `normalizeBatch()` 的对照表，
> 也是 task 42（接真批次）与 task 45（运维 CLI）之间的接口约定。

## 一、为什么先定这张表

主屏有四区（顶栏摘要 / 差异表 / 证据抽屉 / 提交条），它们读的是同一批数据。
如果先写界面、后接数据，字段名会在两个方向上漂：内核的 `verdicts.csv` 列名
是蛇形（`cost_center` / `actual_amount`），界面的渲染习惯是驼峰
（`costCenter` / `actualAmount`）。**渲染层只认归一化后的驼峰结构**，
蛇形 → 驼峰的映射只发生在 `normalizeBatch()` 一处。

```
成本系统导出 ─┐
预算表 xlsx  ─┼─► adapter（三种取数形态）─► CostRow / 聚合视图 ─► verdicts.csv
正式接口     ─┘         （task 9/30/31）                            （内核产物）
                                                                    │
                     ┌──────────────────────────────────────────────┘
                     ▼
              mock/batch.js ──┐
                                ├─► normalizeBatch() ─► 驼峰结构 ─► 四区渲染
              真实 IPC     ──┘   （唯一映射点）
```

## 二、归一化结构（渲染层唯一契约）

`normalizeBatch(raw)` 返回：

| 字段 | 类型 | 说明 |
|------|------|------|
| `batch.batchRef` | string | 批次号，形如 `B-2026-03-001` |
| `batch.period` | string | 期间，归一后为 `YYYY-MM` |
| `batch.budgetVersion` | string | 预算口径版本，如 `V2026.03` |
| `batch.state` | string | 批次状态（`RECEIVED` / `ROUTED` / … / `SUBMITTED`） |
| `batch.degraded` | boolean | 是否降级产物（模型不可达，走确定性模板） |
| `batch.sourceFiles[]` | {kind,name,rows} | 本批入站材料清单：kind = detail / budget / note |
| `summary.totalAmount` | string | 本期实际总额（千分位字符串，原样显示，不做二次格式化） |
| `summary.varianceCount` | number | 偏差条目数 |
| `summary.consistency` | string | 复算一致率，如 `100.00%` |
| `summary.pendingCheck` | number | 待人工勾选条数 |
| `summary.trayPending` | number | 托盘角标：待复核批数 |
| `rows[].itemId` | string | 四元组主键 `cost_center\|cost_item\|cost_element\|period` |
| `rows[].costCenter` | string | 成本中心编码 |
| `rows[].costItem` | string | 收费项目 |
| `rows[].costElement` | string | 成本要素 |
| `rows[].period` | string | 期间 `YYYY-MM` |
| `rows[].actualAmount` | string | 实际金额（十进制字符串） |
| `rows[].budgetAmount` | string | 预算金额；口径不可比或未匹配时为空串 |
| `rows[].varianceAmount` | string | 差异额；同上，无基数时为空串 |
| `rows[].varianceRate` | string | 差异率；无基数时为 `—`（界面不显示 0%） |
| `rows[].direction` | `up` \| `down` \| `none` | 差异方向，决定图标与数值色 |
| `rows[].flags[]` | string[] | `incomparable`（口径不可比）/ `unmatched`（未匹配） |
| `rows[].basis` | string | 判定依据（可读句子，不含原文片段） |
| `rows[].checked` | boolean | 人工勾选态 |
| `rows[].handles[]` | {value,short,file,lineNo,rawLine,snippet} | 证据句柄；`short` 是徽章上显示的短串 |
| `rows[].sourceLineNos[]` | number[] | 原始明细行号 |
| `submit.idempotencyFingerprint` | string | 幂等键指纹（显示前 8 位十六进制） |
| `submit.targetSystem` | string | 目标系统名 |
| `submit.receiptNo` | string | 回执号；未提交时为空串 |
| `submit.statusLamp` | `idle` \| `pending` \| `submitted` \| `degraded` \| `failed` | 状态灯 |

## 三、字段对照：mock ⇄ verdicts.csv 列 ⇄ 真实 IPC

| 归一化字段 | mock fixture | `out/verdicts.csv` 列 | 真实 IPC（计划命令） |
|-----------|-------------|----------------------|--------------------|
| `batch.batchRef` | `batch.batch_ref` | —（批次台账） | `list_batches` → `batch_ref` |
| `batch.period` | `batch.period` | `period` | `get_batch_detail` → `period` |
| `batch.budgetVersion` | `batch.budget_version` | `budget_version` | `get_batch_detail` → `budget_version` |
| `batch.degraded` | `batch.degraded` | —（批次台账） | `get_batch_detail` → `degraded` |
| `summary.totalAmount` | `summary.total_amount` | 聚合视图求和 | `get_batch_detail` → `summary.total_amount` |
| `summary.varianceCount` | `summary.variance_count` | 行数 | `get_batch_detail` → `summary.variance_count` |
| `summary.consistency` | `summary.recompute_consistency` | `reports/recompute-consistency.json` | `get_batch_detail` → `summary.recompute_consistency` |
| `summary.pendingCheck` | `summary.pending_check` | 勾选记录表 | `get_batch_detail` → `summary.pending_check` |
| `rows[].itemId` | `rows[].item_id` | 四元组拼接 | `get_batch_detail` → `review_items[].item_id` |
| `rows[].costCenter` | `rows[].cost_center` | `cost_center` | `review_items[].cost_center` |
| `rows[].costItem` | `rows[].cost_item` | `cost_item` | `review_items[].cost_item` |
| `rows[].costElement` | `rows[].cost_element` | `cost_element` | `review_items[].cost_element` |
| `rows[].actualAmount` | `rows[].actual_amount` | `actual_amount` | `review_items[].amount` |
| `rows[].budgetAmount` | `rows[].budget_amount` | `budget_amount` | `review_items[].budget_amount` |
| `rows[].varianceAmount` | `rows[].variance_amount` | `variance_amount` | `review_items[].variance_amount` |
| `rows[].varianceRate` | `rows[].variance_rate` | `variance_rate` | `review_items[].variance_rate` |
| `rows[].flags[]` | `rows[].flags` | `flags`（`;` 分隔） | `review_items[].flags[]` |
| `rows[].basis` | `rows[].basis` | `basis` | `review_items[].basis_ref` + 依据表 |
| `rows[].handles[].value` | `rows[].evidence_handles[]` | `evidence_handles`（空格分隔） | `review_items[].evidence_handles[]` |
| `rows[].handles[].file` | `rows[].evidence[].file` | —（原文库） | `get_evidence(handle)` → `file` |
| `rows[].handles[].lineNo` | `rows[].evidence[].line_no` | `source_line_nos` | `get_evidence(handle)` → `line_no` |
| `rows[].handles[].rawLine` | `rows[].evidence[].raw_line` | —（原文库） | `get_evidence(handle)` → `raw_line` |
| `rows[].handles[].snippet` | `rows[].evidence[].snippet` | —（命中位置） | `get_evidence(handle)` → `snippet` |
| `rows[].checked` | `rows[].checked` | —（勾选记录表） | `toggle_check(item_id, checked)` |
| `submit.idempotencyFingerprint` | `submit.idempotency_fingerprint` | —（提交请求体派生） | `get_batch_detail` → `submit.idempotency_fingerprint` |
| `submit.receiptNo` | `submit.receipt_no` | —（回执表） | `submit_batch` → `receipt_no` |

## 四、Tauri 命令（task 12 注册外壳，task 42 全部接通；业务层不直接碰 SQLite）

> 实现状态：下表命令已在 `src-tauri/src/main.rs` 注册并由 `costreview_core::batchops`
> 承接（起批处理 / 详情组装 / 证据回查 / 勾选 / 提交 / 取消 / 导出 / 配置 / 脏数据预览）。
> `get_batch_detail` 返回本文件第二节的归一化结构（蛇形字段），`app.js` 的
> `normalizeBatch()` 是唯一映射点。运维侧等价导出：`costreview-core dump --batch <ref>`。

| 命令 | 入参 | 出参 | 谁用 |
|------|------|------|------|
| `list_batches` | — | 批次摘要列表（供托盘角标与批次切换） | 顶栏 |
| `get_batch_detail` | `batch_ref` | 归一化结构（batch / summary / rows / submit） | 四区 |
| `get_evidence` | `handle` | `{file, line_no, raw_line, snippet}` | 证据抽屉 |
| `toggle_check` | `item_id`, `checked` | 新的待勾选数 | 差异表勾选框 |
| `submit_batch` | `batch_ref` | `{receipt_no, status, degraded}` | 提交条 |
| `open_inbox` | — | 投递目录绝对路径 | 顶栏 / 空态 |
| `start_batch` | — | 新批次号 | 顶栏「立即起批」 |

## 五、换数据源的唯一改法

`app.js` 里只有一个函数负责取数：

```js
function loadBatch() {
  return Promise.resolve(normalizeBatch(window.__MOCK_BATCH__ || {}));
}
```

接真数据时改成：

```js
function loadBatch() {
  return invoke("get_batch_detail", { batchRef: currentBatchRef() })
    .then(normalizeBatch);
}
```

**只改这一个函数**：`normalizeBatch()` 的入参字段名、渲染层的字段名、四区结构
全部不动。若将来发现渲染层要改字段名，说明映射点放错了位置 —— 应当扩展
`normalizeBatch()`，而不是在渲染层里就地改名。

## 六、边界约定

- 金额、差异率**一律以字符串原样显示**：内核用十进制精度算好后序列化，界面不再
  做任何二次格式化或四舍五入，避免「显示值 ≠ 复算值」。
- 无基数的差异率显示 `—`，不显示 `0%`；空值显示 `—`，不显示 `0`。
- `flags` 为空的行可勾选；带 `incomparable` / `unmatched` 的行没有证据句柄，
  勾选框禁用，提交时被拦。
- 骨架期所有按钮只改可见提示文案，**不触发任何真实动作**（不提交、不落库、不调模型）。
