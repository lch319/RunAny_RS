# 脚本扩展示例

`main.py` 从最后一个命令行参数（或 stdin）读上下文 JSON，stdout 输出一行 JSON：

```json
{"ok": true, "message": "提示", "clipboard": "写进剪贴板的内容"}
```

`manifest.json` 里声明了 `clipboard` 权限，启用前会弹确认。
