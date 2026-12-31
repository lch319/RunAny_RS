# RunAny_RS

<img src="assets/icon.png" width="96" alt="RunAny_RS">

![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011-0078D4?style=for-the-badge&logo=windows11&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-GPUI-orange?style=for-the-badge&logo=rust&logoColor=white)
![Release](https://img.shields.io/github/v/release/lch319/RunAny_RS?style=for-the-badge&label=Release&color=brightgreen)
![Stars](https://img.shields.io/github/stars/lch319/RunAny_RS?style=for-the-badge&logo=github&color=yellow)
![Downloads](https://img.shields.io/github/downloads/lch319/RunAny_RS/total?style=for-the-badge&color=blueviolet)
![License](https://img.shields.io/github/license/lch319/RunAny_RS?style=for-the-badge&color=orange)

**简体中文** | 国内镜像：[Gitee](https://gitee.com/lch319/RunAny_RS)（源码、在线扩展与发行包同步托管，软件更新可在设置里选择 Gitee / GitHub / 智能判断）

**RunAny_RS 重写自 [RunAny](https://github.com/hui-Zz/RunAny)（AutoHotkey），是一套纯 Rust、基于 GPUI 原生渲染的 Windows 快捷启动菜单。** 常用程序、文件夹、脚本和常规动作全部收进一张随手唤出的多列菜单：一次按键、一次点击就完成。它保留了同类工具的核心体验，同时在界面、响应速度和配置方式上重新做了设计。纯绿色便携，解压即用，配置是可读可 diff 的 JSON 文件。

当前面向 **Windows 10 / 11**。

## 为什么选择 RunAny_RS

### 最顺手的操作，收进一张菜单

每天重复的动作不该来回切换窗口、翻找文件夹。RunAny_RS 用多列级联菜单把高频操作集中到一起，弹出即用、选完即走。

- **多列级联**：一列放不下就自动展开子列，四列、五列还能顺畅浏览，自动避开屏幕边缘。
- **选中什么，菜单就变成什么**：选中文件、图片、网址、颜色、JSON、特定窗口……只显示当下用得上的项。
- **置顶与悬浮**：菜单可以钉在桌面上连续操作，也可以把任意一项变成桌面悬浮按钮。
- **全局快捷键、局部快捷键、热字符串**：全局随时呼出；局部只在指定窗口 / 程序存在时生效；热字符串敲完即展开。

### 快捷键直接执行，不弹菜单

并不是每次操作都要先打开菜单。给常用的菜单项配一颗快捷键或一条规则，按下就直接执行。

- **触发快捷键**：每个菜单项都能单独绑定全局快捷键，支持左右修饰键、鼠标键（中键 / 侧键）和生效条件。
- **一键直达**：抓取选中内容后按规则表判断（正则 / 网址 / 文件 / 颜色 / IP / 后缀…），命中第一条就执行。
- **按住键点击**：对某一项设置任意组合键（`Ctrl`、`CapsLock`、`F8`、鼠标中键…），按住它再点这一项就执行另一条功能；支持与全局手势共存。
- **极简搜索框**：用快捷键呼出独立的搜索窗口，边打边筛，回车执行。

### 强大的动作系统

六种动作加上占位符和动作链，覆盖绝大多数启动器和自动化需求。

- **动作类型**：运行程序、打开网址、发送按键、发送文本、内置动作、运行脚本（AutoHotkey v1 / v2）。
- **动作链**：一个菜单项可以挂多条动作，每条可设间隔延迟、可单独测试，前一条执行完再走下一条。
- **占位符**：`{selection}`、`{clipboard}`、`{path}`、`{date}`、`{env:NAME}`……随时把当前选中的文字、剪贴板、时间等带进命令。
- **运行选项**：管理员权限、工作目录、窗口状态、已在运行时激活 / 重启，一条菜单项全部搞定。

### 所见即所得的可视化编辑

不用背配置格式，菜单和外观都能直接改。

- **编辑模式**：在菜单里按快捷键进入编辑模式，双击直接编辑、选中再点原地重命名，支持拖拽排序、多选批量移动 / 删除、右键隐藏和复制粘贴。
- **图形化菜单项编辑器**：基本信息、图标、快捷键、抓手、生效条件、上下文菜单动作……一个窗口改完。
- **自动规则与文件夹生成**：子菜单内容可以由文件夹决定，也可以按规则自动生成。
- **多套菜单配置**：配置随时切换、导入导出、备份恢复，也能直接读取原版 `RunAny.ini`。

### 界面现代，细节可控

- **原生 GPU 渲染**：GPUI 原生界面，不依赖 WebView 或浏览器内核，圆角、阴影、透明度和明暗主题全部原生绘制。
- **主题配色**：内置多套浅色 / 深色主题，也可以逐项调整颜色、字号、行高、列宽、圆角和透明度，支持跟随系统。
- **悬浮桌面按钮**：把常用项钉在桌面角落，支持拖动、调整大小、右键菜单和悬停提示。
- **悬停提示**：鼠标停一会儿弹出内容卡片，模板可自定义，支持按住键点击提示、路径和快捷键说明。
- **轻量常驻**：单个 exe、零依赖，启动器本身只做轻量本地处理；Everything 作为可选的路径搜索加速。

## 界面预览

### 多列弹出菜单

![多列弹出菜单](docs/images/menu.png)

**多列级联**  
主菜单、子菜单和分组列一眼看清，菜单项自动适配宽度。

### 深色主题

![深色主题](docs/images/menu-dark.png)

**深色主题**  
同一套菜单在深色配色下依然清晰，跟随系统或固定明暗都可以。

### 编辑模式与极简搜索

<table>
<tr>
<td width="42%" valign="top">
<img src="docs/images/menu-edit.png" alt="编辑模式">
<br>
<b>编辑模式</b><br>
拖动调整布局、双击编辑、多选批量操作，不离开菜单就能改。
</td>
<td width="58%" valign="top">
<img src="docs/images/quick-search.png" alt="极简搜索">
<br>
<b>极简搜索</b><br>
按快捷键呼出搜索框，边打字边筛选菜单项，回车直接执行。
</td>
</tr>
</table>

### 菜单项编辑窗口

![菜单项编辑](docs/images/editor.png)

**编辑菜单项**  
左侧基本信息、图标、快捷键和生效条件，右侧动作链编辑和逐条测试。

### 设置与外观

![设置-菜单项](docs/images/settings-items.png)

**菜单项管理**  
搜索、筛选、批量增删改，列表里直接显示子菜单、选中条件和按住键点击等标记。

![设置-外观](docs/images/settings-appearance.png)

**主题与外观**  
内置多套配色方案，颜色、字号、列宽、行高、透明度和圆角都可以按自己的习惯调整。

## 开始使用

前往 [下载页面](https://github.com/lch319/RunAny_RS/releases) 下载最新版本：

- **绿色便携版**：解压 `RunAny_RS-<版本>.zip` 到任意目录，双击 `RunAny_RS.exe`。
- 首次运行会在同目录生成 `settings.json` 和 `menus/默认.runa`。
- `Everything64.dll` 建议和 exe 放在一起：菜单项只写文件名时，用它快速解析完整路径；没有它也能用，只是少了一层搜索加速。

默认按 **`` ` ``**（反引号）在鼠标位置弹出菜单；托盘图标左键也能呼出，右键是托盘菜单。呼出键可以在 **设置 → 热键** 里修改。

> 首次打开菜单前会抓取当前选中的内容，如果没有选中文字，菜单会稍等片刻再弹出，这是正常现象。

更多说明见 **[docs/使用说明.md](docs/使用说明.md)**。

## 命令行

```bash
RunAny_RS.exe --menu                 # 弹出菜单（当前配置）
RunAny_RS.exe --menu 工作             # 弹出「工作」那套配置
RunAny_RS.exe --run "打开设置"         # 直接执行某个菜单项（按名字或 id）
RunAny_RS.exe --run 工作:custom-12    # 在指定配置里执行（也支持中文冒号）
RunAny_RS.exe --search               # 打开极简搜索框
RunAny_RS.exe --settings             # 打开设置窗口
RunAny_RS.exe --settings 常规         # 直接落到某一页（中英文都认）
RunAny_RS.exe --settings 常规:禁用应用  # 直接落到某一页的某个页签（也可分成两个参数）
```

已经有实例在运行时不会重启，命令会转交给正在运行的实例。

## 扩展中心

菜单项的动作可以来自**扩展**：在 **设置 → 扩展中心** 里安装、启用，然后在菜单项编辑器里把动作类型选成「扩展动作」即可，参数表单会按扩展声明自动生成。

- **无代码 JSON 动作**：一个 `manifest.json` 组合现有动作（运行程序 / 打开网址 / 发送按键 / 发送文本 / 内置动作），`params` 暴露参数，模板里用 `{params.键}` 引用。
- **内嵌 JS 脚本（推荐）**：程序内置 QuickJS，直接写 `script: { runtime: "js", code: "..." }` 或 `main.js`，无需用户装任何解释器；`runany` 宿主对象提供 input/params/options/copy/paste/fetch/run/spawn/fs/storage/notify 等，按 `permissions` 真正鉴权。
- **外部脚本**：也支持任意解释器（Python / AutoHotkey / PowerShell / Node …），上下文 JSON 走 stdin（同时写到临时文件，路径在 `RUNANY_EXT_CONTEXT` 且作为最后一个参数），stdout 输出一行 JSON；自带超时与进程树清理。
- **扩展级选项**：`options` 支持 text / secret / path（自动探测）/ number / range / bool / select；密钥单独存 `extensions-secrets.json`，不进菜单与备份。
- **门禁与结果管道**：`requires`（text / url / email / file / folder / option-键=值 / 取反）+ `regex` 自动隐藏并收窄选中内容；`after` 支持 show / copy / paste / preview-result。
- **权限确认**：脚本扩展声明的权限（网络 / 文件 / 剪贴板 / 启动程序 / 系统命令）首次启用时弹窗列出并确认。
- **在线扩展**：从索引（默认本仓库 `extensions/index.json`）搜索、一键安装 / 更新，校验 sha256；也支持导入 zip、从文件夹安装、卸载。
- **开发者模式**：一键生成动作 / JS 模板，可填测试选中文字「测试运行」；保存后热重载；「最近运行」记录每次脚本执行结果与耗时；支持 `.runaext` 扩展包与命令行 `--install-ext`。
- **图标与多语言**：扩展图标支持 `text:译` / 内联 SVG / 本地图片 / iconify（自动缓存）；名称、描述、参数与选项标签支持 `{ "zh-CN": …, "en": … }` 多语言。
- **让 AI 帮你写**：扩展中心内置「复制 AI 提示词」，发给任意 AI 并补上自己的需求，就能按规范生成 `manifest.json` / 脚本。

详细规范见 [docs/extensions.md](docs/extensions.md) 与 [AI 提示词](docs/extensions-ai-prompt.md)，官方示例在 [extensions/examples](extensions/examples)。

## 和原版 RunAny 的区别

| | 原版 RunAny | **RunAny_RS** |
|---|---|---|
| 运行环境 | 需要 AutoHotkey | **单个 exe**，零依赖 |
| 界面渲染 | AHK 控件 / 自绘 | **GPUI 原生 GPU 渲染**：圆角、明暗主题、跟随系统 |
| 配置格式 | `.ini` | **JSON**（`settings.json` + `menus/*.runa`，可读、可 diff） |
| 菜单编辑 | 修改 ini | **图形编辑器**：拖拽排序、批量操作、逐条测试 |
| 选中判断 | 正则 | **规则表**：正则 / 网址 / 文件 / 颜色 / JSON / IP / 后缀 |
| 原版配置 | — | **直接读取 `RunAny.ini`** |

## 反馈与建议

使用中遇到问题，或有希望增加的功能，欢迎在 [问题反馈页面](https://github.com/lch319/RunAny_RS/issues) 留言。

## 社区交流

欢迎加入 **RunAny_RS 交流群**，交流使用体验、提出建议、了解后续开发进展。

**RunAny_RS 交流群**  
群号：246308937

<img src="docs/images/qq-group.png" width="240" alt="RunAny_RS 交流群二维码，群号 246308937">

打开 QQ 搜索群号 **246308937**，或扫描上面的二维码加入。也可以在软件的 **设置 → 关于 → 交流群** 里查看同一张二维码，点「复制群号」即可复制群号。

## 开发与构建

需要 Rust 工具链、Visual Studio 的「使用 C++ 的桌面开发」工作负载和 Windows SDK。

```bash
git clone https://github.com/lch319/RunAny_RS.git
cd RunAny_RS

# 开发调试版本
cargo run

# 常规发布版本，产物在 target/release/RunAny_RS.exe
cargo build --release

# 测试
cargo test --release
```

发布用的极致体积构建（只用于打包上传）：

```bash
cargo build --profile dist -j 1
```

## 许可

[MIT](LICENSE)

> 第三方组件：[GPUI](https://github.com/zed-industries/zed)（Apache-2.0）、
> [Everything SDK](https://www.voidtools.com/support/everything/sdk/)（voidtools 许可，DLL 见 `third_party/everything-sdk/`）。
