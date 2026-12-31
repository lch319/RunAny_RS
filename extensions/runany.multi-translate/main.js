// 多引擎划词翻译（RunAny_RS）：复刻 MioClip 多引擎翻译卡片的交互
//
// 引擎：微软翻译 / Google 翻译 / Bilibili 翻译（Index-Translate）/ DeepL / DeepLX / 有道词典
// 以及最多 8 个自定义 OpenAI 兼容引擎。
//
// 卡片内交互：
//   - 顶部可直接修改原文（回车重译）、切换源/目标语言、朗读/复制/清空/open 设置
//   - 每个引擎独立分组，先出 loading 卡片，再逐个 patchUI 刷新结果，失败可重试/去配置
//   - 卡片右上角齿轮进入设置页：开关引擎、上移/下移排序、配置参数、恢复默认、添加自定义 AI
//   - 设置全部保存在本机 runany.storage（扩展独立存储）

var CARD_ICON = "🌐";

var FROM_LANGS = [
  { label: "自动检测", value: "auto" },
  { label: "English", value: "en" },
  { label: "简体中文", value: "zh-CN" },
  { label: "日本語", value: "ja" },
  { label: "한국어", value: "ko" }
];

var TO_LANGS = [
  { label: "简体中文", value: "zh-CN" },
  { label: "English", value: "en" },
  { label: "日本語", value: "ja" },
  { label: "한국어", value: "ko" }
];

var DEFAULT_TARGET_OPTIONS = [
  { label: "智能中英互译 (Auto)", value: "auto" },
  { label: "简体中文 (zh-CN)", value: "zh-CN" },
  { label: "English (en)", value: "en" },
  { label: "日本語 (ja)", value: "ja" },
  { label: "한국어 (ko)", value: "ko" }
];

var BILI_MODEL_OPTIONS = [
  { label: "Index-Translate-9B", value: "Index-Translate-9B" },
  { label: "Index-Translate-2B", value: "Index-Translate-2B" },
  { label: "Index-Translate-35B-A3B", value: "Index-Translate-35B-A3B" }
];

var ENGINES = {
  microsoft: { id: "microsoft", name: "微软翻译", tag: "Edge 免费 / Azure", configurable: true },
  google: { id: "google", name: "Google 翻译", tag: "免费直连", configurable: false },
  bilibili: { id: "bilibili", name: "Bilibili 翻译", tag: "Index-Translate", configurable: true },
  deepl: { id: "deepl", name: "DeepL", tag: "官方 API", configurable: true },
  deeplx: { id: "deeplx", name: "DeepLX", tag: "自建接口", configurable: true },
  youdao: { id: "youdao", name: "有道词典", tag: "免费词典", configurable: false }
};

var DEFAULT_ORDER = ["microsoft", "google", "bilibili", "deepl", "deeplx", "youdao"];
var MAX_CUSTOM_AI_ENGINES = 8;

var DEFAULT_PREFS = {
  order: DEFAULT_ORDER.slice(),
  enabled: {
    microsoft: true,
    google: true,
    bilibili: true,
    deepl: false,
    deeplx: false,
    youdao: true
  },
  defaultTarget: "auto",
  bilibiliModel: "Index-Translate-9B",
  bilibiliUrl: "",
  deeplUrl: "",
  deeplxUrl: "http://127.0.0.1:1188/translate",
  microsoftRegion: "",
  customEngines: []
};

var DEFAULT_SECRETS = {
  deeplKey: "",
  deeplxToken: "",
  bilibiliKey: "",
  microsoftKey: "",
  aiKeys: {}
};

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

function str(v) {
  return v == null ? "" : String(v);
}

function trimTrailingSlash(url) {
  return str(url).replace(/\/+$/, "");
}

function hasOwn(obj, key) {
  return !!obj && Object.prototype.hasOwnProperty.call(obj, key);
}

function textOf(v) {
  if (v == null) return "";
  if (typeof v === "string") return v;
  if (typeof v === "number" || typeof v === "boolean") return String(v);
  try {
    return JSON.stringify(v);
  } catch (e) {
    return String(v);
  }
}

function stripTags(s) {
  return str(s).replace(/<[^>]+>/g, "").trim();
}

function stripThink(s) {
  var out = str(s);
  out = out.replace(/<think>[\s\S]*?<\/think>/gi, "");
  if (/<\/think>/i.test(out)) out = out.split(/<\/think>/i).pop();
  out = out.replace(/<\/?think>/gi, "");
  return out.trim();
}

function parseJsonOrThrow(res) {
  var raw = "";
  if (res && typeof res.text === "function") {
    try {
      raw = res.text();
    } catch (e) {
      raw = "";
    }
  }
  if (!raw) raw = textOf(res && res.data);
  raw = str(raw).replace(/^\uFEFF/, "").trim();
  if (raw.indexOf(")]}'") === 0) {
    var nl = raw.indexOf("\n");
    raw = nl >= 0 ? raw.slice(nl + 1) : raw.replace(/^\)\]\}',?\s*/, "");
  }
  try {
    return JSON.parse(raw);
  } catch (e) {
    throw new Error("返回不是有效 JSON（可能被风控或代理拦截）");
  }
}

function resJson(res) {
  if (res && typeof res.json === "function") {
    try {
      var parsed = res.json();
      if (parsed && typeof parsed === "object") return parsed;
    } catch (e) {
      // 有些响应带 XSSI 前缀，回退手动解析
    }
  }
  return parseJsonOrThrow(res);
}

function httpErrorText(res) {
  var status = res && res.status != null ? res.status : "?";
  var raw = res && typeof res.text === "function" ? str(res.text()) : textOf(res && res.data);
  raw = raw.replace(/\s+/g, " ").trim();
  if (raw) {
    try {
      var parsed = JSON.parse(raw);
      if (parsed) {
        if (parsed.error) {
          if (typeof parsed.error === "string") return "HTTP " + status + "：" + parsed.error.slice(0, 160);
          if (parsed.error.message) return "HTTP " + status + "：" + textOf(parsed.error.message).slice(0, 160);
        }
        if (parsed.message && typeof parsed.message === "string") {
          return "HTTP " + status + "：" + parsed.message.slice(0, 160);
        }
        if (parsed.msg && typeof parsed.msg === "string") {
          return "HTTP " + status + "：" + parsed.msg.slice(0, 160);
        }
      }
    } catch (e) {
      raw = raw.replace(/<[^>]+>/g, " ").replace(/\s+/g, " ").trim();
    }
    if (raw) {
      if (raw.length > 140) raw = raw.slice(0, 140) + "…";
      return "HTTP " + status + "：" + raw;
    }
  }
  return "HTTP " + status;
}

function errorText(err) {
  var msg = err && err.message != null ? String(err.message) : textOf(err);
  msg = msg.replace(/\s+/g, " ").trim();
  if (!msg) return "请求失败";
  if (/timed?\s*out|timeout|超时/i.test(msg)) return "请求超时";
  if (msg.length > 180) msg = msg.slice(0, 180) + "…";
  return msg;
}

// ---------------------------------------------------------------------------
// 持久化配置（runany.storage 存 JSON 字符串）
// ---------------------------------------------------------------------------

function loadJson(key, fallback) {
  try {
    var raw = runany.storage.get(key, "");
    if (!raw) return fallback;
    var parsed = JSON.parse(String(raw));
    return parsed && typeof parsed === "object" ? parsed : fallback;
  } catch (e) {
    return fallback;
  }
}

function saveJson(key, value) {
  try {
    runany.storage.set(key, JSON.stringify(value));
  } catch (e) {
    try {
      runany.log("保存配置失败：" + errorText(e));
    } catch (_) {}
  }
}

function normalizeCustomEngines(raw) {
  var out = [];
  var seen = {};
  if (!Array.isArray(raw)) return out;
  for (var i = 0; i < raw.length && out.length < MAX_CUSTOM_AI_ENGINES; i++) {
    var item = raw[i];
    if (!item || typeof item !== "object") continue;
    var id = str(item.id).trim();
    if (!/^ai_[a-zA-Z0-9_-]{1,24}$/.test(id) || seen[id]) continue;
    seen[id] = true;
    out.push({
      id: id,
      name: str(item.name).trim() || "OpenAI 兼容",
      baseUrl: str(item.baseUrl).trim(),
      model: str(item.model).trim(),
      prompt: str(item.prompt).trim()
    });
  }
  return out;
}

function getEngineMeta(id, prefs) {
  if (ENGINES[id]) return ENGINES[id];
  var list = prefs && Array.isArray(prefs.customEngines) ? prefs.customEngines : [];
  for (var i = 0; i < list.length; i++) {
    if (list[i].id === id) {
      return {
        id: list[i].id,
        name: list[i].name || "OpenAI 兼容",
        tag: list[i].model || "OpenAI 兼容",
        configurable: true,
        isCustomAi: true,
        custom: list[i]
      };
    }
  }
  return null;
}

function normalizeOrder(rawOrder, customEngines) {
  var customMap = {};
  var cList = Array.isArray(customEngines) ? customEngines : [];
  for (var c = 0; c < cList.length; c++) customMap[cList[c].id] = true;
  var out = [];
  var seen = {};
  if (Array.isArray(rawOrder)) {
    for (var i = 0; i < rawOrder.length; i++) {
      var id = str(rawOrder[i]);
      if ((ENGINES[id] || customMap[id]) && !seen[id]) {
        seen[id] = true;
        out.push(id);
      }
    }
  }
  for (var j = 0; j < DEFAULT_ORDER.length; j++) {
    var did = DEFAULT_ORDER[j];
    if (!seen[did]) {
      seen[did] = true;
      out.push(did);
    }
  }
  for (var k = 0; k < cList.length; k++) {
    var cid = cList[k].id;
    if (!seen[cid]) {
      seen[cid] = true;
      out.push(cid);
    }
  }
  return out;
}

function loadPrefs() {
  var src = loadJson("mt_prefs", {});
  var customEngines = normalizeCustomEngines(src.customEngines);
  var enabled = {};
  var srcEnabled = src.enabled && typeof src.enabled === "object" ? src.enabled : {};
  for (var i = 0; i < DEFAULT_ORDER.length; i++) {
    var id = DEFAULT_ORDER[i];
    enabled[id] = typeof srcEnabled[id] === "boolean" ? srcEnabled[id] : DEFAULT_PREFS.enabled[id];
  }
  for (var c = 0; c < customEngines.length; c++) {
    var cid = customEngines[c].id;
    enabled[cid] = typeof srcEnabled[cid] === "boolean" ? srcEnabled[cid] : true;
  }
  return {
    order: normalizeOrder(src.order, customEngines),
    enabled: enabled,
    defaultTarget: typeof src.defaultTarget === "string" && src.defaultTarget ? src.defaultTarget : "auto",
    bilibiliModel: typeof src.bilibiliModel === "string" && src.bilibiliModel
      ? src.bilibiliModel
      : DEFAULT_PREFS.bilibiliModel,
    bilibiliUrl: typeof src.bilibiliUrl === "string" ? src.bilibiliUrl.trim() : "",
    deeplUrl: typeof src.deeplUrl === "string" ? src.deeplUrl.trim() : "",
    deeplxUrl: typeof src.deeplxUrl === "string" ? src.deeplxUrl.trim() : DEFAULT_PREFS.deeplxUrl,
    microsoftRegion: typeof src.microsoftRegion === "string" ? src.microsoftRegion.trim() : "",
    customEngines: customEngines
  };
}

function savePrefs(prefs) {
  var customEngines = normalizeCustomEngines(prefs.customEngines);
  saveJson("mt_prefs", {
    order: normalizeOrder(prefs.order, customEngines),
    enabled: prefs.enabled || {},
    defaultTarget: prefs.defaultTarget || "auto",
    bilibiliModel: prefs.bilibiliModel || DEFAULT_PREFS.bilibiliModel,
    bilibiliUrl: prefs.bilibiliUrl || "",
    deeplUrl: prefs.deeplUrl || "",
    deeplxUrl: prefs.deeplxUrl || "",
    microsoftRegion: prefs.microsoftRegion || "",
    customEngines: customEngines
  });
}

function loadSecrets() {
  var src = loadJson("mt_secrets", {});
  var aiKeys = {};
  if (src.aiKeys && typeof src.aiKeys === "object") {
    var keys = Object.keys(src.aiKeys);
    for (var i = 0; i < keys.length; i++) {
      var k = keys[i];
      if (typeof src.aiKeys[k] === "string" && src.aiKeys[k].trim()) {
        aiKeys[k] = src.aiKeys[k].trim();
      }
    }
  }
  return {
    deeplKey: typeof src.deeplKey === "string" ? src.deeplKey.trim() : "",
    deeplxToken: typeof src.deeplxToken === "string" ? src.deeplxToken.trim() : "",
    bilibiliKey: typeof src.bilibiliKey === "string" ? src.bilibiliKey.trim() : "",
    microsoftKey: typeof src.microsoftKey === "string" ? src.microsoftKey.trim() : "",
    aiKeys: aiKeys
  };
}

function saveSecrets(secrets) {
  saveJson("mt_secrets", {
    deeplKey: secrets.deeplKey || "",
    deeplxToken: secrets.deeplxToken || "",
    bilibiliKey: secrets.bilibiliKey || "",
    microsoftKey: secrets.microsoftKey || "",
    aiKeys: secrets.aiKeys && typeof secrets.aiKeys === "object" ? secrets.aiKeys : {}
  });
}

function getEnabledEngines(prefs) {
  var list = [];
  for (var i = 0; i < prefs.order.length; i++) {
    var id = prefs.order[i];
    if (prefs.enabled[id] && getEngineMeta(id, prefs)) list.push(id);
  }
  return list;
}

// ---------------------------------------------------------------------------
// 语言处理
// ---------------------------------------------------------------------------

function isChineseText(text) {
  return /[\u4e00-\u9fff]/.test(str(text));
}

function resolveTargetLang(text, from, preferredTo, allowAutoFlip) {
  var zh = isChineseText(text);
  if (!preferredTo || preferredTo === "auto") return zh ? "en" : "zh-CN";
  if (allowAutoFlip && from === "auto") {
    if (zh && preferredTo === "zh-CN") return "en";
    if (!zh && preferredTo === "en") return "zh-CN";
  }
  return preferredTo;
}

function initialTargetFor(text, prefs) {
  var q = str(text).trim();
  var wanted = prefs && prefs.defaultTarget ? prefs.defaultTarget : "auto";
  if (!q) return wanted === "auto" ? "zh-CN" : wanted;
  return resolveTargetLang(q, "auto", wanted, true);
}

function langDisplayName(code) {
  if (code === "zh-CN") return "Simplified Chinese";
  if (code === "en") return "English";
  if (code === "ja") return "Japanese";
  if (code === "ko") return "Korean";
  return code || "Simplified Chinese";
}

function msLangCode(code) {
  if (!code || code === "auto") return "";
  if (code === "zh-CN") return "zh-Hans";
  return code;
}

function deeplLangCode(code) {
  if (!code || code === "auto") return "ZH-HANS";
  if (code === "zh-CN") return "ZH-HANS";
  if (code === "en") return "EN-US";
  if (code === "ja") return "JA";
  if (code === "ko") return "KO";
  return str(code).toUpperCase();
}

function deeplxLangCode(code) {
  if (!code || code === "auto") return "auto";
  if (code === "zh-CN") return "ZH";
  if (code === "en") return "EN";
  if (code === "ja") return "JA";
  if (code === "ko") return "KO";
  return str(code).toUpperCase();
}

function resolveDeepLUrl(inputUrl, authKey) {
  if (!inputUrl) {
    return str(authKey).endsWith(":fx")
      ? "https://api-free.deepl.com/v2/translate"
      : "https://api.deepl.com/v2/translate";
  }
  var trimmed = str(inputUrl).replace(/\/+$/, "");
  if (/\/v2$/i.test(trimmed)) return trimmed + "/translate";
  if (!/\/translate$/i.test(trimmed) && trimmed.indexOf("?") === -1) {
    return trimmed + "/v2/translate";
  }
  return trimmed;
}

function resolveDeepLXUrl(inputUrl) {
  var trimmed = str(inputUrl).replace(/\/+$/, "");
  if (/^https?:\/\/[^/]+$/i.test(trimmed)) return trimmed + "/translate";
  return trimmed;
}

function resolveBiliUrl(inputUrl) {
  var base = str(inputUrl || "https://index-translate.bilibili.com/v1").trim().replace(/\/+$/, "");
  if (/\/chat\/completions$/i.test(base)) return base;
  return base + "/chat/completions";
}

function resolveOpenAIUrl(inputUrl) {
  var base = str(inputUrl).trim().replace(/\/+$/, "");
  if (!base) return "";
  if (/\/chat\/completions$/i.test(base)) return base;
  if (/^https?:\/\/[^\/]+$/i.test(base)) return base + "/v1/chat/completions";
  return base + "/chat/completions";
}

// ---------------------------------------------------------------------------
// 卡片 UI 构造辅助（映射到 RunAny 文档模型）
// ---------------------------------------------------------------------------

function uiText(text, opts) {
  var b = { type: "text", text: str(text) };
  if (opts) {
    if (opts.tone) b.tone = opts.tone;
    if (opts.size) b.size = opts.size;
    if (opts.weight) b.weight = opts.weight;
    if (opts.mono) b.mono = true;
    if (opts.width) b.width = opts.width;
    if (opts.flex === false) b.flex = false;
    if (opts.flex === true) b.flex = true;
  }
  return b;
}

function uiButton(spec) {
  var b = { type: "button" };
  if (!spec) return b;
  if (spec.label != null) b.label = spec.label;
  if (spec.icon != null) b.icon = spec.icon;
  if (spec.action != null) b.action = spec.action;
  if (spec.variant != null) b.variant = spec.variant;
  if (spec.tooltip != null) b.tooltip = spec.tooltip;
  if (spec.copy != null) b.copy = spec.copy;
  if (spec.speak != null) b.speak = spec.speak;
  if (spec.audioUrl != null) b.audioUrl = spec.audioUrl;
  if (spec.disabled != null) b.disabled = spec.disabled;
  if (spec.flex != null) b.flex = spec.flex;
  if (spec.width != null) b.width = spec.width;
  return b;
}

function uiRow(children, opts) {
  var b = { type: "row", children: children || [] };
  if (opts) {
    if (opts.gap != null) b.gap = opts.gap;
    if (opts.align) b.align = opts.align;
    if (opts.wrap) b.wrap = true;
    if (opts.justify) b.justify = opts.justify;
  }
  return b;
}

function uiCol(children, opts) {
  var b = { type: "col", children: children || [] };
  if (opts && opts.gap != null) b.gap = opts.gap;
  return b;
}

function uiDivider() {
  return { type: "divider" };
}

function uiSpacer(height) {
  return { type: "spacer", height: height == null ? 1 : height };
}

function uiGroup(id, title, status, collapsible, children) {
  return {
    type: "group",
    id: id,
    title: title,
    status: status,
    collapsible: !!collapsible,
    children: children || []
  };
}

function baseCardDoc() {
  return {
    title: "多引擎翻译",
    icon: CARD_ICON,
    width: 400,
    maxHeight: 591,
    showHeader: false,
    closeOnBlur: true,
    alwaysOnTop: true,
    window: {
      movable: true,
      resizable: true,
      rememberPosition: true,
      closeOnBlur: true,
      alwaysOnTop: true,
      minWidth: 400,
      minHeight: 280,
      showPin: true,
      showCopy: false,
      responsive: true,
      scrollbars: "y"
    },
    actions: {}
  };
}

// 首次运行（或从旧版本升级）写入默认卡片窗口位置/尺寸；之后用户拖拽/缩放仍由
// RunAny 的 window-state.json 记住，不会反复覆盖。
var DEFAULT_CARD_WINDOW = { x: 681, y: 281, w: 400, h: 591 };
var WINDOW_STATE_SEED_KEY = "mt_window_state_seed_v1";
function ensureDefaultWindowState() {
  try {
    if (runany.storage.get(WINDOW_STATE_SEED_KEY, "") === "done") return;
    if (!runany.dataDir || typeof fs === "undefined" || !fs || typeof fs.writeText !== "function") return;
    var sep = String(runany.dataDir).indexOf("\\") >= 0 ? "\\" : "/";
    var path = String(runany.dataDir).replace(/[\\/]+$/, "") + sep + "window-state.json";
    fs.writeText(path, JSON.stringify(DEFAULT_CARD_WINDOW, null, 2));
    runany.storage.set(WINDOW_STATE_SEED_KEY, "done");
  } catch (_) {}
}

var REV_SEQ = 0;
function freshRev() {
  REV_SEQ++;
  return Date.now().toString(36).slice(-6) + REV_SEQ.toString(36) + Math.floor(Math.random() * 46656).toString(36);
}

// ---------------------------------------------------------------------------
// 请求构造与解析
// ---------------------------------------------------------------------------

function makeSimpleResult(out) {
  return {
    status: "ok",
    children: [
      uiText(out, { size: 12.5 }),
      uiRow([
        uiButton({ icon: "volume2", speak: out, tooltip: "朗读", flex: false }),
        uiButton({ icon: "copy", copy: out, tooltip: "复制", flex: false })
      ], { gap: 4, align: "center" })
    ]
  };
}

function makeErrorResult(engineId, msg, showSettingsBtn) {
  var btns = [];
  if (showSettingsBtn) {
    var meta = engineId ? getEngineMeta(engineId, loadPrefs()) : null;
    var cfgAction = meta && meta.configurable ? ("open_engine_config:" + engineId) : "open_settings";
    btns.push(uiButton({ label: "去配置", variant: "primary", action: cfgAction, flex: false }));
  }
  btns.push(uiButton({ label: "重试", variant: "default", action: "retry:" + engineId, flex: false }));
  return {
    status: "error",
    children: [
      uiText(msg, { tone: "danger", size: 11.5 }),
      uiRow(btns, { gap: 4, align: "center" })
    ]
  };
}

function buildEngineRequest(engineId, text, from, to, prefs, secrets) {
  var q = encodeURIComponent(text);

  if (engineId === "microsoft") {
    var msFrom = msLangCode(from);
    var msTo = msLangCode(to) || "zh-Hans";
    if (secrets.microsoftKey) {
      var azUrl = "https://api.cognitive.microsofttranslator.com/translate?api-version=3.0" +
        (msFrom ? "&from=" + encodeURIComponent(msFrom) : "") +
        "&to=" + encodeURIComponent(msTo);
      var azHeaders = {
        "Content-Type": "application/json",
        "Ocp-Apim-Subscription-Key": secrets.microsoftKey
      };
      if (prefs.microsoftRegion) azHeaders["Ocp-Apim-Subscription-Region"] = prefs.microsoftRegion;
      return {
        engineId: "microsoft",
        url: azUrl,
        method: "POST",
        headers: azHeaders,
        body: JSON.stringify([{ Text: text }]),
        timeoutMs: 10000
      };
    }
    return {
      engineId: "microsoft",
      url: "https://edge.microsoft.com/translate/translatetext?from=" +
        encodeURIComponent(msFrom) + "&to=" + encodeURIComponent(msTo) + "&isEnterpriseClient=false",
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify([text]),
      timeoutMs: 10000
    };
  }

  if (engineId === "google") {
    var gFrom = !from || from === "auto" ? "auto" : from;
    return {
      engineId: "google",
      url: "https://translate.googleapis.com/translate_a/single?client=gtx&sl=" +
        encodeURIComponent(gFrom) + "&tl=" + encodeURIComponent(to) + "&dt=t",
      fallbackUrl: "https://clients5.google.com/translate_a/t?client=dict-chrome-ex&sl=auto&tl=" +
        encodeURIComponent(to),
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded;charset=UTF-8" },
      body: "q=" + encodeURIComponent(text),
      timeoutMs: 8000,
      fallbackTimeoutMs: 6000
    };
  }

  if (engineId === "bilibili") {
    var targetName = langDisplayName(to);
    return {
      engineId: "bilibili",
      url: resolveBiliUrl(prefs.bilibiliUrl),
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "Authorization": "Bearer " + (secrets.bilibiliKey || "sk-bilibili"),
        "User-Agent": "Index-Translate-Client/1.0"
      },
      body: JSON.stringify({
        model: prefs.bilibiliModel || DEFAULT_PREFS.bilibiliModel,
        temperature: 0,
        chat_template_kwargs: { enable_thinking: false },
        messages: [
          {
            role: "system",
            content: "You are a professional translator. Translate the user text directly into " +
              targetName + ". Output ONLY the translation without explanations."
          },
          { role: "user", content: text }
        ]
      }),
      timeoutMs: 15000
    };
  }

  if (engineId === "deepl") {
    if (!secrets.deeplKey && !prefs.deeplUrl) {
      return { engineId: "deepl", unconfigured: "未配置 DeepL API Key" };
    }
    var dlHeaders = { "Content-Type": "application/json" };
    if (secrets.deeplKey) dlHeaders["Authorization"] = "DeepL-Auth-Key " + secrets.deeplKey;
    return {
      engineId: "deepl",
      url: resolveDeepLUrl(prefs.deeplUrl, secrets.deeplKey),
      method: "POST",
      headers: dlHeaders,
      body: JSON.stringify({ text: [text], target_lang: deeplLangCode(to) }),
      timeoutMs: 12000
    };
  }

  if (engineId === "deeplx") {
    if (!prefs.deeplxUrl) return { engineId: "deeplx", unconfigured: "未配置 DeepLX 接口地址" };
    var dlxHeaders = { "Content-Type": "application/json" };
    if (secrets.deeplxToken) dlxHeaders["Authorization"] = "Bearer " + secrets.deeplxToken;
    return {
      engineId: "deeplx",
      url: resolveDeepLXUrl(prefs.deeplxUrl),
      method: "POST",
      headers: dlxHeaders,
      body: JSON.stringify({
        text: text,
        source_lang: !from || from === "auto" ? "auto" : deeplxLangCode(from),
        target_lang: deeplxLangCode(to)
      }),
      timeoutMs: 12000
    };
  }

  if (engineId === "youdao") {
    return {
      engineId: "youdao",
      url: "https://dict.youdao.com/jsonapi_s?doctype=json&jsonversion=4&q=" + q,
      method: "GET",
      timeoutMs: 10000
    };
  }

  var customMeta = getEngineMeta(engineId, prefs);
  if (customMeta && customMeta.isCustomAi && customMeta.custom) {
    var c = customMeta.custom;
    if (!/^https?:\/\//i.test(c.baseUrl || "") || !c.model) {
      return { engineId: engineId, unconfigured: "请先配置接口地址与模型名" };
    }
    var aiTargetName = langDisplayName(to);
    var sysPrompt = c.prompt
      ? c.prompt.replace(/\{targetLang\}/g, aiTargetName)
      : ("You are a professional translator. Translate the user text directly into " +
        aiTargetName + ". Output ONLY the translation without explanations.");
    var aiHeaders = { "Content-Type": "application/json" };
    var aiKey = secrets && secrets.aiKeys && secrets.aiKeys[engineId] ? secrets.aiKeys[engineId] : "";
    if (aiKey) aiHeaders["Authorization"] = "Bearer " + aiKey;
    return {
      engineId: engineId,
      url: resolveOpenAIUrl(c.baseUrl),
      method: "POST",
      headers: aiHeaders,
      body: JSON.stringify({
        model: c.model,
        temperature: 0.2,
        stream: false,
        messages: [
          { role: "system", content: sysPrompt },
          { role: "user", content: text }
        ]
      }),
      timeoutMs: 25000
    };
  }

  return null;
}

function parseHttpError(engineId, res) {
  return makeErrorResult(engineId, "请求失败：" + httpErrorText(res), false);
}

function parseMicrosoft(res) {
  if (!res || !res.ok) return parseHttpError("microsoft", res);
  try {
    var data = resJson(res);
    var out = "";
    if (Array.isArray(data) && data.length) {
      out = data.map(function (item) {
        if (item && Array.isArray(item.translations) && item.translations[0] && item.translations[0].text) {
          return String(item.translations[0].text);
        }
        if (item && typeof item.text === "string") return item.text;
        return "";
      }).filter(Boolean).join("\n").trim();
    }
    if (!out) throw new Error("空结果");
    return makeSimpleResult(out);
  } catch (e) {
    return makeErrorResult("microsoft", "解析失败：" + errorText(e), false);
  }
}

function parseGoogleResponse(data) {
  if (!Array.isArray(data) || !Array.isArray(data[0])) return "";
  var out = "";
  var first = data[0];
  if (first.length && Array.isArray(first[0])) {
    // translate_a/single（gtx）：[[["译文","原文",...], ...], ...]
    for (var i = 0; i < first.length; i++) {
      var seg = first[i];
      if (Array.isArray(seg) && typeof seg[0] === "string") out += seg[0];
    }
  } else if (first.length && typeof first[0] === "string") {
    // clients5 translate_a/t（dict-chrome-ex）：["译文", "检测语言"]
    out = first[0];
  } else {
    for (var j = 0; j < first.length; j++) {
      var seg2 = first[j];
      if (Array.isArray(seg2) && typeof seg2[0] === "string") out += seg2[0];
    }
  }
  return out.trim();
}

function parseGoogle(res) {
  if (!res || !res.ok) return parseHttpError("google", res);
  try {
    var out = parseGoogleResponse(resJson(res));
    if (!out) throw new Error("空结果");
    return makeSimpleResult(out);
  } catch (e) {
    return makeErrorResult("google", "解析失败：" + errorText(e), false);
  }
}

function parseBilibili(res) {
  if (!res || !res.ok) return parseHttpError("bilibili", res);
  try {
    var data = resJson(res);
    var out = data && Array.isArray(data.choices) && data.choices[0] &&
      data.choices[0].message && data.choices[0].message.content
      ? stripThink(data.choices[0].message.content)
      : "";
    if (!out) throw new Error("空结果");
    return makeSimpleResult(out);
  } catch (e) {
    return makeErrorResult("bilibili", "解析失败：" + errorText(e), false);
  }
}

function parseOpenAI(engineId, res) {
  if (!res || !res.ok) {
    var errMsg = "";
    try {
      var errData = resJson(res);
      if (errData && errData.error && errData.error.message) errMsg = String(errData.error.message);
    } catch (_) {}
    if (errMsg) return makeErrorResult(engineId, "请求失败：" + errMsg, true);
    return makeErrorResult(engineId, "请求失败：" + httpErrorText(res), true);
  }
  try {
    var data = resJson(res);
    var content = data && Array.isArray(data.choices) && data.choices[0] && data.choices[0].message
      ? data.choices[0].message.content
      : "";
    var out = "";
    if (typeof content === "string") {
      out = content;
    } else if (Array.isArray(content)) {
      out = content.map(function (p) {
        return typeof p === "string" ? p : (p && p.text ? String(p.text) : "");
      }).join("");
    }
    out = stripThink(out);
    if (!out) throw new Error("空结果");
    return makeSimpleResult(out);
  } catch (e) {
    return makeErrorResult(engineId, "解析失败：" + errorText(e), true);
  }
}

function parseDeepL(res) {
  if (!res || !res.ok) return parseHttpError("deepl", res);
  try {
    var data = resJson(res);
    var out = data && Array.isArray(data.translations) && data.translations[0] && data.translations[0].text
      ? String(data.translations[0].text).trim()
      : "";
    if (!out) throw new Error("空结果");
    return makeSimpleResult(out);
  } catch (e) {
    return makeErrorResult("deepl", "解析失败：" + errorText(e), true);
  }
}

function parseDeepLX(res) {
  if (!res || !res.ok) return parseHttpError("deeplx", res);
  try {
    var data = resJson(res);
    if (data && typeof data.code === "number" && data.code !== 200) {
      throw new Error(String(data.message || data.data || "code " + data.code));
    }
    var out = "";
    if (data && typeof data.data === "string") out = data.data.trim();
    else if (data && Array.isArray(data.translations) && data.translations[0] && data.translations[0].text) {
      out = String(data.translations[0].text).trim();
    }
    if (!out) throw new Error("空结果");
    return makeSimpleResult(out);
  } catch (e) {
    return makeErrorResult("deeplx", "解析失败：" + errorText(e), true);
  }
}

function asObj(v) {
  if (Array.isArray(v)) return v.length ? v[0] : null;
  return v && typeof v === "object" ? v : null;
}

function extractYoudaoText(v) {
  if (v == null) return "";
  if (typeof v === "string") return v.trim();
  if (typeof v === "number" || typeof v === "boolean") return String(v);
  if (Array.isArray(v)) {
    return v.map(extractYoudaoText).filter(Boolean).join("");
  }
  if (typeof v === "object") {
    if (v["#text"] != null) return extractYoudaoText(v["#text"]);
    if (v.l && v.l.i != null) return extractYoudaoText(v.l.i);
    if (v.i != null) return extractYoudaoText(v.i);
    if (v.value != null) return extractYoudaoText(v.value);
    if (v.tran != null) return extractYoudaoText(v.tran);
  }
  return "";
}

function parseYoudao(queryText, res) {
  if (!res || !res.ok) return parseHttpError("youdao", res);
  try {
    var data = resJson(res);
    var ec = data && data.ec ? asObj(data.ec.word) : null;
    if (ec && Array.isArray(ec.trs) && ec.trs.length) {
      var children = [];
      var headword = extractYoudaoText(ec["return-phrase"]) || str(queryText);
      children.push(uiText(headword, { size: 17, weight: "semibold" }));

      var examTypes = data && data.ec && Array.isArray(data.ec.exam_type) ? data.ec.exam_type : [];
      var examLabels = [];
      for (var et = 0; et < Math.min(examTypes.length, 8); et++) {
        var etText = extractYoudaoText(examTypes[et]);
        if (etText) examLabels.push(etText);
      }
      if (examLabels.length) {
        children.push(uiText(examLabels.join(" · "), { tone: "muted", size: 10.5 }));
      }

      var ukPhone = extractYoudaoText(ec.ukphone);
      var usPhone = extractYoudaoText(ec.usphone);
      if (ukPhone) {
        var ukSpeech = extractYoudaoText(ec.ukspeech);
        var ukUrl = ukSpeech
          ? "https://dict.youdao.com/dictvoice?audio=" + ukSpeech
          : "https://dict.youdao.com/dictvoice?audio=" + encodeURIComponent(headword) + "&type=1";
        children.push(uiRow([
          uiText("英 /" + ukPhone + "/", { tone: "muted", size: 11, flex: true }),
          uiButton({ icon: "volume2", audioUrl: ukUrl, tooltip: "英式发音", flex: false })
        ], { gap: 4, align: "center" }));
      }
      if (usPhone) {
        var usSpeech = extractYoudaoText(ec.usspeech);
        var usUrl = usSpeech
          ? "https://dict.youdao.com/dictvoice?audio=" + usSpeech
          : "https://dict.youdao.com/dictvoice?audio=" + encodeURIComponent(headword) + "&type=2";
        children.push(uiRow([
          uiText("美 /" + usPhone + "/", { tone: "muted", size: 11, flex: true }),
          uiButton({ icon: "volume2", audioUrl: usUrl, tooltip: "美式发音", flex: false })
        ], { gap: 4, align: "center" }));
      }

      var trs = ec.trs;
      var copyLines = [headword];
      for (var i = 0; i < Math.min(trs.length, 8); i++) {
        var tr = trs[i];
        var pos = tr ? extractYoudaoText(tr.pos) : "";
        var tran = tr ? extractYoudaoText(tr.tran) : "";
        if (!tran && tr && Array.isArray(tr.tr)) {
          tran = tr.tr.map(extractYoudaoText).filter(Boolean).join("；");
        }
        if (tran) {
          copyLines.push(pos ? pos + " " + tran : tran);
          if (pos) {
            children.push(uiRow([
              uiText(pos, { tone: "muted", size: 10.5, width: 28, flex: false }),
              uiText(tran, { size: 12 })
            ], { gap: 4, align: "start" }));
          } else {
            children.push(uiText(tran, { size: 12 }));
          }
        }
      }

      var wfs = Array.isArray(ec.wfs) ? ec.wfs : [];
      if (wfs.length) {
        var wfParts = [];
        for (var wi = 0; wi < wfs.length; wi++) {
          var wf = wfs[wi] && wfs[wi].wf ? wfs[wi].wf : wfs[wi];
          var wfName = wf ? extractYoudaoText(wf.name) : "";
          var wfValue = wf ? extractYoudaoText(wf.value) : "";
          if (wfName && wfValue) wfParts.push(wfName + "：" + wfValue);
        }
        if (wfParts.length) {
          children.push(uiDivider());
          children.push(uiText("词态变化", { tone: "muted", size: 10.5 }));
          children.push(uiText(wfParts.join(" · "), { tone: "muted", size: 11 }));
        }
      }

      var phrs = data && data.phrs && Array.isArray(data.phrs.phrs) ? data.phrs.phrs : [];
      if (phrs.length) {
        children.push(uiDivider());
        children.push(uiText("短语", { tone: "muted", size: 10.5 }));
        for (var pi = 0; pi < Math.min(phrs.length, 4); pi++) {
          var ph = phrs[pi];
          var phw = ph ? extractYoudaoText(ph.headword) : "";
          var pht = ph ? extractYoudaoText(ph.translation) : "";
          if (phw) {
            children.push(uiRow([
              uiText(phw, { size: 11, weight: "medium", width: 120, flex: false }),
              uiText(pht, { tone: "muted", size: 11 })
            ], { gap: 4, align: "start" }));
          }
        }
      }

      var sents = data && data.blng_sents_part && Array.isArray(data.blng_sents_part["sentence-pair"])
        ? data.blng_sents_part["sentence-pair"]
        : [];
      if (sents.length) {
        children.push(uiDivider());
        children.push(uiText("例句", { tone: "muted", size: 10.5 }));
        for (var j = 0; j < Math.min(sents.length, 3); j++) {
          var pair = sents[j];
          var enLine = pair && pair["sentence-eng"]
            ? stripTags(extractYoudaoText(pair["sentence-eng"]))
            : (pair ? extractYoudaoText(pair.sentence) : "");
          var zhLine = pair ? extractYoudaoText(pair["sentence-translation"]) : "";
          if (enLine) children.push(uiText(enLine, { size: 12 }));
          if (zhLine) children.push(uiText(zhLine, { tone: "muted", size: 11 }));
        }
      }

      children.push(uiRow([
        uiButton({ icon: "volume2", speak: headword, tooltip: "朗读词头", flex: false }),
        uiButton({ icon: "copy", copy: copyLines.join("\n"), tooltip: "复制释义", flex: false })
      ], { gap: 4, align: "center" }));
      return { status: "ok", children: children };
    }

    var ce = data && data.ce ? asObj(data.ce.word) : null;
    if (ce && Array.isArray(ce.trs) && ce.trs.length) {
      var ceChildren = [];
      var ceHead = extractYoudaoText(ce["return-phrase"]) || str(queryText);
      ceChildren.push(uiText(ceHead, { size: 17, weight: "semibold" }));
      var cePhone = extractYoudaoText(ce.phone);
      if (cePhone) {
        ceChildren.push(uiRow([
          uiText("/" + cePhone + "/", { tone: "muted", size: 11 }),
          uiButton({ icon: "volume2", speak: ceHead, tooltip: "朗读", flex: false })
        ], { gap: 4, align: "center" }));
      }
      var ceLines = [ceHead];
      for (var k = 0; k < Math.min(ce.trs.length, 6); k++) {
        var cTr = ce.trs[k];
        if (!cTr) continue;
        var cTerm = extractYoudaoText(cTr["#text"]);
        var cNote = extractYoudaoText(cTr["#tran"]);
        if (!cTerm && Array.isArray(cTr.tr)) {
          cTerm = cTr.tr.map(extractYoudaoText).filter(Boolean).join("; ");
        }
        if (cTerm) {
          ceLines.push(cNote ? cTerm + " — " + cNote : cTerm);
          var rowItems = [uiText(cTerm, { size: 12, weight: "medium" })];
          var cVoice = extractYoudaoText(cTr.voice);
          if (cVoice) {
            rowItems.push(uiButton({
              icon: "volume2",
              audioUrl: "https://dict.youdao.com/dictvoice?audio=" + cVoice,
              tooltip: "朗读",
              flex: false
            }));
          }
          ceChildren.push(uiRow(rowItems, { gap: 4, align: "center" }));
          if (cNote) ceChildren.push(uiText(cNote, { tone: "muted", size: 11 }));
        }
      }
      var ceSents = data && data.blng_sents_part && Array.isArray(data.blng_sents_part["sentence-pair"])
        ? data.blng_sents_part["sentence-pair"]
        : [];
      if (ceSents.length) {
        ceChildren.push(uiDivider());
        ceChildren.push(uiText("例句", { tone: "muted", size: 10.5 }));
        for (var sj = 0; sj < Math.min(ceSents.length, 2); sj++) {
          var sp = ceSents[sj];
          var sSrc = sp && sp["sentence-eng"]
            ? stripTags(extractYoudaoText(sp["sentence-eng"]))
            : (sp ? extractYoudaoText(sp.sentence) : "");
          var sDst = sp ? extractYoudaoText(sp["sentence-translation"]) : "";
          if (sSrc) ceChildren.push(uiText(sSrc, { size: 12 }));
          if (sDst) ceChildren.push(uiText(sDst, { tone: "muted", size: 11 }));
        }
      }
      ceChildren.push(uiRow([
        uiButton({ icon: "copy", copy: ceLines.join("\n"), tooltip: "复制释义", flex: false })
      ], { gap: 4, align: "center" }));
      return { status: "ok", children: ceChildren };
    }

    var webList = data && data.web_trans && Array.isArray(data.web_trans["web-translation"])
      ? data.web_trans["web-translation"]
      : [];
    if (webList.length && Array.isArray(webList[0].trans) && webList[0].trans.length) {
      var wVals = webList[0].trans.map(function (t) {
        return t ? extractYoudaoText(t.value) : "";
      }).filter(Boolean).slice(0, 5);
      if (wVals.length) return makeSimpleResult(wVals.join("; "));
    }

    var webTrans = data && data.fanyi ? extractYoudaoText(data.fanyi.tran) : "";
    if (webTrans) return makeSimpleResult(webTrans);

    return {
      status: "ok",
      children: [uiText("未找到有道词典释义", { tone: "muted", size: 12 })]
    };
  } catch (e) {
    return makeErrorResult("youdao", "解析失败：" + errorText(e), false);
  }
}

function parseEngineResponse(engineId, queryText, res) {
  if (engineId === "microsoft") return parseMicrosoft(res);
  if (engineId === "google") return parseGoogle(res);
  if (engineId === "bilibili") return parseBilibili(res);
  if (engineId === "deepl") return parseDeepL(res);
  if (engineId === "deeplx") return parseDeepLX(res);
  if (engineId === "youdao") return parseYoudao(queryText, res);
  if (str(engineId).indexOf("ai_") === 0) return parseOpenAI(engineId, res);
  return makeErrorResult(engineId, "未知引擎", false);
}

// ---------------------------------------------------------------------------
// 翻译流程：先画加载卡片，再逐引擎并发请求并 patchUI
// ---------------------------------------------------------------------------

function buildHeader(q, from, to) {
  var rev = freshRev();
  return {
    type: "col",
    gap: 4,
    children: [
      {
        type: "input",
        id: "query",
        variant: "ghost",
        size: "lg",
        value: q,
        placeholder: "输入或粘贴要翻译的文字，按回车查询…",
        onSubmit: "retranslate_submit"
      },
      uiRow([
        {
          type: "select",
          id: "from_lang_" + rev,
          value: from,
          options: FROM_LANGS,
          variant: "compact",
          width: 96,
          flex: false,
          onChange: "retranslate"
        },
        uiText("→", { tone: "muted", size: 11, width: 14, flex: false }),
        {
          type: "select",
          id: "to_lang_" + rev,
          value: to,
          options: TO_LANGS,
          variant: "compact",
          width: 96,
          flex: false,
          onChange: "retranslate"
        },
        uiSpacer(1),
        uiButton({ icon: "volume2", variant: "ghost", speak: "{{query}}", tooltip: "朗读原文", flex: false }),
        uiButton({ icon: "copy", variant: "ghost", copy: "{{query}}", tooltip: "复制原文", flex: false }),
        uiButton({ icon: "x", variant: "ghost", action: "clear_query", tooltip: "清空（纯本地）", flex: false }),
        uiButton({ icon: "settings", variant: "ghost", action: "open_settings", tooltip: "翻译引擎与排序设置", flex: false })
      ], { gap: 4, align: "center" })
    ]
  };
}

function buildTranslateCard(text, from, to, prefs, activeEngines) {
  var blocks = [];
  if (!text) {
    blocks.push(uiText("输入要翻译的文本，按回车查询…", { tone: "muted", size: 12 }));
  } else if (!activeEngines.length) {
    blocks.push(uiGroup("empty_engines", "未启用任何翻译引擎", "ok", false, [
      uiText("请点击右上角齿轮按钮启用并排序需要使用的翻译引擎。", { tone: "muted", size: 12 }),
      uiButton({ label: "打开设置启用引擎", variant: "primary", action: "open_settings" })
    ]));
  } else {
    for (var i = 0; i < activeEngines.length; i++) {
      var id = activeEngines[i];
      var meta = getEngineMeta(id, prefs);
      if (!meta) continue;
      blocks.push(uiGroup(id, meta.name, "loading", true, [
        uiText(id === "youdao" ? "查询中…" : "翻译中…", { tone: "muted", size: 12 })
      ]));
    }
  }

  var doc = baseCardDoc();
  doc.state = { view: "translate", query: text, from: from, to: to };
  doc.header = buildHeader(text, from, to);
  doc.blocks = blocks;
  return doc;
}

async function fetchEngineOnce(engineId, req, text) {
  var res = await runany.fetch(req.url, {
    method: req.method || "GET",
    headers: req.headers || {},
    body: req.body,
    timeout: req.timeoutMs || 15000
  });
  if (engineId === "google" && req.fallbackUrl) {
    var primary = parseGoogle(res);
    if (primary.status === "ok") return primary;
    try {
      var fbRes = await runany.fetch(req.fallbackUrl, {
        method: "POST",
        headers: req.headers || {},
        body: req.body,
        timeout: req.fallbackTimeoutMs || 6000
      });
      var fallback = parseGoogle(fbRes);
      if (fallback.status === "ok") return fallback;
    } catch (_) {}
    return primary;
  }
  return parseEngineResponse(engineId, text, res);
}

async function runEngines(engineIds, text, from, to, prefs, secrets) {
  var tasks = [];
  for (var i = 0; i < engineIds.length; i++) {
    var id = engineIds[i];
    var built = buildEngineRequest(id, text, from, to, prefs, secrets);
    if (!built) continue;
    if (built.unconfigured) {
      runany.patchUI(id, makeErrorResult(id, built.unconfigured, true));
      continue;
    }
    tasks.push((async function (eid, req) {
      try {
        var result = await fetchEngineOnce(eid, req, text);
        runany.patchUI(eid, result);
      } catch (e) {
        runany.patchUI(eid, makeErrorResult(eid, "请求失败：" + errorText(e), true));
      }
    })(id, built));
  }
  if (tasks.length) await Promise.all(tasks);
}

async function renderTranslate(text, from, to) {
  var q = str(text).trim();
  var prefs = loadPrefs();
  var activeEngines = q ? getEnabledEngines(prefs) : [];
  runany.showUI(buildTranslateCard(q, from || "auto", to || "zh-CN", prefs, activeEngines));
  if (!q || !activeEngines.length) return;
  var secrets = loadSecrets();
  await runEngines(activeEngines, q, from || "auto", to || "zh-CN", prefs, secrets);
}

// ---------------------------------------------------------------------------
// 设置页 / 引擎配置页 / 自定义 AI 配置页
// ---------------------------------------------------------------------------

function buildSettingsHeader() {
  return uiRow([
    uiButton({ label: "← 返回翻译", variant: "default", action: "apply_and_back", flex: false }),
    uiSpacer(1),
    uiText("引擎设置", { size: 12, weight: "semibold", flex: true })
  ], { gap: 6, align: "center" });
}

function buildSettingsDoc(ctx, opts) {
  var prefs = loadPrefs();
  var rev = freshRev();
  var confirm = opts && opts.confirm ? opts.confirm : "";
  var blocks = [];

  if (confirm === "reset") {
    blocks.push({
      type: "box",
      tone: "danger",
      title: "恢复默认设置？",
      gap: 6,
      children: [
        uiText("将重置内置引擎开关与显示顺序（自定义 AI 引擎与密钥保留）。", { tone: "muted", size: 11.5 }),
        uiRow([
          uiButton({ label: "恢复默认", variant: "destructive", action: "reset_do", flex: false }),
          uiButton({ label: "取消", variant: "default", action: "reset_cancel", flex: false })
        ], { gap: 6, align: "center" })
      ]
    });
  }

  blocks.push(uiRow([
    uiText("默认目标语言", { size: 12, weight: "medium" }),
    uiSpacer(1),
    {
      type: "select",
      id: "cfg_default_target_" + rev,
      value: prefs.defaultTarget,
      options: DEFAULT_TARGET_OPTIONS,
      variant: "compact",
      width: 190,
      flex: false,
      onChange: "set_default_target"
    }
  ], { gap: 6, align: "center" }));

  blocks.push(uiDivider());
  blocks.push(uiText("点击开关启用/停用，使用箭头调整显示顺序，点击齿轮配置引擎参数。", { tone: "muted", size: 11 }));

  var engineRows = [];
  for (var i = 0; i < prefs.order.length; i++) {
    var id = prefs.order[i];
    var meta = getEngineMeta(id, prefs);
    if (!meta) continue;
    var isOn = !!prefs.enabled[id];
    var rowChildren = [
      {
        type: "toggle",
        id: "tg_" + id + "_" + rev,
        label: meta.name,
        description: meta.tag,
        value: isOn,
        onChange: "toggle_engine:" + id,
        flex: true
      },
      uiButton({
        icon: "↑",
        variant: "ghost",
        tooltip: "上移 " + meta.name,
        action: "move_engine_up:" + id,
        disabled: i === 0,
        flex: false
      }),
      uiButton({
        icon: "↓",
        variant: "ghost",
        tooltip: "下移 " + meta.name,
        action: "move_engine_down:" + id,
        disabled: i === prefs.order.length - 1,
        flex: false
      })
    ];
    if (meta.configurable) {
      rowChildren.push(uiButton({
        icon: "settings",
        variant: "ghost",
        tooltip: "配置 " + meta.name,
        action: "open_engine_config:" + id,
        flex: false
      }));
    } else {
      // 占位保持右侧四列（开关/上移/下移/配置）在所有引擎行里对齐；
      // 否则没有配置按钮的引擎行开关和箭头会右移 28px。
      rowChildren.push(uiText("", { width: 28, flex: false }));
    }
    engineRows.push(uiRow(rowChildren, { gap: 2, align: "center" }));
  }
  blocks.push(uiCol(engineRows, { gap: 2 }));

  blocks.push(uiDivider());
  blocks.push(uiRow([
    uiButton({ label: "恢复默认", variant: "default", action: "reset_confirm", flex: false }),
    uiButton({ label: "添加 AI", icon: "plus", variant: "default", action: "open_add_ai", flex: false }),
    uiSpacer(1),
    uiButton({ label: "应用并返回", variant: "primary", action: "apply_and_back", flex: false })
  ], { gap: 6, align: "center" }));

  var doc = baseCardDoc();
  doc.state = {
    view: "settings",
    query: ctx && ctx.query ? ctx.query : "",
    from: ctx && ctx.from ? ctx.from : "auto",
    to: ctx && ctx.to ? ctx.to : "auto",
    confirm: confirm
  };
  doc.header = buildSettingsHeader();
  doc.blocks = blocks;
  return doc;
}

function buildConfigHeader(title, backLabel, backAction) {
  return uiRow([
    uiButton({ label: backLabel, variant: "default", action: backAction, flex: false }),
    uiSpacer(1),
    uiText(title, { size: 12.5, weight: "semibold", flex: true })
  ], { gap: 6, align: "center" });
}

function buildEngineConfigDoc(engineId, ctx) {
  var prefs = loadPrefs();
  var meta = getEngineMeta(engineId, prefs);
  if (!meta || !meta.configurable) return null;
  if (meta.isCustomAi) return buildAiConfigDoc(engineId, ctx, "");
  var secrets = loadSecrets();
  var fields = [];

  if (engineId === "deepl") {
    fields.push(uiText("DeepL 官方 API 参数，留空接口地址时自动识别 Free（:fx）或 Pro。", { tone: "muted", size: 11 }));
    fields.push({
      type: "input",
      id: "inp_deepl_key",
      label: "DeepL Auth Key（仅存本机）",
      value: secrets.deeplKey,
      placeholder: "填写 DeepL Auth Key（Free 以 :fx 结尾）"
    });
    fields.push({
      type: "input",
      id: "inp_deepl_url",
      label: "接口地址",
      value: prefs.deeplUrl,
      placeholder: "接口地址（留空自动识别官方 Free / Pro）"
    });
  } else if (engineId === "deeplx") {
    fields.push(uiText("填写自建或第三方 DeepLX 服务地址，Token 无鉴权时可留空。", { tone: "muted", size: 11 }));
    fields.push({
      type: "input",
      id: "inp_deeplx_url",
      label: "DeepLX 地址",
      value: prefs.deeplxUrl,
      placeholder: "例如 http://127.0.0.1:1188/translate"
    });
    fields.push({
      type: "input",
      id: "inp_deeplx_token",
      label: "Bearer Token（仅存本机）",
      value: secrets.deeplxToken,
      placeholder: "Bearer Token（无鉴权可留空）"
    });
  } else if (engineId === "bilibili") {
    fields.push(uiText("默认使用官方免费公网 Index-Translate 端点，也可自定义兼容 OpenAI 的地址。", { tone: "muted", size: 11 }));
    fields.push({
      type: "select",
      id: "sel_bili_model",
      label: "模型",
      value: prefs.bilibiliModel,
      options: BILI_MODEL_OPTIONS
    });
    fields.push({
      type: "input",
      id: "inp_bili_url",
      label: "接口地址",
      value: prefs.bilibiliUrl,
      placeholder: "留空使用官方免费公网端点"
    });
    fields.push({
      type: "input",
      id: "inp_bili_key",
      label: "API Key（仅存本机）",
      value: secrets.bilibiliKey,
      placeholder: "API Key（官方公网端点免 Key 可留空）"
    });
  } else if (engineId === "microsoft") {
    fields.push(uiText("留空密钥时使用 Edge 免费直连；填入 Azure Key 可切换为官方 API。", { tone: "muted", size: 11 }));
    fields.push({
      type: "input",
      id: "inp_ms_key",
      label: "Azure Key（仅存本机）",
      value: secrets.microsoftKey,
      placeholder: "留空使用 Edge 免费直连，或填写 Azure Key"
    });
    fields.push({
      type: "input",
      id: "inp_ms_region",
      label: "Azure 区域",
      value: prefs.microsoftRegion,
      placeholder: "Azure 区域（如 eastasia，可选）"
    });
  } else {
    fields.push(uiText("该引擎无需配置。", { tone: "muted", size: 11.5 }));
  }

  var title = meta.name + " 参数配置";
  var doc = baseCardDoc();
  doc.state = {
    view: "engine_config",
    engineId: engineId,
    query: ctx && ctx.query ? ctx.query : "",
    from: ctx && ctx.from ? ctx.from : "auto",
    to: ctx && ctx.to ? ctx.to : "auto"
  };
  doc.header = buildConfigHeader(title, "← 返回设置", "back_settings");
  doc.blocks = [
    uiCol(fields, { gap: 8 }),
    uiDivider(),
    uiRow([
      uiText("密钥仅存本机，不进入菜单文件", { tone: "muted", size: 10.5 }),
      uiSpacer(1),
      uiButton({ label: "保存配置", variant: "primary", action: "save_engine_config:" + engineId, flex: false })
    ], { gap: 6, align: "center" })
  ];
  return doc;
}

function buildAiConfigDoc(aiId, ctx, confirmDelete) {
  var prefs = loadPrefs();
  var secrets = loadSecrets();
  var existing = aiId ? getEngineMeta(aiId, prefs) : null;
  var cur = existing && existing.isCustomAi && existing.custom
    ? existing.custom
    : { id: "", name: "", baseUrl: "", model: "", prompt: "" };
  var curKey = aiId && secrets.aiKeys && secrets.aiKeys[aiId] ? secrets.aiKeys[aiId] : "";
  var title = aiId ? cur.name + " 参数配置" : "添加 OpenAI 兼容引擎";
  var blocks = [];

  if (aiId && confirmDelete === aiId) {
    blocks.push({
      type: "box",
      tone: "danger",
      title: "删除此 AI 引擎？",
      gap: 6,
      children: [
        uiText("将移除「" + cur.name + "」及其本机保存的 API Key。", { tone: "muted", size: 11.5 }),
        uiRow([
          uiButton({ label: "删除", variant: "destructive", action: "delete_ai_do:" + aiId, flex: false }),
          uiButton({ label: "取消", variant: "default", action: "delete_ai_cancel:" + aiId, flex: false })
        ], { gap: 6, align: "center" })
      ]
    });
  }

  blocks.push(uiCol([
    uiText("支持 DeepSeek、OpenAI、Gemini 兼容接口及本地 Ollama / LM Studio。", { tone: "muted", size: 11 }),
    {
      type: "input",
      id: "inp_ai_name",
      label: "显示名称",
      value: cur.name,
      placeholder: "显示名称（如 DeepSeek、GPT-4o mini、本地 Ollama）"
    },
    {
      type: "input",
      id: "inp_ai_url",
      label: "API 地址",
      value: cur.baseUrl,
      placeholder: "API 地址（如 https://api.deepseek.com/v1）"
    },
    {
      type: "input",
      id: "inp_ai_model",
      label: "模型名称",
      value: cur.model,
      placeholder: "模型名称（如 deepseek-chat、qwen2.5:7b）"
    },
    {
      type: "input",
      id: "inp_ai_key",
      label: "API Key（仅存本机）",
      value: curKey,
      placeholder: "API Key（本地无鉴权模型可留空）"
    },
    {
      type: "input",
      id: "inp_ai_prompt",
      label: "系统提示词（可选）",
      value: cur.prompt,
      placeholder: "自定义系统提示词（可选，支持 {targetLang}，留空使用默认翻译提示词）"
    }
  ], { gap: 8 }));

  var footerChildren = [];
  if (aiId) {
    footerChildren.push(uiButton({
      label: "删除",
      variant: "destructive",
      action: "delete_ai_confirm:" + aiId,
      flex: false
    }));
  } else {
    footerChildren.push(uiText("密钥仅存本机", { tone: "muted", size: 10.5 }));
  }
  footerChildren.push(uiSpacer(1));
  footerChildren.push(uiButton({
    label: "保存配置",
    variant: "primary",
    action: "save_ai_config:" + (aiId || ""),
    flex: false
  }));
  blocks.push(uiDivider());
  blocks.push(uiRow(footerChildren, { gap: 6, align: "center" }));

  var doc = baseCardDoc();
  doc.state = {
    view: "ai_config",
    aiId: aiId || "",
    confirmDelete: confirmDelete || "",
    query: ctx && ctx.query ? ctx.query : "",
    from: ctx && ctx.from ? ctx.from : "auto",
    to: ctx && ctx.to ? ctx.to : "auto"
  };
  doc.header = buildConfigHeader(title, "← 返回列表", "back_settings");
  doc.blocks = blocks;
  return doc;
}

// ---------------------------------------------------------------------------
// 事件处理
// ---------------------------------------------------------------------------

function extractValueByPrefix(vals, prefix) {
  var keys = Object.keys(vals || {});
  for (var i = 0; i < keys.length; i++) {
    if (keys[i].indexOf(prefix) === 0) return str(vals[keys[i]]);
  }
  return "";
}

function ctxFrom(state, vals) {
  state = state || {};
  vals = vals || {};
  var query = typeof vals.query === "string" ? vals.query : str(state.query || "");
  var from = extractValueByPrefix(vals, "from_lang_") || str(state.from || "auto");
  var to = extractValueByPrefix(vals, "to_lang_") || str(state.to || "auto");
  return { query: query, from: from, to: to };
}

function showSettings(ctx, confirm) {
  runany.showUI(buildSettingsDoc(ctx, { confirm: confirm || "" }));
}

function actionArg(action, prefix) {
  return action.indexOf(prefix) === 0 ? action.slice(prefix.length) : "";
}

async function backToTranslate(ctx) {
  var q = str(ctx && ctx.query).trim();
  var from = ctx && ctx.from ? ctx.from : "auto";
  var prefs = loadPrefs();
  var keepTo = ctx && ctx.to ? str(ctx.to) : "";
  var to = keepTo && keepTo !== "auto" ? keepTo : initialTargetFor(q, prefs);
  await renderTranslate(q, from, to);
}

async function handleEvent(ev) {
  var state = ev.state && typeof ev.state === "object" ? ev.state : {};
  var vals = ev.values && typeof ev.values === "object" ? ev.values : {};
  var action = str(ev.action);
  var ctx = ctxFrom(state, vals);
  var prefs = loadPrefs();
  var secrets = loadSecrets();

  if (!action) return;

  if (action === "clear_query") {
    await renderTranslate("", ctx.from || "auto", ctx.to || "zh-CN");
    return;
  }

  if (action === "open_settings") {
    showSettings(ctx, "");
    return;
  }

  if (action === "apply_and_back") {
    await backToTranslate(ctx);
    return;
  }

  if (action === "back_settings") {
    showSettings(ctx, "");
    return;
  }

  if (action === "set_default_target") {
    var nextTarget = extractValueByPrefix(vals, "cfg_default_target_") || "auto";
    prefs.defaultTarget = nextTarget;
    savePrefs(prefs);
    ctx.to = initialTargetFor(ctx.query, prefs);
    showSettings(ctx, "");
    runany.notify("默认目标语言已更新", { tone: "success" });
    return;
  }

  if (action.indexOf("toggle_engine:") === 0) {
    var tid = actionArg(action, "toggle_engine:");
    var tMeta = getEngineMeta(tid, prefs);
    if (tMeta) {
      prefs.enabled[tid] = !prefs.enabled[tid];
      savePrefs(prefs);
      showSettings(ctx, "");
      runany.notify(tMeta.name + (prefs.enabled[tid] ? " 已启用" : " 已停用"), { tone: "success" });
    }
    return;
  }

  if (action.indexOf("move_engine_up:") === 0 || action.indexOf("move_engine_down:") === 0) {
    var up = action.indexOf("move_engine_up:") === 0;
    var mid = actionArg(action, up ? "move_engine_up:" : "move_engine_down:");
    var index = prefs.order.indexOf(mid);
    var swapWith = up ? index - 1 : index + 1;
    if (index >= 0 && swapWith >= 0 && swapWith < prefs.order.length) {
      var tmp = prefs.order[index];
      prefs.order[index] = prefs.order[swapWith];
      prefs.order[swapWith] = tmp;
      savePrefs(prefs);
      showSettings(ctx, "");
    }
    return;
  }

  if (action.indexOf("open_engine_config:") === 0) {
    var cfgId = actionArg(action, "open_engine_config:");
    var cfgDoc = buildEngineConfigDoc(cfgId, ctx);
    if (cfgDoc) runany.showUI(cfgDoc);
    else showSettings(ctx, "");
    return;
  }

  if (action === "open_add_ai") {
    if (prefs.customEngines.length >= MAX_CUSTOM_AI_ENGINES) {
      runany.notify("最多支持添加 " + MAX_CUSTOM_AI_ENGINES + " 个自定义 AI 引擎", { tone: "danger" });
      return;
    }
    runany.showUI(buildAiConfigDoc("", ctx, ""));
    return;
  }

  if (action.indexOf("save_engine_config:") === 0) {
    var sid = actionArg(action, "save_engine_config:") || str(state.engineId);
    var sMeta = ENGINES[sid];
    if (hasOwn(vals, "inp_deepl_url")) prefs.deeplUrl = str(vals.inp_deepl_url).trim();
    if (hasOwn(vals, "inp_deeplx_url")) prefs.deeplxUrl = str(vals.inp_deeplx_url).trim();
    if (hasOwn(vals, "sel_bili_model") && vals.sel_bili_model) {
      prefs.bilibiliModel = str(vals.sel_bili_model).trim();
    }
    if (hasOwn(vals, "inp_bili_url")) prefs.bilibiliUrl = str(vals.inp_bili_url).trim();
    if (hasOwn(vals, "inp_ms_region")) prefs.microsoftRegion = str(vals.inp_ms_region).trim();
    if (hasOwn(vals, "inp_deepl_key")) secrets.deeplKey = str(vals.inp_deepl_key).trim();
    if (hasOwn(vals, "inp_deeplx_token")) secrets.deeplxToken = str(vals.inp_deeplx_token).trim();
    if (hasOwn(vals, "inp_bili_key")) secrets.bilibiliKey = str(vals.inp_bili_key).trim();
    if (hasOwn(vals, "inp_ms_key")) secrets.microsoftKey = str(vals.inp_ms_key).trim();
    savePrefs(prefs);
    saveSecrets(secrets);
    showSettings(ctx, "");
    runany.notify((sMeta ? sMeta.name : "引擎") + " 配置已保存", { tone: "success" });
    return;
  }

  if (action.indexOf("save_ai_config:") === 0) {
    var editId = actionArg(action, "save_ai_config:").trim();
    var aiName = str(vals.inp_ai_name).trim();
    var aiUrl = str(vals.inp_ai_url).trim();
    var aiModel = str(vals.inp_ai_model).trim();
    var aiKey = str(vals.inp_ai_key).trim();
    var aiPrompt = str(vals.inp_ai_prompt).trim();
    if (!aiName) {
      runany.notify("请填写显示名称", { tone: "danger" });
      return;
    }
    if (!/^https?:\/\//i.test(aiUrl)) {
      runany.notify("API 地址需以 http:// 或 https:// 开头", { tone: "danger" });
      return;
    }
    if (!aiModel) {
      runany.notify("请填写模型名称", { tone: "danger" });
      return;
    }
    var targetId = editId;
    if (!targetId) {
      if (prefs.customEngines.length >= MAX_CUSTOM_AI_ENGINES) {
        runany.notify("最多支持添加 " + MAX_CUSTOM_AI_ENGINES + " 个自定义 AI 引擎", { tone: "danger" });
        return;
      }
      var used = {};
      for (var uiIdx = 0; uiIdx < prefs.customEngines.length; uiIdx++) {
        used[prefs.customEngines[uiIdx].id] = true;
      }
      var seq = 1;
      while (used["ai_" + seq]) seq++;
      targetId = "ai_" + seq;
      prefs.customEngines.push({
        id: targetId,
        name: aiName,
        baseUrl: aiUrl,
        model: aiModel,
        prompt: aiPrompt
      });
      prefs.enabled[targetId] = true;
      prefs.order.push(targetId);
    } else {
      var found = false;
      for (var ej = 0; ej < prefs.customEngines.length; ej++) {
        if (prefs.customEngines[ej].id === targetId) {
          prefs.customEngines[ej] = {
            id: targetId,
            name: aiName,
            baseUrl: aiUrl,
            model: aiModel,
            prompt: aiPrompt
          };
          found = true;
          break;
        }
      }
      if (!found) {
        runany.notify("未找到该 AI 引擎", { tone: "danger" });
        return;
      }
    }
    if (!secrets.aiKeys || typeof secrets.aiKeys !== "object") secrets.aiKeys = {};
    if (aiKey) secrets.aiKeys[targetId] = aiKey;
    else delete secrets.aiKeys[targetId];
    savePrefs(prefs);
    saveSecrets(secrets);
    showSettings(ctx, "");
    runany.notify(aiName + " 配置已保存", { tone: "success" });
    return;
  }

  if (action.indexOf("delete_ai_confirm:") === 0) {
    var delConfirmId = actionArg(action, "delete_ai_confirm:");
    if (!getEngineMeta(delConfirmId, prefs)) {
      showSettings(ctx, "");
      return;
    }
    runany.showUI(buildAiConfigDoc(delConfirmId, ctx, delConfirmId));
    return;
  }

  if (action.indexOf("delete_ai_cancel:") === 0) {
    var delCancelId = actionArg(action, "delete_ai_cancel:");
    runany.showUI(buildAiConfigDoc(delCancelId, ctx, ""));
    return;
  }

  if (action.indexOf("delete_ai_do:") === 0) {
    var delId = actionArg(action, "delete_ai_do:").trim();
    prefs.customEngines = prefs.customEngines.filter(function (c) { return c.id !== delId; });
    prefs.order = prefs.order.filter(function (x) { return x !== delId; });
    delete prefs.enabled[delId];
    if (secrets.aiKeys) delete secrets.aiKeys[delId];
    savePrefs(prefs);
    saveSecrets(secrets);
    showSettings(ctx, "");
    runany.notify("已删除 AI 引擎", { tone: "success" });
    return;
  }

  if (action === "reset_confirm") {
    showSettings(ctx, "reset");
    return;
  }

  if (action === "reset_cancel") {
    showSettings(ctx, "");
    return;
  }

  if (action === "reset_do") {
    var keptEnabled = Object.assign({}, DEFAULT_PREFS.enabled);
    for (var ke = 0; ke < prefs.customEngines.length; ke++) {
      var kcid = prefs.customEngines[ke].id;
      keptEnabled[kcid] = !!prefs.enabled[kcid];
    }
    prefs.order = DEFAULT_ORDER.concat(prefs.customEngines.map(function (c) { return c.id; }));
    prefs.enabled = keptEnabled;
    prefs.defaultTarget = DEFAULT_PREFS.defaultTarget;
    prefs.bilibiliModel = DEFAULT_PREFS.bilibiliModel;
    prefs.bilibiliUrl = DEFAULT_PREFS.bilibiliUrl;
    prefs.deeplUrl = DEFAULT_PREFS.deeplUrl;
    prefs.deeplxUrl = DEFAULT_PREFS.deeplxUrl;
    prefs.microsoftRegion = DEFAULT_PREFS.microsoftRegion;
    savePrefs(prefs);
    showSettings(ctx, "");
    runany.notify("已恢复默认内置引擎与顺序", { tone: "success" });
    return;
  }

  if (action === "retranslate" || action === "retranslate_submit") {
    var q = str(ctx.query).trim();
    if (!q) return;
    var from = ctx.from || "auto";
    var prefTo = ctx.to || "auto";
    var isSubmit = action === "retranslate_submit";
    var finalTo = resolveTargetLang(q, from, prefTo, isSubmit);
    await renderTranslate(q, from, finalTo);
    return;
  }

  if (action.indexOf("retry:") === 0) {
    var eng = actionArg(action, "retry:");
    if (!getEngineMeta(eng, prefs)) return;
    var rq = str(ctx.query).trim();
    if (!rq) return;
    runany.patchUI(eng, {
      status: "loading",
      children: [uiText("重试中…", { tone: "muted", size: 12 })]
    });
    await runEngines([eng], rq, ctx.from || "auto", ctx.to || "zh-CN", prefs, secrets);
    return;
  }
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

var ev = runany.ui && runany.ui.event ? runany.ui.event : null;
if (!ev) {
  ensureDefaultWindowState();
  var source = str(runany.input && runany.input.text).trim();
  var initPrefs = loadPrefs();
  var initFrom = "auto";
  var initTo = initialTargetFor(source, initPrefs);
  await renderTranslate(source, initFrom, initTo);
} else {
  await handleEvent(ev);
}