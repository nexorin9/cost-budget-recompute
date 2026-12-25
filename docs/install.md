# 安装与部署说明（信息科）

成本预算复算系统 · Windows 桌面程序 · NSIS 安装包
（`成本预算复算_0.1.0_x64-setup.exe`，约 7.5 MB）

## 系统要求

- Windows 10 / 11 x64；
- **Microsoft Edge WebView2 Runtime**（界面渲染依赖）。Win10/11 通常已随 Edge
  预装；安装时若未检测到，安装器会给出明确提示并中止（不会静默产出无法运行的程序）。
  离线机器请向信息科获取运行时安装包先行安装；
- 除 WebView2 外**无其他外网依赖**：前端资源全部本地打包（系统字体栈
  PingFang SC / Microsoft YaHei 等 + 内联 SVG 图标精灵），运行时仅本机台账读写
  与 Tauri IPC，无外部请求（离线审计见 `logs/task46-offline-audit.log`，
  2026-12-25 实测通过）。

## 安装

### 图形化安装

双击安装包，按向导完成。默认**按当前用户安装**（无需管理员权限），
目录 `%LOCALAPPDATA%\Programs\成本预算复算`。

### 静默安装（批量部署）

```powershell
# 默认目录静默安装
成本预算复算_0.1.0_x64-setup.exe /S

# 指定目录（/D= 必须是最后一个参数；路径含空格才加引号）
成本预算复算_0.1.0_x64-setup.exe /S /D=C:\HospitalTools\成本预算复算
```

安装器标志（沿用 Tauri/NSIS 安装器约定）：`/P` 被动模式（仅进度条）、
`/NS` 不创建快捷方式、`/R` 安装完成后启动程序、`/ARGS=<参数>` 传给程序的启动参数、
`/UPDATE` 升级模式。

> 实测记录（2026-12-25，沙箱目录 `C:\nsis_sandbox\costreview`）：
> `/S /D=` 静默安装退出码 0；安装目录含 costreview-app.exe、WebView2Loader.dll、
> uninstall.exe；注册表卸载项（HKCU）与开始菜单快捷方式就位；
> 安装后程序直接启动成功，`data\ledger.db` 与 `cost-inbox\` 随程序自动创建。

## 数据目录

| 路径 | 内容 |
|------|------|
| `<安装目录>\data\ledger.db` | 本机台账：批次、复算结论、证据句柄映射、原文行引用、逐条勾选记录、状态迁移、配置变更留痕、提交回执（九张表，SQLite） |
| `<安装目录>\cost-inbox\` | 投递目录：成本明细 CSV 与预算表 xlsx 放入即被监听处理（文件名前缀 = 批次号，如 `B-2026-04-001_detail.csv` / `B-2026-04-001_budget.xlsx`；文件落地实时触发 + 30 秒兜底扫描） |
| `<安装目录>\out\`、`reports\` | 处理产物：竖切产物、复算一致性报告、审计包导出 |

从源码目录直接运行 exe（开发态）时，数据目录为产品根目录下的同名目录，
解析逻辑一致（exe 向上找产品根，找不到则用 exe 所在目录）。

## 首次配置

凭据一律只从环境变量读取，不进配置文件、不入库：

| 环境变量 | 必需性 | 说明 |
|----------|--------|------|
| `FIN_BUDGET_BASE_URL` | 提交时必需 | 院内成本-预算系统基址（出站提交用）；未配置时界面提交条显示「未配置提交端点」，提交亮红灯、可原键重投，**不影响起批处理与逐条勾选** |
| `FIN_BUDGET_TOKEN` | 提交时必需 | 出站提交令牌（Bearer） |
| `OPENAI_BASE_URL` / `OPENAI_API_KEY` / `OPENAI_MODEL` | 可选 | OpenAI 兼容模型端点（差异归因草稿）；未配置或不可达时降级为确定性规则模板，复算判定不依赖模型 |
| `FIN_DB_DSN` / `FIN_DB_USER` / `FIN_DB_PASSWORD` | 可选 | 只读数据库视图取数（Oracle/SQL Server）；未配置时走文件投递形态 |

运行期阈值（界面「设置」面板可改，改动留痕台账、下一批起生效）：
门控差异率阈值（默认 5%）、绝对金额阈值（默认 1000 元）、提交分片阈值（默认 50）。

## 升级注意

- 直接运行新版安装包即原位升级（按用户安装覆盖）；安装器从注册表读取已装版本，
  提供升级/重装/降级选择，**默认禁止降级**（防旧版覆盖新台账）；
- 台账数据库带 schema 版本，新版首次启动自动迁移；**升级前请备份
  `<安装目录>\data\`**（整目录复制即可，ledger.db 为单文件 SQLite）；
- 从旧 MSI/WiX 安装升级：安装器自动检测并迁移卸载入口；
- 勾选记录、状态迁移、提交回执均落台账，升级不丢失。

## 卸载

- 开始菜单 → 成本预算复算 → 卸载；或 设置 → 应用 → 成本预算复算 → 卸载；
- 静默卸载：`<安装目录>\uninstall.exe /S`；
- 卸载移除程序文件（含 WebView2Loader.dll）、快捷方式与注册表卸载项，
  **保留 `data\` 与 `cost-inbox\`**——台账属审计数据，不随卸载删除；
  如需彻底清理，请手动删除安装目录。

> 实测记录（2026-12-25）：`uninstall.exe /S` 退出码 0；程序/DLL/卸载器/注册表项/
> 开始菜单全部清除；`data\ledger.db` 按设计保留。

## 内网离线构建（复现安装包）

构建机无需外网（GitHub 不可达环境下已验证）：

1. 安装 NSIS 3.x：MSYS2 执行 `pacman -S mingw-w64-x86_64-nsis`
   （或官方 NSIS 安装程序，使 `makensis.exe` 入 PATH，或设 `NSIS_PATH`）；
2. `cargo build --release -p costreview-app`（依赖走 crates.io 镜像即可）；
3. `powershell -ExecutionPolicy Bypass -File scripts\nsis\build.ps1`
   （可选 `-BinaryPath` / `-OutFile` 覆盖），产物在
   `target\release\bundle\nsis\x64\成本预算复算_0.1.0_x64-setup.exe`。

构建脚本基于 tauri-bundler 2.11.1 的 NSIS 模板渲染 + 离线适配
（插件调用替换为原生实现等，逐条见 `scripts\nsis\README.md`）。
构建机可访问外网时，也可用官方 `cargo tauri build`
（`crates/costreview-app/src-tauri/tauri.conf.json` 已配置
`bundle.targets=["nsis"]`、按用户安装、简中/英文语言、LZMA 压缩）。

## 已验证范围

- `/S` 静默安装 + `/D=` 指定目录 + `/S` 静默卸载：沙箱实测通过（见上方实测记录）；
- 安装后程序启动、台账自动建库、投递目录自动创建：实测通过；
- 离线渲染：前端资源全本地（离线审计通过）；界面四区与中文渲染以同引擎
  （Chromium/WebView2）浏览器实测截图佐证（`docs/screenshots/task42-*.png`，
  2026-12-25）；安装态窗口的像素级截图需桌面会话授权，本轮自动环境未采集，
  以「进程存活 + 台账落库 + 同引擎截图」三重佐证替代。