// 人民币大写：把选中的金额转成规范财务大写
// 例：12345.67 → 壹万贰仟叁佰肆拾伍元陆角柒分
//
// 输出方式由菜单项参数 mode 决定：
//   card  （默认）弹出结果卡片：默认不置顶；标题栏 📌 可置顶（置顶后失焦不消失），✕ 或 Esc 关闭
//   copy  直接复制到剪贴板
//   paste 直接粘贴到当前前台窗口

var DIGITS = "零壹贰叁肆伍陆柒捌玖";
var UNITS = ["", "拾", "佰", "仟"];
var BIG = ["", "万", "亿", "万亿"];

// 全角字符转半角（数字、小数点、负号、逗号等）
function toHalfWidth(s) {
  return String(s == null ? "" : s)
    .replace(/[\uFF01-\uFF5E]/g, function (ch) {
      return String.fromCharCode(ch.charCodeAt(0) - 0xFEE0);
    })
    .replace(/\u3000/g, " ");
}

// 整数部分（纯数字字符串）转大写；最多 16 位（万亿级）
// 从高位到低位按 4 位一组（个/万/亿/万亿）逐位输出，遇到 0 先记一个「待补零」，
// 等下一个非零数字出现时补写一个「零」——这样 1001000 → 壹佰万零壹仟、1005 → 壹仟零伍。
function intToUpper(intStr) {
  intStr = String(intStr).replace(/^0+/, "");
  if (intStr === "") return "";
  var len = intStr.length;
  var groupCount = Math.ceil(len / 4);
  if (groupCount > BIG.length) return null;

  var result = "";
  var needZero = false;
  for (var g = 0; g < groupCount; g++) {
    var end = len - (groupCount - 1 - g) * 4;
    var start = Math.max(0, end - 4);
    var group = intStr.slice(start, end);
    var hasValue = false;
    for (var i = 0; i < group.length; i++) {
      var d = group.charCodeAt(i) - 48;
      var place = group.length - 1 - i;
      if (d === 0) {
        if (result !== "") needZero = true;
      } else {
        if (needZero) {
          result += "零";
          needZero = false;
        }
        result += DIGITS.charAt(d) + UNITS[place];
        hasValue = true;
      }
    }
    if (hasValue) result += BIG[groupCount - 1 - g];
  }
  return result;
}

// 纯数字字符串 +1（用于四舍五入进位）
function incDigits(s) {
  var arr = s.split("");
  var i = arr.length - 1;
  while (i >= 0) {
    if (arr[i] === "9") {
      arr[i] = "0";
      i--;
    } else {
      arr[i] = String(arr[i].charCodeAt(0) - 48 + 1);
      break;
    }
  }
  if (i < 0) arr.unshift("1");
  return arr.join("");
}

var PURE_NUM = /^[+-]?(?:\d+(?:\.\d+)?|\.\d+)$/;

// 从文本里找出最像「金额」的一个数字。
// 直接选中 12345.67 / ¥12,345.67 时整段就是数字；选中「合计：12345.67元」时按上下文打分挑出来。
function pickAmountToken(text) {
  var compact = text
    .replace(/[¥￥]/g, "")
    .replace(/人民币|RMB|CNY/gi, "")
    .replace(/[,，_\s]/g, "");

  if (PURE_NUM.test(compact)) {
    return { token: compact.replace(/^\+/, ""), extracted: false };
  }
  // 整段就是数字字符但格式不对（如 12.3.4），直接判为无效，不要硬抠出其中一段
  if (/^[+-]?[\d.]+$/.test(compact)) return null;

  var re = /[+-]?(?:\d+(?:\.\d+)?|\.\d+)/g;
  var best = null;
  var bestScore = -1e9;
  var m;
  while ((m = re.exec(compact)) !== null) {
    var tok = m[0];
    var start = m.index;
    var end = start + tok.length;
    var before = compact.slice(Math.max(0, start - 8), start);
    var after = compact.slice(end, end + 6);
    var score = 0;
    if (/[元圆块]/.test(after)) score += 4;
    if (/[:：]$/.test(before) && /(?:金额|合计|总计|共计|总价|单价|价款|税额|价税合计|小写|大写)$/.test(before.slice(0, -1))) score += 3;
    if (tok.indexOf(".") >= 0) score += 2;
    if (score > bestScore) {
      bestScore = score;
      best = tok;
    }
  }
  if (!best) return null;
  return { token: best.replace(/^\+/, ""), extracted: true };
}

// 解析并转换金额；失败返回 { ok: false, error }
function convertAmount(raw) {
  var text = toHalfWidth(raw).trim();
  if (!text) return { ok: false, error: "请输入或选中一个金额，例如 12345.67" };

  var picked = pickAmountToken(text);
  if (!picked) return { ok: false, error: "没有识别到金额数字，请选中类似 12345.67 的金额" };

  var token = picked.token;
  var negative = false;
  if (token.charAt(0) === "-") {
    negative = true;
    token = token.slice(1);
  } else if (token.charAt(0) === "+") {
    token = token.slice(1);
  }

  var parts = token.split(".");
  var intPart = (parts[0] || "0").replace(/^0+/, "") || "0";
  var frac = parts.length > 1 ? parts[1] : "";

  // 超过两位小数：按「分」四舍五入（纯字符串进位，不经过浮点数）
  var rounded = false;
  var combined = intPart + (frac + "00").slice(0, 2);
  if (frac.length > 2 && /[1-9]/.test(frac.slice(2))) {
    rounded = true;
    if (frac.charAt(2) >= "5") combined = incDigits(combined);
  }
  intPart = combined.slice(0, combined.length - 2).replace(/^0+/, "") || "0";
  var frac2 = combined.slice(-2);

  if (intPart.length > 16) {
    return { ok: false, error: "金额过大，整数部分最多支持 16 位（万亿级）" };
  }

  var jiao = frac2.charCodeAt(0) - 48;
  var fen = frac2.charCodeAt(1) - 48;
  var isZero = intPart === "0" && jiao === 0 && fen === 0;
  if (isZero) negative = false;

  var body;
  if (intPart === "0") {
    if (jiao === 0 && fen === 0) body = "零元整";
    else if (jiao === 0) body = "零元零" + DIGITS.charAt(fen) + "分";
    else if (fen === 0) body = "零元" + DIGITS.charAt(jiao) + "角整";
    else body = "零元" + DIGITS.charAt(jiao) + "角" + DIGITS.charAt(fen) + "分";
  } else {
    body = intToUpper(intPart) + "元";
    if (jiao === 0 && fen === 0) body += "整";
    else if (jiao === 0) body += "零" + DIGITS.charAt(fen) + "分";
    else if (fen === 0) body += DIGITS.charAt(jiao) + "角整";
    else body += DIGITS.charAt(jiao) + "角" + DIGITS.charAt(fen) + "分";
  }

  var upper = (negative ? "负" : "") + body;
  var grouped = intPart.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  var hasFrac = frac.length > 0 || frac2 !== "00";
  var tail = hasFrac ? "." + frac2 : "";

  return {
    ok: true,
    upper: upper,
    money: (negative ? "-¥" : "¥") + grouped + tail,
    display: (negative ? "-" : "") + grouped + tail,
    token: (negative ? "-" : "") + intPart + "." + frac2,
    extracted: picked.extracted,
    rounded: rounded
  };
}

// 结果卡片：默认不置顶（失焦收起）；标题栏 📌 点一下才置顶且失焦不消失，✕ / Esc 关闭
function buildCardDoc(res, inputValue) {
  var ok = !!(res && res.ok);
  var upper = ok ? res.upper : "";
  var blocks = [];

  if (ok) {
    var badges = [{ text: "小写 " + res.money, tone: "accent" }];
    if (res.rounded) badges.push({ text: "已四舍五入到分", tone: "warn" });
    if (res.extracted) badges.push({ text: "从文本中提取", tone: "gray" });
    blocks.push({ type: "badges", items: badges });
    blocks.push({
      type: "box",
      title: "人民币大写",
      children: [
        { type: "text", text: upper, size: 20, tone: "accent" }
      ]
    });
  } else {
    blocks.push({
      type: "alert",
      tone: "danger",
      title: "无法转换",
      text: (res && res.error) || "没有识别到金额"
    });
  }

  blocks.push({ type: "input", id: "amount", label: "金额", value: inputValue || "", placeholder: "例如 12345.67" });
  blocks.push({
    type: "buttons",
    items: [
      { label: "复制大写", action: "copy", variant: "primary", icon: "📋", disabled: !ok },
      { label: "粘贴到前台", action: "paste", variant: "default", disabled: !ok },
      { label: "重新换算", action: "recalc", variant: "default", icon: "🔄" }
    ]
  });

  return {
    title: "人民币大写",
    icon: "💰",
    accent: "amber",
    width: 460,
    maxHeight: 640,
    position: "cursor",
    window: {
      movable: true,
      resizable: false,
      closeOnBlur: true,
      alwaysOnTop: false,
      showPin: true,
      scrollbars: false
    },
    blocks: blocks,
    actions: {
      copy: { kind: "copy", text: upper },
      paste: { kind: "paste", text: upper }
    }
  };
}

// ---------- 卡片按钮回传：重新换算 ----------
var ev = runany.ui && runany.ui.event ? runany.ui.event : null;
if (ev) {
  if (ev.action === "recalc") {
    var vals = ev.values || {};
    var typed = String(vals.amount == null ? "" : vals.amount);
    runany.showUI(buildCardDoc(convertAmount(typed), typed));
  }
  return;
}

// ---------- 首次运行：以选中文本为金额 ----------
var inputText = String((runany.input && runany.input.text) || "").trim();
if (!inputText) {
  return { ok: false, error: "请先选中一个金额，例如 12345.67" };
}

var parsed = convertAmount(inputText);
if (!parsed.ok) {
  return { ok: false, error: parsed.error };
}

var mode = String((runany.params && runany.params.mode) || "card");

if (mode === "copy") {
  runany.copy(parsed.upper);
  return { ok: true, message: "已复制：" + parsed.upper };
}

if (mode === "paste") {
  runany.paste(parsed.upper);
  return { ok: true, message: "已粘贴：" + parsed.upper };
}

// 默认：弹出置顶卡片
runany.showUI(buildCardDoc(parsed, parsed.token));
return;