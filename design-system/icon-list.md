# 图标清单（Lucide 内联 SVG · 禁 emoji）

本项目的图标一律用 Lucide 的内联 SVG，**不得**用 emoji 代替（UI_BASELINE §5：
emoji 当图标是「像 demo」的最强信号）。图标本体已 vendored 在
`design-system/icons/`，院内离线环境直接可用，不联网加载。

- 图标来源：Lucide（ISC 许可），固定版本 `lucide-static@1.77.0`
- 尺寸：24×24 视窗，描边 2px，`stroke="currentColor"` —— 颜色随所在文字色，
  因此在暗底上自动变浅，不需要第二套图。
- 用法：`<svg class="icon"><use href="#icon-name"></use></svg>` 或直接把
  `design-system/icons/<file>` 的内容内联进页面（构建期拷贝，运行时不联网）。
- 清单由 `python3 scripts/fetch_icons.py` 生成，用途与文件逐条对应，改图标先改脚本。

| 图标 | 用途 | 来源文件 | sha256 前 12 位 |
|------|------|----------|----------------|
| `inbox` | 顶栏「打开投递目录」入口，批处理守护的投递箱 | `design-system/icons/inbox.svg` | `b66d783b11b7` |
| `folder-open` | 打开 cost-inbox/ 投递目录 | `design-system/icons/folder-open.svg` | `512398d60fe6` |
| `file-spreadsheet` | 成本明细 CSV / 预算表 xlsx 的文件类型标记 | `design-system/icons/file-spreadsheet.svg` | `33aa74f2a3c8` |
| `file-text` | 科室差异说明 txt/docx 的文件类型标记 | `design-system/icons/file-text.svg` | `24565355a366` |
| `table-2` | 差异表主界面入口与表头标记 | `design-system/icons/table-2.svg` | `2154d5b9f987` |
| `panel-right` | 右侧证据抽屉的开关与标题标记 | `design-system/icons/panel-right.svg` | `668720b0e77f` |
| `link-2` | 证据句柄 ccr: 徽章，点开取回原始明细行 | `design-system/icons/link-2.svg` | `eb971616f707` |
| `search` | 差异表内检索（按科室 / 成本项 / 期间） | `design-system/icons/search.svg` | `2241c0c5f7be` |
| `filter` | 按成本中心、成本要素、差异方向筛选 | `design-system/icons/filter.svg` | `dbc4c317f0a1` |
| `building-2` | 成本中心（科室）列标记 | `design-system/icons/building-2.svg` | `2274a093efe0` |
| `layers` | 成本要素与口径分层标记 | `design-system/icons/layers.svg` | `abc9ed07100c` |
| `coins` | 金额列与金额汇总标记 | `design-system/icons/coins.svg` | `228c6feb3960` |
| `percent` | 差异率列标记 | `design-system/icons/percent.svg` | `d2d00c3bb3b5` |
| `trending-up` | 超支方向标记（差异为正） | `design-system/icons/trending-up.svg` | `ba6334d209fd` |
| `trending-down` | 节约方向标记（差异为负） | `design-system/icons/trending-down.svg` | `73c9ac0a70d2` |
| `circle-alert` | 失败、整批拒收、可重投状态 | `design-system/icons/circle-alert.svg` | `3b915360ed94` |
| `triangle-alert` | 待人工确认、临界、部分成功状态 | `design-system/icons/triangle-alert.svg` | `37ec7fcc226c` |
| `circle-check` | 已提交、复算一致、通过状态 | `design-system/icons/circle-check.svg` | `aae01f77ee36` |
| `circle-slash` | 口径不可比、成本中心未匹配、拒判状态 | `design-system/icons/circle-slash.svg` | `7a7f2c118c9f` |
| `loader-circle` | 加载态：批次处理中与压缩进度 | `design-system/icons/loader-circle.svg` | `1125cdfa6e11` |
| `send` | 提交到院内成本-预算系统 | `design-system/icons/send.svg` | `e3b154e3fa6b` |
| `download` | 导出离线审计包 | `design-system/icons/download.svg` | `fad29cf36877` |
| `refresh-cw` | 立即起批、重新复算 | `design-system/icons/refresh-cw.svg` | `1b1b992f76cd` |
| `settings-2` | 运行期阈值设置面板入口 | `design-system/icons/settings-2.svg` | `bb416d004d1f` |
| `x` | 关闭证据抽屉、取消操作 | `design-system/icons/x.svg` | `5a403bf8f9dc` |
