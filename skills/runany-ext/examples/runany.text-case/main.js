// 大小写转换面板：演示「控件 + 事件回传脚本重跑 + 刷新同一张卡片」的交互模式。
// 第一次运行：画选择面板（select + toggle + 按钮）。
// 点「转换」：卡片把 { action: "convert", values: { mode, trim } } 回传，脚本重新执行，
// 读到 runany.ui.event 后计算并调用 showUI 刷新成结果界面。

const text = runany.input.text || "";
const ev = runany.ui.event;

const MODES = [
  { value: "upper", label: "全大写" },
  { value: "lower", label: "全小写" },
  { value: "title", label: "首字母大写" },
  { value: "reverse", label: "倒序" }
];

function modeLabel(value) {
  const hit = MODES.find(function (m) { return m.value === value; });
  return hit ? hit.label : value;
}

function convert(mode, input, trim) {
  let s = trim ? input.trim() : input;
  if (mode === "upper") return s.toUpperCase();
  if (mode === "lower") return s.toLowerCase();
  if (mode === "title") return s.replace(/\b([A-Za-z])/g, function (_, c) { return c.toUpperCase(); });
  if (mode === "reverse") return Array.from(s).reverse().join("");
  return s;
}

function panelDoc(selectedMode, trim) {
  return {
    title: "大小写转换",
    subtitle: "选中了 " + text.length + " 个字符",
    icon: "🔤",
    accent: "purple",
    width: 440,
    blocks: [
      { type: "code", text: text.length > 160 ? text.slice(0, 160) + "…" : text },
      { type: "select", id: "mode", label: "转换方式", value: selectedMode || "upper", options: MODES },
      { type: "toggle", id: "trim", label: "先去掉首尾空白", value: !!trim },
      { type: "buttons", items: [
        { label: "转换", action: "convert", variant: "primary", icon: "✨" },
        { label: "关闭", action: "close", variant: "default" }
      ]}
    ],
    actions: { close: { kind: "close" } }
    // "convert" 没写在 actions 里 → 回传给脚本重跑
  };
}

if (ev && ev.action === "convert") {
  const values = ev.values || {};
  const out = convert(values.mode || "upper", text, values.trim === "true");
  runany.showUI({
    title: "转换结果",
    subtitle: modeLabel(values.mode || "upper"),
    icon: "✅",
    accent: "green",
    width: 440,
    blocks: [
      { type: "badges", items: [
        { text: modeLabel(values.mode || "upper"), tone: "purple" },
        { text: out.length + " 字符", tone: "success" }
      ]},
      { type: "code", text: out },
      { type: "buttons", items: [
        { label: "复制结果", action: "copy", variant: "primary" },
        { label: "粘贴回原处", action: "paste" },
        { label: "换个方式", action: "back", variant: "default" }
      ]}
    ],
    actions: {
      copy: { kind: "copy", text: out },
      paste: { kind: "paste", text: out }
      // "back" 回传给脚本
    }
  });
  return;
}

if (ev && ev.action === "back") {
  const values = ev.values || {};
  runany.showUI(panelDoc(values.mode, values.trim === "true"));
  return;
}

// 首次运行：画选择面板
runany.showUI(panelDoc("upper", false));