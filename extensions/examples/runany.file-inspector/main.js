// 文件信息面板：演示 await dialog + fs.stat + table 卡片。
// 权限：dialog（弹文件对话框）、files（读取文件信息）。

// 异步弹对话框：等待用户选择期间不计入脚本超时
const files = await runany.dialog.openFile({
  title: "选择要查看的文件（可按住 Ctrl 多选）",
  multiple: true
});
if (!files || !files.length) {
  return { ok: false, error: "没有选择文件" };
}

function fmtSize(n) {
  if (n < 1024) return n + " B";
  if (n < 1048576) return (n / 1024).toFixed(1) + " KB";
  if (n < 1073741824) return (n / 1048576).toFixed(2) + " MB";
  return (n / 1073741824).toFixed(2) + " GB";
}

function pad(x) { return (x < 10 ? "0" : "") + x; }

function fmtTime(ms) {
  if (!ms) return "—";
  const d = new Date(ms);
  return d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + " " + pad(d.getHours()) + ":" + pad(d.getMinutes());
}

const rows = files.map(function (p) {
  const s = runany.fs.stat(p) || {};
  return {
    path: p,
    name: p.split(/[\\/]/).pop() || p,
    size: s.size || 0,
    mtime: s.mtimeMs || 0
  };
});
const total = rows.reduce(function (sum, r) { return sum + r.size; }, 0);

runany.showUI({
  title: "文件信息",
  subtitle: rows.length + " 个文件 · 共 " + fmtSize(total),
  icon: "📁",
  accent: "amber",
  width: 600,
  footer: "大小与修改时间来自 runany.fs.stat",
  blocks: [
    {
      type: "table",
      headers: ["文件", "大小", "修改时间"],
      rows: rows.map(function (r) { return [r.name, fmtSize(r.size), fmtTime(r.mtime)]; })
    },
    {
      type: "buttons",
      items: [
        { label: "复制路径列表", action: "copy", variant: "primary", icon: "📋" },
        { label: "关闭", action: "close", variant: "default" }
      ]
    }
  ],
  actions: {
    copy: { kind: "copy", text: rows.map(function (r) { return r.path; }).join("\n") },
    close: { kind: "close" }
  }
});