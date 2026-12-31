# 大小写转换面板（runany.text-case）

选中文字后运行：弹出卡片选择「全大写 / 全小写 / 首字母大写 / 倒序」和「去掉首尾空白」，点「转换」后卡片刷新为结果，可「复制结果」「粘贴回原处」或「换个方式」。

- 权限：不需要任何权限。
- 演示交互模式：`runany.showUI` 的 `select` / `toggle` / `buttons` 控件，按钮事件回传给脚本（`runany.ui.event = { action, values, state }`，`state` 来自文档顶层 `state`），脚本重新调 `showUI` 刷新同一张卡片并保留已选值。