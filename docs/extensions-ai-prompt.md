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
2. **内嵌 JS 脚本（逻辑处理首选）**：`script.runtime = "js"`，在 `script.code` 里写一段 JavaScript（或写 `script.main` 指向扩展目录里的 `.js` 文件）。程序**内置 QuickJS 引擎**，用户机器上不需要安装 Python / Node / 任何解释器；还能直接调用宿主能力（剪贴板、HTTP、读文件、运行命令、存储…）。**任何需要计算、解析、请求接口、条件判断的需求，都用这一种。**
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
- `permissions`：**只声明真正用到的**，可选值：`network`（网络）、`files`（读写文件）、`clipboard`（剪贴板）、`run`（启动程序）、`shell`（执行系统命令）。未知值会导致加载失败。JS 运行时会在调用对应宿主 API 时真正检查权限；外部脚本写在 `permissions` 里用于首次启用确认。
- `min_version`：最低软件版本（如 `"0.3.9"`）。**默认不要写这个字段**（省略 / 留空 = 不限制）；只有用户明确要求、且知道对方软件版本时才写。写了高于用户当前版本的值会让扩展被拒绝加载（报「此扩展需要 RunAny_RS x.y.z 或更新版本」），UI/JS 运行时等能力在当前版本里本身就已提供，不需要靠它来声明。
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

### 扩展选项 `options[]`（扩展级，在扩展中心「选项」里填写一次）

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
- 不需要任何门禁就留空 `[]` / `""`。

## 五、结果管道 `after`

JS / 脚本的最后返回值（或返回对象的 `result` 字段）按 `after` 处理：

| after | 效果 |
|---|---|
| `auto`（默认） | `message` 弹一个光标旁提示；`clipboard` 写剪贴板；返回字符串作为提示文字 |
| `show-result` | 把 `result` 作为提示文字显示（适合简短结果，≤ 300 字） |
| `copy-result` | 把 `result` 复制到剪贴板（有 `message` 则同时弹提示，没有就提示「已复制结果」） |
| `paste-result` | 把 `result` 通过剪贴板粘贴到前台窗口（自动还原剪贴板；适合文本转换类，如大小写/翻译/改写） |
| `preview-result` | 把 `result` 作为多行结果气泡贴在光标旁显示（适合 Markdown / 多行文本 / 长结果，最多约 24 行） |

- 外层对象还可以带 `clipboard`（总是写剪贴板）和 `message`（提示文字）。
- 用户是在**别的程序里选中文字后呼出菜单点这个扩展**的：如果要「处理选中文字并粘贴回去」，用 `after: "paste-result"` 且脚本 `return 结果` 即可，不要自己调 `runany.paste`。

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

- `script.code`：内联代码；或 `script.main: "main.js"` 读扩展目录里的文件（可二选一；都写时优先 `code`）。`timeout_ms` 默认 8000（100~60000），超时会被强制中断。
- **同步执行**：代码被包在函数里运行（你可以直接 `return`），**不支持 `await` / Promise / `setTimeout`**；`runany.fetch`、`runany.run` 都是同步阻塞的。
- 返回值约定：
  - 返回字符串 / 数字 → 当作 `result`，按 `after` 处理；
  - 返回对象 `{ ok: true, result, message, clipboard, error }` → 同上（`ok: false` 时把 `error` 作为失败提示）；
  - 不返回（`undefined` / `null`）→ 只靠宿主调用产生效果（如 `runany.copy(...)`、`runany.notify(...)`）；
  - 抛异常 → 自动捕获并把错误信息（含前几行堆栈）作为失败提示。
- **只允许标准 ES2020 语法，不要用 ESM `import`、`require`、`await`。**

### 宿主对象 `runany`

| 成员 | 说明 | 需要的权限 |
|---|---|---|
| `runany.input` | `{ text, fullText, clipboard, files: [] }`：`text` 已按 `requires/regex` 收窄 | — |
| `runany.params` | 对象：菜单项参数（值都是字符串） | — |
| `runany.options` | 对象：扩展级选项（含 secret，字符串） | — |
| `runany.context` | 完整上下文 `{ selection, selection_full, clipboard, window: { title, process }, params, options, paths, ... }` | — |
| `runany.copy(text)` | 写剪贴板 | `clipboard` |
| `runany.paste(text)` | 写剪贴板并模拟 Ctrl+V 粘贴到当前焦点窗口 | `clipboard` |
| `runany.readClipboard()` | 读剪贴板文本 | `clipboard` |
| `runany.fetch(url, { method?, headers?, body?, timeout? })` | **同步** HTTP 请求，返回 `{ status, ok, data, contentType, text(), json() }`；默认超时 15000ms（最大 60000），响应最大 2 MB | `network` |
| `runany.run(cmd, args?, { stdin?, timeout? })` | 同步运行命令行程序，返回 `{ code, stdout, stderr }`（隐藏窗口，默认超时 10000ms） | `shell` |
| `runany.spawn(cmd, args?)` | 非阻塞启动程序，返回 `{ ok, pid, error }` | `run` |
| `runany.openUrl(url)` | 用默认浏览器打开网址 | — |
| `runany.openPath(path, { reveal? })` | 用默认程序打开文件/文件夹（`reveal: true` 在资源管理器里选中） | — |
| `runany.notify(message)` | 收集一条提示（没有 `message` 结果时作为提示显示） | — |
| `runany.log(...)` | 写运行日志（调试用） | — |
| `runany.sleep(ms)` | 同步等待（≤ 3000ms） | — |
| `runany.fs.exists/readText/writeText(path)` | 读写文本文件（相对路径相对扩展目录；读上限 4 MB） | `files` |
| `runany.storage.get(key, default?) / set(key, value) / remove / keys() / clear()` | 每个扩展独立的持久存储（字符串键值，≤ 256 键，单项 ≤ 64 KB），存于 `runany.dataDir` 下 | — |
| `runany.dataDir` / `runany.cacheDir` / `runany.extDir` | 数据目录 / 缓存目录 / 扩展目录路径 | — |

**权限检查**：没在 `permissions` 里声明的权限，调用对应 API 会直接抛错并作为失败提示（例如 `runany.fetch 需要权限「network」`）。请在 manifest 的 `permissions` 里只加实际需要的。

## 七、示例 A：无代码 JSON 动作（搜索类）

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

## 八、示例 B：内嵌 JS 脚本（统计选中文字并粘贴结果）

文件：`extensions/zhangsan.text-stats/manifest.json`

```json
{
  "id": "zhangsan.text-stats",
  "name": "文字统计",
  "version": "1.0.0",
  "api": 1,
  "author": "zhangsan",
  "description": "统计选中文字的字数、字符数和行数，把统计结果直接粘贴回去",
  "icon": "text:数",
  "requires": ["text"],
  "after": "paste-result",
  "script": {
    "runtime": "js",
    "timeout_ms": 3000,
    "code": "const text = runany.input.text;\nconst chars = text.length;\nconst noSpace = text.replace(/\\s+/g, '').length;\nconst lines = text.split(/\\r?\\n/).length;\nreturn `字数 ${noSpace} · 字符 ${chars} · 行数 ${lines}`;"
  }
}
```

## 九、示例 C：调接口 + 密钥选项 + 结果气泡（翻译 / AI 改写类）

需求类似「选中英文 → 调 OpenAI 兼容接口翻译成中文 → 多行气泡显示」，可以这样写（`script.main` 指向单独文件更好改）：

`extensions/zhangsan.ai-translate/manifest.json`

```json
{
  "id": "zhangsan.ai-translate",
  "name": "AI 翻译",
  "version": "1.0.0",
  "api": 1,
  "author": "zhangsan",
  "description": "把选中的英文翻译成中文，用 OpenAI 兼容接口",
  "icon": "text:译",
  "permissions": ["network"],
  "requires": ["text"],
  "after": "preview-result",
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
const res = runany.fetch(runany.options.base_url || "https://api.openai.com/v1/chat/completions", {
  method: "POST",
  headers: {
    "Content-Type": "application/json",
    "Authorization": "Bearer " + key
  },
  body: JSON.stringify({
    model: runany.options.model || "gpt-4o-mini",
    messages: [
      { role: "system", content: "把用户输入翻译成简体中文，只输出译文。" },
      { role: "user", content: text }
    ]
  }),
  timeout: 25000
});
if (!res.ok) {
  return { ok: false, error: "接口返回 HTTP " + res.status + "：" + res.text().slice(0, 160) };
}
const data = res.json();
const answer = data && data.choices && data.choices[0] && data.choices[0].message ? data.choices[0].message.content : "";
if (!answer) return { ok: false, error: "接口没有返回翻译结果" };
return answer.trim();
```

## 十、输出要求

1. 先用 2–4 行说明方案：选无代码还是 JS、用到哪些 `params` / `options` / `requires` / `after` / `permissions`。
2. 再给出**完整、可直接保存运行**的文件。每个文件先写一行「文件：`extensions/<id>/<文件名>`」，再给代码块（JSON 或 JS）。
3. `manifest.json` 必须是严格合法的 JSON：不能有注释、不能有尾逗号、UTF-8 编码。
4. 最后给 3–5 步安装使用说明：保存文件 → 设置 → 扩展中心 → 从文件夹安装 / 把文件夹打成 zip（可改名 `.runaext`）导入 → 点启用（声明了权限会弹确认）→ 菜单项编辑器加动作选「扩展动作」（或在「扩展中心 → 选项」填 API Key 等）。
5. 不要省略代码，不要用 `...` 占位；**只使用规范里列出的字段、权限名和 `runany.*` API**，不要编造 `mioclip` / `popclip` / `import` / `await` / `setTimeout` 这类东西；**不要写 `min_version`**（除非用户明确要求）。
6. 不要做危险或破坏性操作（删文件、改系统设置、上传隐私数据）；需要联网时只发必要内容并处理 HTTP 失败 / 超时；错误信息用中文短句。
7. 如果需求明显含糊（比如用哪家翻译接口、结果要复制还是粘贴），先问 1–2 个关键问题；否则直接给出完整实现。

## 十一、我的需求

（把下面这行改成你想要的功能，可以写得更具体）

【示例：我想要一个扩展：选中一段英文后，执行时用免费翻译接口把翻译结果显示出来并复制到剪贴板；如果没有免费接口，就打开 DeepL 网页。请按我的实际情况选择实现方式。】
