# runany.* JS API 参考（QuickJS，异步执行，支持 await）

所有 API 都挂在全局对象 `runany` 上（别名 `popclip`）。JS 报错信息里的中文/英文提示由 `is_english()` 决定。未声明的权限 → 调用抛错并作为失败提示。

## 全局与上下文

| 成员 | 说明 |
|---|---|
| `runany.api` | `3` |
| `runany.platform` / `runany.appVersion` | `"windows"` / 当前软件版本 |
| `runany.machine` | `{ platform, arch, hostname, username, appVersion }` |
| `runany.input` | `{ text, matched, fullText, clipboard, files: [], kind }`；`text` 已按 `requires/regex` 收窄；`kind`: `"text"` / `"files"` / `""` |
| `runany.params` | 菜单项参数对象（值都是字符串） |
| `runany.options` | 扩展选项对象（含 secret，字符串） |
| `runany.context` | 完整上下文 JSON（`selection`, `selection_full`, `clipboard`, `file`, `window: {title, process}`, `params`, `options`, `input`, `paths`, `ui_event` …） |
| `runany.ui` | `{ event: null \| { action, values, state }, values: { 控件id: 值 } }`；首次运行 `event` 为 `null`；交互回传时 `values` 来自本次事件，`state` 为卡片文档顶层 `state` 字段的当前值（未设置则 `null`） |
| `runany.dataDir` / `runany.cacheDir` / `runany.extDir` | 扩展数据目录 / 缓存目录 / 扩展目录绝对路径 |
| `runany.which(name)` | PATH 里找程序 → 完整路径或 `null`（无需权限） |
| 全局函数 | `btoa(s)` / `atob(s)`（Latin-1）、`encodeURIComponent` / `decodeURIComponent` / `encodeURI` / `decodeURI`、`console.log`（= `runany.log`）、`sleep(ms)`（异步 Promise，需 `await`）、`sleepSync(ms)`（同步） |

## 结果卡片（无需权限）

- `runany.showUI(doc)`：显示/刷新 GPUI 结果卡片；`doc` 必须是对象（≤512 KB）。**脚本运行期间调用会立即实时刷新**同一张卡片（可先画 loading 占位，再 `await` 后继续 `showUI` / `patchUI` 逐步更新），不会等脚本结束；刷新不抢焦点、不把窗口拽到前台；卡片关闭后本轮迟到的更新与最终结果会被忽略。详见 `ui-blocks.md`。
- `runany.patchUI(id, patch)`：在已调用过 `runany.showUI` 的前提下按块 `id` 局部更新卡片；`patch` 必须是对象。`id` 为 `"__root"` / `""` / `null` 时更新根文档；否则在 `header` / `blocks` / `children` 中递归查找第一个 `id` 匹配的块（找不到会抛错「runany.patchUI 找不到 id 为「…」的块」）。普通字段覆盖；`children` 整体替换；`appendChildren` 把数组追加到节点的 `children`；`replace` 整体替换节点；`remove: true` 删除该子节点（`replace` / `remove` 不作为普通字段写入）。更新后的文档同样限制 512 KB。注意：根文档正文是 `blocks`，根更新用 `blocks: [...]` 整体覆盖或 `replace`，`appendChildren` 追加的是 `children` 字段。详见 `ui-blocks.md`。
- `runany.showText(text, opts?)`：等价于生成 `{ blocks: [markdown(text), buttons(复制/关闭)] }` 的卡片。`opts`: `{ title, subtitle, icon, accent, image, caption, width, maxHeight, position, closeOnBlur, copyLabel, closeLabel }`。
- `runany.showImage(src, opts?)`：只含一张图片（本地路径或 data URI）的卡片，`opts` 同上加 `height`。
- 交互回传：`runany.ui.event = { action, values, state }`；脚本读它后再次 `showUI(新文档)` 即可刷新同一张卡片。`state` 可在文档顶层任意设置，适合跨交互保存中间结果；刷新文档时仍存在的输入框保留用户输入，但同一 `id` 的 `value` 若相对上一版文档发生变化会被重置为新值。

## 剪贴板（权限 `clipboard`）

| API | 说明 |
|---|---|
| `runany.copy(text)` / `runany.clipboard.writeText(text)` | 写文本 |
| `runany.paste(text)` | 写剪贴板 + 模拟 Ctrl+V |
| `runany.readClipboard()` / `runany.clipboard.readText()` | 读文本（空返回 `""`） |
| `runany.clipboard.readFiles()` | 剪贴板里复制的文件路径数组 |
| `runany.clipboard.writeFiles(paths)` | 把文件列表放进剪贴板（CF_HDROP） |
| `runany.clipboard.readImage({ saveTo? })` | 读剪贴板图片 → `{ path, width, height, bytes }`（PNG 存到 saveTo 或 cacheDir） |
| `runany.clipboard.writeImage(path)` | 本地图片 → 剪贴板，返回 `{ width, height }` |
| `runany.clipboard.clear()` | 清空剪贴板 |

## 打开与提示（无需权限）

- `runany.openUrl(url)`
- `runany.openPath(path, { reveal? })`、`runany.reveal(path)`
- `runany.openHtml(html)`：写临时 HTML 并用默认浏览器打开 → 返回路径
- `runany.notify(message, { tone? })` / `runany.toast(...)`：记录提示；脚本运行期间若卡片已打开，会立即在卡片右上角以浮层 toast 显示约 1.8 秒（不占用正文布局；`tone` 为 `danger` / `error` / `red` 时前缀 `⚠ `）；没有卡片时作为最终气泡提示。
- `runany.log(...)`：写运行日志
- `runany.sleepAsync(ms)` / `runany.wait(ms)` / 全局 `sleep(ms)`：**异步**等待（返回 Promise，需 `await`，0~600000 ms，等待期间不占单步超时）。
- `runany.sleep(ms)` / 全局 `sleepSync(ms)`：**同步**阻塞等待（0~3000 ms，会卡住当前线程/界面，一般不用）。没有 `runany.sleepSync`。

## 异步执行（重要）

- 脚本整体包在 `async` 函数里执行，**支持顶层 `await` / Promise**；`return` 的 Promise 解析值就是结果。
- 返回 Promise、必须 `await` 的 API：`runany.fetch`、`runany.fetchAll`、`runany.dialog.openFile/openFolder/saveFile`、`runany.runAsync`、`runany.sleepAsync` / `runany.wait`、全局 `sleep(ms)`。
- 同步兼容版：`runany.fetchSync`、`runany.dialog.openFileSync/openFolderSync/saveFileSync`、`runany.run`、`runany.sleep`（等价全局 `sleepSync(ms)`）。
- 超时：`timeout_ms` 是单步预算，每次 `await` 的宿主操作完成后重新计时；等待文件对话框期间不计超时（上限 30 分钟）；整次运行总上限 180 秒（不含对话框等待）。没有 `setTimeout` / `setInterval`，用 `await sleep(ms)`。

## 网络（权限 `network`）

`await runany.fetch(url, { method?, headers?, body?, timeout?, responseType? })`

- **异步**请求，返回 Promise，必须 `await`；默认 `timeout` 15000（最大 60000）；响应最大 16 MB；`body` 为字符串；`headers` 是普通对象，若自定义 `User-Agent` 不会重复追加默认 UA。
- 解析后的返回对象：`{ status, ok, data, contentType, bytes, text(), json(), base64() }`。
  - `data`：默认文本；`responseType: "base64"`（或 `"arraybuffer"`）时是 base64 字符串。
  - `text()` 文本（base64 模式会先解码）；`json()` 解析 `data`；`base64()` 返回 base64。
  - `ok` = `200 <= status < 300`。
- `runany.fetchAll([url1, {url, method...}, ...])`：并发请求，返回结果数组的 Promise（需 `await`）。
- `runany.fetchSync(url, opts?)`：同步兼容版（阻塞界面，不推荐）。

## 进程

| API | 权限 | 说明 |
|---|---|---|
| `runany.run(cmd, args?, { stdin?, timeout?, cwd? })` | `shell` | 同步执行（隐藏窗口），返回 `{ code, stdout, stderr }`；默认超时 10000（500~30000），超时 `taskkill /F /T` 并抛错；stdout 截 512 KB，stderr 截 256 KB |
| `await runany.runAsync(cmd, args?, { stdin?, timeout?, cwd? })` | `shell` | 异步版 `run`，返回 Promise（需 `await`），参数与返回值同上 |
| `runany.spawn(cmd, args?, { cwd?, showWindow? })` | `run` | 非阻塞启动，返回 `{ ok, pid, error }`；默认隐藏窗口 |

## 文件系统（权限 `files`；`fs.tempPath` 免权限）

相对路径相对扩展目录，支持 `%ENV%` 展开；写操作自动建父目录。

| API | 说明 |
|---|---|
| `fs.exists(path)` | bool |
| `fs.readText(path)` / `fs.writeText(path, text)` / `fs.appendText(path, text)` | 文本（读上限 4 MB） |
| `fs.readBase64(path)` / `fs.writeBase64(path, b64)` | 二进制（上限 16 MB） |
| `fs.remove(path)` | 删文件/目录；**仅允许 dataDir / cacheDir / extDir 之内** |
| `fs.stat(path)` | `{ exists, isFile, isDir, size, mtimeMs, readonly }` |
| `fs.readDir(path)` / `fs.list(path)` | `[{ name, path, isDir, isFile, size }]` 目录在前按名排序 |
| `fs.copy(from, to)` | 复制文件 |
| `fs.rename(from, to)` | 移动/重命名；`from` 必须在扩展自己目录内 |
| `fs.mkdir(path)` | 递归建目录 |
| `fs.tempPath(name)` | cacheDir 下唯一临时路径（无权限要求） |

## 持久存储（无需权限）

`runany.storage.get(key, default?)` / `set(key, value, ttlMs?)` / `remove(key)` / `keys()` / `clear()`

- 每个扩展独立（`dataDir/storage.json`，TTL 存 `storage-ttl.json`）；≤256 键；单项 ≤64 KB；键值都是字符串。
- `ttlMs` 可选，到期自动失效。

## 加密 / 编码 / 文本（无需权限）

| API | 说明 |
|---|---|
| `crypto.md5(text)` `sha1` `sha256` `sha512` | 小写 hex（UTF-8） |
| `crypto.hash(algo, text)` | algo: `md5`/`sha1`/`sha256`/`sha512` |
| `crypto.hmac(algo, key, text)` | 小写 hex |
| `crypto.uuid()` | UUID v4 |
| `crypto.randomBytes(n, format?)` | `n` 1~1024；format `"hex"`（默认）/ `"base64"` |
| `base64.encode(text)` / `base64.decode(text)`（= `text.base64.*`） | UTF-8 文本 ↔ Base64 |
| `text.pinyinInitial(text)` | 拼音首字母（**大写**，如 `你好`→`NH`；非汉字原样保留） |

## 压缩包（权限 `files`）

- `archive.list(path)` → `[{ name, size }]`
- `archive.unzip(path, destDir)` → `{ count, dest }`（防 zip-slip 路径穿越）
- `archive.zip(destPath, [{ name, path }])` → `{ count, path }`（stored/deflate）

## 音频（权限 `audio`）

- `audio.play(path)`：MCI 播放（mp3/wav…），异步；新播放会停上一个
- `audio.stop()`：停止
- `audio.beep(kind?)`：`"ok"`（默认）/ `"info"` / `"warn"` / `"error"`
- `audio.speak(text, { rate?, volume? })`：SAPI 朗读，`rate` -10~10（0），`volume` 0~100（100），异步

## 对话框（权限 `dialog`）

- `await dialog.openFile({ title?, filter?, multiple?, dir? })` → 多选返回数组，否则单个路径 / `null`（异步 Promise，等待期间不计超时，上限 30 分钟）
- `await dialog.openFolder({ title?, dir? })` → 路径 / `null`
- `await dialog.saveFile({ title?, defaultName?, filter?, dir? })` → 路径 / `null`
- 同步兼容别名：`dialog.openFileSync` / `dialog.openFolderSync` / `dialog.saveFileSync`
- `filter` 是 Windows 过滤器串，用 `\u0000` 分隔：`"文本 (*.txt)\u0000*.txt\u0000所有文件 (*.*)\u0000*.*\u0000"`；目录 `dir` 不存在会被忽略。

## 扩展互调（权限 `extensions`）

- `extensions.list()`：`[{ id, name, version, description, script, provides }]`（已启用且无加载错误）
- `extensions.call(id, text)` / `invoke(id, text)`：调用另一个**脚本扩展**，`text` 作为其 `runany.input.text`，返回 `{ ok, result, message }` 或 `{ ok: false, error }`；最多嵌套 3 层；不会弹界面

## 系统

| API | 权限 | 说明 |
|---|---|---|
| `env(name, default?)` | `system` | 读环境变量，没有返回 default | `null` |
| `pressKey(combo)` | `system` | 发按键到前台，如 `"Ctrl+C"` `"Shift+Tab"` `"Enter"` |
| `screen.size()` | — | 主屏逻辑尺寸 `{ width, height }` |
| `screen.cursor()` | — | 光标位置 `{ x, y }` |

## 运行环境限制（写代码时避免）

- 支持顶层 `await` / `Promise` / `async`；没有 `setTimeout` / `setInterval`（延时用 `await sleep(ms)`）；没有 `fetch` 全局（用 `await runany.fetch`）；没有 `require` / `import` / `module.exports`；没有 DOM / `window` / `document`；没有 `eval` 之外的动态加载文件（要拆文件就在 `main.js` 里写函数）。
- 可用 ES2020 语法（`const/let`、箭头函数、模板字符串、`Array.from`、`padStart`、`Object.entries`、`JSON`、`Math`、`Date` 等），也支持 `?.` 和 `??`。
- 内存上限 64 MB、栈 1 MB；`timeout_ms` 控制单步超时，每次 `await` 的宿主操作完成后重新计时，等待文件对话框期间暂停计时（上限 30 分钟），整次运行总上限 180 秒（不含对话框等待）；死循环等同步阻塞仍会被强制中断。
- `showUI` 的图片 `src` 只支持本地路径和 `data:image/...;base64,...`，不支持网络 URL（请 `runany.fetch(url, {responseType:"base64"})` → `fs.writeBase64(fs.tempPath("pic.png"), res.data)` → `showImage(path)`）。