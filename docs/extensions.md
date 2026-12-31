# 扩展中心：自己写 RunAny_RS 的动作扩展

> 入口：**设置 → 扩展中心**。扩展放在程序目录的 `extensions/<目录>/` 下，
> 状态（启用 / 已确认权限 / 在线索引地址 / 开发者模式）存在 `extensions-state.json`，不写进 `settings.json`。
> 装好并启用后，菜单项编辑器里就能把动作类型选成 **扩展动作**，挑扩展、填参数。

一个扩展就是一个文件夹：

```
extensions/
└── author.my-ext/
    ├── manifest.json      # 必须
    ├── README.md          # 可选
    ├── icon.png           # 可选（manifest 的 "icon" 不写就找 icon.png）
    └── main.py / *.ahk …  # 脚本扩展用
```

有两种扩展，**二选一**（同一个 manifest 里不能同时写 `actions` 和 `script`）：

| | 无代码 JSON 动作 | 脚本扩展 |
|---|---|---|
| 怎么写 | `actions` 里组合现有动作（Run / Url / Keys / Text / Builtin） | `script.command` 起一个解释器（Python / AHK / PowerShell / Node …） |
| 能做什么 | 拼网址、带参数启动程序、发按键 / 文本… | 任意逻辑：请求网络、读文件、算结果、写剪贴板 |
| 权限确认 | 不需要 | `permissions` 里声明的权限，首次启用时弹窗确认 |
| 风险 | 低（只是把现有动作拼起来） | 以你的身份在本机运行，只启用可信来源的扩展 |

## 1. 无代码 JSON 动作

```json
{
  "id": "author.search-web",
  "name": "网页搜索",
  "version": "1.0.0",
  "api": 1,
  "author": "author",
  "description": "把关键词或选中内容丢给搜索引擎",
  "tags": ["搜索"],
  "params": [
    { "key": "engine", "label": "引擎", "type": "select", "options": ["bing", "baidu"], "default": "bing" },
    { "key": "query", "label": "关键词", "type": "text", "default": "{selection}", "placeholder": "要搜什么" },
    { "key": "limit", "label": "结果数", "type": "number", "default": 10, "min": 1, "max": 50, "step": 5 },
    { "key": "copy", "label": "同时复制", "type": "bool", "default": false }
  ],
  "actions": [
    { "kind": "Url", "value": "https://www.bing.com/search?q={params_enc.query}&count={params.limit}" }
  ]
}
```

- `params` 会自动变成菜单项编辑器里的表单：
  - `type`: `text`（默认）/ `number`（配 `min` / `max` / `step`）/ `select`（配 `options`）/ `bool`。
  - `options` 可以写字符串数组，也可以写 `{"value": "bing", "label": "必应"}` 来显示中文名。
  - `default` 可以写字符串 / 数字 / 布尔（`true` 存成 `"1"`）。
- 模板占位符：
  - `{params.键}` → 用户填的参数；
  - `{params_enc.键}` → 做 URL 编码（带空格、中文的参数拼进网址时用它）；
  - 全局占位符照常可用：`{selection}`、`{clipboard}`、`{env:...}`、`{ahkvar:A_Now}` 等（见设置 → 行为与占位符）。
- `actions` 每一项：
  - `kind`: `Run`（运行程序 / 命令，支持 `params` 里的运行选项，如 `{"mode": "ahk"}`、`{"runas": "1"}`）/ `Url` / `Keys` / `Text` / `Builtin`（`value` 是内置动作 id 或 `open-settings` 这类旧 key）；
  - `delay_ms`：这一步执行完等多久再走下一步；`text_escapes` / `text_paste` / `paste_wait_ms` 同「发送文本」动作。
- 扩展那一行在动作链里的 `delay_ms` 会加到最后一步之后。

## 2. 脚本扩展

```json
{
  "id": "author.hello",
  "name": "打个招呼",
  "version": "1.0.0",
  "api": 1,
  "permissions": ["clipboard"],
  "params": [
    { "key": "name", "label": "称呼", "type": "text", "default": "RunAny" }
  ],
  "script": {
    "command": ["python", "main.py"],
    "args": [],
    "timeout_ms": 8000
  }
}
```

- `command` 可以写成数组 `["python", "main.py"]`，也可以写成字符串 `"python main.py"`（按空白 / 引号拆分）。
  带目录分隔符的相对路径（如 `.\tool\run.exe`）会相对扩展自己的文件夹解析；`{ext_dir}` 会替换成扩展目录，`{context}` 会替换成上下文文件路径。
- `args` 追加在 `command` 后面；工作目录 = 扩展自己的文件夹。
- 解释器按 PATH / 系统查找；建议写清楚（如 `["C:\\Python313\\python.exe", "main.py"]`）。

### 调用协议（JSON in → JSON out）

调用时扩展会收到：

1. **stdin**：上下文 JSON（写完即关闭）；
2. 环境变量 `RUNANY_EXT_CONTEXT`：同一个 JSON 的临时文件路径；
3. **最后一个命令行参数**：同一个临时文件路径（AHK 这类不方便读 stdin 的脚本直接读 `A_Args[A_Args.Length()]`）。

上下文 JSON：

```json
{
  "api": 1,
  "extension": "author.hello",
  "version": "1.0.0",
  "params": { "name": "阿软" },
  "selection": "弹出菜单前选中的文字",
  "clipboard": "当前剪贴板文本",
  "cwd": "D:\\...\\extensions\\author.hello",
  "window": { "title": "前台窗口标题", "process": "C:\\...\\notepad.exe" }
}
```

- `params` 已经合并默认值，并展开了 `{selection}` 这类全局占位符；
- `selection` 取的是弹出菜单那一刻抓到的选中内容（或者现场重新抓的）。

脚本在 **stdout 输出一行 JSON**（前面有普通日志行也行，取最后一行 `{...}`）：

```json
{ "ok": true, "message": "鼠标旁显示的提示（最多 300 字）", "clipboard": "要写进剪贴板的内容（可选）", "error": "失败时的说明（ok=false 时用）" }
```

- `ok` 省略时按进程退出码判断；
- 退出码非 0 且没有输出 JSON：把 stderr 的末尾当失败原因弹提示；
- `message` 不写就只在成功且有 `clipboard` 时写入剪贴板；
- 超时（默认 8000 ms，`timeout_ms` 可改，范围 100–60000）会 **taskkill /T** 杀掉整棵进程树。

内嵌 JS 最小示例见 `extensions/examples/runany.text-stats/`、`runany.text-case/`、`runany.file-inspector/`；外部解释器示例见 `extensions/examples/runany.hello-script/main.py`。设置 → 扩展中心 → 开发者模式 → **新建脚本模板** 会生成 `manifest.json` + `main.js`。

### 权限

`permissions` 可写（大小写不敏感，未知权限会拒绝加载）：

| 权限 | 含义 |
|---|---|
| `network` | 网络访问（`runany.fetch`） |
| `files` | 读写文件、压缩包（`runany.fs.*` / `runany.archive.*`） |
| `clipboard` | 剪贴板文本 / 文件 / 图片（`runany.copy` / `runany.clipboard.*`） |
| `run` | 启动程序（`runany.spawn`） |
| `shell` | 执行系统命令并拿输出（`runany.run`） |
| `dialog` | 弹出文件 / 文件夹对话框（`runany.dialog.*`） |
| `audio` | 播放音频、系统朗读、提示音（`runany.audio.*`） |
| `extensions` | 调用其他扩展（`runany.extensions.call`） |
| `system` | 读环境变量、模拟按键（`runany.env` / `runany.pressKey`） |

声明了权限的扩展首次启用时会弹出确认框（列出申请的权限），确认后才写入 `consented` 并启用。
卸载扩展时它的授权记录一起清掉。权限目前是**提示 + 同意**机制，并不是系统级沙箱——只启用你信任来源的扩展。

## 3. 安装 / 更新 / 卸载

- **在线扩展**：设置 → 扩展中心顶部有索引地址（默认 `extensions/index.json`，指向本仓库 `main` 分支），
  列表支持搜索名字 / 作者 / 标签；点「安装」下载 zip 并校验 `sha256`（索引里给了就必须匹配），解压后校验 manifest。
- **导入 zip 包…**：本地 zip，根目录有 `manifest.json` 或只有一个带 manifest 的子文件夹；
- **从文件夹安装…**：直接选扩展文件夹；
- **更新**：同 ID 再装一次即覆盖目录，启用状态和已确认权限保留；
- **卸载**：设置页里点「卸载」→ 确认框 → 删掉 `extensions/<目录>` 和状态记录。
- **热重载**：扩展列表每次渲染都重新读盘，改完 `manifest.json` 回到设置页 / 重开编辑窗口就生效。

## 4. 发布到在线索引

1. 把扩展文件夹打成 zip（`manifest.json` 在 zip 根目录或唯一子目录里）；
2. 上传 zip（放本仓库 `extensions/packages/` 提 PR，或放你的 GitHub Release）；
3. 在 `extensions/index.json` 的 `extensions` 数组里加一条：

```json
{
  "id": "author.search-web",
  "name": "网页搜索",
  "version": "1.0.0",
  "author": "author",
  "description": "把关键词或选中内容丢给搜索引擎",
  "tags": ["搜索"],
  "categories": ["网络"],
  "download": "https://raw.githubusercontent.com/lch319/RunAny_RS/main/extensions/packages/author.search-web-1.0.0.zip",
  "sha256": "<zip 的 sha256 十六进制>",
  "min_version": "0.4.0",
  "homepage": "https://github.com/author/runany-ext"
}
```

`min_version` 可选，和扩展 manifest 里的最低版本保持一致；比当前程序版本高时在线列表里的按钮会直接显示「需要 vX.Y.Z+」并禁用安装，不会下载后才报错。

也可以在设置页把索引地址改成自己的 `index.json`（http/https 均可，`extensions` 字段或直接数组都认）。

## 5. 生成的模板

开发者模式 →「新建动作模板」/「新建脚本模板」会在 `extensions/<名字>/` 生成：

- `manifest.json`（合法、可立即启用）
- `README.md`
- 脚本模板额外带 `main.js`（内嵌 JS 的结果卡片交互示例）

`manifest.json` 速查：

```json
{
  "id": "author.search",            // 必填，英文 / 数字 / - _ . ，≤64 字符
  "name": "网页搜索",
  "version": "1.0.0",               // 留空 = 0.0.0
  "api": 1,                         // 必填 1（以后协议不兼容时递增）
  "author": "",
  "description": "",
  "homepage": "",
  "tags": [],
  "icon": "",                       // 相对扩展目录；留空找 icon.png
  "permissions": [],
  "provides": [],                   // 可选：对外能力说明（extensions.list 展示）
  "params": [],
  "actions": [],
  "script": null
}
```

## 6. 让 AI 帮你写扩展

设置 → 扩展中心 → **让 AI 帮你写扩展** →「复制 AI 提示词」，把整段发给常用的 AI（ChatGPT / Claude / DeepSeek / Kimi 等），再把末尾的【我的需求】改成你想要的功能；AI 会按本规范输出 `manifest.json`（和脚本文件）。

提示词原文见 [extensions-ai-prompt.md](extensions-ai-prompt.md)（同一份内容也嵌在 exe 里，离线可用）。它已经写好了 manifest 字段、参数类型、模板占位符、动作步骤、脚本 JSON 协议、权限、两个完整示例和输出要求，你只需要描述需求。

## 7. 内嵌 JS 脚本（推荐，无需安装解释器）

`script.runtime: "js"`：程序内置 QuickJS 引擎，直接写 JS 即可（`script.code` 内联，或 `script.main: "main.js"` 读扩展目录文件）。
异步执行：代码包在 `async` 函数里运行，支持顶层 `await` / Promise，也可以直接 `return`；`timeout_ms`（默认 8000）控制单步超时，每次 `await` 的宿主操作完成后重新计时，等待系统文件对话框期间不计入超时（最多 30 分钟），整次运行总上限 180 秒（不含对话框等待）。没有 `setTimeout` / `setInterval`，延时用 `await sleep(ms)`。

- 返回值：字符串 / 数字 → 当作 `result`（按 `after` 处理）；对象 `{ ok, result, message, clipboard, error }` → 同外部脚本协议；不返回 → 只靠宿主调用；抛异常 → 自动作为失败提示（带前几行堆栈）。
- 内置全局：`btoa` / `atob`、`encodeURIComponent` / `decodeURIComponent` / `encodeURI` / `decodeURI`、`console.log`（等同 `runany.log`）、`sleep(ms)`（异步，返回 Promise，需 `await`）、`sleepSync(ms)`（同步）、`runany`（别名 `popclip`）。
- 完整 API 一览（`runany.*`，权限不合规会直接抛错）：

| 分类 | API | 权限 |
|---|---|---|
| 上下文 | `input` `{text, matched, fullText, clipboard, files, kind}` / `params` / `options` / `context` / `ui` `{event, values}` / `platform` / `appVersion` / `machine` / `dataDir` `cacheDir` `extDir` | — |
| 结果卡片 | `showUI(doc)` / `showText(text, opts)` / `showImage(src, opts)` | — |
| 剪贴板 | `copy` `paste` `readClipboard`；`clipboard.readText` `writeText` `readFiles` `writeFiles` `readImage({saveTo?})` `writeImage(path)` `clear` | `clipboard` |
| 打开 / 提示 | `openUrl` `openPath(path,{reveal})` `reveal` `openHtml(html)` `notify` `toast` `log` `sleep(ms)`（异步）/ `sleepSync(ms)` `which(name)` | — |
| 网络 | `fetch(url,{method,headers,body,timeout,responseType})`（异步 Promise，需 `await`；解析后 `{status,ok,data,contentType,bytes,text(),json(),base64()}`，最大 16 MB） / `fetchAll(list)`（并发） / `fetchSync(...)`（同步兼容） | `network` |
| 进程 | `run(cmd,args,{stdin,timeout,cwd})` 拿 `{code,stdout,stderr}` / `runAsync(...)`（异步）/ `spawn(cmd,args,{cwd,showWindow})` | `shell` / `run` |
| 文件 | `fs.exists` `readText` `writeText` `appendText` `readBase64` `writeBase64` `remove` `stat` `readDir`/`list` `copy` `rename` `mkdir` `tempPath`（`remove`/`rename` 只能动扩展自己目录） | `files` |
| 存储 | `storage.get(key,def)` `set(key,value,ttlMs?)` `remove` `keys` `clear`（每扩展独立，≤256 键、单项 ≤64 KB，可带 TTL） | — |
| 加密 / 编码 | `crypto.md5` `sha1` `sha256` `sha512` `hash(algo,text)` `hmac(algo,key,text)` `uuid()` `randomBytes(n,format)`；`base64.encode/decode`；`text.pinyinInitial(text)`（大写首字母） | — |
| 压缩包 | `archive.list(path)` → `[{name,size}]`；`archive.unzip(path,dest)`；`archive.zip(dest,[{name,path}])` | `files` |
| 音频 | `audio.play(path)` `stop()` `beep(kind)` `speak(text,{rate,volume})` | `audio` |
| 对话框 | `await dialog.openFile({title,filter,multiple,dir})` `openFolder({title,dir})` `saveFile({title,defaultName,filter,dir})`（异步 Promise，等待对话框不计超时；同步兼容别名 `*Sync`）；`filter` 用 `\u0000` 分隔 | `dialog` |
| 扩展互调 | `extensions.list()`；`extensions.call(id, text)` → `{ok,result,message}`（同步调用其他脚本扩展，最多 3 层） | `extensions` |
| 系统 | `env(name,def)` `pressKey(combo)`；`screen.size()` `screen.cursor()`（免权限） | `system` |

### 7.1 结果卡片 UI（`runany.showUI(doc)` / `showText` / `showImage`）

`preview-result` 和 `showUI` 用同一个 GPUI 结果卡片窗口（跟随主题、圆角、可滚动、支持交互），文档就是一个 JSON 对象：

```json
{
  "title": "标题", "subtitle": "副标题", "icon": "✨", "accent": "blue",
  "width": 440, "maxHeight": 560, "position": "cursor", "closeOnBlur": true, "footer": "底部小字",
  "blocks": [ { "type": "markdown", "text": "**你好**" } ],
  "actions": { "copy": { "kind": "copy", "text": "内容" }, "close": { "kind": "close" } }
}
```

- 顶层：`width` 260~900（默认 400）、`maxHeight` 120~1000（默认 600）、`position`: `cursor`（默认）/ `center`、`accent`: `blue`/`green`/`amber`/`red`/`purple`/`pink`/`gray`、`showHeader` 默认 `true`（`false` 隐藏大标题栏只留最小拖拽条）；不写 `subtitle` 时标题栏为 40px 紧凑单行，写了 `subtitle` 为 52px 双行。
- 窗口 `window` 选项：`movable`（默认 `true`）、`resize`: `"resizable"`（默认，可拖四边四角缩放）/ `"fixed"`（固定尺寸，隐藏缩放手柄；兼容 `resizable: false`、`fixedSize: true`）、`responsive`（默认 `true`，窗口缩放时内容跟随宽度重排；`false` 时固定 `contentWidth` 宽度，放不下出水平滚动条）、`contentWidth`（默认文档 `width`）、`contentAlign`（`start`/`center`/`end`，固定内容在宽窗口里的对齐）、`minContentWidth`（默认 260，自适应模式内容最小宽度，再窄出水平滚动条）、`scrollbars`（`both` 默认 / `x` / `y` / `none` 或布尔；兼容 `scroll`、`scrollX`、`scrollY`，没溢出自动隐藏）、`rememberPosition`（记住位置/尺寸到扩展数据目录 `window-state.json`；固定尺寸不恢复旧尺寸；钉子状态不持久化）、`closeOnBlur`（默认 `true`，失焦即关闭，运行中也会关且本轮迟到的刷新不再弹窗）、`alwaysOnTop`（默认 `false`，显示期间始终置顶）、`showPin`（默认 `true`，右上角图钉只控制「失焦也不关闭」，不改变置顶）、`showCopy`（默认 `false`，标题栏 ⧉ 复制纯文本）、`minWidth`/`minHeight`（默认 300/180）；兼容顶层写 `closeOnBlur` / `alwaysOnTop` / `width` / `maxHeight`。`Esc` 随时关闭。
- 固定头部：顶层 `header` 可放一个块（通常 `col`），固定在滚动区上方不随结果滚动，适合放输入框 + 语言栏 + 工具按钮。
- 块类型：`heading`（text, level）、`text`（text, tone?, size?, mono?, weight?: bold/semibold/medium）、`markdown`、`code`（text, lang?，顶部工具条 + 复制按钮）、`kv`（items/pairs，圆角卡片右对齐值）、`list`（items: title, subtitle/description?, icon?, trailing?, badge?, tone?, action?, selected?, disabled?）、`group`（id, title, status?: loading/ok/error, collapsible?, collapsed?, children；可折叠分组卡片，标题带状态圆点）、`buttons`/`button`（variant: primary/default/soft/outline/ghost/danger/destructive/success/warning，size: sm/md/lg，full?, icon?, tooltip?, disabled?；图标可写内置名 `volume2/copy/x/settings/trash/chevron-down/chevron-right/plus/refresh/play/pin/check`，label 为空且 icon 非空时为 28×28 图标按钮；按钮还可直接写 `copy` / `speak` / `audioUrl` 字段点击即复制、朗读或播放音频 URL；buttons 支持 gap/align）、`badges`（按 tone 着色）、`progress`（label?, tone?, showValue?）、`alert`/`callout`（tone?, title?, text?, icon?）、`stats`/`stat`（指标卡，items:[{value,label?,hint?,icon?,tone?}]）、`grid`/`cards`（columns?, gap?, minCardWidth?, items:[{title?,text?,icon?,badge?,tone?,action?}]）、`image`（caption?/height?/fit?）、`table`（headers?, rows）、`divider`（label?）、`spacer`（height?, flex?）、`row`（children, gap?, align?, justify?, wrap?；子块 width?/flex?）、`col`（children, gap?, padding?, tone?, radius?）、`box`（title?, subtitle?, children, gap?, padding?, tone?, radius?, divider?）。
- 交互控件：`input`（id, label?, value?, placeholder?, onChange?, onSubmit?（回车触发动作）, variant: "ghost"?, size: "lg"?, fontSize?）、`toggle`（id, label, description?/hint?, value?, disabled?, onChange?）、`select`（id, label?, value?, options:[{value,label,icon?}], onChange?, compact? / variant: "compact"（下拉选择，不用分段芯片））、`tabs`（同 select，另支持 `variant: "underline"`，适合视图切换）。
- 动作：原生动作 `{kind:"copy", text}`（`text` 支持 `{{控件id}}` 插值）、`{kind:"paste", text}`（关闭卡片后粘贴到前台）、`{kind:"openUrl", url}`、`{kind:"openPath", path, reveal?}`、`{kind:"close"}`、`{kind:"set", id, value}`、`{kind:"pin"}`（切换置顶）、`{kind:"speak", text}`、`{kind:"audioUrl", url}`；**没写的动作 id（或 `{kind:"event"}`）会回传给脚本重跑**，脚本读 `runany.ui.event = { action, values, state }`（`state` 是文档顶层的 `state` 对象），再调 `runany.showUI(新文档)` 刷新同一张卡片（保留仍在的输入框内容）。
- 实时刷新：运行中多次调用 `runany.showUI(doc)` 会立即刷新卡片（首次显示可先画 loading 占位）；`runany.patchUI(id, patch)` 按节点 id 局部更新（`id` 为 `"__root"` 或空串时更新根文档）：普通字段覆盖、`children` 整体替换、`appendChildren` 追加、`replace` 整体替换、`remove: true` 删除；配合异步 `fetch` 可做逐项加载。
- 快捷封装：`runany.showText(markdown, { title, subtitle, icon, accent, image, caption, width, maxHeight, position, closeOnBlur })` 生成「Markdown + 复制/关闭」卡片；`runany.showImage(src, opts)` 生成图片卡片。
- 图片 `src` 支持本地路径和 data URI（不联网抓图，网络图片请 `fetch` 后 `fs.writeBase64` 到 `fs.tempPath(...)` 再显示）。

### 7.2 JS 片段示例

```js
// 选中内容 → 卡片展示统计，带「复制 / 粘贴回原处」按钮
const t = runany.input.text;
runany.showUI({
  title: "文字统计", icon: "📊", accent: "blue", width: 400,
  blocks: [
    { type: "kv", items: [
      { label: "字数", value: String(t.replace(/\s+/g, "").length) },
      { label: "行数", value: String(t.split(/\r?\n/).length) }
    ]},
    { type: "buttons", items: [
      { label: "复制", action: "copy", variant: "primary" },
      { label: "粘贴", action: "paste", variant: "default" }
    ]}
  ],
  actions: {
    "copy": { kind: "copy", text: t },
    "paste": { kind: "paste", text: t }
  }
});
```

```js
// 选文件（异步等待，不计入超时）→ 读内容 → 显示前 40 行
const file = await runany.dialog.openFile({ title: "选择日志", filter: "日志 (*.log)\u0000*.log\u0000所有文件 (*.*)\u0000*.*\u0000" });
if (!file) return { ok: false, error: "没有选择文件" };
runany.showText(runany.fs.readText(file).split(/\r?\n/).slice(0, 40).join("\n"), { title: "日志预览", icon: "📄" });
```

- 外部解释器脚本仍沿用「声明 + 启用前确认」；`script.command` 与 `runtime: "js"` 不能同时生效（`runtime: "js"` 时忽略 command）。
- 脚本上下文 JSON 同样有 `options`、`selection_full`、`input`、`paths` 字段（外部脚本也能读 `options`）。

完整规范（含给 AI 的提示词、卡片文档全字段、9 个示例）见 [extensions-ai-prompt.md](extensions-ai-prompt.md)；现成示例扩展见 `extensions/examples/`。

## 8. 扩展级选项 `options`

与 `params`（每个菜单项各自一份）不同，`options` 是**扩展全局**、在设置 → 扩展中心 → 该扩展 →「选项」里填一次的配置（点击「选项」会弹出独立设置窗口，修改即时保存，窗口可留着重挂到别的扩展）：

```json
"options": [
  { "key": "api_key", "label": "API Key", "type": "secret" },
  { "key": "exe", "label": "程序路径", "type": "path", "detect": { "env": ["MYTOOL_EXE"], "executable": "mytool.exe", "candidates": ["%LOCALAPPDATA%\\MyTool\\mytool.exe"] } },
  { "key": "lang", "label": "语言", "type": "select", "options": ["zh", {"value":"en","label":"English"}], "default": "zh" },
  { "key": "count", "label": "数量", "type": "range", "min": 1, "max": 20, "step": 1, "default": 5 },
  { "key": "verbose", "label": "详细输出", "type": "bool", "default": false }
]
```

- 类型：`text` / `secret` / `path` / `number` / `range` / `bool` / `select`（`key` 也可以写 `identifier`，类型名也接受 `multiple` / `boolean` 等别名）。
- **`secret`** 的值存在 exe 同目录的 `extensions-secrets.json`，**不进 `settings.json`、不进菜单 `.runa`、不随设置备份**；普通值存在 `extensions-state.json`。
- **`path`** 有「选择…」「自动探测」按钮；`detect` 依次试：环境变量 → `candidates` → 注册表 `App Paths`（HKCU/HKLM）→ PATH / 程序索引（`executable` / `app_names`）。
- 值支持 `%ENV%` / `{env:NAME}` 占位符展开；JS / 外部脚本里从 `options`（或 `runany.options`）按字符串读取。

## 9. `requires` / `regex` 显示门禁与文本收窄

```json
"requires": ["text"],
"regex": "https?://(\\S+)"
```

- `requires` 支持：`text`、`url`（选区里提取第一个网址，`www.` 补 `http://`）、`isurl`（整段就是一个网址）、`email`（提取邮箱）、`path` / `file` / `folder`（存在的路径 / 文件 / 文件夹）、`paste`、`!xxx`（取反）、`option-键=值`（选项满足才显示，值可省略表示开/非空）。
- 不满足时：**菜单里这一项自动隐藏**；通过热键直接执行会弹提示说明原因（如「需要选中内容里包含网址」）。
- **注意**：如果希望不选文字时也能通过快捷键/悬浮按钮直接打开卡片并手动输入，**不要写 `requires: ["text"]`**，在脚本里对空的 `runany.input.text` 显示空态卡片即可。
- `grabSelection`（默认 `true`）：脚本扩展在运行前会自动抓一次当前选中文字，快捷键直达 / 悬浮按钮 / 快捷菜单触发都能拿到 `runany.input.text`（前台是本程序悬浮按钮时会自动转抓最近一个外部窗口）；纯工具型扩展不需要划词时写 `false` 可省去这次抓取。
- 收窄结果作为 `selection`（JS 的 `runany.input.text`）；完整原文在 `selection_full` / `runany.input.fullText`。`regex` 优先取第 1 个捕获组，否则取整个匹配。

## 10. 结果管道 `after`

`"after": "auto" | "show-result" | "copy-result" | "paste-result" | "preview-result"`

- `auto`（默认）：老行为（`message` 弹提示、`clipboard` 写剪贴板；外部脚本纯文本 stdout 当提示）。
- `show-result`：`result` 当提示文字（≤300 字）。
- `copy-result`：`result` 写剪贴板（没 `message` 时提示「已复制结果」）。
- `paste-result`：`result` 通过剪贴板粘贴到前台窗口（自动还原剪贴板）。
- `preview-result`：用 GPUI 结果卡片显示（贴在光标旁，支持 Markdown / JSON 高亮 / 滚动，带「复制」「关闭」按钮）。脚本自己调 `runany.showUI(doc)` 时会直接弹出同一个卡片窗口，优先于 `after`。
- 响应 JSON 新增 `"result"` 字段（字符串 / 数字 / 对象均可，对象会序列化为 JSON 文本）；外部脚本在 `copy/paste/preview` 模式下输出的纯文本 stdout 也会被当作 `result`。

## 11. 图标、多语言、作者、版本

- `icon`：`text:译`（≤2 字）/ 内联 `<svg …>`（≤16 KB）/ 扩展目录内图片相对路径 / `iconify:<set>:<name>`（自动拉取并缓存到 `Icon/ext/`，失败回退首字）。扩展中心列表和菜单编辑器的扩展胶囊都会显示图标。
- `name` / `description` / `params[].label` / `options[].label` / select 的 `label` 支持多语言映射 `{ "zh-CN": "中文", "en": "English" }`，随界面语言自动选。
- `author` 支持 `"名字"` 或 `{ "name": "...", "url": "..." }`。
- `min_version`：最低软件版本，**一般不写**（省略 = 不限制）；写了高于当前版本的值会让扩展被拒绝加载并提示升级。

## 12. 安装与开发辅助

- 扩展包可以叫 `.runaext`（就是 zip），也继续支持 `.zip`；设置页「导入 zip 包…」、或命令行 `RunAny_RS.exe --install-ext <文件夹或 .runaext/.zip>` 都能装（装完自动打开扩展中心）。
- 扩展中心里每个扩展有「选项」「测试运行」（用面板里填的「测试用选中文字」，留空用剪贴板文本，只显示返回值不执行粘贴/复制结果；JS/外部脚本都能测）、「打开目录」「卸载」。
- 新建脚本模板会在 `extensions/<名字>/` 生成 `manifest.json` + `main.js`（一张带按钮和事件回传的交互卡片示例）+ `README.md`，不再需要 Python。
