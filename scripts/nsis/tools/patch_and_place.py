# -*- coding: utf-8 -*-
"""task 46：把渲染好的 installer.nsi + tauri-bundler includes/languages 修补为
离线可构建版本，落到 cost-budget-recompute/scripts/nsis/（含 build.ps1 / README.md）。

修补原则（全部在 scripts/nsis/README.md 留痕）：
1. nsis_tauri_utils 插件（GitHub 不可达，DLL 无法获取）的 8 处调用 → NSIS 原生等价实现；
2. !addplugindir 行移除（无插件后无需插件目录）；
3. 路径类 define（LICENSE/INSTALLERICON/MAINBINARYSRCPATH/OUTFILE）加 !ifndef 守卫，
   build.ps1 以 -D 绝对路径覆盖，脚本本身可跨机器复现；
4. webview2.nsh 空安装模式（内嵌引导程序需微软 CDN，内网构建不可达）→ 缺 WebView2 时
   明确报错中止（静默模式写控制台），而非静默产出无法渲染的程序；
5. 语言文件 {{product_name}} 占位符 → 直接内嵌产品名（StrReplace 的替代）；
6. 全部文件以 UTF-8 BOM 落盘（与 tauri-bundler write_utf8_with_bom 一致，NSIS Unicode 解析）。
"""
from __future__ import annotations

import re
import shutil
import sys
from pathlib import Path

sys.stdout.reconfigure(encoding="utf-8", errors="replace")

ROOT = Path(__file__).resolve().parent.parent          # round root
BUILD = ROOT / "_tmp_nsis_build"
BUNDLER = Path(r"C:\Users\intel\AppData\Local\Temp\tauri-bundler-src\tauri-bundler-2.11.1\src\bundle\windows\nsis")
OUT = ROOT / "cost-budget-recompute" / "scripts" / "nsis"

PRODUCT_NAME = "成本预算复算"

failures: list[str] = []


def patch(text: str, old: str, new: str, label: str, count: int = 1) -> str:
    n = text.count(old)
    if n != count:
        failures.append(f"{label}: 期望 {count} 处，实际 {n} 处")
        return text
    return text.replace(old, new)


def patch_re(text: str, pat: str, repl, label: str, count: int) -> str:
    matches = list(re.finditer(pat, text, re.M))
    if len(matches) != count:
        failures.append(f"{label}: 期望 {count} 处，实际 {len(matches)} 处")
        return text
    return re.sub(pat, repl, text, flags=re.M)


def write_bom(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content.encode("utf-8-sig"))
    print(f"  wrote {path.relative_to(ROOT)} ({len(content.encode('utf-8-sig'))} bytes)")


# ---------------------------------------------------------------- installer.nsi
src = (BUILD / "out-installer.nsi").read_text(encoding="utf-8")

# 1) 移除插件目录声明（无插件后不需要）
src = patch(
    src,
    "# additional plugins\n;\n; Keep above the includes below, they use plugin commands\n!addplugindir \"${ADDITIONALPLUGINSPATH}\"\n",
    "# additional plugins\n;\n; 离线适配：nsis_tauri_utils 插件 DLL 在内网构建环境不可达（GitHub 被墙），\n; 本目录内所有插件调用均已替换为 NSIS 原生等价实现（见 README.md），\n; 因此无需声明任何插件目录。\n",
    "installer.nsi: addplugindir",
)

# 2) RunMainBinary：RunAsUser → Exec（currentUser 安装即当前用户权限）
src = patch(
    src,
    'Function RunMainBinary\n  nsis_tauri_utils::RunAsUser "$INSTDIR\\${MAINBINARYNAME}.exe" ""\nFunctionEnd',
    'Function RunMainBinary\n  ; 离线适配：以当前用户权限启动刚安装的程序（等价于 RunAsUser 的空参数形态）\n  Exec \'"$INSTDIR\\${MAINBINARYNAME}.exe"\'\nFunctionEnd',
    "installer.nsi: RunMainBinary",
)

# 3) .onInit 降级检查：SemverCompare → WordFunc ${VersionCompare} 原生映射
SEMVER_NATIVE = (
    "{I}; 离线适配：nsis_tauri_utils 不可用，改用 NSIS 内置 WordFunc ${{VersionCompare}}\n"
    "{I}; （0=相等 1=前者新 2=后者新），映射到模板期望的 -1/0/1 语义\n"
    "{I}${{If}} $ExistingVersion == \"\"\n"
    "{I}{I}StrCpy $VersionCompareResult 1\n"
    "{I}${{Else}}\n"
    "{I}{I}${{VersionCompare}} \"${{VERSION}}\" $ExistingVersion $R0\n"
    "{I}{I}${{If}} $R0 = 2\n"
    "{I}{I}{I}StrCpy $VersionCompareResult -1\n"
    "{I}{I}${{ElseIf}} $R0 = 0\n"
    "{I}{I}{I}StrCpy $VersionCompareResult 0\n"
    "{I}{I}${{Else}}\n"
    "{I}{I}{I}StrCpy $VersionCompareResult 1\n"
    "{I}{I}${{EndIf}}\n"
    "{I}${{EndIf}}"
)
src = patch_re(
    src,
    r'^([ \t]*)nsis_tauri_utils::SemverCompare "\$\{VERSION\}" \$ExistingVersion\n[ \t]*Pop \$VersionCompareResult',
    lambda m: SEMVER_NATIVE.format(I=m.group(1)),
    "installer.nsi: SemverCompare",
    1,
)

# 4) .onInstSuccess /R 启动：RunAsUser(带参数) → 条件 Exec
src = patch(
    src,
    '      nsis_tauri_utils::RunAsUser "$INSTDIR\\${MAINBINARYNAME}.exe" "$LaunchArgs"',
    '      ; 离线适配：带 /ARGS 载荷以当前用户权限启动\n'
    '      ${If} $LaunchArgs != ""\n'
    '        Exec \'"$INSTDIR\\${MAINBINARYNAME}.exe" "$LaunchArgs"\'\n'
    '      ${Else}\n'
    '        Exec \'"$INSTDIR\\${MAINBINARYNAME}.exe"\'\n'
    '      ${EndIf}',
    "installer.nsi: onInstSuccess RunAsUser",
)

# 5) 路径 define 加 !ifndef 守卫（build.ps1 用 -D 覆盖为绝对路径）
for name, default in [
    ("LICENSE", r"..\..\LICENSE"),
    ("INSTALLERICON", r"..\..\crates\costreview-app\src-tauri\icons\icon.ico"),
    ("MAINBINARYSRCPATH", r"..\..\target\release\costreview-app.exe"),
]:
    src = patch(
        src,
        f'!define {name} "{default}"',
        f"!ifndef {name}\n!define {name} \"{default}\"\n!endif",
        f"installer.nsi: guard {name}",
    )
# OUTFILE：守卫 + 文件名对齐 tauri-bundler 的 {product}_{version}_{arch}-setup.exe
src = patch(
    src,
    '!define OUTFILE "..\\..\\target\\release\\bundle\\nsis\\x64\\成本预算复算_0.1.0_setup-x64.exe"',
    '!ifndef OUTFILE\n'
    '!define OUTFILE "..\\..\\target\\release\\bundle\\nsis\\x64\\成本预算复算_0.1.0_x64-setup.exe"\n'
    '!endif',
    "installer.nsi: guard OUTFILE",
)

# 6) WebView2Loader.dll：Tauri v2 主程序需同目录携带（bundler 经 binaries 上下文拷贝；
#    本构建 binaries 为空，显式声明；build.ps1 以 -DWEBVIEW2LOADERPATH 覆盖）。
src = patch(
    src,
    "  ; Copy external binaries\n\n  ; Create file associations",
    "  ; Copy external binaries\n"
    "\n"
    "  ; 离线适配：Tauri v2 要求 WebView2Loader.dll 与主程序同目录\n"
    "  ; （tauri-bundler 经 binaries 上下文拷贝；本构建 binaries 为空，在此显式声明），\n"
    "  ; build.ps1 以 -DWEBVIEW2LOADERPATH 覆盖路径。\n"
    '  !ifndef WEBVIEW2LOADERPATH\n'
    '  !define WEBVIEW2LOADERPATH "..\\..\\target\\release\\WebView2Loader.dll"\n'
    '  !endif\n'
    '  File "/oname=WebView2Loader.dll" "${WEBVIEW2LOADERPATH}"\n'
    "\n"
    "  ; Create file associations",
    "installer.nsi: WebView2Loader.dll",
)

# 7) 卸载段：随主程序清理 WebView2Loader.dll（应用二进制，非用户数据；
#    data/ 与 cost-inbox/ 按模板设计保留——台账审计数据不随卸载删除）。
src = patch(
    src,
    "  ; Delete external binaries\n\n  ; Delete app associations",
    "  ; Delete external binaries\n"
    "\n"
    "  ; 离线适配：WebView2Loader.dll 随主程序一并清理（应用二进制，非用户数据）\n"
    '  Delete "$INSTDIR\\WebView2Loader.dll"\n'
    "\n"
    "  ; Delete app associations",
    "installer.nsi: uninstall WebView2Loader.dll",
)

# ---------------------------------------------------------------- includes（平铺）
include_names = [
    "console.nsh",
    "context.nsh",
    "dpi.nsh",
    "FileAssociation.nsh",
    "process.nsh",
    "shell.nsh",
    "shortcuts.nsh",
    "utils.nsh",
    "webview2.nsh",
]
placed: dict[str, str] = {}
for name in include_names:
    placed[name] = (BUNDLER / "includes" / name).read_text(encoding="utf-8")

# process.nsh：StrReplace ×4 → StrCpy（语言文件已内嵌产品名）
placed["process.nsh"] = patch_re(
    placed["process.nsh"],
    r'^([ \t]*)nsis_tauri_utils::StrReplace "\$\((\w+)\)" "\{\{product_name\}\}" "\$\{productName\}"\n[ \t]*Pop (\$\w+)',
    lambda m: f'{m.group(1)}StrCpy {m.group(3)} "$({m.group(2)})" ; 离线适配：语言文件已内嵌产品名',
    "process.nsh: StrReplace",
    4,
)

# webview2.nsh：空安装模式 + 未检测到 WebView2 → 明确报错中止
placed["webview2.nsh"] = patch(
    placed["webview2.nsh"],
    '          Abort "$(webview2AbortError)"\n        ${EndIf}\n      !endif',
    '          Abort "$(webview2AbortError)"\n        ${EndIf}\n'
    "      !else\n"
    "        ; 离线适配：内嵌 WebView2 引导程序需要微软 CDN（内网构建不可达），\n"
    "        ; 故未检测到运行时说明原因并中止，而非静默产出无法渲染的程序。\n"
    "        ; 前置依赖见 docs/install.md。\n"
    "        ${If} ${Silent}\n"
    '          !insertmacro WriteErrorToConsole "$(webview2MissingAbort)"\n'
    "        ${Else}\n"
    '          MessageBox MB_ICONSTOP|MB_OK "$(webview2MissingAbort)"\n'
    "        ${EndIf}\n"
    "        Abort\n"
    "      !endif",
    "webview2.nsh: empty-mode abort",
)

# pages/reinstall.nsh：SemverCompare ×1 → 原生映射
placed["pages\\reinstall.nsh"] = patch_re(
    (BUNDLER / "includes" / "pages" / "reinstall.nsh").read_text(encoding="utf-8"),
    r'^([ \t]*)nsis_tauri_utils::SemverCompare "\$\{VERSION\}" \$ExistingVersion\n[ \t]*Pop \$VersionCompareResult',
    lambda m: SEMVER_NATIVE.format(I=m.group(1)),
    "reinstall.nsh: SemverCompare",
    1,
)
placed["pages\\uninstall-confirm.nsh"] = (
    BUNDLER / "includes" / "pages" / "uninstall-confirm.nsh"
).read_text(encoding="utf-8")

# ---------------------------------------------------------------- languages
lang_extra = {
    "SimpChinese.nsh": (
        f'\nLangString webview2MissingAbort ${{LANG_SIMPCHINESE}} '
        '"未检测到 Microsoft Edge WebView2 Runtime。本程序界面依赖 WebView2 渲染，'
        '请先安装 WebView2（Windows 10/11 通常已随 Edge 预装；离线机器请联系信息科获取运行时安装包）'
        '后再运行本安装程序。"\n'
    ),
    "English.nsh": (
        "\nLangString webview2MissingAbort ${LANG_ENGLISH} "
        '"Microsoft Edge WebView2 Runtime was not detected. This application requires '
        "WebView2 to render its interface. Please install WebView2 (bundled with Edge on "
        'Windows 10/11) and run this installer again."\n'
    ),
}
for name, extra in lang_extra.items():
    text = (BUNDLER / "languages" / name).read_text(encoding="utf-8")
    n = text.count("{{product_name}}")
    if n == 0:
        failures.append(f"languages/{name}: 无 {{{{product_name}}}} 占位符（预期 ≥1）")
    text = text.replace("{{product_name}}", PRODUCT_NAME)
    print(f"  languages/{name}: 内嵌产品名 {n} 处")
    placed[f"languages\\{name}"] = text + extra

# ---------------------------------------------------------------- 落盘
if failures:
    print("\n!! 补丁失败：")
    for f in failures:
        print("  -", f)
    raise SystemExit(1)

write_bom(OUT / "installer.nsi", src)
for rel, text in placed.items():
    write_bom(OUT / rel, text)
shutil.copyfile(BUILD / "context.json", OUT / "render_context.json")
print("\n补丁全部应用，文件已落盘。")