# 结果卡片 UI 文档模型（`runany.showUI(doc)`）

`doc` 是 JSON 对象，用声明式块拼出 GPUI 原生卡片（跟随软件明暗主题、圆角、可滚动、自动测高与防出屏）。`showText` / `showImage` / `after: "preview-result"` 都基于同一套模型。

## 顶层字段（都可省略）

```json
{
  "title": "卡片标题",
  "subtitle": "副标题",
  "icon": "✨",
  "accent": "blue",
  "width": 440,
  "maxHeight": 560,
  "position": "cursor",
  "footer": "底部小字",
  "window": {
    "movable": true,
    "resize": "resizable",
    "responsive": true,
    "contentWidth": 440,
    "contentAlign": "start",
    "minContentWidth": 260,
    "scrollbars": "both",
    "rememberPosition": false,
    "closeOnBlur": true,
    "alwaysOnTop": false,
    "showPin": true,
    "showCopy": false,
    "minWidth": 300,
    "minHeight": 180
  },
  "showHeader": true,
  "blocks": [ ... ],
  "actions": { ... }
}
```

| 字段 | 取值 | 说明 |
|---|---|---|
| `title` | 字符串 | 空则用扩展名 |
| `subtitle` | 字符串 | 标题下小灰字 |
| `icon` | emoji / 字符 | 左侧 32×32 圆角图标块，颜色跟 `accent`；不写时用淡色 `✦` |
| `accent` | `blue`(默认) `green` `amber` `red` `purple` `pink` `gray` | 图标、标题栏底色与强调色 |
| `width` | 260~900，默认 400 | 初始卡片宽度（也可写到 `window.width`） |
| `maxHeight` | 120~1000，默认 600 | 初始高度上限，超出则 body 内部滚动（也可写到 `window.maxHeight`） |
| `position` | `cursor`(默认) / `center` | 首次出现的位置：贴鼠标（右下，放不下自动翻到左/上并夹在屏内）或屏幕居中 |
| `footer` | 字符串 | 底部灰色小字 |
| `showHeader` | bool，默认 `true` | `false` 时隐藏标题栏，只保留右上角的最小拖拽/置顶/关闭条 |

### 窗口行为 `window`（也兼容顶层写 `closeOnBlur` / `width` / `maxHeight`）

| 选项 | 默认 | 说明 |
|---|---|---|
| `movable` | `true` | 可按住标题栏拖动窗口（无边框 PopUp 手动拖窗） |
| `resize` | `"resizable"` | `"resizable"`：可拖窗口四边与四角调整大小；`"fixed"`：固定尺寸，隐藏缩放手柄且禁止缩放（`rememberPosition` 不会恢复旧尺寸）。也兼容旧写法 `resizable: true/false`、`fixedSize: true` |
| `responsive` | `true` | 窗口缩放时内容是否跟随宽度自适应重排（`grid`/`cards` 自动重排列数、`image` 跟随宽度）。`false` 时按 `contentWidth` 固定内容宽度，窗口变窄就出水平滚动条（也支持 `window.contentMode: "fixed"`） |
| `contentWidth` | 文档 `width` | `responsive: false` 时的固定内容宽度（逻辑像素，160~2000） |
| `contentAlign` | `"start"` | `responsive: false` 且窗口比内容宽时，固定内容在窗口中的对齐：`start` / `center` / `end` |
| `minContentWidth` | `260` | `responsive: true` 时内容允许压缩到的最小宽度；窗口再窄就出水平滚动条 |
| `scrollbars` | `"both"` | 水平/垂直滚动条：`"both"` / `"x"` / `"y"` / `"none"`，或布尔值；内容没溢出对应方向时自动隐藏（也兼容 `window.scroll`、`scrollX`、`scrollY`） |
| `rememberPosition` | `false` | 把窗口位置、尺寸和置顶状态存到扩展数据目录的 `window-state.json`，下次打开恢复（屏幕外/过小会自动回退到默认定位；固定尺寸窗口不恢复旧尺寸） |
| `closeOnBlur` | `true` | 失焦自动收起；点标题栏的 📌 置顶后忽略失焦收起，再点取消 |
| `alwaysOnTop` | `false` | 首次打开即置顶；用户点 📌 后以用户操作为准 |
| `showPin` | `true` | 显示标题栏 📌 置顶按钮（置顶时高亮） |
| `showCopy` | `false` | 显示标题栏 ⧉ 复制按钮：把标题、正文各块的文字拼成纯文本复制到剪贴板 |
| `minWidth` / `minHeight` | `300` / `180` | 用户拖拽缩放时的最小逻辑尺寸 |
| `width` / `maxHeight` | — | 与顶层同名（优先读顶层） |

其他行为：
- 标题栏（含图标与标题区域）可拖动；标题栏按钮不触发拖动。
- 窗口四边/四角有透明拖拽手柄（`resize: "fixed"` / `resizable: false` 时隐藏，窗口尺寸固定不可拖拽）。
- 窗口缩放后：`responsive: true`（默认）内容宽度跟随窗口重新排版；`responsive: false` 时内容保持 `contentWidth`，窗口放不下会出现可拖拽的半透明水平/垂直滚动条（悬停/拖拽变强调色）。
- 拖拽或缩放结束后如果 `rememberPosition: true`，会写盘保存几何与置顶状态。
- 标题栏右侧：`showCopy` 开启时 `⧉` 复制，`showPin` 开启时 `📌` 置顶，最后是 `✕` 关闭；`Esc` 随时关闭。
- 扩展脚本再次调用 `showUI` 刷新已有卡片时，如果用户没有手动缩放/移动过，会按新文档重新测高；用户调整过尺寸/位置后保留当前窗口几何。

## 块类型 `blocks[]`（纵向排列，块间距 10px，左右内边距 16px）

| `type` | 字段 | 渲染 |
|---|---|---|
| `heading` | `text`, `level`: 1/2/3（默认 2） | 18 / 15 / 13.5 px 半粗标题 |
| `text` | `text`, `tone`?, `size`?, `mono`? | 段落（支持 `\n`）；`tone`: `muted`/`secondary`/`faint`/`accent`/`success`/`warn`/`warning`/`danger`/`error`/`purple`/`info`（默认主文字色）；`size` 默认 12.5 |
| `markdown` | `text` | `#`/`##`/`###` 标题、`- `/`* ` 列表圆点、`> ` 引用（左侧强调条）、```代码块、`---`/`***` 分隔线；行内 `**粗体**`、`*斜体*`、`` `代码` ``、`[文字](地址)`（只显示文字并用强调色） |
| `code` | `text`, `lang`? / `language`? | 圆角代码块：顶部工具条显示语言标签（无则 `CODE`），右侧自带「复制」按钮；等宽（Consolas）按行渲染 |
| `kv` | `items: [{label, value}]` 或 `pairs: {键: 值}` | 圆角描边卡片内的键值行（label 灰、value 右对齐加粗，行间细分隔线） |
| `list` | `items: [{ title, subtitle?, description?, icon?, trailing?, badge?, tone?, action?, selected?, disabled? }]` | 圆角列表项；`icon` 显示 28×28 强调色图标块；`subtitle`/`description` 为副标题；`badge` 是标题后的胶囊；`trailing` 是右侧灰字；`selected: true` 高亮强调色；`disabled: true` 半透明禁用；有 `action` 可点击（hover 高亮并出现 `›`） |
| `buttons` | `items: [按钮]`, `gap`?, `align`?(`start` 默认/`center`/`end`/`between`) | 流式按钮排（自动换行） |
| `button` | 同按钮字段 | 单个按钮 |
| `badges` | `items: ["文本", { text, tone? }]` | 胶囊标签（按 tone 着色浅底 + 同色描边 + 同色文字） |
| `progress` | `value`（0~1 或 0~100，>1 视为百分比）, `label`?, `tone`?, `showValue`? | 圆角进度条；右侧显示百分比（`showValue:false` 可隐藏），`tone` 可改颜色 |
| `alert` / `callout` | `tone`?（`info` 默认 / `success` / `warn` / `danger`）, `title`?, `text` / `message`?, `icon`? | 带圆形图标和淡色描边的提示条（类似 mioclip 的 info / success / warning / danger 提示） |
| `stats` / `stat` | `items: [{ value, label?, hint?, icon?, tone? }]` 或单条 `{ value, label?, hint?, icon?, tone? }` | 指标卡片网格（自动换行，每个约 112 宽起），大号数值 + 标签 + 可选提示 |
| `grid` / `cards` | `items: [{ title?, label?, text? / description?, icon?, badge?, tone?, action? }]`, `columns`?（默认 2，1~6）, `gap`?, `minCardWidth`?（默认 120） | 等宽卡片网格；有 `action` 可点击；`icon` 着色图标块 + 标题 + 可选徽章 + 描述文字。`window.responsive` 开启时列数按可用宽度自动减少（不会挤成一条），卡片宽度随窗口拉伸；固定内容模式下保持 `columns` |
| `image` | `src`, `caption`?, `height`?, `fit`?（`contain` 默认 / `cover`） | 圆角图片；不写 `height` 按图片比例算（60~420 且不超过 maxHeight-120）；加载失败显示灰字提示 |
| `table` | `headers?: [..]`, `rows: [[..], ..]` | 圆角描边表格，表头灰底，行间细分隔线；单元格转字符串；等宽列（flex_1） |
| `divider` | `label`? | 1px 分隔线；带 `label` 时显示为「—— 文字 ——」分隔条 |
| `spacer` | `height`?（默认 8）, `flex`? | 空白；`flex: true` 时占据剩余纵向空间 |
| `row` | `children: [块…]`, `gap`?（8）, `align`?（`start`/`center` 默认/`end`/`stretch`）, `justify`?（`start`/`center`/`end`/`between`/`around`）, `wrap`? | 横向排列；子块默认等宽（flex_1），子块可写 `"width": 120` 固定宽度或 `"flex": false` 不伸缩 |
| `col` | `children: [块…]`, `gap`?（8）, `padding`? / `pad`?, `tone`?, `radius`? | 纵向排列子块；可加内边距/淡色背景 |
| `box` | `title`?, `subtitle`?, `children: [块…]`, `gap`?（8）, `padding`?（10）, `tone`?, `radius`?（10）, `divider`? | 圆角背景分组卡片（表面色 + 描边 + 内边距），可选小标题/副标题/标题下分隔线；`tone` 带淡色底与同色描边 |

### 按钮字段

```json
{ "label": "复制", "action": "copy", "variant": "primary", "size": "md", "full": false, "icon": "📋", "disabled": false }
```

- `action` 为空、`disabled: true` 或卡片正在等待脚本回传（`busy`）时按钮半透明禁用。
- `variant`：
  - `"primary"`（默认/空）：实心强调色
  - `"default"` / `"secondary"`：表面色描边
  - `"soft"`：淡强调色底 + 强调色字
  - `"outline"`：透明底 + 强调色描边
  - `"ghost"` / `"link"`：无边框文字按钮
  - `"danger"`：淡红底 + 红描边红字
  - `"success"` / `"warning"`：对应色调的淡底 + 描边 + 文字
- `size`：`"sm"`（10/4，11.5px）/ 默认 `"md"`（13/6，12.5px）/ `"lg"`（17/8，13.5px）。
- `full: true` 让按钮占满整行（适合主操作或纵向卡片底部）。
- `icon` 是可选的 emoji/字符，会和 label 用空格拼在一起。

## 交互控件（需要 `id`）

| `type` | 字段 | 说明 |
|---|---|---|
| `input` | `id`, `label`?, `value`?, `placeholder`?, `onChange`? | 单行输入框（复用软件自带 TextInput）。用户在框里输入会实时写进内部 `values[id]`（点击任意按钮时同步）；不写 `value` 则初始为空 |
| `toggle` | `id`, `label`, `description`? / `hint`?, `value`?（bool，默认 false）, `disabled`?, `onChange`? | 开关行（左标题+描述，右滑动开关）；点击后 `values[id]` 变 `"true"`/`"false"`，若写了 `onChange` 则立刻触发该 action |
| `select` | `id`, `label`?, `value`?, `options: ["a" | {value,label,icon?}]`, `onChange`? | 胶囊分段选择（分段选中为强调色实心）；点击选中后 `values[id]` 更新，若写了 `onChange` 立刻触发 |
| `tabs` | `id`, `label`?, `value`?, `options: ["a" | {value,label,icon?}]`, `variant`?（`segmented` 默认 / `underline`）, `onChange`? | 标签页切换；比 `select` 更宽，适合内容分类/视图切换；行为与 `select` 相同 |

- 控件可以嵌套在 `row` / `col` / `box` / `grid` 的 `children` 里（初始化/取值都会递归收集）。
- `input` 的 placeholder 只在第一次建控件时取（按 id 在 doc 里深度查找）。
- 文档刷新时：仍然存在的 `input` 控件保留已输入的值（`toggle` / `select` / `tabs` 的当前值也保留），新 `id` 用文档里的 `value` 初始化，消失的 `id` 会被清理。

## 动作 `actions`

`actions` 是对象：`{ "动作id": { ...动作描述 } }`。按钮 / 列表项 / 控件的 `action`（或 `onChange`）填的就是这个键。

### 原生动作（卡片直接执行，不重跑脚本）

```json
{
  "my-copy": { "kind": "copy",   "text": "{{q}} 的统计结果：{{count}}" },
  "my-paste":{ "kind": "paste",  "text": "{{q}}" },
  "open":    { "kind": "openUrl", "url": "https://www.bing.com/search?q={{q}}" },
  "show":    { "kind": "openPath", "path": "{{file}}", "reveal": false },
  "close":   { "kind": "close" },
  "fill":    { "kind": "set", "id": "q", "value": "新内容" },
  "pin":     { "kind": "pin" }
}
```

- `copy`：`{{id}}` / `{{values.id}}` 插值后写剪贴板，卡片顶部闪一下「已复制」。
- `paste`：插值后**关闭卡片**，140ms 后把文字粘贴到前台窗口。
- `openUrl`：打开网址（不关闭卡片）。
- `openPath`：`reveal: true` 在资源管理器选中；否则文件夹打开文件夹、文件用默认程序打开；失败顶部闪错误。
- `close`：关闭卡片。
- `set`：把 `values[id]` 设为插值后的 `value`（只改内部值，不触发 action）。
- `pin`：切换窗口置顶（同点标题栏 📌）。
- 插值语法：`{{控件id}}` 或 `{{values.控件id}}`，找不到的占位符原样保留。

### 事件回传（重跑脚本刷新卡片）

`actions` 里**没写**的动作 id（或写了 `{ "kind": "event" }`）会启动一个后台任务重新执行扩展脚本：

- 新上下文里的 `runany.ui.event = { action: "<动作id>", values: { 控件id: 当前值, ... } }`，`runany.ui.values` 同 `values`。
- 脚本再次调用 `runany.showUI(新文档)` 时复用同一张卡片窗口刷新内容（窗口尺寸按新文档重算）。
- 等待期间卡片 `busy = true`：按钮禁用、标题栏右侧显示 `…`；脚本结束（即使没有调 `showUI`）后恢复。
- 回传时可用的 `runany.input` / `params` / `options` 与首次运行相同；卡片被关闭后事件不会再触发。
- 脚本抛错 / `ok:false` 会走正常的失败气泡提示。

## 设计建议

- 宽度 400~480 最舒服；有表格或多列对比时 560~700。
- 每个卡片给一个主按钮（`variant: "primary"`）+ 至多两个次按钮；关闭按钮用 `close` 原生动作。
- 结果值优先用 `stats` / `kv` / `badges` / `list` / `table`，不要全塞进 `markdown`；长文本用 `markdown`；代码/JSON 用 `code`（自带复制按钮）。
- 提醒/风险/成功状态用 `alert`；多入口用 `grid` 卡片或可点击 `list`；视图切换用 `tabs`。
- `icon` 用 emoji（✨ 📊 🌐 🔐 📁 ✏️ 🧮 🖼 ✅ ⚠️），比 `text:` 字标更灵动。
- 需要一直参考的卡片（翻译、清单、备忘）用 `window: { alwaysOnTop: true, showPin: true, resizable: true, rememberPosition: true }`，用户可置顶/缩放并记住位置。
- `closeOnBlur: false` 用于需要一直看着的参考卡片；默认失焦即收更适合快操作。
- 图片提前用 `height` 限高，避免长图把按钮挤到滚动区下面。

## 可运行示例

### 1) 带输入 + 按钮回传的换算器

```js
const ev = runany.ui.event;
if (!ev) {
  runany.showUI({
    title: "汇率换算", icon: "🧮", accent: "blue", width: 400,
    blocks: [
      { type: "input", id: "amount", label: "美元金额", value: runany.input.text || "100", placeholder: "输入数字" },
      { type: "buttons", items: [
        { label: "换算", action: "convert", variant: "primary" },
        { label: "关闭", action: "close", variant: "default" }
      ]}
    ],
    actions: { close: { kind: "close" } }
  });
  return;
}
if (ev.action === "convert") {
  const n = Number(ev.values.amount);
  const ok = !isNaN(n) && ev.values.amount !== "";
  const out = ok ? (n * 7.2).toFixed(2) : "";
  runany.showUI({
    title: "汇率换算", icon: "🧮", accent: "blue", width: 400,
    blocks: [
      { type: "badges", items: [{ text: "按 1 : 7.2 估算", tone: "accent" }] },
      ok
        ? { type: "heading", text: ev.values.amount + " 美元 ≈ " + out + " 人民币", level: 2 }
        : { type: "alert", tone: "danger", title: "输入无效", text: "请输入有效数字" },
      { type: "buttons", items: [
        { label: "复制结果", action: "copy", variant: "primary", disabled: !ok },
        { label: "重新输入", action: "back", variant: "default" },
        { label: "关闭", action: "close", variant: "default" }
      ]}
    ],
    actions: {
      copy: { kind: "copy", text: out + " 元" },
      close: { kind: "close" }
    }
  });
  return;
}
if (ev.action === "back") {
  runany.showUI({
    title: "汇率换算", icon: "🧮", accent: "blue", width: 400,
    blocks: [
      { type: "input", id: "amount", label: "美元金额", value: ev.values.amount || "100", placeholder: "输入数字" },
      { type: "buttons", items: [
        { label: "换算", action: "convert", variant: "primary" },
        { label: "关闭", action: "close", variant: "default" }
      ]}
    ],
    actions: { close: { kind: "close" } }
  });
}
```

> 注：刷新卡片时同一 `input` 会保留用户实际输入的值；`value` 主要用于首次初始化。

### 2) 纯结果卡片（markdown + 原生按钮）

```js
runany.showUI({
  title: "AI 翻译", subtitle: "gpt-4o-mini", icon: "🌐", accent: "blue", width: 460, maxHeight: 520,
  window: { resizable: true, rememberPosition: true, showPin: true },
  blocks: [
    { type: "markdown", text: answer },
    { type: "divider" },
    { type: "buttons", items: [
      { label: "复制译文", action: "copy", variant: "primary", icon: "📋" },
      { label: "粘贴到原处", action: "paste" },
      { label: "关闭", action: "close", variant: "default" }
    ]}
  ],
  actions: {
    copy: { kind: "copy", text: answer },
    paste: { kind: "paste", text: answer },
    close: { kind: "close" }
  }
});
```

### 3) 仪表盘风格卡片（stats + alert + tabs + grid + progress）

```js
runany.showUI({
  title: "项目概览", subtitle: "RunAny_RS · v0.3.9", icon: "📊", accent: "blue",
  width: 520, maxHeight: 680,
  window: { resizable: true, rememberPosition: true, alwaysOnTop: true, showCopy: true },
  blocks: [
    { type: "stats", items: [
      { value: "42", label: "已安装扩展", icon: "🧩", tone: "accent" },
      { value: "3", label: "今日更新", icon: "⬆️", tone: "success" },
      { value: "1", label: "待处理警告", icon: "⚠️", tone: "warn" }
    ]},
    { type: "alert", tone: "info", title: "提示", text: "窗口可拖动标题栏、拖边缘缩放、点 📌 置顶。" },
    { type: "tabs", id: "view", value: "overview", options: [
      { value: "overview", label: "概览", icon: "🏠" },
      { value: "files", label: "文件", icon: "📁" },
      { value: "about", label: "关于", icon: "ℹ️" }
    ]},
    { type: "grid", columns: 2, items: [
      { title: "设置", text: "打开设置窗口", icon: "⚙️", action: "open-settings" },
      { title: "扩展目录", text: "浏览已安装扩展", icon: "📦", action: "open-dir" }
    ]},
    { type: "progress", value: 0.72, label: "处理进度", tone: "success" },
    { type: "code", lang: "js", text: "runany.showUI({ title: \"Hello\" });" },
    { type: "buttons", align: "end", items: [
      { label: "关闭", action: "close", variant: "default" }
    ]}
  ],
  actions: { close: { kind: "close" } }
});
```

### 4) 列表 + 表格 + 徽章 + 进度

```js
runany.showUI({
  title: "下载进度", icon: "⬇️", accent: "green", width: 480,
  blocks: [
    { type: "badges", items: [{ text: "3 个任务", tone: "accent" }, { text: "1 个失败", tone: "danger" }] },
    { type: "progress", value: 62, label: "总进度" },
    { type: "table", headers: ["文件", "大小", "状态"], rows: [["a.zip", "12 MB", "完成"], ["b.png", "2 MB", "进行中"]] },
    { type: "list", items: [
      { title: "a.zip", subtitle: "已完成 · 2 秒前", icon: "✅", trailing: "12 MB" },
      { title: "b.png", subtitle: "下载中 62%", icon: "⏳", badge: "进行中", action: "open-b" }
    ]},
    { type: "buttons", items: [{ label: "关闭", action: "close", variant: "default" }] }
  ],
  actions: { close: { kind: "close" } }
});
// 点了 b.png → 事件 action = "open-b" 回传脚本
```