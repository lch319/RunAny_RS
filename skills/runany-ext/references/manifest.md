# manifest.json 与扩展机制

## 目录结构

```
extensions/
└── author.my-ext/          # 文件夹名必须等于 manifest.id
    ├── manifest.json       # 必须
    ├── main.js             # script.main 指向的 JS（推荐）
    ├── README.md           # 可选
    └── icon.png / icon.svg # 可选（manifest.icon 不写就找 icon.png）
```

安装位置：程序目录 `extensions/<id>/`（`extensions::root()` 取 exe 同目录）。状态存 `extensions-state.json`，`secret` 选项存 `extensions-secrets.json`，扩展数据存 `extensions-data/<id>/`（`runany.dataDir`，缓存在其下 `cache/`）。

## 完整字段

```json
{
  "id": "author.my-ext",
  "name": "显示名（可多语言映射 {zh-CN,en}）",
  "version": "1.0.0",
  "api": 1,
  "author": { "name": "作者", "url": "https://..." },
  "description": "一句话说明（可多语言映射）",
  "icon": "text:译",
  "tags": ["文本"],
  "permissions": [],
  "provides": [],
  "after": "auto",
  "requires": [],
  "regex": "",
  "options": [],
  "params": [],
  "actions": [],
  "script": null
}
```

- `id`：必填，小写英文/数字/`-`/`_`/`.`，≤64 字符；文件夹名必须一致。
- `api`：固定 `1`（必填）。
- `icon`：`text:译`（≤2 字，最稳）/ 内联 `<svg …>`（≤16 KB）/ 扩展目录内图片相对路径 / `iconify:<set>:<name>`（联网缓存，失败回退首字）。
- `permissions`：只写真正用到的，未知权限拒绝加载。可用：`network, files, clipboard, run, shell, dialog, audio, extensions, system`。首次启用弹确认框；JS 运行时对每个宿主调用做真实检查。
- `provides`：可选，能力说明字符串数组（`runany.extensions.list()` 返回里可见）。
- `min_version`：**默认不写**。
- `actions` 与 `script` 只能二选一。

## params（每个菜单项一份）

```json
{ "key": "query", "label": "搜索内容", "type": "text", "default": "{selection}", "placeholder": "要搜什么" }
```

- `type`: `text`（默认）/ `number`（`min/max/step`）/ `select`（`options: ["a", {"value":"a","label":"甲"}]`）/ `bool`。
- `default` 可写全局占位符 `{selection}` `{clipboard}` `{date}` `{time}` `{env:NAME}` 等。
- 无代码动作模板中用 `{params.键}`，URL 里用 `{params_enc.键}`。JS 里不替换，直接读 `runany.params.键`（已展开占位符）。

## options（扩展级，在扩展中心「选项」填一次）

```json
{ "key": "api_key", "label": "API Key", "type": "secret", "default": "", "placeholder": "sk-…" }
```

- `type`: `text` / `secret`（只存 `extensions-secrets.json`）/ `path`（界面有选择与自动探测）/ `number` / `range`（`min/max/step/unit`）/ `bool` / `select`（`options`）。
- `path` 的 `detect`: `{ "env": ["MY_EXE"], "executable": "mytool.exe", "app_names": ["MyTool"], "candidates": ["%LOCALAPPDATA%\\MyTool\\mytool.exe"] }`，依次试：环境变量 → candidates → 注册表 App Paths → PATH。
- JS 里通过 `runany.options.键` 读（全是字符串，数字要 `Number(...)`；布尔是 `"true"` / `"1"`）。

## requires / regex（显示门禁与文本收窄）

`requires` 数组全部满足才显示，并收窄文本：

| 写法 | 含义 |
|---|---|
| `text` | `runany.input.text` 非空 |
| `url` | 选区里提取第一个网址（`www.` 补 `http://`） |
| `isurl` | 整段就是一个网址 |
| `email` | 提取邮箱 |
| `path` / `file` / `folder` | 选区是存在的路径 / 文件 / 文件夹 |
| `paste` | 不限 |
| `!xxx` | 取反 |
| `option-键=值` | 选项满足才显示（值可省略=开/非空） |

`regex`：对选区匹配，不匹配不显示；`runany.input.text` 变成第 1 捕获组（无捕获组则整个匹配）。原全文在 `runany.input.fullText`。不满足时菜单项隐藏，热键直跑会弹提示。

## after（结果管道）

| after | 行为 |
|---|---|
| `auto`（默认） | `message` 弹气泡；`clipboard` 写剪贴板；`result` 作为气泡文字（截 300 字） |
| `show-result` | `result` 作为气泡文字（≤300 字） |
| `copy-result` | `result` 写剪贴板（无 `message` 时提示「已复制结果」） |
| `paste-result` | `result` 通过剪贴板粘贴到前台窗口（自动还原剪贴板） |
| `preview-result` | `result` 用 GPUI 结果卡片显示（自动识别 Markdown / JSON，带复制/关闭） |

**注意**：只要脚本调了 `runany.showUI / showText / showImage`，卡片优先，不再走气泡和 `after`。

## 无代码 JSON 动作（`actions[]`）

```json
{ "kind": "Url", "value": "https://www.bing.com/search?q={params_enc.query}" }
```

`kind`: `Run`（`value` 为程序/命令；`params` 可带 `{"mode":"ahk"|"cmd"}`、`{"runas":"1"}`、`{"workdir":"…"}`）、`Url`、`Keys`、`Text`、`Builtin`。可加 `delay_ms`。

## 外部脚本协议（`script.command`，一般不用）

- `command`: 数组或字符串；`args` 追加；工作目录 = 扩展目录；`{ext_dir}` `{context}` 占位符可用。
- 输入：stdin 的上下文 JSON（同时写临时文件，路径在 `RUNANY_EXT_CONTEXT` 和最后一个命令行参数）。
- 输出：stdout 最后一行 JSON `{ok, message, clipboard, result, error}`；退出码非 0 且无 JSON 取 stderr 末尾。

## JS 脚本配置

```json
"script": { "runtime": "js", "main": "main.js", "timeout_ms": 8000 }
```

或 `"code": "return ...;"` 内联（`main` 与 `code` 都写时优先 `code`）。`timeout_ms` 默认 8000（100~60000），超时强杀并报错。

## 安装 / 调试

- 界面：设置 → 扩展中心 →「从文件夹安装…」「导入 zip 包…」（`.zip` / `.runaext`）→ 启用 → 菜单项编辑器把动作类型改为「扩展动作」。
- 命令行：`RunAny_RS.exe --install-ext <文件夹或 .runaext/.zip>`，装完自动打开扩展中心。
- 扩展中心面板：「选项」「测试运行」（填测试选中文字，留空用剪贴板文本，只显示返回值不粘贴/复制）、「打开目录」「卸载」「运行日志」。
- 模板：`extensions::create_template(name, true)` 生成 manifest.json + main.js（卡片交互模板）+ README.md。
- 发版 / 编译（项目规则）：版本号写 `Cargo.toml`；`cargo build --profile dist -j 1`；不用 UPX；zip 只含 exe + Everything64.dll 且外层套 `RunAny_RS/`；`gh` 不可用，`git` 不在本机 PATH。