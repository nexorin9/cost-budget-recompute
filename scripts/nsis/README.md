# NSIS 离线安装包构建（scripts/nsis）

生成「成本预算复算」的医院可分发 NSIS 安装包（`成本预算复算_0.1.0_x64-setup.exe`），
支持 `/S` 静默安装、`/D=<目录>` 指定目录与标准 NSIS 卸载流程。

## 来源与 provenance

- 模板：tauri-bundler **2.11.1**（Apache-2.0 / MIT，The Tauri Programme）的
  `src/bundle/windows/nsis/{installer.nsi, includes/, languages/}`，
  经 crates.io 镜像（rsproxy.cn）下载源码包解出。
- 渲染：handlebars 以 `tools/context.json` 渲染 `installer.nsi`
  （字段值与 `crates/costreview-app/src-tauri/tauri.conf.json` 的 bundle 配置一一对应）。
- `includes/`、`languages/` 文件按模板目录原样平铺到 installer.nsi 同级
  （与 bundler `write_template_includes` 的行为一致），全部以 UTF-8 BOM 落盘。

## 为什么需要离线适配（与模板的偏差，逐条）

内网构建环境 GitHub 不可达，tauri-bundler 的两项 GitHub 依赖无法获取：

1. **NSIS 工具链**（`github.com/tauri-apps/binary-releases` 的 nsis-3.13.zip）
   → 改用 MSYS2 pacman 的 `mingw-w64-x86_64-nsis`（官方 NSIS **3.13**，
   与模板缓存目录名 `NSIS-3.13` 同版本）。
2. **nsis_tauri_utils 插件 DLL**（`github.com/tauri-apps/nsis-tauri-utils`，
   sha256 校验、无法伪造字节）→ 模板中全部 **8 处**调用替换为 NSIS 原生等价实现：

| 位置 | 原调用 | 替换 |
|---|---|---|
| installer.nsi `RunMainBinary` | `nsis_tauri_utils::RunAsUser` | `Exec`（currentUser 安装即当前用户权限） |
| installer.nsi `.onInit` | `nsis_tauri_utils::SemverCompare` | WordFunc `${VersionCompare}` + 空值守卫，映射 -1/0/1 |
| installer.nsi `.onInstSuccess` | `nsis_tauri_utils::RunAsUser`（带参） | 条件 `Exec`（`/ARGS` 非空时） |
| process.nsh ×4 | `nsis_tauri_utils::StrReplace` | 语言文件直接内嵌产品名，改 `StrCpy` |
| pages/reinstall.nsh ×1 | `nsis_tauri_utils::SemverCompare` | 同 `.onInit` |

3. **WebView2 引导程序内嵌**（embedBootstrapper 需构建时从微软 CDN 下载）
   → 本构建用空安装模式；`webview2.nsh` 增加一个分支：未检测到运行时时
   以中英文明确报错并中止（静默模式写控制台），而非静默产出无法渲染的程序。
   WebView2 为 `docs/install.md` 记载的前置条件。
4. 路径类 define（LICENSE / INSTALLERICON / MAINBINARYSRCPATH / OUTFILE）加
   `!ifndef` 守卫，`build.ps1` 用 `-D` 绝对路径覆盖，脚本本身与机器无关、可复现。
5. 输出文件名对齐 bundler 约定：`{product}_{version}_{arch}-setup.exe`。
6. **WebView2Loader.dll** —— Tauri v2 主程序需同目录携带该 DLL（tauri-bundler 经
   `binaries` 上下文拷贝）；本构建 `binaries` 为空，故在 `installer.nsi` Install 段
   显式 `File "/oname=WebView2Loader.dll"` + `!ifndef WEBVIEW2LOADERPATH` 守卫，
   `build.ps1` 传 `-DWEBVIEW2LOADERPATH`（自主程序所在目录解析）。缺它则安装后
   启动即退（加载器失败，已实测定位）。卸载段同步补 `Delete`（应用二进制随卸载清理；
   `data/` 与 `cost-inbox/` 按模板设计保留——台账审计数据不随卸载删除）。

其余安装器行为（MUI2 页面、SimpChinese/English 语言、按用户安装目录、
开始菜单/桌面快捷方式、注册表卸载项、`/P` `/NS` `/R` `/ARGS` `/UPDATE` 标志、
WiX 迁移检测、降级保护、Restart Manager 应用占用检测）均保持模板原样。

## 构建

```powershell
# 前置
cargo build --release -p costreview-app        # 产出 target\release\costreview-app.exe
# NSIS 3.x（二选一）：
pacman -S mingw-w64-x86_64-nsis                # MSYS2
#   或官方 NSIS 安装程序（makensis 入 PATH）/ 设置 NSIS_PATH

# 构建
powershell -ExecutionPolicy Bypass -File build.ps1
# 可选：-BinaryPath <exe>  -OutFile <输出路径>
```

## 安装 / 卸载语义（信息科用）

- 双击图形化安装：默认按用户安装到 `%LOCALAPPDATA%\Programs\成本预算复算`；
- 静默：`成本预算复算_0.1.0_x64-setup.exe /S`；指定目录加 `/D=C:\目标目录`
  （`/D` 必须是最后一个参数；路径含空格才加引号）；
- 卸载：开始菜单 → 成本预算复算 → 卸载，或 控制面板 → 程序和功能；
  静默卸载：`<安装目录>\Uninstall.exe /S`；
- 数据目录：`<安装目录>\data\`（ledger.db 台账）与 `<安装目录>\cost-inbox\`（投递目录），
  详见 `docs/install.md`。

## 重新渲染（升级 tauri 模板时）

`tools/` 内有 `render.js`（handlebars 渲染）、`context.json`（渲染上下文）与
`patch_and_place.py`（上述离线适配的补丁脚本）。补丁脚本顶部的 `BUNDLER` 路径
需指向解包后的 tauri-bundler 源码目录；运行后会把修补好的文件写回本目录。