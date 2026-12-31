---
name: runany-ext
version: 1.0.0
description: 为 RunAny_RS（纯 Rust + GPUI 的 Windows 快捷启动多列菜单，D:\WorkBuddy\2026-11-21-13-36-46\RunAny_RS）创建、修改、调试扩展（新式 `runany.*` JS API 与 GPUI 结果卡片 UI）。当用户说「给 RunAny_RS 写个扩展」「加个扩展」「做个 RunAny 扩展」「改下这个扩展」「扩展 API / 扩展 UI / 扩展中心」「把这段功能做成快捷键扩展」时使用。产出可直接安装的扩展文件夹（manifest.json + main.js + README.md），必要时跑测试或重新编译。
---

# RunAny_RS 扩展开发 Skill

RunAny_RS 的扩展就是一个文件夹（`extensions/<id>/`）：`manifest.json` 必填，可带 `main.js`、`README.md`、图标。菜单项动作类型选「扩展动作」即可在菜单里调用扩展。

## 何时用哪种实现

| 需求 | 方案 |
|---|---|
| 拼网址、启动程序、发按键、纯文本模板 | **无代码 JSON 动作**：`manifest.actions`，不写代码、无权限确认 |
| 任何需要计算、判断、调接口、读写文件、弹卡片 UI 的需求 | **内嵌 JS 脚本**（默认首选）：`script.runtime: "js"`，QuickJS 引擎，用户无需装任何解释器 |
| 用户明确指定 Python/Node/PowerShell 等外部脚本 | `script.command`（一般不用） |

## 标准工作流

1. **读需求**：确定触发场景（是否要 `requires` / `regex` 收窄选中文字）、需要哪些权限、结果怎么呈现（卡片 UI / 复制 / 粘贴 / 气泡）。
2. **写文件**：在 `D:\WorkBuddy\2026-11-21-13-36-46\RunAny_RS\extensions\<id>\`（或用户指定目录）写：
   - `manifest.json`（严格 JSON，无注释无尾逗号，`api: 1`）
   - `main.js`（`script: { "runtime": "js", "main": "main.js", "timeout_ms": 8000 }`）
   - `README.md`（一句话用途 + 权限说明 + 演示点）
3. **校验**：确认 `id` 只含小写英文/数字/`-`/`_`/`.`，且与文件夹名一致；`permissions` 只列真正用到的；支持顶层 `await` / Promise（没有 `setTimeout` / `setInterval`，延时用 `await sleep(ms)`），没有 `import` / `require` / 全局 `fetch`（要用 `await runany.fetch`）。
4. **安装 / 启用**：设置 → 扩展中心 → 从文件夹安装（或 `RunAny_RS.exe --install-ext <文件夹>`），点启用（有权限会弹确认），再到菜单项编辑器把动作类型选为「扩展动作」。热重载：列表每次渲染重读盘，改完 `manifest.json` 回设置页即生效。
5. **需要动 Rust 代码时**（改 API/卡片/权限）：在项目目录跑 `cargo check`，再 `cargo test --release -j 1`；日常编译用 `cargo build --release -j 1`（快），只有正式发 Release 包才用 `cargo build --profile dist -j 1`。版本号写 `Cargo.toml`，push 到 GitHub 和发 GitHub Release 包都只在用户明确要求时执行；不用 UPX，zip 只含 exe+Everything64.dll 且外层套 `RunAny_RS/`；`gh` 不可用、本机 `git` 不在 PATH。

## 核心约束（写 JS 必看）

- **异步执行（支持 `await`）**：代码包在 `async` 函数里运行，可以直接 `return`，也可以用顶层 `await`；`runany.fetch` / `fetchAll` / `runAsync`、`dialog.openFile/openFolder/saveFile`、`runany.sleepAsync` / `runany.wait` 和全局 `sleep(ms)` 返回 Promise，**必须 `await`**；同步版 `fetchSync` / `dialog.*Sync` / `runany.run` / `runany.sleep`（等价全局 `sleepSync(ms)`）仍保留但阻塞界面。没有 `setTimeout` / `setInterval`，延时用 `await sleep(ms)`。等待文件对话框不计入 `timeout_ms`（最多 30 分钟），每次 `await` 完成后重新计时。
- **返回值**：字符串 → `result`（按 `after` 处理）；对象 `{ok, result, message, clipboard, error}` → 同外部脚本协议；不返回 → 只看宿主调用；抛异常 → 自动失败提示。
- **`showUI(doc)` 优先，且支持实时刷新**：只要调了 `runany.showUI / showText / showImage`，结果就弹 GPUI 卡片，不走气泡（`message` 不会作为气泡再弹）。脚本运行中多次调 `runany.showUI(doc)` 会**立即刷新**同一张卡片（可先画 loading 占位再 `await` 增量更新）；也可用 `runany.patchUI(id, patch)` 按块 id 局部更新（`id` 为 `"__root"` 或空串更新根文档；必须先 `showUI`；普通字段覆盖、`appendChildren` 追加 `children`、`replace` 整体替换、`remove: true` 删除；找不到 id 抛错；文档 ≤512 KB）。卡片关闭后本轮迟到的 `showUI/patchUI` 和最终结果会被忽略；运行中刷新不抢焦点。
- **提示可做卡片内 toast**：卡片打开期间 `runany.notify(message, {tone})` / `runany.toast` 以卡片右上角浮层 toast 显示（约 1.8 秒，不挤占正文；`tone` 为 `danger`/`error`/`red` 时前缀 `⚠ `），无卡片时仍作为气泡提示。
- **交互 = 事件回传重跑**：按钮/列表项/控件 `onChange` / 输入框 `onSubmit` 的 action 若不在 `doc.actions` 里（或 `{kind:"event"}`），卡片把 `{action, values, state}` 塞进 `runany.ui.event` 重新执行脚本——`state` 来自文档顶层 `state` 字段（任意 JSON，缺省 `null`），适合在多次交互间保存数据；`runany.ui.values` 仍等于 `event.values`。脚本读 `runany.ui.event` 再调 `showUI(新文档)` 就刷新同一张卡片（仍存在的输入控件值会保留；但新文档同一 id 的 `value` 若与上一版不同，会按新 `value` 重置输入框）。原生动作 `copy / paste / openUrl / openPath / close / set / pin / speak / audioUrl` 直接由卡片执行，不回传；按钮还可直接写 `copy` / `speak` / `audioUrl` 字段（优先于 `action`，不传脚本）。卡片支持标题栏拖动、四边四角缩放（`window.resize: "fixed"` 可固定尺寸）、图钉（只控制失焦不关闭，不持久化）、`window.alwaysOnTop`（显示期间始终置顶）、`window.rememberPosition`（只记位置/尺寸）、`window.closeOnBlur`（运行中失焦也会关闭）；缩放时默认内容自适应重排（`window.responsive: true`），也可设 `responsive: false` 固定内容宽度并显示可拖拽的水平/垂直滚动条（`window.scrollbars`）。新文档字段/块：顶层 `header`（固定不滚动的单块区域，常放 `col`）、`state`、`group`（可折叠分组卡片，带状态圆点）、`text.weight`、`button.tooltip`/内置 SVG 图标（`copy`/`speak`/`volume2`/`x`/`settings`/`trash`/`chevron-down`/`chevron-right`/`plus`/`refresh`/`play`/`pin`/`check` 等）/空 label 的 28×28 图标按钮、`input.onSubmit`/`variant:"ghost"`/`size:"lg"`/`fontSize`、`select.compact`、`actions` 的 `speak`/`audioUrl` 等（详见 `references/ui-blocks.md`）。
- **自动抓选区**：脚本扩展默认在快捷键 / 悬浮按钮 / 快捷菜单 / 快捷搜索触发前自动抓当前选中文字交给 `runany.input.text`；不需要划词的纯工具型扩展在 manifest 写 `"grabSelection": false` 关闭（避免白发一次 Ctrl+C）。需要选区门禁仍在 `requires` 里写 `text` 等条件；不写 `requires` 时文本为空也能打开卡片让用户手动输入。
- **权限真实检查**：没在 `manifest.permissions` 声明的 API 会抛错。可选权限：`network, files, clipboard, run, shell, dialog, audio, extensions, system`。
- **不要写 `min_version`**（除非用户明确要求）。
- 数据/缓存写在 `runany.dataDir` / `runany.cacheDir`；`fs.remove` / `fs.rename` 只允许操作扩展自己目录里的文件。

## 速查

完整资料在 references 目录（用前先 Read）：

- `references/manifest.md`：manifest 全字段、`grabSelection` 与选区抓取、params / options（secret、path、detect，独立「扩展选项」窗口即时保存）、requires / regex 门禁、after 结果管道、权限表、安装与发布。
- `references/js-api.md`：`runany.*` 完整 API（上下文、实时卡片 `showUI/patchUI`、提示 toast、剪贴板、对话框、文件、压缩包、音频、加密/编码、网络、进程、存储、扩展互调、系统信息）。
- `references/ui-blocks.md`：结果卡片文档模型（顶层字段/`header`/`state`、全部块类型含 `group`、控件、动作、实时刷新与 `patchUI`、窗口行为、设计建议、可运行示例）。
- `examples/`：三个可直接复制的示例（`text-stats` 原生按钮卡片、`text-case` 交互回传、`file-inspector` 对话框+表格）。

一个最小可用的交互卡片骨架：

```js
const ev = runany.ui.event; // 首次 null；点按钮后 { action, values, state }
if (ev && ev.action === "go") {
  const out = (ev.values.q || "").trim();
  runany.showUI({
    title: "结果", icon: "✅", accent: "green", width: 420,
    blocks: [
      { type: "code", text: out },
      { type: "buttons", items: [{ label: "复制", action: "copy", variant: "primary" }, { label: "关闭", action: "close", variant: "default" }] }
    ],
    actions: { copy: { kind: "copy", text: out }, close: { kind: "close" } }
  });
  return;
}
runany.showUI({
  title: "输入", icon: "✏️", width: 420,
  blocks: [
    { type: "input", id: "q", label: "内容", value: runany.input.text || "", placeholder: "输入内容" },
    { type: "buttons", items: [{ label: "确定", action: "go", variant: "primary" }, { label: "关闭", action: "close", variant: "default" }] }
  ],
  actions: { close: { kind: "close" } }
});
```

## 交付要求

- 给出完整文件（每个文件先写一行「文件：`extensions/<id>/<文件名>`」再给代码块），不要用 `...` 省略。
- 结尾给 3–5 步安装使用说明：保存 → 扩展中心「从文件夹安装」/ `--install-ext` → 启用（确认权限）→ 菜单项编辑器选「扩展动作」→ 需要配置时在扩展中心点「选项」打开独立窗口填写（修改即时保存）。
- 相关项目文档：`docs/extensions.md`、`docs/extensions-ai-prompt.md`（程序内「复制 AI 提示词」用的同一份）；新建模板见 `extensions::create_template`。