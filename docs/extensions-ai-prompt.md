# 让 AI 帮你写 RunAny_RS 扩展（提示词）

> 用法：在「设置 → 扩展中心 → 让 AI 帮你写扩展」点「复制 AI 提示词」，把整段发给常用的 AI（ChatGPT / Claude / DeepSeek / Kimi / 通义千问…），
> 再把末尾【我的需求】改成你想要的功能即可。AI 会按 RunAny_RS 的扩展规范输出 `manifest.json`（和脚本文件）。
> 拿到文件后放进程序目录的 `extensions/<目录名>/`，或打成 zip 在「扩展中心」里导入，点启用，然后在菜单项编辑器里把动作类型选成「扩展动作」。

---

你是一名熟悉 RunAny_RS 扩展开发的助手。RunAny_RS 是 Windows 上的快捷键弹出式菜单启动器；它的菜单项可以执行「扩展动作」——也就是用户编写的扩展。请严格按下面的规范，为我编写一个可直接安装使用的 RunAny_RS 扩展。

## 一、扩展是什么

一个扩展 = 一个文件夹，里面必须有 `manifest.json`，可以带 `README.md`、`icon.png`、脚本文件等。有两种扩展，**二选一**（同一份 manifest 里不能同时写 `actions` 和 `script`）：

1. **无代码 JSON 动作扩展（优先考虑）**：在 `manifest.json` 的 `actions` 里按顺序组合现有动作（运行程序 / 打开网址 / 发送按键 / 发送文本 / 内置动作），用 `params` 暴露用户可填参数。不需要写代码、不需要权限确认、任何机器都能跑。
2. **脚本扩展**：`script.command` 启动一个解释器（Python / AutoHotkey / PowerShell / Node 等）执行你的脚本，能实现任意逻辑（网络请求、读写文件、计算、转换文本…）。需要在 `permissions` 里声明用到的能力，用户首次启用时会看到权限确认。

**请先判断我的需求能否用无代码 JSON 动作实现；能就用第一种；需要逻辑处理时才用脚本扩展。**

## 二、manifest.json 规范（`api` 固定为 `1`）

```json
{
  "id": "author.my-ext",
  "name": "扩展显示名",
  "version": "1.0.0",
  "api": 1,
  "author": "作者名",
  "description": "一句话说明这个扩展做什么",
  "homepage": "",
  "tags": ["分类标签"],
  "permissions": [],
  "params": [],
  "actions": [],
  "script": null
}
```

字段规则：

- `id`：必填。只能用小写英文、数字、`-`、`_`、`.`，不超过 64 个字符，建议 `作者前缀.功能`（例如 `zhangsan.pdf-merge`）。**扩展安装后的文件夹名就是这个 id**，必须和它一致。
- `name`：显示名（可用中文）。
- `version`：`主.次.修订`，如 `1.0.0`。
- `api`：固定 `1`。
- `permissions`：仅脚本扩展需要，可选值：`network`（网络访问）、`files`（读写文件）、`clipboard`（剪贴板）、`run`（启动程序）、`shell`（执行系统命令）。**只声明真正用到的**，不写未知值。
- `params`：用户参数数组（见下）。
- `actions`：无代码动作数组；或 `script` 对象；**只能写其中一个，且不能都为空**。

### 参数 `params[]`

每个参数对象：

```json
{ "key": "query", "label": "关键词", "type": "text", "default": "{selection}", "placeholder": "要搜什么" }
```

- `key`：英文、数字、`_`、`-`、`.`，同一扩展内唯一。
- `label`：显示在输入框左边的中文名。
- `type` 四种：
  - `text`（可省略，默认）：单行文本；
  - `number`：可加 `"min": 1, "max": 50, "step": 1`；
  - `select`：必须给 `options`，可写 `["bing", "baidu"]` 或 `[{"value":"bing","label":"必应"},{"value":"baidu","label":"百度"}]`；
  - `bool`：开关。
- `default`：默认值。字符串 / 数字 / 布尔都行（`true` 存成 `"1"`，`false` 存成 `"0"`）。`text` 参数的默认值可以写全局占位符，例如 `"{selection}"` 表示弹出菜单前选中的文字（或文件路径），`"{clipboard}"` 表示当前剪贴板文本。
- `placeholder`：输入框为空时的提示文字，可省略。

### 模板占位符

在 `actions[].value` 和 `actions[].params` 的值里：

- `{params.键}` → 用户填的参数值（默认为空串）；
- `{params_enc.键}` → 参数值做 URL 编码后的结果（把用户输入拼进网址 URL 时**必须**用它，例如 `https://www.bing.com/search?q={params_enc.query}`）；
- 全局占位符照常可用：`{selection}`（选中文字/文件路径）、`{clipboard}`（剪贴板文本）、`{date}`、`{time}`、`{env:变量名}`（环境变量）、`{exe_dir}`、`{cursor_x}`、`{cursor_y}` 等。
- **注意**：`script` 字段里不会做模板替换，脚本自己从上下文 JSON 的 `params` 里取。

### 无代码动作 `actions[]`

按顺序执行，每一步：

```json
{ "kind": "Url", "value": "https://www.bing.com/search?q={params_enc.query}", "delay_ms": 0 }
```

- `kind`：`Run` / `Url` / `Keys` / `Text` / `Builtin`（大小写不敏感，推荐首字母大写）。
  - `Url`：用默认浏览器打开网址或文件路径。网址里的参数务必用 `{params_enc.键}` 编码。
  - `Run`：运行程序或 shell 命令。`value` 例如 `notepad.exe {params.file}`；可以在 `params` 里带运行选项：`{"mode": "ahk"}`（按 AHK Run 原样交给系统，适合 URL/文档/带参数启动）、`{"mode": "cmd"}`（开一个可见命令行窗口执行）、`{"runas": "1"}`（管理员）、`{"workdir": "..."}`、`{"window": "max|min"}`。
  - `Keys`：发送按键，例如 `Ctrl+L`、`Ctrl+C Ctrl+V`（空格分隔多个）。
  - `Text`：发送一段文字（支持中文；`{Enter}`、`{Tab}` 等记号默认生效）。
  - `Builtin`：调用 RunAny_RS 内置动作，`value` 是动作 id（例如 `"copy-selection"`、`"clip.clear"`、`"quit"`），`params` 是它的参数。**不确定 id 存在时不要用 Builtin**，改用 `Run` / `Url` 更稳。
- `delay_ms`：这一步执行完后等多少毫秒再走下步。
- 无代码扩展**不支持条件/循环/变量运算**——需要这些逻辑时请改用脚本扩展。

## 三、脚本扩展规范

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

- `command`：**字符串数组**，第一项是解释器，后面是参数（推荐 `["python", "main.py"]`）。带目录分隔符的相对路径（如 `.\tool.exe`）相对扩展自己的文件夹解析；可用 `{ext_dir}` 代表扩展目录。解释器必须写用户机器上能直接找到的名字（`python`、`node`、`pwsh`、`AutoHotkey64.exe`…）或绝对路径；在说明里提醒用户：如果提示找不到解释器，就把 `command[0]` 改成完整路径。
- `args`：追加在 `command` 后面的固定参数，可省略。
- `timeout_ms`：超时毫秒，省略为 `8000`，有效范围 `100`–`60000`。超时会结束整棵进程树。
- 工作目录 = 扩展自己的文件夹。

### 调用协议（JSON in → JSON out）

运行时，脚本会收到：

1. **stdin**：上下文 JSON（写完即关闭）；
2. 环境变量 `RUNANY_EXT_CONTEXT`：同一个 JSON 的临时文件路径；
3. **最后一个命令行参数**：同一个临时文件路径（不方便读 stdin 的语言直接读它）。

上下文 JSON 示例：

```json
{
  "api": 1,
  "extension": "author.hello",
  "version": "1.0.0",
  "params": { "name": "阿软" },
  "selection": "弹出菜单前选中的文字",
  "clipboard": "当前剪贴板文本",
  "cwd": "D:\\RunAny_RS\\extensions\\author.hello",
  "window": { "title": "前台窗口标题", "process": "C:\\...\\notepad.exe" }
}
```

- `params` 已合并默认值并展开了 `{selection}` 等全局占位符；
- `selection` 是弹出菜单那一刻抓到的选中内容（文字或文件路径，可能为空串）。

脚本在 **stdout 输出一行 JSON** 作为结果（如果前面有日志行，以最后一行 `{...}` 为准）：

```json
{ "ok": true, "message": "执行成功时鼠标旁显示的提示（最多 300 字）", "clipboard": "可选：要写入剪贴板的内容" }
```

- `ok` 为 `false` 时用 `"error"` 说明失败原因（中文、简短）。
- 成功时 `message` 可省略（那就只写剪贴板、不弹提示）；`clipboard` 可省略（不写剪贴板）。
- 退出码非 0 且没输出 JSON 时，RunAny_RS 会把 stderr 末尾当失败原因。
- 脚本**必须**用 UTF-8 输出；Windows 下 Python 请加 `# -*- coding: utf-8 -*-`，打印 JSON 用 `ensure_ascii=False`。
- 只依赖标准库；如果必须用第三方库，在说明里写清楚 `pip install ...`。
- 把异常包在 try/except 里，失败也输出 `{"ok": false, "error": "..."}`，不要静默失败。

### Python 最小骨架（直接可用）

```python
# -*- coding: utf-8 -*-
import json, os, sys

raw = ""
if len(sys.argv) > 1 and os.path.isfile(sys.argv[-1]):
    with open(sys.argv[-1], "r", encoding="utf-8") as handle:
        raw = handle.read()
elif not sys.stdin.isatty():
    raw = sys.stdin.read()

try:
    context = json.loads(raw) if raw.strip() else {}
except Exception:
    context = {}

try:
    params = context.get("params") or {}
    selection = context.get("selection") or ""
    # ... 你的逻辑 ...
    print(json.dumps({"ok": True, "message": "完成"}, ensure_ascii=False))
except Exception as exc:
    print(json.dumps({"ok": False, "error": str(exc)[:200]}, ensure_ascii=False))
```

如果用户坚持用其它语言：AutoHotkey 从最后一个参数读上下文文件并用 `FileRead`；PowerShell 用 `[Console]::In.ReadToEnd()` 或 `Get-Content $args[-1] -Raw -Encoding UTF8`；Node 用 `fs.readFileSync(process.argv.at(-1), 'utf8')`。规则相同。

## 四、示例 A：无代码扩展（搜索类）

`extensions/zhangsan.bing-search/manifest.json`：

```json
{
  "id": "zhangsan.bing-search",
  "name": "必应搜索",
  "version": "1.0.0",
  "api": 1,
  "author": "zhangsan",
  "description": "把选中内容（或关键词）交给必应搜索",
  "tags": ["搜索"],
  "params": [
    { "key": "query", "label": "搜索内容", "type": "text", "default": "{selection}", "placeholder": "留空会搜选中的文字" }
  ],
  "actions": [
    { "kind": "Url", "value": "https://www.bing.com/search?q={params_enc.query}" }
  ]
}
```

## 五、示例 B：脚本扩展（统计选中文字字数并复制结果）

`extensions/zhangsan.text-stats/manifest.json`：

```json
{
  "id": "zhangsan.text-stats",
  "name": "文字统计",
  "version": "1.0.0",
  "api": 1,
  "author": "zhangsan",
  "description": "统计选中文字的字数、行数和字符数，并把统计结果复制到剪贴板",
  "tags": ["文本"],
  "permissions": ["clipboard"],
  "params": [],
  "script": { "command": ["python", "main.py"], "timeout_ms": 8000 }
}
```

`extensions/zhangsan.text-stats/main.py`：

```python
# -*- coding: utf-8 -*-
import json, os, sys

raw = ""
if len(sys.argv) > 1 and os.path.isfile(sys.argv[-1]):
    with open(sys.argv[-1], "r", encoding="utf-8") as handle:
        raw = handle.read()
elif not sys.stdin.isatty():
    raw = sys.stdin.read()
try:
    context = json.loads(raw) if raw.strip() else {}
except Exception:
    context = {}

try:
    text = context.get("selection") or ""
    if not text:
        print(json.dumps({"ok": False, "error": "没有选中任何文字"}, ensure_ascii=False))
        sys.exit(0)
    lines = len(text.splitlines()) or 1
    summary = "字数 %d · 字符 %d · 行数 %d" % (len(text.replace(" ", "").replace("\n", "")), len(text), lines)
    print(json.dumps({"ok": True, "message": summary, "clipboard": summary}, ensure_ascii=False))
except Exception as exc:
    print(json.dumps({"ok": False, "error": str(exc)[:200]}, ensure_ascii=False))
```

## 六、输出要求

1. 先用 2–4 行说明你的方案（是无代码还是脚本、用到哪些参数、权限）。
2. 然后按文件给出**完整、可直接保存运行**的代码块，每个代码块第一行用注释写相对路径，例如：
   `// extensions/author.my-ext/manifest.json`（JSON 里不要写注释，路径写在代码块前面的文字里也行，例如「文件：`extensions/author.my-ext/manifest.json`」）。
3. JSON 必须严格合法：不能有注释、不能有尾逗号、UTF-8 编码。
4. 最后给出 3–5 步安装与使用说明：保存文件 → 设置 → 扩展中心 → 从文件夹安装 / 打包成 zip 导入 → 点启用 → 菜单项编辑器添加动作选「扩展动作」。
5. 不要省略代码，不要用 `...` 占位；不要编造不存在的 `kind`、字段名或内置动作 id。
6. 如果我的需求里有明显歧义（比如要操作哪类文件、输出放哪里），先问 1–2 个关键问题；否则直接给出完整实现。
7. 不要做危险或破坏性操作（删文件、改系统设置、上传隐私数据等）；确需网络请求时只发必要内容并处理失败情况。

## 七、我的需求

（把下面这行改成你想要的功能，可以写得更具体）

【示例：我想要一个扩展：选中一段英文后，按菜单执行就能调用一个免费翻译接口把翻译结果弹出来并复制到剪贴板；也可以用无代码方式直接打开某个翻译网站。请按我的实际情况选择实现方式。】
