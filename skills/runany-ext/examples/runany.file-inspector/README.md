# 文件信息面板（runany.file-inspector）

运行后弹出系统文件对话框（可多选），选完用表格卡片显示每个文件的名称、大小、修改时间与总计，可一键复制全部路径。

- 权限：`dialog`（打开文件对话框）、`files`（`runany.fs.stat` 读取文件信息）。
- 演示：`await runany.dialog.openFile({ multiple: true })`（异步等待对话框，不计入 `timeout_ms`）、`runany.fs.stat`、`table` + `buttons` 卡片与原生 `copy` 动作。