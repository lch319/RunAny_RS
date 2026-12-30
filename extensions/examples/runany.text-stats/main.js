// 文字统计：选中一段文字 → 用 GPUI 结果卡片显示统计，带「复制摘要」「粘贴回原处」原生按钮。
// 不需要任何权限：只用 showUI 和原生 copy / paste 动作。

const t = runany.input.text || "";
const norm = t.replace(/\s+/g, "");
const stats = [
  { label: "字数（不含空白）", value: String(norm.length) },
  { label: "字符数", value: String(t.length) },
  { label: "行数", value: String(t.split(/\r?\n/).length) },
  { label: "中文字数", value: String((t.match(/[\u4e00-\u9fff]/g) || []).length) },
  { label: "英文单词", value: String((t.match(/[A-Za-z]+/g) || []).length) },
  { label: "数字个数", value: String((t.match(/\d/g) || []).length) }
];
const summary = stats.map((s) => s.label + "：" + s.value).join("\n");
const preview = norm.length > 90 ? norm.slice(0, 90) + "…" : norm;

runany.showUI({
  title: "文字统计",
  subtitle: "纯本地计算，不联网",
  icon: "📊",
  accent: "blue",
  width: 400,
  blocks: [
    {
      type: "badges",
      items: [
        { text: "共 " + t.length + " 字符", tone: "accent" },
        { text: t.split(/\r?\n/).length + " 行", tone: "success" }
      ]
    },
    { type: "kv", items: stats },
    { type: "divider" },
    {
      type: "box",
      title: "内容预览",
      children: [
        { type: "text", text: preview || "（空）", tone: "muted" }
      ]
    },
    {
      type: "buttons",
      items: [
        { label: "复制摘要", action: "copy", variant: "primary" },
        { label: "粘贴回原处", action: "paste" },
        { label: "关闭", action: "close", variant: "default" }
      ]
    }
  ],
  actions: {
    copy: { kind: "copy", text: summary },
    paste: { kind: "paste", text: summary },
    close: { kind: "close" }
  }
});