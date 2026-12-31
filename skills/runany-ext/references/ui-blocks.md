# 结果卡片 UI 文档模型（`runany.showUI(doc)` / `runany.patchUI(id, patch)`）

`doc` 是 JSON 对象，用声明式块拼出 GPUI 原生卡片（跟随软件明暗主题、圆角、可滚动、自动测高与防出屏）。`showText` / `showImage` / `after: "preview-result"` 都基于同一套模型。脚本运行期间可以多次调用 `showUI` 实时刷新，或用 `patchUI` 按块 `id` 局部更新（见后文「实时刷新与 patchUI」）。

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
  "state": { "requestId": "req-1" },
  "header": { "type": "col", "children": [ ... ] },
  "blocks": [ ... ],
  "actions": { ... }
}
```

| 字段 | 取值 | 说明 |
|---|---|---|
| `title` | 字符串 | 空则用扩展名 |
| `subtitle` | 字符串 | 标题下小灰字；写了 `subtitle` 标题栏为 52px 双行，不写则为 40px 紧凑单行标题栏（想紧凑就别写） |
| `icon` | emoji / 字符 | 左侧 32×32 圆角图标块，颜色跟 `accent`；不写时用淡色 `✦` |
| `accent` | `blue`(默认) `green` `amber` `red` `purple` `pink` `gray` | 图标、标题栏底色与强调色 |
| `width` | 260~900，默认 400 | 初始卡片宽度（也可写到 `window.width`） |
| `maxHeight` | 120~1000，默认 600 | 初始高度上限，超出则 body 内部滚动（也可写到 `window.maxHeight`） |
| `position` | `cursor`(默认) / `center` | 首次出现的位置：贴鼠标（右下，放不下自动翻到左/上并夹在屏内）或屏幕居中 |
| `footer` | 字符串 | 底部灰色小字 |
| `showHeader` | bool，默认 `true` | `false` 时隐藏标题栏，只保留右上角的最小拖拽/钉住/关闭条 |
| `header` | 单个块对象（不是数组） | 固定在滚动区上方、不随正文滚动的顶部区域；通常写 `col`（也可 `row`/`box` 等任意块）。底部自带分隔线，左右留白与正文一致，高度计入窗口测量；可放输入框、语言栏、工具栏按钮等控件。可以给 header 里的块写 `id` 供 `patchUI` 定位；非对象忽略 |
| `state` | 任意 JSON 值（通常对象） | 不参与渲染；交互事件回传时原样放进 `runany.ui.event.state`（缺省 `null`）。适合保存逐项加载的中间结果、请求 id、原文等跨交互数据；更新卡片时重新给 `state`，或用 `patchUI("__root", { state: ... })` 更新 |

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
| `rememberPosition` | `false` | 把窗口位置、尺寸存到扩展数据目录的 `window-state.json`，下次打开恢复（屏幕外/过小会自动回退到默认定位；固定尺寸窗口不恢复旧尺寸）。**只记位置/尺寸，不保存也不恢复图钉置顶状态** |
| `closeOnBlur` | `true` | 失焦自动收起；**脚本运行中失焦也会关闭**（之后本轮迟到的 `showUI`/`patchUI`/最终结果会被忽略，不再自动弹窗）。点标题栏图钉后忽略失焦收起，再点取消（切换只变图钉高亮，不弹状态提示条） |
| `alwaysOnTop` | `false` | 为 `true` 时卡片显示期间**始终置顶**（包括运行中刷新时；取消图钉也不会沉下去）。为 `false` 时由图钉控制临时置顶/钉住（保持旧手感） |
| `showPin` | `true` | 显示标题栏图钉按钮：切换「钉住 / 失焦不关闭」（不持久化）；`alwaysOnTop: true` 时图钉不改变始终置顶 |
| `showCopy` | `false` | 显示标题栏 ⧉ 复制按钮：把标题、正文各块的文字拼成纯文本复制到剪贴板 |
| `minWidth` / `minHeight` | `300` / `180` | 用户拖拽缩放时的最小逻辑尺寸 |
| `width` / `maxHeight` | — | 与顶层同名（优先读顶层） |

其他行为：
- 标题栏（含图标与标题区域）可拖动；标题栏按钮（内置 SVG 图钉 / 关闭图标）不触发拖动。
- 窗口四边/四角有透明拖拽手柄（`resize: "fixed"` / `resizable: false` 时隐藏，窗口尺寸固定不可拖拽）。拖拽缩放期间会节流并实时同步新尺寸给内容排版；Win10 下松手后再统一裁剪圆角。
- 窗口缩放后：`responsive: true`（默认）内容宽度跟随窗口重新排版；`responsive: false` 时内容保持 `contentWidth`，窗口放不下会出现可拖拽的半透明水平/垂直滚动条（悬停/拖拽变强调色）。
- 拖拽或缩放结束后如果 `rememberPosition: true`，会写盘保存**位置与尺寸**（不保存图钉/置顶状态）。
- 标题栏右侧：`showCopy` 开启时 `⧉` 复制，`showPin` 开启时图钉（只控制失焦不关闭），最后是 `✕` 关闭；`Esc` 随时关闭；`closeOnBlur: true` 且未钉住时失焦也会关闭（运行中同样关闭，关闭后本轮迟到更新被忽略）。
- 脚本运行中再次调用 `showUI` 刷新已有卡片时：只更新内容，不抢焦点、不主动把窗口拽到前台（`alwaysOnTop` 卡片保持置顶）；如果用户没有手动缩放/移动过，会按新文档重新测高/宽；用户调整过尺寸/位置后保留当前窗口几何。
- 窗口 `header` 固定在滚动区上方，正文滚动时 header 保持不动。

## 块类型 `blocks[]`（纵向排列，块间距 10px，左右内边距 16px）

| `type` | 字段 | 渲染 |
|---|---|---|
| `heading` | `text`, `level`: 1/2/3（默认 2） | 18 / 15 / 13.5 px 半粗标题 |
| `text` | `text`, `tone`?, `size`?, `mono`?, `weight`? | 段落（支持 `\n`）；`tone`: `muted`/`secondary`/`faint`/`accent`/`success`/`warn`/`warning`/`danger`/`error`/`purple`/`info`（默认主文字色）；`size` 默认 12.5；`weight`: `bold` / `semibold` / `medium` 都渲染为半粗体（SEMIBOLD），其他值忽略 |
| `group` | `id`?, `title`?, `status`?, `collapsible`?, `collapsed`?, `children: [块…]`, `gap`?（默认 8） | 圆角 10 的表面色分组卡片 + 描边。标题栏左侧状态圆点 + 标题 + 折叠箭头（`chevron-right` 折叠 / `chevron-down` 展开）。`status`: `loading`/`pending`/`running` → 强调色圆点；`error`/`err`/`failed`/`fail` → 危险色；`ok`/`done`/`success` → 成功色；其他/不写无圆点。`collapsible: true` 时点击标题栏仅本地切换折叠/展开，不回传脚本；`collapsed` 默认 `false`。折叠状态按 `id` 在文档刷新后保留（新文档仍有同 id 的 group 时）；需要折叠保持或被 `patchUI` 定位请写唯一 `id`。`children` 递归渲染，可嵌套其它块/控件 |
| `markdown` | `text` | `#`/`##`/`###` 标题、`- `/`* ` 列表圆点、`> ` 引用（左侧强调条）、```代码块、`---`/`***` 分隔线；行内 `**粗体**`、`*斜体*`、`` `代码` ``、`[文字](地址)`（只显示文字并用强调色） |
| `code` | `text`, `lang`? / `language`? | 圆角代码块：顶部工具条显示语言标签（无则 `CODE`），右侧自带「复制」按钮；等宽（Consolas）按行渲染 |
| `kv` | `items: [{label, value}]` 或 `pairs: {键: 值}` | 圆角描边卡片内的键值行（label 灰、value 右对齐加粗，行间细分隔线） |
| `list` | `items: [{ title, subtitle?, description?, icon?, trailing?, badge?, tone?, action?, selected?, disabled? }]` | 圆角列表项；`icon` 显示 28×28 强调色图标块；`subtitle`/`description` 为副标题；`badge` 是标题后的胶囊；`trailing` 是右侧灰字；`selected: true` 高亮强调色；`disabled: true` 半透明禁用；有 `action` 可点击（hover 高亮并出现 `›`） |
| `buttons` | `items: [按钮]`, `gap`?, `align`?(`start` 默认/`center`/`end`/`between`) | 流式按钮排（自动换行）；每个按钮同下方「按钮字段」 |
| `button` | 同按钮字段 | 单个按钮；支持 `tooltip`、直接 `copy` / `speak` / `audioUrl` 字段点击复制/朗读/播放；`label` 为空且 `icon` 非空时为 28×28 图标按钮；`icon` 可写内置 SVG 图标名（见下方按钮字段） |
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

> 任何块对象都可以额外写 `id`（如 `group`、`box`、`col`、`text` 等）供 `runany.patchUI(id, patch)` 精确定位更新；`input` / `toggle` / `select` / `tabs` 的 `id` 同时还是控件值键。

### 按钮字段（`button` 与 `buttons.items[]` 共用）

```json
{
  "label": "复制",
  "action": "copy",
  "variant": "primary",
  "size": "md",
  "full": false,
  "icon": "copy",
  "tooltip": "复制译文",
  "disabled": false,
  "copy": "{{q}}",
  "speak": "{{q}}",
  "audioUrl": "https://example.com/a.mp3"
}
```

- `action` 为空且没有非空的直接动作字段（`copy`/`speak`/`audioUrl`），或 `disabled: true` 时按钮半透明禁用。**脚本等待回传（`busy`）不再禁用按钮**，只在标题栏显示 `…`；重复点击会启动新一轮并废弃上一轮的迟到结果。
- `variant`：
  - `"primary"`（默认/空）：实心强调色；别名 `"accent"`
  - `"default"` / `"secondary"`：表面色描边
  - `"soft"`：淡强调色底 + 强调色字
  - `"outline"`：透明底 + 强调色描边
  - `"ghost"` / `"link"`：无边框文字按钮
  - `"danger"`：淡红底 + 红描边红字；别名 `"destructive"`
  - `"success"` / `"warning"`：对应色调的淡底 + 描边 + 文字；`warning` 可写别名 `"warn"`
- `size`：`"sm"`（10/4，11.5px）/ 默认 `"md"`（13/6，12.5px）/ `"lg"`（17/8，13.5px）。纯图标按钮忽略 `size`，固定 28×28。
- `full: true` 让按钮占满整行（适合主操作或纵向卡片底部）。
- `tooltip`：鼠标悬停提示；不写时回退取 `title`。图标按钮建议配上 `tooltip` 说明用途。
- `icon`：可写 emoji/字符，也可写内置线性 SVG 图标名（不区分大小写，`_` 等价 `-`，不认识的按 emoji/文字渲染）：
  - 音量/朗读：`volume2` / `volume` / `volume-2` / `speaker` / `speak` / `sound`
  - 复制：`copy` / `clipboard` / `content-copy`
  - 关闭/清空：`x` / `close` / `clear`
  - 删除：`trash` / `trash-2` / `delete`
  - 设置：`settings` / `gear` / `cog`
  - 折叠箭头：`chevron-down` / `chevron` / `down`；`chevron-right` / `right`
  - 其他：`plus` / `add`；`grip` / `grip-vertical` / `drag`；`refresh` / `retry` / `reload`；`play`；`pin`；`check`
- **纯图标按钮**：`label` 为空（或全空白）且 `icon` 非空时渲染成 28×28 图标按钮；表示未写 `variant` 时默认 `"ghost"`。适合放在 `header`/工具条里做紧凑操作（复制、朗读、刷新、关闭）。
- 普通按钮有 `icon` 时，图标在左、文字在右；无 `icon` 时只显示 `label`。

**按钮直接动作字段**（写在按钮对象上，点按钮直接执行，**不传脚本、不回传事件**，优先级 `copy` > `speak` > `audioUrl` > `action`）：

- `copy`: 字符串，支持 `{{控件id}}` / `{{values.控件id}}` 插值；点击后复制到剪贴板并在卡片右上角浮层提示「已复制」。
- `speak`: 字符串，支持插值；后台调用系统 SAPI 朗读（异步、不关闭卡片）。
- `audioUrl`（也兼容 `audio_url`）：音频 URL 字符串，支持插值；后台下载（约 10 秒超时、最大 8 MB）后播放，不关闭卡片、不回传脚本；失败静默。
- 这些动作由宿主卡片直接执行，不需要在 `manifest.permissions` 里声明权限。四个字段里只要前一个非空优先执行前一个，不再走 `action`；把 `copy` 留空（如 `""`）可让给后面的字段或 `action`。

> 注意：`copy` / `speak` / `audioUrl` 的插值只能引用**控件 id 的当前值**（`values`），不能引用 `state` 字段；需要把固定文本放进按钮时，在 JS 里直接拼字符串写进字段即可。

## 交互控件（需要 `id`）

| `type` | 字段 | 说明 |
|---|---|---|
| `input` | `id`, `label`?, `value`?, `placeholder`?, `onChange`?, `onSubmit`?, `variant`?, `borderless`?, `size`?, `fontSize`? | 单行输入框（复用软件自带 TextInput）。`onChange`：输入变化时触发该动作；`onSubmit`：按回车时触发该动作（先同步当前输入值，不重入读取，不关闭卡片）。`variant: "ghost"`（或 `borderless: true`）隐藏 label、内边距更紧凑、淡边框，默认字号 14.5；`size: "lg"` 字号 14.5；`fontSize` 自定义字号（限制 10~24），默认 12.5。用户输入实时写进内部 `values[id]`（点击按钮/触发动作时同步） |
| `toggle` | `id`, `label`, `description`? / `hint`?, `value`?（bool，默认 false）, `disabled`?, `onChange`? | 开关行（左标题+描述，右滑动开关）；点击后 `values[id]` 变 `"true"`/`"false"`，若写了 `onChange` 则立刻触发该 action |
| `select` | `id`, `label`?, `value`?, `options: ["a", {value,label,icon?}]`, `onChange`?, `compact`?, `variant`? | 默认胶囊分段选择；`compact: true` 或 `variant: "compact"` 时（只作用于 `select`，`tabs` 不支持）渲染为下拉选择触发器（当前选项 label + `chevron-down`），点击展开**绝对定位浮层**（覆盖内容、不撑高卡片）；选中项用强调色 + `check` 图标，选择后写入 `values[id]` 并触发 `onChange` |
| `tabs` | `id`, `label`?, `value`?, `options: ["a", {value,label,icon?}]`, `variant`?（`segmented` 默认 / `underline`）, `onChange`? | 标签页切换；比 `select` 更宽，适合内容分类/视图切换；行为与 `select` 相同 |

- 控件可以嵌套在 `row` / `col` / `box` / `grid` / `group` 的 `children`（以及 `header`）里，初始化/取值/事件收集都会递归处理。
- `input` 的 placeholder 只在第一次建控件时取（按 id 在 doc 中递归查找）。
- **文档刷新的输入值语义**：仍然存在的 `input` 默认保留用户已经输入的值；如果新文档里同一 `id` 的初始 `value` 与上一版文档的 `value` 不同（`changed_by_doc`），会按新 `value` 重置输入框文本和 `values[id]`（可用于「清空」「换一题」「返回重译」）。新 `id` 用文档里的 `value` 初始化；新文档里消失的控件 id 会连同输入框实体一起清理。`toggle` / `select` / `tabs` 的当前值也保留。
- `onSubmit` 的 action 若在 `doc.actions` 里定义则执行该动作（原生动作或事件回传均可）；`input` 回车不会触发 `onChange` 之外的额外逻辑。
- `select` 的 `compact` 下拉浮层只保留一个展开状态；文档刷新后控件消失会自动关闭。

## 动作 `actions`

`actions` 是对象：`{ "动作id": { ...动作描述 } }`。按钮 / 列表项 / 控件的 `action`（或 `onChange` / `onSubmit`）填的就是这个键。

### 原生动作（卡片直接执行，不重跑脚本）

```json
{
  "my-copy": { "kind": "copy",   "text": "{{q}} 的统计结果：{{count}}" },
  "my-paste":{ "kind": "paste",  "text": "{{q}}" },
  "open":    { "kind": "openUrl", "url": "https://www.bing.com/search?q={{q}}" },
  "show":    { "kind": "openPath", "path": "{{file}}", "reveal": false },
  "close":   { "kind": "close" },
  "fill":    { "kind": "set", "id": "q", "value": "新内容" },
  "pin":     { "kind": "pin" },
  "say":     { "kind": "speak", "text": "{{q}}" },
  "play":    { "kind": "audioUrl", "url": "https://example.com/a.mp3" }
}
```

- `copy`：`{{id}}` / `{{values.id}}` 插值后写剪贴板，卡片右上角浮层提示「已复制」。
- `paste`：插值后**关闭卡片**，140ms 后把文字粘贴到前台窗口。
- `openUrl`：打开网址（不关闭卡片）。
- `openPath`：`reveal: true` 在资源管理器选中；否则文件夹打开文件夹、文件用默认程序打开；失败顶部浮层闪错。
- `close`：关闭卡片。
- `set`：把 `values[id]` 设为插值后的 `value`；若 `id` 是输入框，**同时把输入框里显示的文本改成新值**（不触发 action）。
- `pin`：切换「钉住」（失焦不关闭，同点标题栏图钉；不持久化）。未设置 `window.alwaysOnTop` 时沿用旧行为会同时临时置顶；`alwaysOnTop: true` 时窗口始终置顶，图钉只影响失焦是否关闭。
- `speak`：`{ kind: "speak", text }`，插值后后台调用系统 SAPI 朗读；不关闭卡片、不回传脚本。
- `audioUrl`：`{ kind: "audioUrl", url }`，插值后后台下载并播放音频 URL（约 10 秒超时、最大 8 MB）；不关闭卡片、不回传脚本，失败静默。
- 原生动作不需要额外权限（由宿主卡片直接执行）。
- 插值语法：`{{控件id}}` 或 `{{values.控件id}}`，找不到的占位符原样保留（只读 `values`，不读 `state`）。

### 事件回传（重跑脚本刷新卡片）

`actions` 里**没写**的动作 id（或写了 `{ "kind": "event" }`）会启动一个后台任务重新执行扩展脚本：

- 新上下文里的 `runany.ui.event = { action: "<动作id>", values: { 控件id: 当前值, ... }, state: <文档顶层 state> }`，`runany.ui.values` 同 `values`。`state` 未设置时为 `null`；也可用 `patchUI("__root", { state: ... })` 或重新 `showUI` 更新后再触发交互。
- 脚本再次调用 `runany.showUI(新文档)` 时复用同一张卡片窗口刷新内容（窗口尺寸按新文档重算；用户手动调整过几何则保留）。
- 等待期间卡片 `busy = true`：标题栏右侧显示 `…`；**按钮不禁用**，可继续点击/操作（会先同步当前输入值，再启动新一轮并废弃上一轮迟到结果）。
- 回传时可用的 `runany.input` / `params` / `options` 与首次运行相同；卡片被关闭后事件不会再触发。
- 脚本抛错 / `ok:false` 会走正常的失败气泡提示；被新一轮替代的旧运行结果会被忽略，不会覆盖新界面。

## 实时刷新与 `patchUI`

- **实时 `showUI`**：脚本运行期间（`await` 前后）随时可以多次调用 `runany.showUI(doc)`，卡片会立即显示/刷新（不必等脚本结束）。典型做法：先画一张 loading 占位卡片（`group` 的 `status: "loading"` 或 `progress`），`await runany.fetch(...)` 后再次 `showUI` 或 `patchUI` 更新结果。刷新不会抢输入焦点、不会把窗口拽到前台（`alwaysOnTop` 卡片保持置顶）。
- **`runany.patchUI(id, patch)`**：必须先调用过 `runany.showUI(doc)`；`patch` 必须是非 null 对象。
  - `id` 为 `"__root"`、空字符串 `""` 或 `null`：更新根文档（如 `patchUI("__root", { title: "新标题", state: {...}, blocks: [...] })`）。
  - 其他 `id`：在 `header` / `blocks` / `children` 中递归查找第一个 `id` 匹配的块并应用补丁；找不到会抛错 `runany.patchUI 找不到 id 为「…」的块`。
  - `patch` 字段：
    - 普通字段：直接覆盖（如 `status: "ok"`, `title: "完成"`, `text: "…"`）。
    - `children: [...]`：**整体替换**该节点的 `children` 数组。
    - `appendChildren: [...]`：把数组追加到节点的 `children` 末尾（没有则创建；不适用于根文档正文——根正文是 `blocks`，要整体覆盖 `blocks`）。
    - `replace: {...}`：用给出的节点整体替换该节点。
    - `remove: true`：删除该子节点（从父数组清理；`replace` / `remove` 不作为普通字段写入）。
  - 限制：每次 `showUI` / `patchUI` 后的整份文档 ≤ 512 KB；不合法的 `patch` 会抛错，脚本未捕获时按失败处理。
  - 被 `patchUI` 定位的块必须写有 `id`（`group`、`box`、`col`、`text`、`button` 等任意块都可加 `id`；控件本身已有 `id`）。
- **关闭与过期**：卡片被 `Esc` / `✕` / `closeOnBlur` 关闭后，当前运行会被标记关闭，后续迟到的 `showUI` / `patchUI` / 最终结果会被忽略，不会再自动弹窗；同一扩展再次打开卡片或触发新交互会生成新运行令牌，旧运行的迟到结果不会覆盖新界面。

## 设计建议

- 宽度 400~480 最舒服；有表格或多列对比时 560~700。
- 每个卡片给一个主按钮（`variant: "primary"`）+ 至多两个次按钮；关闭按钮用 `close` 原生动作。
- 结果值优先用 `stats` / `kv` / `badges` / `list` / `table`，不要全塞进 `markdown`；长文本用 `markdown`；代码/JSON 用 `code`（自带复制按钮）。
- 提醒/风险/成功状态用 `alert`；多入口用 `grid` 卡片或可点击 `list`；视图切换用 `tabs`。
- 原文/语言栏/工具条放顶层 `header`（固定不滚动），翻译结果或分步任务用 `group`（可折叠 + 状态圆点 `loading`/`ok`/`error`）；慢操作先 `showUI` 画 loading 占位，再 `await` 后用 `showUI` 或 `patchUI` 逐项更新。
- 工具条/紧凑操作优先用纯图标按钮：`{ type: "button", icon: "copy", tooltip: "复制", copy: "…" }`，不用写 `label`，默认 28×28 ghost 按钮。
- `icon` 用 emoji（✨ 📊 🌐 🔐 📁 ✏️ 🧮 🖼 ✅ ⚠️）或内置线性图标名（`copy` / `speak` / `volume2` / `x` / `settings` / `trash` / `refresh` / `play` / `pin` / `check` / `chevron-down` / `chevron-right` / `plus` 等），比 `text:` 字标更灵动。
- 需要一直参考的卡片（翻译、清单、备忘）用 `window: { alwaysOnTop: true, showPin: true, resize: "resizable", rememberPosition: true }`：显示期间始终置顶、可缩放并记住位置/尺寸（图钉只控制失焦不关闭，不持久化）。
- `closeOnBlur: false` 用于需要一直看着的参考卡片；默认失焦即收更适合快操作（注意运行中也会失焦关闭）。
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

> 注：刷新卡片时同一 `input` 会保留用户实际输入的值；但如果新文档里同一 `id` 的 `value` 与上一版文档不同，会按新 `value` 重置输入框（可用于清空/换内容）；`value` 也用于首次初始化。

### 2) 纯结果卡片（markdown + 原生按钮）

```js
runany.showUI({
  title: "AI 翻译", subtitle: "gpt-4o-mini", icon: "🌐", accent: "blue", width: 460, maxHeight: 520,
  window: { resize: "resizable", rememberPosition: true, showPin: true },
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
  window: { resize: "resizable", rememberPosition: true, alwaysOnTop: true, showCopy: true },
  blocks: [
    { type: "stats", items: [
      { value: "42", label: "已安装扩展", icon: "🧩", tone: "accent" },
      { value: "3", label: "今日更新", icon: "⬆️", tone: "success" },
      { value: "1", label: "待处理警告", icon: "⚠️", tone: "warn" }
    ]},
    { type: "alert", tone: "info", title: "提示", text: "窗口可拖动标题栏、拖边缘缩放；点图钉后失焦也不关闭。" },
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

### 5) 固定头部 + 可折叠分组 + 实时加载（`showUI` / `patchUI`）

```js
// manifest 需声明 permissions: ["network"]
const text = runany.input.text || "Hello";
runany.showUI({
  title: "多引擎翻译", icon: "🌐", accent: "blue", width: 500,
  window: { resize: "resizable", responsive: true, rememberPosition: true },
  state: { source: text },
  header: {
    type: "col", gap: 6, children: [
      { type: "text", text: text, tone: "muted" },
      { type: "row", gap: 6, children: [
        { type: "button", icon: "copy", tooltip: "复制原文", copy: text },
        { type: "button", icon: "speak", tooltip: "朗读原文", speak: text }
      ]}
    ]
  },
  blocks: [
    { type: "group", id: "gpt", title: "GPT", status: "loading", collapsible: true,
      children: [{ type: "text", text: "正在翻译…", tone: "muted" }] }
  ]
});
const res = await runany.fetch("https://api.example.com/translate?q=" + encodeURIComponent(text));
const out = res.ok ? res.text() : "翻译失败";
runany.patchUI("gpt", {
  status: res.ok ? "ok" : "error",
  children: [
    { type: "text", text: out },
    { type: "row", gap: 6, children: [
      { type: "button", icon: "copy", tooltip: "复制译文", variant: "soft", copy: out },
      { type: "button", icon: "volume2", tooltip: "朗读译文", variant: "soft", speak: out }
    ]}
  ]
});
runany.notify("翻译完成");
return out;
```