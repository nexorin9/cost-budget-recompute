# 视觉基线：成本预算复算系统

本文件是本产品界面的**视觉与交互约束**，与 `uis/UI_BASELINE.md`（医院信息系统视觉基线 v1）
同源、但不冲突：基线给通用规则，本文件给本产品落到具体数值。冲突时以基线为准。

- 权威令牌层：项目根 `tokens.css`（唯一真源，前端只允许 `var(--…)`）
- 机器可读镜像：`design-system/default/tokens.json`（由 `scripts/check_tokens.py --sync` 从
  `tokens.css` 生成，勿手改）
- 图标：`design-system/icons/*.svg`（Lucide 内联 SVG，禁 emoji，清单见 `design-system/icon-list.md`）
- 渲染栈：Tauri v2 窗口 + 系统 WebView + 原生 HTML/CSS/JS（不引运行时 UI 框架）
- 自检：`python3 scripts/check_tokens.py` 与 `python3 scripts/contrast_check.py`

---

## 一、从通用生成结果到本产品取值的改写记录

选型期用 `python3 ../cf_ui_ref.py --design-system` 生成过一套通用令牌（Analytics Dashboard
风格、Fira Sans/Code 字体、通用蓝主色）。按 `uis/UI_BASELINE.md` 逐条改写如下，每条都有理由：

| 项 | 通用生成 | 本产品取值 | 为什么这么改 |
|----|----------|------------|--------------|
| 主色 | `#1E40AF` 通用蓝 | `#0E7490` 深青蓝（hover `#0B6079` / active `#094E62`） | 机构识别色系；深青在白底上 5.04:1，长时间看不刺眼 |
| 强调色 | `#D97706` 当 CTA | `#D97706` 保留但**只作「差异 / 超支」语义色**，文字用 `#A2540A` | CTA 必须是主色；超支是本产品的主角，不能混进按钮色 |
| 背景 | `#F8FAFC` 冷白 | `#F7F8F8`，卡片 `#FFFFFF` | 基线取值；靠 hairline + 轻阴影分层，不靠大色块 |
| 正文色 | `#1E3A8A` 带蓝 | `#1E293B`，次要 `#5B6670`，占位 `#98A2AC` | 正文不用带色深蓝，金额与差异值才该有颜色 |
| 字体 | Fira Code / Fira Sans（需联网加载） | `-apple-system` + PingFang SC / HarmonyOS Sans / Source Han Sans / Microsoft YaHei | 院内网通常出不去，字体必须本地可用；等宽只给编码与数字列 |
| 语义色 | 只有 destructive 一个 | 差异/超支、成功、待确认、失败、降级 五个 | 基线要求语义色齐全；医疗告警语境下红只表示失败与危险 |
| 字号 | 16px 起 | 基数 14，阶梯 11 / 12 / 13 / 14 / 16 / 20 / 26 / 32 | 核查类表格密度高于内容站 |
| 阴影 | 四级（sm/md/lg/xl） | 三级 `--shadow-1/2/3` | 基线要求卡片 / 浮层 / 模态三级，禁止超过三级 |
| 圆角 | 8 / 12 / 16px | `--radius-sm: 4` / `md: 6` / `lg: 10` / `pill: 999` | 按钮 6px 是基线取值；10px 给卡片与抽屉 |

---

## 二、字号阶梯（基数 14）

界面密度高于内容站，基数是 **14** 而不是 16。正文不小于 12px，字重只用 400 / 500 / 600
（700 以上在中文里会糊）。

| 令牌 | 值 | 用途 |
|------|----|------|
| `--font-size-2xs` | 0.6875rem（11px） | 辅助标记、单位、图表轴标签 |
| `--font-size-xs` | 0.75rem（12px） | 表头、辅助说明、标签 |
| `--font-size-sm` | 0.8125rem（13px） | 表格正文、紧凑列表 |
| `--font-size-base` | 0.875rem（14px） | 正文、表单、按钮 |
| `--font-size-lg` | 1rem（16px） | 区块标题、强调正文 |
| `--font-size-xl` | 1.25rem（20px） | 页面内小节标题 |
| `--font-size-2xl` | 1.625rem（26px） | 页面主标题 |
| `--font-size-3xl` | 2rem（32px） | 概览数字（本期总额、偏差条目数） |

行高：标题 1.25（`--line-height-tight`）、正文 1.5（`--line-height-normal`）、
表格 1.35（`--line-height-table`）、数字卡片 1.1（`--line-height-figure`）。

> **注意**：Web 端字号一律用 `rem`，禁止 `font-size: 14px` 这类裸值（`cf_ui_ref.py --audit`
> 的 `PX_FONT_SIZE` 会报）。`tokens.css` 里已按 rem 落。

---

## 三、间距栅格（4 为基数，8 为主格）

| 令牌 | 值 | 用途 |
|------|----|------|
| `--space-1` | 4px | 图标与文字间距 |
| `--space-2` | 8px | 相邻控件、紧凑单元格 |
| `--space-3` | 12px | 表单行内间距 |
| `--space-4` | 16px | 卡片内边距、常规区块间距 |
| `--space-5` | 20px | 卡片内边距（宽松）、页面边距 |
| `--space-6` | 24px | 区块之间 |
| `--space-8` | 32px | 大区块之间 |
| `--space-10` | 40px | 页面顶部留白 |

行高三档：标准 `--row-height: 36px`、紧凑 `--row-height-compact: 32px`、
可点击 `--row-height-clickable: 44px`；表头 `--table-header-height: 40px`。
页面骨架：左侧栏 `--sidebar-width: 240px`，内容区最大 `--content-max-width: 1280px` 居中。

---

## 四、语义色用途表

**语义色共五个**，加上主色共六种有彩色；不再单设 `info`，说明性信息由主色深青承担
（基线要求「不超过 5 个语义色」）。医疗告警语境下**红色只表示失败与危险**，超支走琥珀色。

| 令牌 | 取值 | 只用于 | 不用于 |
|------|------|--------|-------|
| `--color-primary` | `#0E7490` | 主按钮、选中态、焦点环、说明性文字 | 不做大面积底色 |
| `--color-accent` | `#D97706` | 差异 / 超支的图形标记（徽章底、标记条、方向图标） | **不作 CTA**；不用于失败态 |
| `--color-accent-strong` | `#A2540A` | 超支与差异的**文字**（表格数值列、提要段落） | 不用于图标填充 |
| `--color-success` | `#067647` | 已提交、复算一致、校验通过 | 不用于「可重投」 |
| `--color-warning` | `#B54708` | 待人工确认、临界、部分成功 | 不用于失败态 |
| `--color-danger` | `#B42318` | 失败、拒发、整批拒收、可重投 | 不用于「超支」 |
| `--color-degraded` | `#5A6478` | 降级产物（模型不可达，走确定性模板） | 不用于成功或失败 |

### 状态 → 颜色 → 图标 对应表

颜色**不单独承载含义**（WCAG 1.4.1）：每个状态必须同时给出图标与文字，图标取自
`design-system/icons/`（Lucide 内联 SVG）。

| 状态 | 颜色 | 图标 | 必须同时出现的文字 |
|------|------|------|--------------------|
| 已提交 | success 绿 | `circle-check` | 「已提交」+ 回执号 |
| 降级（无模型） | degraded 石板灰 | `loader-circle` | 「降级产物（无模型）」 |
| 待人工确认 | warning 琥珀棕 | `triangle-alert` | 「待确认」+ 条目数 |
| 失败 / 可重投 | danger 红 | `circle-alert` | 「失败」+ 错误码 |
| 超支 | accent 琥珀 | `trending-up` | 金额与差异率数值 |
| 节约 | 中性文字色 | `trending-down` | 金额与差异率数值 |
| 口径不可比 / 未匹配 | 中性文字色 | `circle-slash` | 「不可比」/「未匹配」+ 原因 |
| 加载中 | 中性文字色 | `loader-circle` | 「处理中」+ 已处理条数 / 总条数 |

### 对比度实测（WCAG 2.2）

`python3 scripts/contrast_check.py` 从 `tokens.css` 取色实算，共 19 组组合：

| 用途 | 实测 | 门槛 |
|------|------|------|
| 正文 / 页面底 | 13.75:1 | 4.5:1 |
| 次要文字 / 卡片面 | 5.87:1 | 4.5:1 |
| 主按钮文字 / 主色 | 5.36:1 | 4.5:1 |
| 差异数值 / 卡片面 | 5.51:1 | 4.5:1 |
| 差异数值 / 超支底色 | 5.02:1 | 4.5:1 |
| 已提交 / 成功底色 | 5.07:1 | 4.5:1 |
| 待确认 / 提示底色 | 4.83:1 | 4.5:1 |
| 失败 / 危险底色 | 5.78:1 | 4.5:1 |
| 降级 / 降级底色 | 5.25:1 | 4.5:1 |
| 超支图形标记 / 卡片面 | 3.19:1 | 3:1（图形） |
| 焦点环 / 卡片面 | 5.36:1 | 3:1 |

占位文字 `#98A2AC` 实测 2.59:1，按 WCAG 1.4.3 属豁免项（inactive component），
脚本只核「看得见」，门槛 2.0:1。

---

## 五、动效：只保留三处

| 位置 | 时长令牌 | 效果 |
|------|----------|------|
| 按钮按下 | `--dur-1`（120ms） | `transform: translateY(1px)` + 阴影收紧，不改布局 |
| 表格行悬停 | `--dur-2`（180ms） | 底色过渡到 `--color-bg-subtle`，其余不动 |
| 证据抽屉滑出 | `--dur-3`（240ms） | 横向位移不超过 24px + 透明度 0→1 |

`--dur-4`（320ms）留给路由切换，本产品是单窗口单页，不使用。
除这三处外**全部保持静态**：超过三处就是装饰（基线 §6）。

**降级**：`tokens.css` 内置 `@media (prefers-reduced-motion: reduce)` 块，把四档时长
归零、动画迭代次数降为 1，并把 `transition-duration` 压到 0.01ms —— 只保留状态切换，
不留位移。

---

## 六、表格规则（核查类产品的主界面）

差异表是本产品的**主角**，一屏一个主角：顶栏摘要与底部提交条都比表格轻。

| 规则 | 做法 |
|------|------|
| 表头 | 粘性固定（`position: sticky`），高 `--table-header-height: 40px`，底 `--color-bg-subtle` |
| 首列 | 冻结（成本中心 / 收费项目），横向滚动时保持可见 |
| 数值列 | 右对齐 + `font-variant-numeric: tabular-nums`（`tokens.css` 的 `.num` / `.tnum` 已备），金额带千分位 |
| 行悬停 | 底色过渡 180ms；选中态与悬停态必须可区分（选中加左侧 `--color-primary` 标记条） |
| 长文本 | 科室名超长截断并保留 `title` 全名 |
| 超差标记 | 差异额与差异率用 `--color-accent-strong`，超支行左侧加 `--color-accent` 标记条，**不整行铺色** |
| 空态 | 给文案与下一步动作（「把明细、预算表与差异说明放进 `cost-inbox/`」），不给一张空白页 |
| 行数 | 超过 200 行分页或虚拟滚动，不一次渲染 |
| 证据句柄 | `ccr:` 徽章用 `--font-mono`，配 `link-2` 图标；取不回原文时徽章转 danger 并禁止勾选 |

---

## 七、焦点态与七态

每个可交互元素七态齐备：默认 / 悬停 / 按下 / **焦点可见** / 禁用 / 加载 / 空与错。

- 焦点可见：`:focus-visible { outline: 2px solid var(--color-ring); outline-offset: 2px }`
  已写在 `tokens.css`，**禁止** `outline: none` 了事（基线 §5）。
- 禁用态：`--color-text-placeholder` 文字 + `--color-bg-subtle` 底 + `cursor: not-allowed`。
- 加载态：`loader-circle` 图标 + 「处理中 已处理 N / M」，超过 2s 给进度条或可取消。
- 空态：图标 + 说明 + 行动入口（打开投递目录）。
- 错态：实际表头 + 前 5 行脏数据入口，不写「查询失败」这种没用的说法。

---

## 八、令牌文件与自检

| 文件 | 作用 | 谁改 |
|------|------|------|
| `tokens.css` | 权威层，前端唯一引用来源 | 人工改，改完跑 `--sync` |
| `design-system/default/tokens.json` | 机器可读镜像（DTCG） | 由 `--sync` 生成，勿手改 |
| `design-system/default/tokens.css` | CSS 镜像副本 | 由 `--sync` 生成，勿手改 |
| `design-system/icons/*.svg` | Lucide 图标本体（离线可用） | `scripts/fetch_icons.py` |
| `design-system/icon-list.md` | 图标清单（用途 + 来源文件 + sha256） | 由 `scripts/fetch_icons.py` 生成 |

自检命令：

```bash
# 令牌齐备 + 镜像一致 + 前端代码 0 处裸色值与裸字号
python3 scripts/check_tokens.py

# WCAG 对比度实算
python3 scripts/contrast_check.py

# 界面体检（裸值、emoji 图标、焦点态、降级、数值对齐、截图证据）
python3 ../cf_ui_ref.py --audit .
```

三处纪律：

1. 代码里除 `0`、`1px`、`100%` 外不得出现裸值，一律走令牌。
2. 每个可交互元素必须有焦点可见样式，`outline: none` 后必须补替代方案。
3. Web 端必须有 `prefers-reduced-motion` 降级。
