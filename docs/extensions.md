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

Python 最小示例见 `extensions/examples/runany.hello-script/main.py`，或者设置 → 扩展中心 → 开发者模式 → **新建脚本模板**。

### 权限

`permissions` 可写（大小写不敏感，未知权限会拒绝加载）：

| 权限 | 含义 |
|---|---|
| `network` | 网络访问 |
| `files` | 读写文件 |
| `clipboard` | 剪贴板 |
| `run` | 启动程序 |
| `shell` | 执行系统命令 |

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
  "homepage": "https://github.com/author/runany-ext"
}
```

也可以在设置页把索引地址改成自己的 `index.json`（http/https 均可，`extensions` 字段或直接数组都认）。

## 5. 生成的模板

开发者模式 →「新建动作模板」/「新建脚本模板」会在 `extensions/<名字>/` 生成：

- `manifest.json`（合法、可立即启用）
- `README.md`
- 脚本模板额外带 `main.py`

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
同步执行（不支持 `await` / `Promise`），代码可以 `return`；超时由 `timeout_ms` 控制（默认 8000，到点强制中断）。

- 返回值：字符串 / 数字 → 当作 `result`（按 `after` 处理）；对象 `{ ok, result, message, clipboard, error }` → 同外部脚本协议；不返回 → 只靠宿主调用；抛异常 → 自动作为失败提示（带前几行堆栈）。
- 宿主对象 `runany`：`input`（`text` 已收窄 / `fullText` / `clipboard` / `files`）、`params`、`options`、`context`；`copy` / `paste` / `readClipboard`（需 `clipboard` 权限）；`fetch(url,{method,headers,body,timeout})`（需 `network`，同步，返回 `{status,ok,data,contentType,text(),json()}`）；`run(cmd,args,opts)`（需 `shell`）；`spawn(cmd,args)`（需 `run`）；`openUrl` / `openPath(path,{reveal})` / `notify` / `log` / `sleep`；`fs.exists/readText/writeText`（需 `files`）；`storage.get/set/remove/keys/clear`；`dataDir` / `cacheDir` / `extDir`。
- **权限会真的检查**：没在 `permissions` 里声明的宿主调用会直接抛错（`runany.fetch 需要权限「network」`）。外部解释器脚本仍沿用「声明 + 启用前确认」。
- 外部解释器（`script.command`）继续可用；`script.command` 与 `runtime: "js"` 不能同时生效（`runtime: "js"` 时忽略 command）。
- 脚本上下文 JSON 同样多了 `options`、`selection_full`、`input`、`paths` 字段（外部脚本也能读 `options`）。

## 8. 扩展级选项 `options`

与 `params`（每个菜单项各自一份）不同，`options` 是**扩展全局**、在设置 → 扩展中心 → 该扩展 →「选项」里填一次的配置：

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
- 收窄结果作为 `selection`（JS 的 `runany.input.text`）；完整原文在 `selection_full` / `runany.input.fullText`。`regex` 优先取第 1 个捕获组，否则取整个匹配。

## 10. 结果管道 `after`

`"after": "auto" | "show-result" | "copy-result" | "paste-result" | "preview-result"`

- `auto`（默认）：老行为（`message` 弹提示、`clipboard` 写剪贴板；外部脚本纯文本 stdout 当提示）。
- `show-result`：`result` 当提示文字（≤300 字）。
- `copy-result`：`result` 写剪贴板（没 `message` 时提示「已复制结果」）。
- `paste-result`：`result` 通过剪贴板粘贴到前台窗口（自动还原剪贴板）。
- `preview-result`：多行结果气泡（贴在光标旁，最多约 24 行 × 120 字，6 秒后自动收起）。
- 响应 JSON 新增 `"result"` 字段（字符串 / 数字 / 对象均可，对象会序列化为 JSON 文本）；外部脚本在 `copy/paste/preview` 模式下输出的纯文本 stdout 也会被当作 `result`。

## 11. 图标、多语言、作者、版本

- `icon`：`text:译`（≤2 字）/ 内联 `<svg …>`（≤16 KB）/ 扩展目录内图片相对路径 / `iconify:<set>:<name>`（自动拉取并缓存到 `Icon/ext/`，失败回退首字）。扩展中心列表和菜单编辑器的扩展胶囊都会显示图标。
- `name` / `description` / `params[].label` / `options[].label` / select 的 `label` 支持多语言映射 `{ "zh-CN": "中文", "en": "English" }`，随界面语言自动选。
- `author` 支持 `"名字"` 或 `{ "name": "...", "url": "..." }`。
- `min_version`：最低软件版本，**一般不写**（省略 = 不限制）；写了高于当前版本的值会让扩展被拒绝加载并提示升级。

## 12. 安装与开发辅助

- 扩展包可以叫 `.runaext`（就是 zip），也继续支持 `.zip`；设置页「导入 zip 包…」、或命令行 `RunAny_RS.exe --install-ext <文件夹或 .runaext/.zip>` 都能装（装完自动打开扩展中心）。
- 扩展中心里每个扩展有「选项」「测试运行」（用面板里填的「测试用选中文字」，留空用剪贴板文本，只显示返回值不执行粘贴/复制结果；JS/外部脚本都能测）、「打开目录」「卸载」。
- 新建脚本模板现在生成的是内嵌 JS 模板（`runtime: "js"`），不再需要 Python。
