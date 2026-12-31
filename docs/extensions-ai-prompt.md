# 让 AI 帮你写 RunAny_RS 扩展（提示词）

> 用法：在「设置 → 扩展中心 → 让 AI 帮你写扩展」点「复制 AI 提示词」，把整段发给常用的 AI（ChatGPT / Claude / DeepSeek / Kimi / 通义千问…），
> 再把末尾【我的需求】改成你想要的功能即可。AI 会按 RunAny_RS 的扩展规范输出 `manifest.json`（和可选的 `.js` 文件）。
> 拿到文件后放进程序目录的 `extensions/<目录名>/`，或打成 zip（推荐后缀 `.runaext`）在「扩展中心」里导入，点启用，然后在菜单项编辑器里把动作类型选成「扩展动作」。

---

你是一名熟悉 RunAny_RS 扩展开发的助手。RunAny_RS 是 Windows 上的快捷键弹出式菜单启动器；它的菜单项可以执行「扩展动作」——也就是用户编写的扩展。请严格按下面的规范，为我编写一个可直接安装使用的 RunAny_RS 扩展。

## 一、扩展是什么

一个扩展 = 一个文件夹，里面必须有 `manifest.json`，可以带 `README.md`、`icon.png` / `icon.svg`、`.js` 脚本等。`api` 固定为 `1`。

有三种实现方式，**按下面的优先级选择**：

1. **无代码 JSON 动作**（最简单场景优先）：`actions` 里组合现有动作（`Run` / `Url` / `Keys` / `Text` / `Builtin`）。适合「拼个网址打开」「启动程序」「发按键」这类不需要逻辑处理的需求。不需要写代码、不需要权限确认。
2. **内嵌 JS 脚本（逻辑处理首选）**：`script.runtime = "js"`，在 `script.code` 里写一段 JavaScript（或写 `script.main` 指向扩展目录里的 `.js` 文件）。程序**内置 QuickJS 引擎**，用户机器上不需要安装 Python / Node / 任何解释器；还能直接调用宿主能力（结果卡片 UI、剪贴板、HTTP、文件、压缩包、对话框、音频、加密、进程、系统信息…）。**任何需要计算、解析、请求接口、条件判断、甚至画界面显示结果的需求，都用这一种。**
3. **外部解释器脚本（仅在用户明确要求时）**：`script.command = ["python", "main.py"]` 这种，依赖用户机器上有对应解释器。一般不要用，除非用户指定。

**无代码场景与 JS 二选一即可，不要同时在本该用 JS 的地方硬凑无代码。**

## 二、manifest.json 规范（`api` 固定为 `1`）

```json
{
  "id": "author.my-ext",
  "name": "扩展显示名",
  "version": "1.0.0",
  "api": 1,
  "author": { "name": "作者名", "url": "https://github.com/author" },
  "description": "一句话说明这个扩展做什么",
  "icon": "text:译",
  "tags": ["分类标签"],
  "permissions": [],
  "provides": [],
  "after": "show-result",
  "requires": ["text"],
  "regex": "",
  "options": [],
  "params": [],
  "actions": [],
  "script": null
}
```

字段规则：

- `id`：必填。只能用小写英文、数字、`-`、`_`、`.`，≤ 64 字符，建议 `作者前缀.功能`（如 `zhangsan.text-tools`）。安装后的文件夹名就是它，必须一致。
- `name` / `description`：可写单个字符串，也可写多语言映射 `{ "zh-CN": "中文", "en": "English" }`。
- `version`：`主.次.修订`，如 `1.0.0`。
- `author`：写 `"名字"`，或 `{ "name": "名字", "url": "主页" }`。
- `icon`：支持：
  - `"text:译"`（1~2 个字符的几何字图标，**最稳、无需联网**，推荐）；
  - 内联 `<svg viewBox="0 0 16 16">…</svg>`（≤ 16 KB，用 `currentColor` 自适应明暗主题）；
  - 扩展目录里的图片相对路径，如 `"icon.png"` / `"icon.svg"`；
  - `"iconify:<集>:<名>"`，如 `"iconify:lucide:sparkles"`（程序联网拉取并缓存，没网时回退为首字）。
- `permissions`：**只声明真正用到的**，可选值（大小写不敏感，未知值会导致加载失败）：
  - `network`（网络请求）、`files`（读写文件、压缩包）、`clipboard`（剪贴板，含图片/文件）、`run`（启动程序）、`shell`（执行命令拿输出，支持同步 `run` 与异步 `runAsync`）、`dialog`（弹文件/文件夹对话框）、`audio`（播声音/朗读/提示音）、`extensions`（调用其他扩展）、`system`（读环境变量、模拟按键）。
  - JS 运行时会在调用对应宿主 API 时**真正检查权限**；外部脚本写在 `permissions` 里用于首次启用确认。
- `provides`：可选字符串数组，说明这个扩展对外提供的能力（如 `["文本处理", "翻译"]`），仅供 `runany.extensions.list()` 展示。
- `min_version`：最低软件版本。**默认不要写这个字段**（省略 / 留空 = 不限制）；只有用户明确要求时才写。
- `after`：结果管道，见第五节。默认 `"auto"`。
- `requires` / `regex`：显示门禁与文本收窄，见第四节。可省略。
- `options`：扩展级选项（API Key、程序路径、默认语言…，**所有菜单项共享一份**），见第三节。
- `params`：每个菜单项单独填的参数，见第三节。
- `actions` 与 `script` **只能写一个**。

## 三、参数 `params[]` 与扩展选项 `options[]`

### 参数 `params[]`（每个菜单项一份）

```json
{ "key": "query", "label": "搜索内容", "type": "text", "default": "{selection}", "placeholder": "要搜什么" }
```

- `key`：英文、数字、`_`、`-`、`.`，同一扩展内唯一。`label` 也可写多语言映射。
- `type`：`text`（默认）/ `number`（可加 `min` / `max` / `step`）/ `select`（必须给 `options`：`["a","b"]` 或 `[{"value":"a","label":"甲"}]`）/ `bool`。
- `default`：字符串 / 数字 / 布尔都行（`true` 存成 `"1"`）。`text` 默认值可写全局占位符：`{selection}`（弹出菜单前选中的文字/文件路径）、`{clipboard}`、`{date}`、`{time}`、`{env:NAME}` 等。
- 无代码动作模板里用 `{params.键}` 取参数、`{params_enc.键}` 做 URL 编码。**JS 脚本里不会做模板替换**，直接从 `runany.params.键` 取（已展开占位符）。

### 扩展选项 `options[]`（扩展级，在扩展中心点「选项」弹出的独立窗口里填写一次）

```json
{
  "key": "api_key",
  "label": "API Key",
  "type": "secret",
  "default": "",
  "placeholder": "sk-…"
}
```

- `key` 也可写 `identifier`。`label` 支持多语言映射。
- `type`：
  - `text`：单行文本；
  - `secret`：密钥 / Token（**只保存在本机 `extensions-secrets.json`，不进菜单文件、不随设置备份**；JS 里通过 `runany.options.键` 读取）；
  - `path`：程序 / 文件路径（界面有「选择…」按钮）；可加 `detect` 自动探测：
    `"detect": { "env": ["MY_EXE"], "executable": "mytool.exe", "app_names": ["MyTool"], "candidates": ["%LOCALAPPDATA%\\MyTool\\mytool.exe"] }`
    （界面「自动探测」会依次试：环境变量 → 候选路径 → 注册表 App Paths → PATH）；
  - `number` / `range`：可加 `min` / `max` / `step` / `unit`；
  - `bool`；`select`（必须给 `options`）。
- JS 里通过 `runany.options.键` 读取（值都是字符串，数字请 `Number(...)`）。
- 在 `requires` 里可以写 `"option-键=值"` 做条件显示（见下节）。

## 四、显示门禁与文本收窄：`requires` + `regex`

`requires` 是字符串数组，**全部满足**才显示这个扩展动作，并把选中的内容收窄后交给脚本：

| 写法 | 含义 / 收窄结果 |
|---|---|
| `text` | 选中了文字（`runany.input.text` 非空） |
| `url` | 选中内容里包含网址 → 自动提取出**第一个网址**（`www.` 开头补 `http://`） |
| `isurl` | 整个选中内容（去首尾空白）就是一个网址 |
| `email` | 选中内容里包含邮箱 → 提取出邮箱 |
| `path` | 选中内容（或选中的文件）是存在的路径 |
| `file` / `folder` | 必须是存在的文件 / 文件夹 |
| `paste` | 不限选中内容（用于粘贴类） |
| `!url`（任意项前加 `!`） | 取反：不满足该项才显示，不改文本 |
| `option-键=值` | 扩展选项等于该值才显示（值可省略表示「开/非空」） |

- 收窄结果放在 `runany.input.text`；完整原文在 `runany.input.fullText`。
- `regex`（字符串）：对选中内容做正则匹配，**不匹配就不显示**；匹配后 `runany.input.text` 变成**第 1 个捕获组**（没有捕获组就是整个匹配）。子串匹配，想整段匹配请自己加 `^…$`。
- 不满足 `requires` / `regex` 时，菜单里这一项会**隐藏**；通过快捷键直接触发时会弹提示说明缺什么。
- **注意**：如果希望不选文字时也能直接打开卡片手动输入（如翻译、搜索、AI 问答），**不要写 `requires`**，在脚本里对空的 `runany.input.text` 显示空态卡片即可。
- 脚本扩展默认在运行前自动抓取当前选中文字（快捷键 / 悬浮按钮 / 快捷菜单直跑都能拿到 `runany.input.text`）；不需要划词的纯工具型扩展在 manifest 写 `"grabSelection": false` 关闭。
- 不需要任何门禁就留空 `[]` / `""`。

## 五、结果怎么展示：`after` 管道 + 结果卡片 UI

JS / 脚本的最后返回值（或返回对象的 `result` 字段）按 `after` 处理：

| after | 效果 |
|---|---|
| `auto`（默认） | `message` 弹一个光标旁小气泡；`clipboard` 写剪贴板；返回字符串作为气泡文字 |
| `show-result` | 把 `result` 作为小气泡文字显示（适合一句话结果，≤ 300 字） |
| `copy-result` | 把 `result` 复制到剪贴板（有 `message` 则同时弹气泡，没有就提示「已复制结果」） |
| `paste-result` | 把 `result` 通过剪贴板粘贴到前台窗口（自动还原剪贴板；适合文本转换类，如大小写/翻译/改写） |
| `preview-result` | 把 `result` 当成 **GPUI 结果卡片**贴在光标旁显示（自动识别 Markdown / JSON，带「复制」「关闭」按钮，可滚动） |

- 外层对象还可以带 `clipboard`（总是写剪贴板）和 `message`（提示文字）。
- 用户是在**别的程序里选中文字后呼出菜单点这个扩展**的：如果要「处理选中文字并粘贴回去」，用 `after: "paste-result"` 且脚本 `return 结果` 即可，不要自己调 `runany.paste`。
- **想要好看的界面，一律在脚本里调 `runany.showUI(doc)`**（或快捷的 `showText` / `showImage`）。调了 `showUI` 后，结果会优先弹出 GPUI 结果卡片，不再走气泡；卡片支持 Markdown、代码块、键值、列表、表格、徽章、进度条、图片、输入框、开关、分段选择、按钮，以及「点按钮回传脚本重跑」的交互。详见第八节。

## 六、内嵌 JS 脚本规范（`script.runtime = "js"`，逻辑处理首选）

```json
"permissions": ["network"],
"after": "paste-result",
"options": [
  { "key": "api_key", "label": "API Key", "type": "secret" }
],
"script": {
  "runtime": "js",
  "code": "const text = runany.input.text;\nreturn text.toUpperCase();",
  "timeout_ms": 8000
}
```

- `script.code`：内联代码；或 `script.main: "main.js"` 读扩展目录里的文件（可二选一；都写时优先 `code`）。`timeout_ms` 默认 8000（100~60000），到点强制中断。
- **异步执行**：代码被包在 `async` 函数里运行，**可以直接用顶层 `await` 和 Promise**（也可以直接 `return`）。`runany.fetch`、`runany.fetchAll`、`runany.dialog.openFile/openFolder/saveFile`、`runany.sleepAsync`/`wait`、全局 `sleep(ms)`、`runany.runAsync` 都返回 Promise，**必须 `await` 才能拿到结果**；同步版本（`fetchSync`、`dialog.*Sync`、`runany.sleep`、`runany.run`）仍然保留，但会阻塞界面。
  - 每次 `await` 的异步宿主操作完成后，`timeout_ms` 会重新计时；长时间等待系统文件对话框期间**不计入超时**（最多等 30 分钟），整次运行总上限 180 秒（不含对话框等待）。
  - 不要写 `setTimeout` / `setInterval`（没有提供）；延时请用 `await sleep(ms)`。`await` 一个永远不会完成的 Promise 会被判定为错误（并立即返回提示）。
- **没有 `require` / `import` / `module.exports`**；只能写标准 ES2020 语法和下面列出的宿主 API。
- 返回值约定：
  - 返回字符串 / 数字 → 当作 `result`，按 `after` 处理；
  - 返回对象 `{ ok: true, result, message, clipboard, error }` → 同上（`ok: false` 时把 `error` 作为失败提示）；
  - 不返回（`undefined` / `null`）→ 只靠宿主调用产生效果（如 `runany.copy(...)`、`runany.showUI(...)`）；
  - 抛异常 → 自动捕获并把错误信息（含前几行堆栈）作为失败提示。
- 内置了一批常用全局函数：`btoa(s)` / `atob(s)`（Latin-1）、`encodeURIComponent` / `decodeURIComponent` / `encodeURI` / `decodeURI`、`console.log(...)`（写运行日志，等同 `runany.log`）、`sleep(ms)`（异步，返回 Promise，需 `await`）、`sleepSync(ms)`（同步阻塞）、`runany`（别名 `popclip`）。

## 七、宿主对象 `runany` 完整 API

> 上下文：`runany.input = { text, matched, fullText, clipboard, files: [], kind }`（`text` 已按 `requires/regex` 收窄）；`runany.params`、`runany.options`（值都是字符串）；`runany.context` 为完整上下文 JSON（含 `window: { title, process }`、`selection_full`、`paths` 等）；`runany.ui = { event, values }`（卡片交互回传的 `action` 与各控件当前值）。

### 1) 基础信息（无需权限）

| 成员 | 说明 |
|---|---|
| `runany.api` | 固定 `3` |
| `runany.platform` / `runany.appVersion` | `"windows"` / 当前 RunAny 版本号 |
| `runany.machine` | `{ platform, arch, hostname, username, appVersion }` |
| `runany.dataDir` / `runany.cacheDir` / `runany.extDir` | 本扩展的数据目录 / 缓存目录 / 扩展目录（绝对路径） |
| `runany.which(name)` | 在 PATH 里找程序，返回完整路径或 `null`（如 `runany.which("pwsh")`） |

> 数据文件请写到 `runany.dataDir` 或 `runany.cacheDir` 下；`fs` 的相对路径以扩展目录为基准。

### 2) 剪贴板（权限 `clipboard`）

| 成员 | 说明 |
|---|---|
| `runany.copy(text)` / `runany.clipboard.writeText(text)` | 写剪贴板文本 |
| `runany.paste(text)` | 写剪贴板并模拟 Ctrl+V 粘贴到当前焦点窗口 |
| `runany.readClipboard()` / `runany.clipboard.readText()` | 读剪贴板文本（没有返回 `""`） |
| `runany.clipboard.readFiles()` | 读剪贴板里复制的文件路径数组 |
| `runany.clipboard.writeFiles([paths])` | 把文件列表放进剪贴板（资源管理器可粘贴） |
| `runany.clipboard.readImage({ saveTo? })` | 读剪贴板图片，存成 PNG，返回 `{ path, width, height, bytes }`；不写 `saveTo` 时存到 `cacheDir` |
| `runany.clipboard.writeImage(path)` | 把本地图片（png/jpg/bmp/gif）写进剪贴板，返回 `{ width, height }` |
| `runany.clipboard.clear()` | 清空剪贴板 |

### 3) 打开与提示（无需权限）

| 成员 | 说明 |
|---|---|
| `runany.openUrl(url)` | 用默认浏览器打开网址 |
| `runany.openPath(path, { reveal? })` | 用默认程序打开文件/文件夹；`reveal: true` 在资源管理器里选中 |
| `runany.reveal(path)` | 等同 `openPath(path, { reveal: true })` |
| `runany.openHtml(html)` | 把 HTML 写成临时文件并用默认浏览器打开，返回文件路径（适合做网页版可视化） |
| `runany.notify(message, { tone? })` / `runany.toast(...)` | 收集一条提示（脚本没有 `message` / 没有 `showUI` 时作为气泡显示） |
| `runany.log(...)` | 写运行日志（调试用，可在扩展中心的运行日志里看） |
| `runany.sleep(ms)` / `runany.sleepAsync(ms)` / `runany.wait(ms)` | 异步等待（返回 Promise，需 `await`；0~600000 ms，期间不占超时） |
| `runany.sleepSync(ms)` / `sleepSync(ms)` | 同步阻塞等待（0~3000 ms，一般不用） |

### 4) 结果卡片 UI（无需权限）—— 见第八节

| 成员 | 说明 |
|---|---|
| `runany.showUI(doc)` | 显示/刷新一张 GPUI 结果卡片，`doc` 是文档对象（见第八节） |
| `runany.showText(text, opts?)` | 快捷卡片：Markdown 文本 + 复制/关闭按钮。`opts`: `{ title, subtitle, icon, accent, image, caption, width, maxHeight, position, closeOnBlur }` |
| `runany.showImage(src, opts?)` | 快捷卡片：只显示一张图（`src` 为本地路径或 `data:image/...;base64,...`），`opts` 同上加 `height` |

### 5) 网络（权限 `network`）

| 成员 | 说明 |
|---|---|
| `runany.fetch(url, { method?, headers?, body?, timeout?, responseType? })` | **异步** HTTP 请求，返回 Promise（需 `await`）。解析后得到 `{ status, ok, data, contentType, bytes, text(), json(), base64() }`；默认 `timeout` 15000（最大 60000）；响应最大 16 MB。`responseType: "base64"` 时 `data` 是 base64，可用 `res.base64()` 存图/存文件或 `res.text()` 解码为文本 |
| `runany.fetchAll([url1, url2, { url, method, ... }])` | 并发请求多个地址，返回解析后结果数组的 Promise（需 `await`） |
| `runany.fetchSync(url, opts?)` | 同步阻塞版 `fetch`（兼容旧脚本，不推荐新代码使用） |

- 请求体是字符串（JSON 就 `JSON.stringify(...)`），`headers` 是普通对象。

### 6) 进程（权限 `shell` / `run`）

| 成员 | 说明 | 权限 |
|---|---|---|
| `runany.run(cmd, args?, { stdin?, timeout?, cwd? })` | 同步运行命令行程序（隐藏窗口），返回 `{ code, stdout, stderr }`；默认超时 10000 ms（最大 30000），超时会 taskkill 整棵进程树并抛错；输出上限 stdout 512 KB / stderr 256 KB | `shell` |
| `runany.runAsync(cmd, args?, { stdin?, timeout?, cwd? })` | 异步版 `run`，返回 Promise（需 `await`）；参数与返回值同上 | `shell` |
| `runany.spawn(cmd, args?, { cwd?, showWindow? })` | 非阻塞启动程序，返回 `{ ok, pid, error }`；默认隐藏窗口 | `run` |

### 7) 文件系统（权限 `files`，`tempPath` 除外）

相对路径一律相对扩展目录（`runany.extDir`）；支持 `%ENV%` 展开。

| 成员 | 说明 |
|---|---|
| `runany.fs.exists(path)` | 是否存在 |
| `runany.fs.readText(path)` | 读文本（≤ 4 MB） |
| `runany.fs.writeText(path, text)` / `appendText(path, text)` | 写 / 追加文本（自动建父目录） |
| `runany.fs.readBase64(path)` / `writeBase64(path, b64)` | 读 / 写二进制（≤ 16 MB） |
| `runany.fs.remove(path)` | 删文件或目录（**只能删扩展自己目录：`dataDir` / `cacheDir` / `extDir` 下的内容**） |
| `runany.fs.stat(path)` | `{ exists, isFile, isDir, size, mtimeMs, readonly }` |
| `runany.fs.readDir(path)` / `runany.fs.list(path)` | 列目录，返回 `[{ name, path, isDir, isFile, size }]`（目录在前，按名称排序） |
| `runany.fs.copy(from, to)` | 复制文件 |
| `runany.fs.rename(from, to)` | 移动/重命名（`from` 必须在扩展自己目录里） |
| `runany.fs.mkdir(path)` | 递归建目录 |
| `runany.fs.tempPath(name)` | 在 `cacheDir` 里生成一个唯一临时路径（**不需要** `files` 权限） |

### 8) 持久存储（无需权限）

`runany.storage.get(key, default?)` / `set(key, value, ttlMs?)` / `remove(key)` / `keys()` / `clear()`

- 每个扩展独立一份（存于 `runany.dataDir/storage.json`），最多 256 个键，单项 ≤ 64 KB，键值都是字符串（对象请 `JSON.stringify`）。
- `set` 第 3 个参数 `ttlMs`（毫秒）可选：到期自动失效（例如缓存 5 分钟：`runany.storage.set("cache", text, 300000)`）。

### 9) 加密与编码（无需权限）

| 成员 | 说明 |
|---|---|
| `runany.crypto.md5(text)` / `sha1(text)` / `sha256(text)` / `sha512(text)` | 返回小写十六进制摘要（UTF-8 编码文本） |
| `runany.crypto.hash(algo, text)` | `algo` 可为 `md5` / `sha1` / `sha256` / `sha512` |
| `runany.crypto.hmac(algo, key, text)` | HMAC，返回小写十六进制（`algo` 同上） |
| `runany.crypto.uuid()` | UUID v4 字符串 |
| `runany.crypto.randomBytes(n, format?)` | `n` 个随机字节（1~1024），`format` 为 `"hex"`（默认）或 `"base64"` |
| `runany.base64.encode(text)` / `decode(text)` | UTF-8 文本 ↔ Base64（= `runany.text.base64`） |
| `runany.text.pinyinInitial(text)` | 中文转拼音首字母（**大写**，如 `"你好"` → `"NH"`；非汉字原样保留） |
| 全局 `btoa` / `atob` | Latin-1 ↔ Base64（与浏览器一致），UTF-8 文本请用 `runany.base64` |
| 全局 `encodeURIComponent` / `decodeURIComponent` / `encodeURI` / `decodeURI` | 浏览器兼容实现 |

### 10) 压缩包（权限 `files`）

| 成员 | 说明 |
|---|---|
| `runany.archive.list(path)` | 列出 zip 条目，返回 `[{ name, size }]` |
| `runany.archive.unzip(path, destDir)` | 解压（防 zip-slip 路径穿越），返回 `{ count, dest }` |
| `runany.archive.zip(destPath, [{ name, path }])` | 把若干本地文件打进 zip（`name` 是包内路径），返回 `{ count, path }`（支持 stored / deflate） |

### 11) 音频（权限 `audio`）

| 成员 | 说明 |
|---|---|
| `runany.audio.play(path)` | 用 MCI 播放音频文件（mp3 / wav 等），异步不阻塞，新播放会停掉上一个 |
| `runany.audio.stop()` | 停止播放 |
| `runany.audio.beep(kind?)` | 系统提示音：`"ok"`（默认）/ `"info"` / `"warn"` / `"error"` |
| `runany.audio.speak(text, { rate?, volume? })` | 用 Windows 系统语音（SAPI）朗读文本；`rate` -10~10（默认 0），`volume` 0~100（默认 100），异步不阻塞 |

### 12) 对话框（权限 `dialog`）

| 成员 | 说明 |
|---|---|
| `await runany.dialog.openFile({ title?, filter?, multiple?, dir? })` | **异步**打开文件对话框（返回 Promise）。`multiple: true` 返回路径数组，否则返回单个路径或 `null`（取消）。等待对话框期间不计入脚本超时（最多等 30 分钟）。`filter` 为 Windows 过滤器串，用 `\u0000` 分隔：`"文本文件 (*.txt)\u0000*.txt\u0000所有文件 (*.*)\u0000*.*\u0000"` |
| `await runany.dialog.openFolder({ title?, dir? })` | **异步**选文件夹，返回路径或 `null` |
| `await runany.dialog.saveFile({ title?, defaultName?, filter?, dir? })` | **异步**另存为对话框，返回路径或 `null` |

> 同步兼容别名：`dialog.openFileSync` / `dialog.openFolderSync` / `dialog.saveFileSync`，新代码优先用 `await` 版本。

### 13) 扩展互调（权限 `extensions`）

| 成员 | 说明 |
|---|---|
| `runany.extensions.list()` | 列出已启用的扩展：`[{ id, name, version, description, script, provides }]` |
| `runany.extensions.call(id, text)` | 调用另一个**脚本扩展**，把 `text` 作为它的选中内容（`runany.input.text`），返回 `{ ok, result, message }` 或 `{ ok: false, error }`；最多嵌套 3 层 |

### 14) 系统（权限 `system`）

| 成员 | 说明 |
|---|---|
| `runany.env(name, default?)` | 读环境变量，没有则返回 `default`（或 `null`） |
| `runany.pressKey(combo)` | 给前台窗口发按键，如 `"Ctrl+C"`、`"Shift+Tab"`、`"Enter"` |
| `runany.screen.size()` | 主屏逻辑尺寸 `{ width, height }`（无需权限） |
| `runany.screen.cursor()` | 当前光标位置 `{ x, y }`（无需权限） |

**权限检查**：没在 `permissions` 里声明的权限，调用对应 API 会直接抛错并作为失败提示（例如 `runany.fetch 需要权限「network」`）。请在 manifest 的 `permissions` 里只加实际需要的。

## 八、结果卡片 UI 文档模型（`runany.showUI(doc)`）

`doc` 是一个 JSON 对象，用声明式的「块」拼出一张卡片，用 GPUI 原生渲染（跟随软件主题明暗、圆角、滚动、自适应窗口高度）。**不需要写 HTML/CSS**；想展示复杂网页时才用 `runany.openHtml`。

```json
{
  "title": "卡片标题",
  "subtitle": "副标题（可省略）",
  "icon": "✨",
  "accent": "blue",
  "width": 440,
  "maxHeight": 560,
  "position": "cursor",
  "showHeader": true,
  "window": {
    "movable": true, "resize": "resizable", "responsive": true,
    "contentWidth": 440, "contentAlign": "start", "minContentWidth": 260,
    "scrollbars": "both", "rememberPosition": false,
    "closeOnBlur": true, "alwaysOnTop": false, "showPin": true, "showCopy": false,
    "minWidth": 300, "minHeight": 180
  },
  "footer": "底部小字（可省略）",
  "blocks": [ /* 块数组，见下 */ ],
  "actions": { /* 按钮/列表项/控件引用的动作，见下 */ }
}
```

顶层字段（都可省略）：

| 字段 | 说明 |
|---|---|
| `title` / `subtitle` / `icon` | 标题栏文字 / 副标题 / 左侧图标（emoji 或字符）；`title` 为空时用扩展名；`showHeader:false` 可隐藏大标题栏只留最小拖拽条；不写 `subtitle` 时标题栏为 40px 紧凑单行，写了 `subtitle` 为 52px 双行（想要紧凑卡片就别写 `subtitle`） |
| `accent` | 强调色：`"blue"`（默认）/ `"green"` / `"amber"` / `"red"` / `"purple"` / `"pink"` / `"gray"` |
| `width` | 初始卡片宽度，260~900，默认 400（也可放 `window.width`） |
| `maxHeight` | 初始高度上限（超出内部滚动），120~1000，默认 600（也可放 `window.maxHeight`） |
| `position` | `"cursor"`（默认，贴鼠标右下并自动避屏）/ `"center"`（屏幕居中） |
| `footer` | 卡片底部灰色小字 |
| `window` | 窗口行为：`movable` 默认 `true`；`resize` 为 `"resizable"`（默认，四边四角缩放）或 `"fixed"`（固定尺寸不可调，也兼容 `resizable:false`/`fixedSize:true`）；`responsive` 默认 `true`（缩放时内容跟随宽度重排），设 `false` 则固定 `contentWidth` 宽度并在放不下时出水平/垂直滚动条（`scrollbars`: `"both"`/`"x"`/`"y"`/`"none"`，可用 `scrollX`/`scrollY`，没溢出自动隐藏；`minContentWidth` 默认 260，`contentAlign`: `start`/`center`/`end`）；`rememberPosition` 记住位置/尺寸到 `window-state.json`（固定尺寸不恢复旧尺寸；钉子状态不持久化）；`closeOnBlur` 默认 `true`（失焦即关闭，运行中也会关；点右上角图钉只控制「失焦也不关闭」，不改变置顶；切换只变色，不弹提示条）；`alwaysOnTop` 默认 `false`，为 `true` 时卡片显示期间始终置顶；`showPin` 默认 `true`；`showCopy` 默认 `false`（标题栏 ⧉ 复制纯文本）；`minWidth`/`minHeight` 默认 300/180。兼容顶层写 `closeOnBlur` / `alwaysOnTop` / `width` / `maxHeight` |

### 块 `blocks[]`（从上到下排列，间距自动）

| `type` | 字段 | 效果 |
|---|---|---|
| `heading` | `text`, `level`(1/2/3，默认 2) | 标题 |
| `text` | `text`, `tone`?, `size`?, `mono`?, `weight`?(`bold`/`semibold`/`medium`) | 普通段落（支持 `\n` 换行）；`tone`: `muted`/`accent`/`success`/`warn`/`danger`/`purple`；`mono: true` 等宽字体 |
| `group` | `id`, `title`, `status`?(`loading`/`ok`/`error`), `collapsible`?, `collapsed`?, `children` | 可折叠分组卡片，标题带状态圆点；点击标题原生折叠（不回传脚本） |
| `markdown` | `text` | 小型 Markdown：`#`/`##`/`###` 标题、`- ` 列表、`> ` 引用、``` 代码块、`---` 分隔线，行内 `**粗体**`、`*斜体*`、`` `代码` ``、`[文字](链接)`（只显示文字） |
| `code` | `text`, `lang`? / `language`? | 圆角代码块：顶部工具条显示语言标签与「复制」按钮，等宽字体按行渲染（自动保留每行） |
| `kv` | `items: [{label, value}]` 或 `pairs: {键: 值}` | 圆角卡片内左右对齐的键值行（value 右对齐加粗，行间细分隔线） |
| `list` | `items: [{ title, subtitle?, description?, icon?, trailing?, badge?, tone?, action?, selected?, disabled? }]` | 圆角列表卡片；有 `action` 可点击（右侧出现 `›`）；`badge` 为标题后胶囊；`selected` 强调高亮；`disabled` 禁用半透明；`trailing` 是右侧灰色小字 |
| `buttons` | `items: [按钮]`, `gap`?, `align`?(`start`/`center`/`end`/`between`) | 一排按钮（自动换行）。按钮：`{ label, action, variant?, size?, full?, icon?, disabled? }`；`variant`: `primary`（默认实心强调色）/ `default`（描边）/ `soft`（淡强调色）/ `outline` / `ghost`（文字按钮）/ `danger` / `success` / `warning`；`size`: `sm`/`md`/`lg`；`full:true` 占满整行 |
| `button` | 同单个按钮字段（另支持 `tooltip`、`copy` / `speak` / `audioUrl` 直接点击复制/朗读/播放；`label` 为空且有 `icon` 时为 28×28 图标按钮；`icon` 可写内置名 `volume2/copy/x/settings/trash/chevron-down/chevron-right/plus/refresh/play/pin/check`） | 单个按钮 |
| `badges` | `items: ["文字", { text, tone? }]` | 一排按 tone 着色的小胶囊标签（浅底 + 同色描边 + 同色文字） |
| `progress` | `value`(0~1 或 0~100), `label`?, `tone`?, `showValue`? | 进度条；右侧显示百分比（`showValue:false` 隐藏） |
| `alert` / `callout` | `tone`?(`info` 默认/`success`/`warn`/`danger`), `title`?, `text`? / `message`?, `icon`? | 带圆形状态图标的淡色提示条 |
| `stats` / `stat` | `items: [{ value, label?, hint?, icon?, tone? }]` 或单条 | 指标卡片网格（大号数值 + 标签 + 可选提示） |
| `grid` / `cards` | `items: [{ title?, label?, text?/description?, icon?, badge?, tone?, action? }]`, `columns`?(默认 2，1~6), `gap`?, `minCardWidth`?(默认 120) | 等宽卡片网格；带 `action` 可点击；`window.responsive` 开启时列数随可用宽度自动减少、卡片随窗口拉伸 |
| `image` | `src`（本地路径或 `data:image/...;base64,...`）, `caption`?, `height`?, `fit`?(`contain`/`cover`) | 圆角图片；不写 `height` 按图片比例（60~420） |
| `table` | `headers?: [..]`, `rows: [[..], ..]` | 表格（单元格转字符串） |
| `divider` | `label`? | 分隔线；带 `label` 显示文字分隔条 |
| `spacer` | `height`?, `flex`? | 空白；`flex:true` 占满剩余纵向空间 |
| `row` | `children: [块…]`, `gap`?, `align`?(`start`/`center`/`end`/`stretch`), `justify`?(`start`/`center`/`end`/`between`/`around`), `wrap`? | 横向排列子块；子块可写 `"width": 120` 固定宽度或 `"flex": false` 不伸缩，默认等分 |
| `col` | `children: [块…]`, `gap`?, `padding`?, `tone`?, `radius`? | 纵向排列子块；可加内边距/淡色背景 |
| `box` | `title`?, `subtitle`?, `children: [块…]`, `gap`?, `padding`?(10), `tone`?, `radius`?(10), `divider`? | 带背景/描边/内边距的分组卡片，可选标题/副标题/分隔线；`tone` 淡色底 |

### 交互控件（需要 `id`，当前值会随动作回传给脚本）

| `type` | 字段 | 说明 |
|---|---|---|
| `input` | `id`, `label`?, `value`?, `placeholder`?, `onChange`?, `onSubmit`?（回车触发动作）, `variant`?(`ghost`/`borderless` 无边框小输入框), `size`?(`lg` 14.5px), `fontSize`? | 单行输入框；用户输入在点击按钮/触发 `onChange` 时进入 `values[id]`；按回车会触发 `onSubmit` 指定的动作 |
| `toggle` | `id`, `label`, `description`?/`hint`?, `value`? (bool), `disabled`?, `onChange`? | 开关行（左标题+描述，右滑块）；值以 `"true"` / `"false"` 存入 `values[id]`，切换触发 `onChange`（若写了） |
| `select` | `id`, `label`?, `value`?, `options: ["a", {value,label,icon?}]`, `onChange`?, `compact`? / `variant: "compact"` | 默认胶囊分段选择；`compact` 时渲染为下拉选择（点击展开内联选项面板），选中值存入 `values[id]` |
| `tabs` | `id`, `label`?, `value`?, `options: ["a", {value,label,icon?}]`, `variant`?(`segmented` 默认/`underline`), `onChange`? | 标签页切换，行为同 `select`，适合分类/视图切换 |

### 动作 `actions` 与交互回传

`actions` 是一个对象：`键 = 动作 id`，值描述点击后做什么。

**原生动作**（卡片直接执行，不重新跑脚本）：

```json
"actions": {
  "copy":   { "kind": "copy", "text": "要复制的文字，可写 {{input_id}} 占位" },
  "paste":  { "kind": "paste", "text": "关闭卡片后粘贴到前台窗口的文字（支持 {{id}}）" },
  "open":   { "kind": "openUrl", "url": "https://example.com" },
  "open":   { "kind": "openPath", "path": "C:\\某个文件", "reveal": false },
  "close":  { "kind": "close" },
  "set":    { "kind": "set", "id": "某个控件id", "value": "新的值" },
  "pin":    { "kind": "pin" }
}
```

- `{{id}}` / `{{values.id}}` 会替换成控件的当前值（适合「把输入框里的内容复制/打开/粘贴」）。
- `pin` 切换窗口置顶（同标题栏 📌）。
- `actions` 里没写的动作 id、或写了 `{ "kind": "event" }`：卡片会把 `{ action: "动作id", values: { 控件id: 值, ... }, state: <文档顶层 state> }` **回传给脚本重新执行**。
- 实时刷新：运行中多次调 `runany.showUI(doc)` 会立即刷新卡片（可先画 loading 占位）；`runany.patchUI(id, patch)` 按节点 id 局部更新（`id` 为 `"__root"` 或空串更新根文档）：普通字段覆盖、`children` 整体替换、`appendChildren` 追加、`replace` 整体替换、`remove: true` 删除。配合 `await runany.fetch` + `Promise.all` 可做逐引擎/逐项加载。
- 顶层可加 `header`（单个块，通常 `col`），固定在滚动区上方不随正文滚动。

**脚本如何响应交互**（无状态模式，最重要）：

```js
const ev = runany.ui.event;                 // 首次运行为 null；点按钮后为 { action, values }
if (!ev) {
  // 第一次：画初始界面
  runany.showUI({
    title: "换算器", icon: "🧮", accent: "blue", width: 400,
    blocks: [
      { type: "input", id: "amount", label: "金额（美元）", value: runany.input.text || "100", placeholder: "输入数字" },
      { type: "buttons", items: [
        { label: "换算", action: "convert", variant: "primary" },
        { label: "关闭", action: "__close", variant: "default" }
      ]}
    ],
    actions: { "__close": { kind: "close" } }
  });
  return;
}
if (ev.action === "convert") {
  const n = Number(ev.values.amount);
  // 再调一次 showUI 就刷新同一张卡片（会保留还存在的输入框内容）
  runany.showUI({
    title: "换算器", icon: "🧮", accent: "blue", width: 400,
    blocks: [
      { type: "heading", text: "结果", level: 2 },
      { type: "text", text: isNaN(n) ? "请输入数字" : `${n} 美元 ≈ ${(n * 7.2).toFixed(2)} 人民币`, tone: isNaN(n) ? "danger" : "success" },
      { type: "buttons", items: [
        { label: "换个金额", action: "back", variant: "default" },
        { label: "关闭", action: "__close", variant: "default" }
      ]}
    ],
    actions: { "__close": { kind: "close" } }
  });
  return;
}
```

- 回传重跑时：脚本仍能读到原来的 `runany.input` / `runany.params` / `runany.options`；`runany.ui.event` 是这次的事件；再调 `runany.showUI(doc)` 会复用同一张卡片窗口刷新内容（`apply_doc` 会保留仍然存在的 `input` 控件已输入的值）。
- 卡片窗口里按 `Esc`、点右上角 `✕`、或失焦（`closeOnBlur` 为 true 且未钉住）都会关闭；卡片被关闭后本轮迟到的 `showUI/patchUI` 会忽略。标题栏可拖动、四边四角可缩放（已节流并延迟圆角裁剪，拖动缩放流畅），点图钉后失焦不消失，`alwaysOnTop: true` 时显示期间始终置顶，`window.rememberPosition` 可记住位置尺寸。脚本扩展默认运行前自动抓选中文字，纯工具扩展可写 `"grabSelection": false` 关闭。
- 同一扩展再次运行也会复用这张卡片并换成新文档。

### 设计建议（让卡片好看）

- **别把所有东西都堆成纯文本**：结果数字/状态用 `stats` / `badges` + `kv`；多条结果用 `list`；对比/多列用 `table`、`grid` 或 `row` + `box`；提醒用 `alert`；长文用 `markdown`；JSON/代码用 `code`。
- 卡片宽度 400~480 最舒服；表格列多时用 `width: 560`；需要一直参考的卡片加 `window: { resize: "resizable", responsive: true, rememberPosition: true, alwaysOnTop: true }`；固定小卡片用 `window: { resize: "fixed" }`；固定内容宽度+横向滚动用 `window: { resize: "resizable", responsive: false, contentWidth: 560, scrollbars: "both" }`。
- 给主操作一个 `variant: "primary"` 按钮，关闭按钮用 `default`；不要超过 3 个按钮。
- 图标用 emoji（如 `"🌐"` `"📋"` `"🧮"` `"🔐"` `"🖼"`），比 `text:` 图标更活泼。
- 只有一句话结果时才考虑 `after: "show-result"` 气泡；有标题、多行、按钮、输入的一律用 `showUI`。

## 九、示例 A：无代码 JSON 动作（搜索类）

`extensions/zhangsan.bing-search/manifest.json`：

```json
{
  "id": "zhangsan.bing-search",
  "name": "必应搜索",
  "version": "1.0.0",
  "api": 1,
  "author": "zhangsan",
  "description": "把选中内容（或关键词）交给必应搜索",
  "icon": "text:搜",
  "requires": ["text"],
  "params": [
    { "key": "query", "label": "搜索内容", "type": "text", "default": "{selection}", "placeholder": "留空会搜选中的文字" }
  ],
  "actions": [
    { "kind": "Url", "value": "https://www.bing.com/search?q={params_enc.query}" }
  ]
}
```

无代码 `actions[].kind` 可用：`Run`（`value` 为程序/命令；`params` 可带 `{"mode":"ahk"}` / `{"mode":"cmd"}` / `{"runas":"1"}` / `{"workdir":"…"}`）、`Url`、`Keys`（如 `Ctrl+L`）、`Text`、`Builtin`（不确定 id 就别用）。

## 十、示例 B：内嵌 JS + 结果卡片（统计选中文字）

`script` 里用 `main.js` 文件更清晰（这里为演示给出内联 `code` 的等价写法）：

`extensions/zhangsan.text-stats/manifest.json`

```json
{
  "id": "zhangsan.text-stats",
  "name": "文字统计",
  "version": "1.0.0",
  "api": 1,
  "author": "zhangsan",
  "description": "统计选中文字的字数、字符数、行数、中英文数，用卡片显示（可一键复制或粘贴回原处）",
  "icon": "text:数",
  "requires": ["text"],
  "script": {
    "runtime": "js",
    "timeout_ms": 3000,
    "main": "main.js"
  }
}
```

`extensions/zhangsan.text-stats/main.js`

```js
const t = runany.input.text;
const norm = t.replace(/\s+/g, "");
const stats = [
  { label: "字数（不含空白）", value: String(norm.length) },
  { label: "字符数", value: String(t.length) },
  { label: "行数", value: String(t.split(/\r?\n/).length) },
  { label: "中文字数", value: String((t.match(/[\u4e00-\u9fff]/g) || []).length) },
  { label: "英文单词", value: String((t.match(/[A-Za-z]+/g) || []).length) }
];
runany.showUI({
  title: "文字统计",
  icon: "📊",
  accent: "blue",
  width: 400,
  blocks: [
    { type: "badges", items: [{ text: "已分析 " + t.length + " 字符", tone: "accent" }] },
    { type: "kv", items: stats },
    { type: "buttons", items: [
      { label: "复制摘要", action: "copy", variant: "primary" },
      { label: "关闭", action: "close", variant: "default" }
    ]}
  ],
  actions: {
    "copy": { kind: "copy", text: stats.map(s => s.label + "：" + s.value).join("\n") },
    "close": { kind: "close" }
  }
});
```

> 带输入框 + 按钮回传脚本重跑的交互例子见第八节「换算器」。

## 十一、示例 C：调接口 + 密钥选项 + 卡片结果（AI 翻译）

`extensions/zhangsan.ai-translate/manifest.json`

```json
{
  "id": "zhangsan.ai-translate",
  "name": "AI 翻译",
  "version": "1.0.0",
  "api": 1,
  "author": "zhangsan",
  "description": "把选中的英文翻译成中文，用 OpenAI 兼容接口，结果用卡片显示",
  "icon": "text:译",
  "permissions": ["network", "clipboard"],
  "requires": ["text"],
  "options": [
    { "key": "base_url", "label": "接口地址", "type": "text", "default": "https://api.openai.com/v1/chat/completions" },
    { "key": "model", "label": "模型", "type": "text", "default": "gpt-4o-mini" },
    { "key": "api_key", "label": "API Key", "type": "secret" }
  ],
  "script": {
    "runtime": "js",
    "timeout_ms": 30000,
    "main": "main.js"
  }
}
```

`extensions/zhangsan.ai-translate/main.js`

```js
const key = String(runany.options.api_key || "").trim();
if (!key) {
  return { ok: false, error: "还没有填 API Key：到 设置 → 扩展中心 → 这个扩展 → 选项 里填" };
}
const text = runany.input.text.trim();
const res = await runany.fetch(runany.options.base_url || "https://api.openai.com/v1/chat/completions", {
  method: "POST",
  headers: { "Content-Type": "application/json", "Authorization": "Bearer " + key },
  body: JSON.stringify({
    model: runany.options.model || "gpt-4o-mini",
    messages: [
      { role: "system", content: "把用户输入翻译成简体中文，只输出译文。" },
      { role: "user", content: text }
    ]
  }),
  timeout: 25000
});
if (!res.ok) return { ok: false, error: "接口返回 HTTP " + res.status + "：" + res.text().slice(0, 160) };
const data = res.json();
const answer = (data && data.choices && data.choices[0] && data.choices[0].message && data.choices[0].message.content || "").trim();
if (!answer) return { ok: false, error: "接口没有返回翻译结果" };
// 原生动作（copy / paste / close）不需要回传脚本
runany.showUI({
  title: "AI 翻译", icon: "🌐", accent: "blue", width: 460,
  blocks: [
    { type: "markdown", text: answer },
    { type: "divider" },
    { type: "buttons", items: [
      { label: "复制译文", action: "copy", variant: "primary" },
      { label: "粘贴到原处", action: "paste" },
      { label: "关闭", action: "close", variant: "default" }
    ]}
  ],
  actions: {
    "copy": { kind: "copy", text: answer },
    "paste": { kind: "paste", text: answer },
    "close": { kind: "close" }
  }
});
```

## 十二、其他常用 API 示例代码

```js
// 选文件 → 读内容 → 卡片显示
const file = await runany.dialog.openFile({ title: "选一个日志文件", filter: "日志 (*.log;*.txt)\u0000*.log;*.txt\u0000所有文件 (*.*)\u0000*.*\u0000" });
if (!file) return { ok: false, error: "没有选择文件" };
const head = runany.fs.readText(file).split(/\r?\n/).slice(0, 40).join("\n");

// 选中内容做 SHA-256 + Base64 + 拼音首字母
const digest = runany.crypto.sha256(runany.input.text);
const b64 = runany.base64.encode(runany.input.text);
const py = runany.text.pinyinInitial(runany.input.text);

// 下载图片到缓存并显示在卡片里
const res = await runany.fetch("https://example.com/pic.png", { responseType: "base64" });
if (res.ok) {
  const path = runany.fs.tempPath("pic.png");
  runany.fs.writeBase64(path, res.data);
  runany.showImage(path, { title: "远程图片", caption: "来自 example.com" });
}

// 打包与解压
runany.archive.zip(runany.dataDir + "/out.zip", [{ name: "a.txt", path: "..." }, { name: "dir/b.txt", path: "..." }]);
const entries = runany.archive.list(runany.dataDir + "/out.zip"); // [{ name, size }]
runany.archive.unzip(runany.dataDir + "/out.zip", runany.dataDir + "/unzipped");

// 朗读 + 系统提示音
runany.audio.speak("处理完成", { rate: 1 });
runany.audio.beep("ok");

// 调用另一个扩展
const ext = runany.extensions.list().find(e => e.id === "runany.text-case");
if (ext) { const r = runany.extensions.call(ext.id, runany.input.text); }

// 环境变量与按键
const temp = runany.env("TEMP", "");
runany.pressKey("Ctrl+Shift+Left");
```

## 十三、输出要求

1. 先用 2–4 行说明方案：选无代码还是 JS、用到哪些 `params` / `options` / `requires` / `after` / `permissions`，以及结果怎么展示（卡片 / 复制 / 粘贴）。
2. 再给出**完整、可直接保存运行**的文件。每个文件先写一行「文件：`extensions/<id>/<文件名>`」，再给代码块（JSON 或 JS）。
3. `manifest.json` 必须是严格合法的 JSON：不能有注释、不能有尾逗号、UTF-8 编码。
4. JS 里字符串若嵌在 JSON 的 `script.code` 中，注意转义（或干脆用 `script.main` + 单独的 `.js` 文件，可读性更好；多行代码一律推荐 `main.js` 文件）。
5. 最后给 3–5 步安装使用说明：保存文件 → 设置 → 扩展中心 → 从文件夹安装 / 把文件夹打成 zip（可改名 `.runaext`）导入 → 点启用（声明了权限会弹确认）→ 菜单项编辑器加动作选「扩展动作」（或在「扩展中心 → 选项」填 API Key 等）。
6. 不要省略代码，不要用 `...` 占位；**只使用本规范里列出的字段、权限名和 `runany.*` API**，不要编造 `import` / `require` / `setTimeout` / `setInterval` / `fetch` 原始全局 / `mioclip` 专有 API 这类东西；调用返回 Promise 的 API（`fetch` / `fetchAll` / `dialog.*` / `runAsync` / `sleep`）要写 `await`；**不要写 `min_version`**（除非用户明确要求）。
7. 不要做危险或破坏性操作（删扩展目录之外的文件、改系统设置、上传隐私数据）；需要联网时只发必要内容并处理 HTTP 失败 / 超时；错误信息用中文短句。
8. 如果需求明显含糊（比如用哪家翻译接口、结果要复制还是粘贴），先问 1–2 个关键问题；否则直接给出完整实现。

## 十四、我的需求

（把下面这行改成你想要的功能，可以写得更具体）

【示例：我想要一个扩展：选中一段英文后，执行时用免费翻译接口把翻译结果做成一张好看的卡片显示出来（带「复制译文」和「粘贴回原处」按钮）；如果没有免费接口，就打开 DeepL 网页。请按我的实际情况选择实现方式。】