/* ==========================================================================
   mock fixture · 成本预算复算系统 · 主屏骨架
   --------------------------------------------------------------------------
   这是**骨架期的假数据**，只用来把四区布局与七态渲染出来，不接任何业务逻辑。
   字段名与内核真实产物（out/verdicts.csv 的列）一一对应，映射表见
   同级 DATA-CONTRACT.md —— 接真数据时只换数据源，不改渲染层字段名。

   科室一律写「示例科室甲/乙/丙」，不含真实科室名与任何患者信息。
   ========================================================================== */

window.__MOCK_BATCH__ = {
  batch: {
    batch_ref: "B-2026-03-001",
    period: "2026-03",
    budget_version: "V2026.03",
    state: "RECOMPUTED",
    degraded: false,
    source_files: [
      { kind: "detail", name: "cost_detail_2026-03.csv", rows: 128 },
      { kind: "budget", name: "budget_2026-03.xlsx", rows: 12 },
      { kind: "note", name: "variance_note_2026-03.txt", rows: 1 },
    ],
  },

  summary: {
    total_amount: "3,907,540.00",
    variance_count: 6,
    recompute_consistency: "100.00%",
    pending_check: 4,
    tray_pending_batches: 3,
  },

  rows: [
    {
      item_id: "CC-1001|床位费|固定成本|2026-03",
      cost_center: "CC-1001",
      cost_item: "床位费",
      cost_element: "固定成本",
      period: "2026-03",
      actual_amount: "16,250.00",
      budget_amount: "15,000.00",
      variance_amount: "1,250.00",
      variance_rate: "8.3333%",
      direction: "up",
      flags: [],
      budget_version: "V2026.03",
      evidence_handles: ["ccr:f7aa842669c785aa6f02e0f4", "ccr:8bba8fb631dcf1c6f7688926"],
      source_line_nos: [4, 5],
      basis: "实际 16,250.00 元，超出预算 15,000.00 元，差异 1,250.00 元（8.3333%）。",
      checked: false,
      evidence: {
        "ccr:f7aa842669c785aa6f02e0f4": {
          file: "cost_detail_2026-03.csv",
          line_no: 4,
          raw_line: "CC-1001,示例科室甲,床位费,固定成本,2026-03,12500.00,AR-01",
          snippet: "床位费",
        },
        "ccr:8bba8fb631dcf1c6f7688926": {
          file: "cost_detail_2026-03.csv",
          line_no: 5,
          raw_line: "CC-1001,示例科室甲,床位费,固定成本,2026-03,3750.00,AR-01",
          snippet: "床位费",
        },
      },
    },
    {
      item_id: "CC-1001|诊疗费|变动成本|2026-03",
      cost_center: "CC-1001",
      cost_item: "诊疗费",
      cost_element: "变动成本",
      period: "2026-03",
      actual_amount: "18,900.50",
      budget_amount: "20,000.00",
      variance_amount: "-1,099.50",
      variance_rate: "-5.4975%",
      direction: "down",
      flags: [],
      budget_version: "V2026.03",
      evidence_handles: ["ccr:6a3fdf3c1e28842450a5de3e"],
      source_line_nos: [7],
      basis: "实际 18,900.50 元，低于预算 20,000.00 元，差异 -1,099.50 元（-5.4975%）。",
      checked: false,
      evidence: {
        "ccr:6a3fdf3c1e28842450a5de3e": {
          file: "cost_detail_2026-03.csv",
          line_no: 7,
          raw_line: 'CC-1001,示例科室甲,诊疗费,变动成本,2026/03,"18,900.50",AR-02',
          snippet: "诊疗费",
        },
      },
    },
    {
      item_id: "CC-1002|西药费|变动成本|2026-03",
      cost_center: "CC-1002",
      cost_item: "西药费",
      cost_element: "变动成本",
      period: "2026-03",
      actual_amount: "24,500.00",
      budget_amount: "30,000.00",
      variance_amount: "-5,500.00",
      variance_rate: "-18.3333%",
      direction: "down",
      flags: [],
      budget_version: "V2026.03",
      evidence_handles: ["ccr:4b530c98dfba986f7d97aa64"],
      source_line_nos: [8],
      basis: "实际 24,500.00 元，低于预算 30,000.00 元，差异 -5,500.00 元（-18.3333%）。",
      checked: false,
      evidence: {
        "ccr:4b530c98dfba986f7d97aa64": {
          file: "cost_detail_2026-03.csv",
          line_no: 8,
          raw_line: "CC-1002,示例科室乙,西药费,变动成本,202603,24500.00,AR-01",
          snippet: "西药费",
        },
      },
    },
    {
      item_id: "CC-1003|检查费|变动成本|2026-03",
      cost_center: "CC-1003",
      cost_item: "检查费",
      cost_element: "变动成本",
      period: "2026-03",
      actual_amount: "8,420.00",
      budget_amount: "7,000.00",
      variance_amount: "1,420.00",
      variance_rate: "20.2857%",
      direction: "up",
      flags: [],
      budget_version: "V2026.03",
      evidence_handles: ["ccr:1d47b90c5a2e6f38bb04d7c1"],
      source_line_nos: [11],
      basis: "实际 8,420.00 元，超出预算 7,000.00 元，差异 1,420.00 元（20.2857%）。",
      checked: false,
      evidence: {
        "ccr:1d47b90c5a2e6f38bb04d7c1": {
          file: "cost_detail_2026-03.csv",
          line_no: 11,
          raw_line: "CC-1003,示例科室丙,检查费,变动成本,2026-03,8420.00,AR-03",
          snippet: "检查费",
        },
      },
    },
    {
      item_id: "CC-1004|化验费|变动成本|2026-03",
      cost_center: "CC-1004",
      cost_item: "化验费",
      cost_element: "变动成本",
      period: "2026-03",
      actual_amount: "6,300.00",
      budget_amount: "",
      variance_amount: "",
      variance_rate: "—",
      direction: "none",
      flags: ["incomparable"],
      budget_version: "V2026.03",
      evidence_handles: [],
      source_line_nos: [13],
      basis: "预算行缺成本要素标签，口径不可比，不出同比。",
      checked: false,
      evidence: {},
    },
    {
      item_id: "CC-1005|卫生材料|变动成本|2026-03",
      cost_center: "CC-1005",
      cost_item: "卫生材料",
      cost_element: "变动成本",
      period: "2026-03",
      actual_amount: "4,180.00",
      budget_amount: "",
      variance_amount: "",
      variance_rate: "—",
      direction: "none",
      flags: ["unmatched"],
      budget_version: "V2026.03",
      evidence_handles: [],
      source_line_nos: [15],
      basis: "明细与预算表成本中心编码不一致，标未匹配，不猜不合并。",
      checked: false,
      evidence: {},
    },
  ],

  submit: {
    idempotency_fingerprint: "sha256:3f9a1c4e",
    target_system: "院内成本-预算系统",
    receipt_no: "",
    status_lamp: "idle",
  },

  /* 状态预置：?state=loading | empty | error 时用 */
  loading: {
    done: 42130,
    total: 100000,
    skeleton_rows: 8,
  },

  error: {
    title: "本批明细整批拒收：缺必需列 cost_element",
    detail: "cost_detail_2026-04.csv 第 1 行起缺少必需列 cost_element，共 1 处；整批拒收，未产生半批数据。",
    headers: ["cost_center", "dept_name", "cost_item", "period", "amount"],
  },
};
