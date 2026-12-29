# -*- coding: utf-8 -*-
# RunAny_RS 脚本扩展示例：读上下文 -> 输出一行 JSON
import json
import os
import sys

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

params = context.get("params") or {}
name = params.get("name") or "RunAny"
selection = context.get("selection") or ""
message = "你好，" + str(name) + ("！选中了：" + selection if selection else "")
print(json.dumps({"ok": True, "message": message[:200], "clipboard": message}, ensure_ascii=False))
