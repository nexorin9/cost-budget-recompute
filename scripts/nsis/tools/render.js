// task 46：用 handlebars 渲染 tauri-bundler 2.11.1 的 installer.nsi 模板（离线适配用）。
// 用法：node render.js <模板路径> <context.json> <输出路径>
const fs = require("fs");
const Handlebars = require("handlebars");

// 模板里用到的自定义 helper（与 tauri-bundler mod.rs 注册的同名同义）：
// no-escape：原样输出（路径含反斜杠，不做 HTML 转义）
Handlebars.registerHelper("no-escape", (v) => (v == null ? "" : String(v)));
// association-description：文件关联描述（本项目无关联，注册为空实现以防解析期引用）
Handlebars.registerHelper("association-description", () => "");

const [, , tplPath, ctxPath, outPath] = process.argv;
const tpl = fs.readFileSync(tplPath, "utf8");
const ctx = JSON.parse(fs.readFileSync(ctxPath, "utf8"));
const template = Handlebars.compile(tpl, { noEscape: true });
fs.writeFileSync(outPath, template(ctx), "utf8");
console.log("rendered:", outPath, fs.statSync(outPath).size, "bytes");