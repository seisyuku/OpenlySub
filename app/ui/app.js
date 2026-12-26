function keyLabel(value) {
  const aliases = {
    cmdorctrl: "Ctrl", commandorcontrol: "Ctrl", cmdorcontrol: "Ctrl", commandorctrl: "Ctrl",
    control: "Ctrl", ctrl: "Ctrl", shift: "Shift", alt: "Alt", option: "Alt",
    super: "Win", meta: "Win", win: "Win", cmd: "Win", command: "Win"
  };
  return String(value || "").split("+").map(token => {
    const key = token.trim();
    return aliases[key.toLowerCase()] || (key.length === 1 ? key.toUpperCase() : key);
  }).join(" + ");
}

function uiCopy() {
  return ({
    "zh-hant": { help: "說明", close: "關閉", license: "授權與著作權" },
    "zh-hans": { help: "帮助", close: "关闭", license: "许可与版权" },
    ja: { help: "ヘルプ", close: "閉じる", license: "ライセンスと著作権" }
  })[snap?.settings.ui_lang] || { help: "Help", close: "Close", license: "Licenses and copyright" };
}

// Keep the live notes in the page so mode changes update the next help view.
function attachHelp(root) {
  const groups = new Map();
  for (const note of root.querySelectorAll("[data-explanation]")) {
    const title = document.getElementById(note.dataset.explanation) ||
      note.closest(".body, .card")?.querySelector("h3, summary");
    if (!title) { note.hidden = false; continue; }
    if (!groups.has(title)) groups.set(title, []);
    groups.get(title).push(note);
  }
  for (const [title, notes] of groups) {
    const name = title.textContent.trim();
    const button = document.createElement("button");
    button.type = "button";
    button.className = "help-trigger";
    button.setAttribute("aria-haspopup", "dialog");
    button.setAttribute("aria-label", name + " · " + uiCopy().help);
    button.textContent = "?";
    button.onclick = event => {
      event.preventDefault();
      event.stopPropagation();
      const dialog = document.getElementById("help-dialog");
      dialog.querySelector("h2").textContent = name;
      dialog.querySelector("button").textContent = uiCopy().close;
      dialog.querySelector("#help-content").replaceChildren(...notes.map(note => {
        const line = document.createElement("p");
        line.textContent = note.innerText || note.textContent;
        if (note.querySelector("br")) line.textContent = Array.from(note.childNodes,
          node => node.nodeName === "BR" ? "\n" : node.textContent).join("");
        if (note.hasAttribute("data-collapsible")) {
          const details = document.createElement("details");
          if (note.hasAttribute("data-scenes")) details.className = "scene-guide";
          const summary = document.createElement("summary");
          summary.textContent = note.dataset.heading;
          details.append(summary, line);
          return details;
        }
        if (note.dataset.heading) {
          const heading = document.createElement("strong");
          heading.textContent = note.dataset.heading;
          line.prepend(heading);
        }
        return line;
      }));
      dialog.showModal();
      dialog.scrollTop = 0;
    };
    title.append(button);
  }
}


const rawInvoke = window.__TAURI__.core.invoke;
/** To the log file (shown on the About page): a toast is gone before it can be copied, and some callers ignore a failure. */
const logError = (msg) => rawInvoke("ui_error", { msg: String(msg) }).catch(() => {});
/** Every failed command is logged with its name and the untranslated error. */
const invoke = (cmd, args) => rawInvoke(cmd, args).catch((e) => { logError(`${cmd}: ${e}`); throw e; });
window.addEventListener("error", (e) => logError(`settings page: ${e.message} (${e.filename}:${e.lineno})`));
window.addEventListener("unhandledrejection", (e) => logError(`settings page: ${e.reason}`));
const { listen } = window.__TAURI__.event;
const { save: saveDialog, open: openDialog } = window.__TAURI__.dialog;

let snap, page, progress = {}, benchMsg = "", hist = [], termsLang, agreed = false;
let activeDownload = null;
let historyReview = null;
let historySession = 0, historyRevision = 0;
let refreshId = 0;
let reviewPlayback = null;
let updateInfo = null, updateChecked = false;
/** "" until the installer download starts, then "downloading", and "ready" or "failed". */
let updateState = "";
let updateProgress = null;
/** [id, label] pairs for the "app audio" source; filled by refresh(). */
let apps = [];
const busy = new Set();
const $ = (s) => document.querySelector(s);
const t = (k) => (I18N[snap?.settings.ui_lang] || I18N.en)[k] || k;
const tierLabel = value => t("tier_" + String(value).toLowerCase());
const esc = (s) => String(s ?? "").replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);
/** Backend errors may be codes such as E_MACOS_PERMISSION or E_MACOS_AUDIO|detail; localize known codes and keep unknown ones verbatim. */
function errText(e) {
  if (String(e).startsWith("Cannot read settings.json")) return t("err_config_read");
  if (String(e).startsWith("hotkey ")) return t("err_key_unavailable");
  if (e === "Settings busy") return t("err_settings_busy");
  if (e === "Settings changed. Reload and try again.") return t("err_change_retry");
  const m = /^E_([A-Z0-9_]+)(?:\|([\s\S]*))?$/.exec(String(e ?? ""));
  if (!m) return String(e);
  const key = "err_" + m[1].toLowerCase();
  const msg = t(key);
  if (msg === key) return String(e);
  return m[2] ? `${msg} (${m[2]})` : msg;
}
const gb = (b) => (b < 1e8 ? (b / 1e6).toFixed(1) + " MB" : (b / 1e9).toFixed(2) + " GB");
const model = (id) => snap.registry.models.find((m) => m.id === id);

const get = (o, path) => path.split(".").reduce((a, k) => a?.[k], o);
function set(o, path, v) {
  const ks = path.split(".");
  const last = ks.pop();
  ks.reduce((a, k) => (a[k] ??= {}), o)[last] = v;
}

function toast(msg, kind = "ok") {
  const el = document.createElement("div");
  el.className = `toast ${kind}`;
  el.textContent = msg;
  $("#toasts").append(el);
  setTimeout(() => el.remove(), kind === "error" ? 7000 : 1800);
}

async function refresh() {
  // A live appearance drag may not have reached settings.json yet; save it first so the snapshot
  // below does not revert the controls (for example when a hotkey starts translation mid-drag).
  await settleAppearance();
  const id = ++refreshId;
  const edit = editId;
  const next = await invoke("snapshot");
  if (id !== refreshId) return;
  if (edit !== editId) return refresh();
  if (next.settings_revision < snap?.settings_revision) return;
  if (next.session_id < historySession) return;
  snap = next;
  $("#book")?.syncCorrection?.();
  resetHistory(snap.session_id);
  snap.settings.overlay = overlayConfig(snap.settings.overlay);
  if (!snap.settings.ui_lang) {
    snap.settings.ui_lang = detectUiLang(navigator.languages);
    // A failed save must not keep the first screen blank; the detected language still applies this session.
    try { await saveSettings(); }
    catch (e) { toast(errText(e), "error"); }
  }
  // Listed only while the app source is chosen: on macOS the list asks for the Screen Recording permission.
  if (snap.settings.source.kind === "app") {
    const beforeList = editId;
    const list = await invoke("audio_apps").catch((e) => (toast(errText(e), "error"), []));
    if (id !== refreshId) return;
    if (beforeList !== editId) return refresh();
    apps = list;
  }
  // Also after a settings save, so turning automatic download on fetches a pending update right away.
  if (id !== refreshId) return;
  if (snap.terms_accepted) checkUpdate().then(downloadUpdate);
  render();
}

/** Checks GitHub once per app session; offline or API errors stay quiet. */
async function checkUpdate() {
  if (updateChecked || !snap.updates_enabled) return;
  updateChecked = true;
  try {
    const u = await invoke("check_update");
    if (u) { updateInfo = u; showUpdateBanner(); }
  } catch { /* offline / API error: stay quiet */ }
}

/**
 * Downloads the installer: in the background when the setting is on, or `manual`ly from the banner's
 * button, which is also the retry after a failure.
 */
async function downloadUpdate(manual = false) {
  if (!updateInfo?.downloadable || updateState === "downloading" || updateState === "ready") return;
  if (!manual && (!snap.settings.auto_update || updateState)) return;
  updateState = "downloading";
  updateProgress = null;
  showUpdateBanner();
  try { await invoke("download_update"); updateState = "ready"; }
  catch (e) { updateState = "failed"; if (manual) toast(errText(e), "error"); }
  showUpdateBanner();
}

async function persist() {
  try { await saveSettings(); toast(t("saved")); }
  catch (e) { toast(errText(e), "error"); }
  await refresh();
}

// --- small builders ---
function opts(pairs, cur) {
  return pairs.map(([v, l]) => `<option value="${esc(v)}" ${String(v) === String(cur ?? "") ? "selected" : ""}>${esc(l)}</option>`).join("");
}
const langOpts = (cur, extra = [], langs = LANGS) => opts([...extra, ...Object.entries(langs)], cur);
function field(label, path, kind = "text", extra = "") {
  const v = get(snap.settings, path);
  if (kind === "check") return `<label class="chk"><input type="checkbox" data-k="${path}" data-t="check" ${v ? "checked" : ""}> ${esc(label)}</label>`;
  return `<label class="f"><span>${esc(label)}</span><input type="${kind}" data-k="${path}" data-t="${kind}" value="${esc(path === "hotkey" ? keyLabel(v) : v)}" ${extra}></label>`;
}
function select(label, path, options, type = "str", disabled = false) {
  return `<label class="f"><span>${esc(label)}</span><select data-k="${path}" data-t="${type}" ${disabled ? "disabled" : ""}>${options}</select></label>`;
}
/** A slider whose value is shown next to it. `fmt` picks the readout: "pct" (0-1 -> %), "px", or plain. */
function rangeField(label, path, min, max, step, fmt = "") {
  const v = get(snap.settings, path);
  const id = `ov-${path.replace(/\W/g, "-")}`;
  const shown = esc(fmtValue(fmt, v));
  return `<label class="f"><span>${esc(label)}</span><span class="ctl"><input id="${id}" type="range" data-k="${path}" data-t="range" data-live="1" data-fmt="${fmt}" min="${min}" max="${max}" step="${step}" value="${esc(v)}" aria-valuetext="${shown}"><output for="${id}" aria-hidden="true">${shown}</output></span></label>`;
}
/** A color picker with the hex value next to it. */
function colorField(label, path) {
  const v = get(snap.settings, path);
  const id = `ov-${path.replace(/\W/g, "-")}`;
  return `<label class="f"><span>${esc(label)}</span><span class="ctl"><input id="${id}" type="color" data-k="${path}" data-t="color" data-live="1" value="${esc(v)}"><code>${esc(v)}</code></span></label>`;
}
function fmtValue(fmt, v) {
  if (fmt === "pct") return `${Math.round(v * 100)}%`;
  if (fmt === "px") return `${v}px`;
  return String(v);
}
/** Every action button goes through here so it shows a spinner and is disabled while its action runs. */
function btn(act, label, { cls = "", disabled = false, id = "" } = {}) {
  const key = id ? `${act}:${id}` : act;
  const b = busy.has(key);
  return `<button data-act="${act}" ${id ? `data-id="${esc(id)}"` : ""} class="${cls}${b ? " busy" : ""}" ${disabled || b ? "disabled" : ""}>${esc(label)}</button>`;
}
const card = (title, body, extra = "") => `<div class="card" ${extra}>${title ? `<h3>${esc(title)}</h3>` : ""}${body}</div>`;

// --- setup state ---
function setupState() {
  const sel = snap.settings.selection;
  if (sel && snap.registry && Object.entries(sel).some(([kind,id]) => model(id)?.kind !== kind)) {
    return { sel: null, downloadable: [], ready: false };
  }
  const fire = sel?.vad === "firered-stream-vad";
  const required = sel ? [fire ? "silero-vad-v6.2.0" : sel.vad, sel.asr, sel.translator] : [];
  const missing = required.filter((id) => !snap.downloaded.includes(id));
  const downloadable = [...missing];
  if (fire && !snap.downloaded.includes(sel.vad)) downloadable.push(sel.vad);
  if (sel && snap.settings.session?.review_noise_filter && model("yamnet") && !snap.downloaded.includes("yamnet")) {
    downloadable.push("yamnet");
  }
  return { sel, downloadable, ready: !!sel && missing.length === 0 };
}

// --- pages ---
function termsView() {
  return `<div class="terms">
    <h1>OpenlySub <span class="badge">Built with PLaMo</span></h1>
    <h2>${t("terms_title")}</h2>
    <p>${t("terms_intro")}</p>
    <p class="muted">${t("about_plamo_license")}</p>
    <div class="seg">${btn("terms-en", "English", { cls: termsLang === "en" ? "on" : "" })}${btn("terms-ja", "日本語", { cls: termsLang === "ja" ? "on" : "" })}</div>
    <pre class="license" id="terms"></pre>
    <label class="chk"><input type="checkbox" id="agree" ${agreed ? "checked" : ""}> ${t("terms_agree")}</label>
    ${btn("accept", t("accept"), { cls: "primary big", disabled: !agreed })}
  </div>`;
}

/** In-flight progress markup. Download events patch it in place instead of re-rendering. */
const progressView = (p) =>
  `<progress data-prog="${esc(p.id)}" max="${p.total}" value="${p.done}"></progress><span class="muted" data-pct="${esc(p.id)}">${Math.floor((100 * p.done) / p.total)}%</span>`;

/**
 * "Runs on" selector for one model kind. The value is persisted by the generic change handler
 * through data-k, so a device change is saved like any other setting. VAD has no GPU path upstream
 * (whisper.cpp hard-forces GPU VAD off), so its control is CPU-only and deliberately has no data-k:
 * there is nothing to store or send.
 */
function deviceRow(kind, key) {
  const note = t("run_cpu_only");
  if (kind === "vad") {
    return `<label class="f" title="${esc(note)}"><span>${t("run_on")}</span><select disabled aria-label="${esc(`${t("run_on")}: ${note}`)}"><option>${t("run_cpu")}</option></select></label>`;
  }
  // snap.gpu_build is false for a source build without a GPU backend; offering GPU there would only fail.
  const pairs = [["auto", t("run_auto")], ...(snap.gpu_build ? [["gpu", t("run_gpu")]] : []), ["cpu", t("run_cpu")]];
  return select(t("run_on"), `${key}_device`, opts(pairs, get(snap.settings, `${key}_device`)));
}

function modelRow(kind, key) {
  const s = snap.settings.selection;
  const list = snap.registry.models.filter((m) => m.kind === kind);
  const cur = model(s[key]);
  if (!cur || cur.kind !== kind) return "";
  const options = opts(list.map((m) => [m.id, `${m.label} · ${gb(m.size)}${snap.downloaded.includes(m.id) ? " ✓" : ""}`]), s[key]);
  const have = snap.downloaded.includes(cur.id);
  const p = activeDownload?.dir === snap.models_dir && progress[cur.id];
  const status = have
    ? `<span class="ok">✓ ${t("downloaded")}</span> ${btn("delete", t("delete"), { cls: "small", id: cur.id })}`
    : p
      ? progressView(p)
      : `<span class="muted">${t("missing")} · ${gb(cur.size)}</span>`;
  return `<div class="mrow">
    ${select(t(kind), `selection.${key}`, options)}
    ${deviceRow(kind, key)}
    <div class="mstatus" data-mstatus="${esc(cur.id)}">${status}</div></div>`;
}


let theme = "systemTheme";
try {
  const saved = localStorage.getItem("openlysub.theme");
  if (["darkTheme","lightTheme"].includes(saved)) theme = saved;
} catch {}
if (document.documentElement) document.documentElement.dataset.theme = theme;

let latestCaption;
let srtProgress = "";
function showCaption() {
  const panel = $("#monitor");
  if (!panel) return;
  const c = snap.running && latestCaption?.session_id === snap.session_id ? latestCaption : null;
  const row = c || hist[hist.length - 1];
  const label = c && c.stage !== "final" ? t("draftText") : t("finalText");
  panel.querySelector("small").textContent = row ? label : "";
  panel.querySelector(".original").textContent = row?.source || "";
  panel.querySelector("strong").textContent = row ? row.translation : snap.running ? t("waiting") : t("no_history");
}

function receiveCaption(c) {
  if (c.session_id < historySession || c.session_id < (snap?.session_id ?? 0)) return;
  if (latestCaption) {
    if (c.session_id < latestCaption.session_id) return;
    if (c.session_id === latestCaption.session_id &&
        (c.revision <= latestCaption.revision || c.id < latestCaption.id ||
         (c.id === latestCaption.id && latestCaption.stage === "final"))) return;
  }
  latestCaption = c;
  if (snap) showCaption();
  if (c.stage === "final") loadHistory();
}

function soundDownload() {
  return btn("download-sound", t("sound_download"), {cls:"small",disabled:!!snap.running || !!activeDownload});
}

function soundSetting() {
  const key = "session.review_noise_filter";
  const toggle = field(t("review_filter"), key, "check");
  if (snap.downloaded?.includes("yamnet")) return toggle;
  return `<span class="row">${esc(t("review_filter"))} ${soundDownload()}</span>`;
}

function reviewHeading(page) {
  const openBook = btn("book", t("work_book"), {cls:"small", disabled:snap.running});
  if (page === "models") return openBook;
  return `<div class="card features">
      <div class="row section-title"><h3>${t("protection")}</h3>${openBook}</div>
      <p hidden data-explanation="">${esc(t("review_caution"))}</p>
      <div class="row">${field(t("context"),"session.use_context","check")}
      ${soundSetting()}
      ${field(t("review_revise"),"session.review_progressive","check")}</div>
    </div>`;
}

let catalogFilter = "catalog_all";

function modelsLocation() {
  const parts = (snap.models_dir || "").split(/[\\/]+/).filter(Boolean);
  if (!snap.settings.models_dir) {
    if (/^io\.github\.(openlysub|overlaysubs)(\.|$)/i.test(parts.at(-2))) return t("existing_models");
    if (parts.slice(-2).join("/").toLowerCase() === "openlysub/models") return t("local_models");
  }
  return parts.slice(-2).join(" › ") || snap.models_dir;
}

function modelCatalog() {
  const filters = ["catalog_all", "asr", "vad", "translator", "downloaded"];
  const tabs = filters.map(key =>
    `<button data-filter="${key}" aria-pressed="${catalogFilter === key}" class="${catalogFilter === key ? "on" : ""}">${esc(t(key))}</button>`
  ).join("");
  const rows = [];
  for (const item of snap.registry.models) {
    if (item.id === "yamnet") {
      const installed = snap.downloaded.includes(item.id);
      if (catalogFilter === "catalog_all" || (catalogFilter === "downloaded" && installed)) {
        const action = installed ? btn("delete",t("delete"),{id:item.id,cls:"small",disabled:snap.running || !!activeDownload}) : soundDownload();
        rows.push(`<div class="catalog-entry"><div>YAMNet<br><small class="muted">${esc(t("review_filter"))} · ${gb(item.size)} · ${t(installed?"downloaded":"missing")}</small></div>${action}</div>`);
      }
      continue;
    }
    if (!["asr", "vad", "translator"].includes(item.kind)) continue;
    const installed = snap.downloaded.includes(item.id);
    if (catalogFilter === "downloaded" && !installed) continue;
    if (catalogFilter !== "catalog_all" && catalogFilter !== "downloaded" && catalogFilter !== item.kind) continue;
    const chosen = snap.settings.selection?.[item.kind] === item.id;
    const action = snap.settings.selection
      ? `<button class="small" data-pick="${esc(item.id)}" ${chosen || snap.running || activeDownload ? "disabled" : ""}>${t(chosen ? "picked_model" : "pick_model")}</button>`
      : "";
    rows.push(`<div class="catalog-entry"><div>${esc(item.label)}<br><small class="muted">${t(item.kind)} · ${gb(item.size)} · ${t(installed ? "downloaded" : "missing")}</small></div>${action}</div>`);
  }
  return `<div class="seg">${tabs}</div><div class="card">${rows.join("") || esc(t("missing"))}</div>`;
}

document.addEventListener("click", event => {
  const control = event.target.closest("#model-catalog button");
  if (!control || control.disabled) return;
  if (control.dataset.filter) {
    catalogFilter = control.dataset.filter;
    const list = $("#model-catalog");
    const page = $("#page");
    list.innerHTML = modelCatalog();
    page.scrollTop += list.getBoundingClientRect().top - page.getBoundingClientRect().top - parseFloat(getComputedStyle(page).paddingTop);
    list.querySelector(".on").focus({preventScroll:true});
    return;
  }
  const item = model(control.dataset.pick);
  const select = item && $(`select[data-k="selection.${item.kind}"]`);
  if (select && !select.disabled && Array.from(select.options).some(opt => opt.value === item.id)) {
    select.value = item.id;
    select.dispatchEvent(new Event("change", {bubbles:true}));
  }
});

function modelsPage() {
  const { sel, downloadable, ready } = setupState();
  const s = snap.settings;
  const total = downloadable.reduce((a, id) => a + model(id).size, 0);
  const cached = snap.hardware;
  const hw = cached?.hardware;
  const checked = cached?.detected_at > 0 ? `${t("last_checked")} ${new Date(cached.detected_at * 1000).toLocaleDateString(s.ui_lang || "en")} · ` : "";
  const step = (n, done, locked, title, body) =>
    `<div class="step ${done ? "done" : ""} ${locked ? "locked" : ""}"><div class="num">${done ? "✓" : n}</div><div class="body"><h3>${esc(title)}</h3>${body}</div></div>`;
  return `<div class="row section-title"><h2 id="setup-title">${t("setupTools")}</h2>
  ${btn("jump-catalog",t("modelList"),{cls:"small"})}</div><div class="card">    <div class="f"><span>${t("models_dir")}</span><div class="row"><span style="overflow-wrap:anywhere;min-width:0">${esc(modelsLocation())}</span>${btn("dir", t("change"), { cls: "small" })}</div></div></div><p hidden data-explanation="setup-title" class="muted">${t("models_intro")}</p>
  ${step(1, !!sel, false, t("step_detect"), `<p hidden data-explanation="" class="muted">${t("step_detect_desc")}</p>
    <div class="row">${btn("detect", sel ? t("redetect") : t("detect"), { cls: sel ? "" : "primary" })}
    ${s.tier ? `<span class="badge">${t("tier")}: ${esc(tierLabel(s.tier))}</span>` : ""}</div>
    ${hw ? `<p class="muted small">${esc(checked + hw.cpu_name)} · ${hw.cpu_threads} ${t("hw_threads")} · RAM ${(hw.ram_mb / 1024).toFixed(0)} GB · GPU ${esc(hw.gpu ? `${hw.gpu.name} (${(hw.gpu.vram_mb / 1024).toFixed(1)} GB${hw.gpu.unified ? ", " + t("hw_shared") : ""})` : t("hw_missing"))}</p>` : ""}`)}
  ${step(2, ready, !sel, t("step_download"), sel
    ? `<p hidden data-explanation="" class="muted">${t("step_download_desc")}</p>
      ${modelRow("asr", "asr")}${modelRow("translator", "translator")}${modelRow("vad", "vad")}
      ${fireNote()}
      ${!snap.downloaded.includes("yamnet") && model("yamnet") ? `<div class="row">${field("YAMNet · " + t("review_filter") + " (4.1 MB)", "session.review_noise_filter", "check")}</div>` : ""}
      ${snap.gpu_build ? "" : `<p class="muted small">${t("gpu_build_cpu")}</p>`}
      ${snap.running ? `<p hidden data-explanation="" class="muted small">${t("model_restart_note")}</p>` : ""}
      ${downloadable.length ? `<div class="row">${btn("download", busy.has("download") ? t("downloading") : `${t("download")} (${gb(total)})`, { cls: "primary" })}</div>` : ""}`
    : `<p class="muted">${t("step_locked")}</p>`)}
  ${step(3, !!benchMsg, !ready, t("step_bench"), `<p hidden data-explanation="" class="muted">${t("step_bench_desc")}</p>
    <div class="row">${btn("bench", busy.has("bench") ? t("benchmarking") : t("benchmark"), { disabled: !ready })}${benchMsg ? `<span>${esc(benchMsg)}</span>` : ""}</div>`)}
  <div class="row section-title"><h2>${t("modelList")}</h2>${reviewHeading("models")}</div>
  <div id="model-catalog">${modelCatalog()}</div>
`;
}

function fireNote() {
  if (snap.settings.selection?.vad !== "firered-stream-vad") return "";
  return `<p hidden data-explanation="" class="muted small">${t(snap.downloaded.includes("firered-stream-vad") ? "fire_min" : "fire_fallback")}</p>`;
}

// Resolve a user-selected scene once. Never change models on startup, when
// changing language, or when the user edits an individual endpoint value.
function scenePreset(id) {
  const { selection, session } = snap.settings;
  const original = id === "default";
  const installed = (key, kind) => snap.downloaded.includes(key) && model(key)?.kind === kind;
  const silero = "silero-vad-v6.2.0", fire = "firered-stream-vad";
  const whisper = "whisper-large-v3-turbo", haas = "haas-ja-v1.0";
  let asr = selection?.asr, vad = selection?.vad;
  const japanese = session.source_lang === "ja" || (!session.source_lang && asr?.startsWith("haas-ja-"));
  if (id === "hybrid") {
    // Reuse the anime endpoint profile so older candidates can read the settings.
    const values = snap.fire_presets?.find(([name]) => name === "anime")?.[1];
    if (!values || !selection || session.source_lang !== "ja" ||
        !installed(whisper,"asr") || !installed(silero,"vad") || !installed(fire,"vad")) return null;
    return { id, values, recover: false, asr: whisper, vad: fire, diarize: true };
  }
  const preferred = id === "action" ? whisper : haas;
  const recommend = !original && japanese && [silero, fire].includes(vad);
  if (selection && [silero, fire].includes(vad) && installed(silero, "vad")) {
    if (original) {
      vad = silero;
      if (installed(whisper, "asr")) asr = whisper;
    } else if (japanese && installed(fire, "vad")) {
      vad = fire;
      if (installed(preferred, "asr")) asr = preferred;
    }
  }
  const presets = vad === fire ? snap.fire_presets : snap.vad_presets;
  const values = original ? snap.vad_defaults : presets.find(([name]) => name === id)?.[1];
  const recover = id === "anime" && vad !== fire;
  return { id, values, recover, asr, vad, diarize: !original, recommended: recommend ? [preferred, fire] : null };
}

function vadCard() {
  const vad = snap.settings.vad;
  const { silence_ms, threshold_percent } = vad;
  const defaults = snap.vad_defaults;
  const locked = snap.running || busy.has("toggle") || busy.has("vad-save") || busy.has("download");
  const threshold = (percent) => (percent / 100).toFixed(2);
  const defaultLabel = (label, isDefault) => isDefault ? `${label} (${t("default_dev")})` : label;
  const silences = snap.vad_silence_options.map((ms) => [ms, defaultLabel(`${ms} ms`, ms === defaults.silence_ms)]);
  const thresholds = snap.vad_threshold_options.map((pct) => [pct, defaultLabel(threshold(pct), pct === defaults.threshold_percent)]);
  const presets = ["default", ...snap.vad_presets.map(([id]) => id)].map(scenePreset);
  const hybrid = scenePreset("hybrid");
  if (hybrid) presets.push(hybrid);
  const recovery = snap.settings.session.recover_short_turns;
  const matched = presets.find(({ id, values, recover, asr, vad: detector, diarize }) =>
    (!snap.diarize_build || diarize === snap.settings.diarize) &&
    Boolean(snap.settings.session.review_f1) === (id === "hybrid") &&
    (vad.preset_id ?? "default") === (id === "hybrid" ? "anime" : id) && recover === recovery &&
    asr === snap.settings.selection?.asr && detector === snap.settings.selection?.vad &&
    Object.keys(defaults).every((key) => key === "preset_id" || values[key] === vad[key]));
  const shortNames = new Map([
    ["whisper-large-v3-turbo", "Whisper F16"], ["whisper-large-v3-turbo-q8_0", "Whisper Q8"],
    ["haas-ja-v1.0", "Haas-ja Q8"], ["haas-ja-v1.0-f16", "Haas-ja F16"],
    ["silero-vad-v6.2.0", "Silero"], ["firered-stream-vad", "FireRed"],
  ]);
  const modelName = key => shortNames.get(key) ?? model(key)?.label ?? key;
  const selected = snap.settings.selection;
  const current = selected ? [selected.asr, selected.vad].map(modelName).join(" + ") : "";
  const recommendations = presets.filter(p => p.recommended);
  const missing = [...new Set(recommendations.flatMap(p => p.recommended)
    .filter(key => !snap.downloaded.includes(key)))];
  const presetOpts = presets.map(({ id, asr, vad, recommended }) => {
    const available = t(`vad_preset_${id}`);
    const differs = recommended && (asr !== recommended[0] || vad !== recommended[1]);
    return [id, differs ? available + " (" + t("scene_available") + ")" : available];
  });
  if (!matched) presetOpts.push(["", t("vad_preset_custom")]);
  const numbers = (label, key, values, format) =>
    select(t(label), `vad.${key}`, opts(values.map((v) => [v ?? "", format(v)]), vad[key]), "nullable-number", locked);
  const disabled = t("vad_min_off");
  const technicalNotes = [
    t("scene_models"), snap.diarize_build && t("scene_speakers"),
    !hybrid && t("hybrid_requires"),
    recommendations.length > 0 && t("scene_recommended"),
    ...recommendations.map(p => t("vad_preset_" + p.id) + " · " + p.recommended.map(modelName).join(" + ")),
    missing.length > 0 && t("scene_reselect"),
    selected?.vad === "firered-stream-vad" && t(snap.downloaded.includes("firered-stream-vad") ? "fire_min" : "fire_fallback"),
    t(snap.running ? "vad_stop_to_edit" : "vad_next_start"),
  ].filter(Boolean);
  return card(t("vad_tuning"), `
    ${select(t("vad_preset"), "vad.preset", opts(presetOpts, matched?.id), "str", locked)}
    ${presetOpts.map(([id,label]) => {
      const key = id === "hybrid" ? "repeat_help" : "scene_" + (id || "custom") + "_help";
      return `<p hidden data-explanation="" data-heading="${esc(label)}">${esc(t(key))}</p>`;
    }).join("")}
    <p hidden data-explanation="" data-collapsible data-scenes data-heading="${esc(t("scene_more"))}">${technicalNotes.map(esc).join("<br>")}</p>
    ${current ? `<p class="small">${esc(t("scene_current"))} <b>${esc(current)}</b></p>` : ""}
    <details${vadDetailsOpen ? " open" : ""} data-vad-details><summary>${esc(t("vad_advanced"))}</summary>
    ${missing.length ? `<div class="row"><span class="small">${esc(t("missing"))} · ${esc(missing.map(modelName).join(", "))}</span>${btn("goto-models", t("goto_models"), {cls:"small"})}</div>` : ""}
    ${select(t("vad_silence"), "vad.silence_ms", opts(silences, silence_ms), "number", locked)}
    ${select(t("vad_threshold"), "vad.threshold_percent", opts(thresholds, threshold_percent), "number", locked)}
    <p class="muted small"><code>${silence_ms} ms · ${esc(t("vad_start"))} ${threshold(threshold_percent)} · ${esc(t("vad_continue"))} ${threshold(threshold_percent - 15)}</code></p>
      ${numbers("vad_min_speech", "min_speech_ms", snap.vad_min_speech_options, (ms) => ms ? `${ms} ms` : disabled)}
      ${numbers("vad_pad", "pad_ms", snap.vad_pad_options, (ms) => ms === null ? t("vad_pad_legacy") : `${ms} ms`)}
      ${numbers("vad_max", "max_speech_s", snap.vad_max_options, (seconds) => `${seconds} s`)}
      ${numbers("vad_batch", "batch_frames", snap.vad_batch_options, (frames) => `${frames * 32} ms`)}
    ${btn("vad-reset", t("vad_reset"), { cls: "small", disabled: locked || matched?.id === "default" })}</details>`);
}

let vadDetailsOpen = false;
document.addEventListener("toggle", (event) => {
  if (event.target.hasAttribute("data-vad-details")) vadDetailsOpen = event.target.open;
}, true);

async function saveVad(vad, scene) {
  if (snap.running || busy.has("toggle") || busy.has("vad-save") || busy.has("download")) return;
  busy.add("vad-save");
  snap.settings.vad = vad;
  snap.settings.session.review_f1 = scene?.id === "hybrid";
  if (scene) {
    snap.settings.session.recover_short_turns = scene.recover;
    if (snap.diarize_build) snap.settings.diarize = scene.diarize;
    if (snap.settings.selection) Object.assign(snap.settings.selection, { asr: scene.asr, vad: scene.vad });
  }
  render();
  try { await persist(); }
  finally { busy.delete("vad-save"); render(); }
}

const srt = { deferred: false, name: "", offset_ms: "0", translated: true, bilingual: true };
let srtFolder = "";
document.addEventListener("input", ({ target }) => {
  const key = target.dataset.srt;
  if (key === "deferred") srt.deferred = target.value === "later";
  else if (key && Object.hasOwn(srt, key)) srt[key] = target.type === "checkbox" ? target.checked : target.value;

});

function finishSrtLabel() {
  if (!snap.deferred) return t(snap.phase === "stopping" ? "stopping" : "srt_finish");
  return t(snap.phase === "stopping" ? "srt_processing" : "srt_output");
}

// Shift the actual exported SRT, including display timing and bilingual line breaks.
function parseTime(text) {
  const m = /^(\d{1,4}):([0-5]\d):([0-5]\d)(?:[,.](\d{1,3}))?$/.exec(text.trim());
  if (!m) throw "E_SRT_OPTIONS";
  return ((+m[1] * 60 + +m[2]) * 60 + +m[3]) * 1000 + Number((m[4] || "").padEnd(3, "0"));
}
function formatTime(ms) {
  const pad = n => String(Math.floor(n)).padStart(2,"0");
  return pad(ms/3600000)+":"+pad(ms/60000%60)+":"+pad(ms/1000%60)+","+String(ms%1000).padStart(3,"0");
}
function parseCues(text) {
  return text.replace(/^\uFEFF/,"").replace(/\r\n?/g,"\n").trim().split(/\n[ \t]*\n+/).map(block => {
    const [, timing, ...lines] = block.split("\n");
    const span = timing?.split(/\s+-->\s+/);
    if (!/^\d+\s*\n/.test(block) || span?.length !== 2 || !lines.length) throw "E_SRT_INVALID";
    const [start,end] = span.map(parseTime);
    if (end <= start) throw "E_SRT_INVALID";
    return {start,end,lines};
  });
}
function shiftCues(rows, delta) {
  if (!Number.isSafeInteger(delta) || Math.abs(delta) > 86400000) throw "E_SRT_OPTIONS";
  let clipped = 0;
  const blocks = [];
  for (const row of rows) {
    if (row.start + delta < 0) clipped++;
    if (row.end + delta <= 0) continue;
    blocks.push([String(blocks.length+1),
      formatTime(Math.max(0,row.start+delta))+" --> "+formatTime(row.end+delta), ...row.lines].join("\r\n"));
  }
  if (!blocks.length) throw "E_SRT_INVALID";
  return {body: blocks.join("\r\n\r\n")+"\r\n", clipped};
}
function calibrate() {
  const dialog = document.getElementById("calibrate");
  dialog.innerHTML = `<h2>${t("timing")}</h2><p>${t("srt_experimental")} ${t("timing_note")}</p>
    <label>${t("timing_file")}<input type="file" accept=".srt"></label>
    <fieldset disabled>
      <label>${t("timing_anchor")}<select></select></label>
      <div class="cue-preview"></div>
      <label>${t("timing_time")}<input type="text" placeholder="00:01:23,450" maxlength="14"></label>
    </fieldset>
    <p role="status"></p>
    <form method="dialog"><button>${t("timing_close")}</button>
    <button type="button" class="primary" disabled>${t("timing_copy")}</button></form>`;
  const file = dialog.querySelector("input");
  const fieldset = dialog.querySelector("fieldset");
  const list = dialog.querySelector("select");
  const time = dialog.querySelector("input[type=text]");
  const preview = dialog.querySelector(".cue-preview");
  const status = dialog.querySelector("[role=status]");
  const save = dialog.querySelector(".primary");
  let rows = [], version = 0;
  const change = () => parseTime(time.value) - rows[list.selectedIndex].start;
  time.oninput = () => {
    save.disabled = true;
    try {
      const delta = change();
      if (Math.abs(delta) > 86400000) throw "E_SRT_OPTIONS";
      const clipped = rows.filter(r => r.start+delta < 0).length;
      status.textContent = t("timing_shift")+" "+(delta>0?"+":"")+delta+" ms"+
        (clipped ? " · "+t("timing_clip")+" "+clipped : "");
      save.disabled = !delta;
    } catch { status.textContent = t("timing_format"); }
  };
  list.onchange = () => {
    const row = rows[list.selectedIndex];
    preview.textContent = row.lines.join("\n");
    time.value = formatTime(row.start);
    time.oninput();
  };
  file.onchange = async () => {
    const id = ++version;
    const source = file.files[0];
    fieldset.disabled = save.disabled = true;
    list.replaceChildren();
    status.textContent = preview.textContent = time.value = "";
    if (!source) return;
    try {
      if (source.size > 16*1024*1024 || !/\.srt$/i.test(source.name)) throw "E_SRT_INVALID";
      const bytes = await source.arrayBuffer();
      if (version !== id) return;
      rows = parseCues(new TextDecoder("utf-8",{fatal:true}).decode(bytes));
      const options = document.createDocumentFragment();
      rows.forEach((row,i) => options.append(new Option(
        (i+1)+" · "+formatTime(row.start)+" · "+row.lines.join(" ").slice(0,64),String(i))));
      list.append(options);
      fieldset.disabled = false;
      list.onchange();
    } catch { status.textContent = t("err_srt_invalid"); }
  };
  save.onclick = async () => {
    save.disabled = fieldset.disabled = file.disabled = true;
    try {
      const {body,clipped} = shiftCues(rows,change());
      if (clipped && !confirm(t("timing_clip")+" "+clipped+"\n"+t("timing_copy")+"?")) return;
      const path = await saveDialog({defaultPath:file.files[0].name.replace(/\.srt$/i,".sync.srt"),
        filters:[{name:"SRT",extensions:["srt"]}]});
      if (!path) return;
      await invoke("save_calibrated",{path,body});
      dialog.close();
      toast(t("exported"));
    } catch(e) { status.textContent = errText(e); }
    finally { save.disabled = fieldset.disabled = file.disabled = false; }
  };
  dialog.showModal();
}

function recordingHeader(ready) {
  if (snap.armed_id != null) return btn("cancel-arm",t("cancel_arm")) + btn("cue-srt",t("cue"),{cls:"primary"});
  if (snap.recording) return btn("complete-srt",finishSrtLabel(),{cls:"primary",disabled:snap.phase!=="running"}) +
    (snap.deferred ? `<div id="srt-progress" aria-live="polite">${esc(srtProgress)}</div>` : "");
  const locked = !ready || busy.has("vad-save") || busy.has("review-audio-next") || busy.has("recover-srt");
  if (page === "history" && !snap.running && !historyReview) return btn("start-srt", t("prepare"), {cls:"primary", disabled:locked});
  return btn("toggle",snap.running?t("stop"):t("start"),{
    cls: "start "+(snap.running?"running":"primary"), disabled:snap.running?snap.phase==="stopping":locked});
}


function timingReminder() {
  return `<p class="timing-note">${t("timing_warn")}</p>`;
}
function cueGuide(preparing = false) {
  const [before, after] = t("cue_note").split("{key}");
  const key = keyLabel(snap.settings.hotkey);
  return `<div class="cue-guide" role="status">
    ${preparing ? `<p>${esc(t("prepare_note"))}</p>` : ""}
    <p>${esc(before)}<kbd>${esc(key)}</kbd>${esc(after)}</p>
  </div>`;
}
function recordingHelp() {
  return `<p hidden data-explanation="">${esc(t("srt_experimental"))}</p>
    <p hidden data-explanation="" data-heading="${esc(t("srt_realtime"))}">${esc(t("srt_help"))}</p>
    <p hidden data-explanation="" data-heading="${esc(t("srt_deferred"))}">${esc(t("srt_explain"))}</p>
    <p hidden data-explanation="" data-collapsible data-heading="${esc(t("srt_recovery"))}">${esc(t("srt_resume_note"))} ${esc(t("srt_restore_help"))}</p>`;
}
function recordingPanel(ready) {
  if (snap.recording) {
    const hint = snap.phase === "starting" ? t("starting") : snap.phase === "stopping" ? finishSrtLabel() : t("finish_note").replace("{action}",finishSrtLabel());
    return card(t("srt_title"), `${recordingHelp()}${snap.armed_id == null ? `<p>${esc(hint)}</p>` : ""}
      <p class="recording-path">${esc(srtFolder)}</p>${timingReminder()}`);
  }
  if (snap.running) return "";
  return `${cueGuide(true)}<details class="card" id="srt-options" ${page === "history" ? (historyRecordingOpen ? "open" : "") : (srtExpanded ? "open" : "")}>
    <summary>${t("srt_title")}</summary>
    ${timingReminder()}
    ${recordingHelp()}
    <div class="row record-mode" role="radiogroup" aria-label="${esc(t("srt_title"))}">
      <label class="chk"><input type="radio" name="srt-mode" data-srt="deferred" value="now" ${!srt.deferred ? "checked" : ""}> ${t("srt_realtime")}</label>
      <label class="chk"><input type="radio" name="srt-mode" data-srt="deferred" value="later" ${srt.deferred ? "checked" : ""}> ${t("srt_deferred")}</label>
    </div>
    <label class="f"><span>${t("srt_name")}</span><input type="text" data-srt="name" value="${esc(srt.name)}" placeholder="OpenlySub"></label>
    <label class="f"><span>${t("srt_offset")}</span><input type="number" data-srt="offset_ms" value="${esc(srt.offset_ms)}" step="1"></label>
    <div class="row">
      <label class="chk"><input type="checkbox" data-srt="translated" ${srt.translated ? "checked" : ""}> ${t("srt_translated")}</label>
      <label class="chk"><input type="checkbox" data-srt="bilingual" ${srt.bilingual ? "checked" : ""}> ${t("srt_both")}</label>
    </div>
    <div class="row">
      ${btn("calibrate",t("timing"))}
      ${btn("recover-srt", t("srt_recover"))}
    </div>

  </details>`;
}
let srtExpanded = false, historyRecordingOpen = true;
document.addEventListener("toggle", ({ target }) => {
  if (target.id === "srt-options" && target.isConnected) {
    if (page === "home") srtExpanded = target.open;
    if (page === "history") historyRecordingOpen = target.open;
  }
}, true);

async function saveRecording(recover) {
  const offset_ms = Number(srt.offset_ms);
  if (!Number.isInteger(offset_ms) || Math.abs(offset_ms) > 86400000 || !(srt.translated || srt.bilingual)) {
    throw "E_SRT_OPTIONS";
  }
  const path = recover && await openDialog({ filters: [{ name: "captions.jsonl / source.jsonl", extensions: ["jsonl"] }] });
  if (recover && !path) return;
  const defaultPath = await window.__TAURI__.path.documentDir();
  const directory = await openDialog({ directory: true, defaultPath });
  if (!directory) return;
  const name = srt.name.trim() || "OpenlySub-" + new Date().toISOString().replace(/[:.]/g, "-");
  const options = { ...srt, name, directory, offset_ms };
  if (recover) {
    const count = await invoke("recover_srt", { path, options });
    toast(t("srt_saved") + " · " + count);
  } else {
    await settleAppearance();
    srtFolder = await window.__TAURI__.path.join(directory, name);
    await invoke("start_srt", { options });

    await refresh();
  }
}

function homePage() {
  const s = snap.settings;
  const { ready } = setupState();
  // macOS captures system audio from every app through ScreenCaptureKit, so there is nothing to pick.
  const macSystem = s.source.kind === "system" && snap.platform === "macos";
  const devs = s.source.kind === "system" ? snap.devices.outputs : snap.devices.inputs;
  // A saved app that is not running now stays selectable, so the choice survives until it is back.
  const appOpts = [["", t("choose_app")], ...apps, ...(s.source.device && !apps.some(([id]) => id === s.source.device) ? [[s.source.device, s.source.device]] : [])];
  const picker = s.source.kind === "app" ? `${select(t("app"), "source.device", opts(appOpts, s.source.device), "nullable")}<p hidden data-explanation="" class="muted small">${t("app_audio_note")}</p>`
    : macSystem ? `<p hidden data-explanation="" class="muted small">${t("system_audio_note")}</p>`
    : select(t("device"), "source.device", opts([["", t("default_dev")], ...devs.map((d) => [d, d])], s.source.device), "nullable");
  const glossary = (s.session.glossary || []).map(([a, b]) => `${a}=${b}`).join("\n");
  return `<div id="monitor">
    <div class="monitor-title"><span>${t("recent")}</span><small></small></div>
    <div class="original"></div><strong></strong>
  </div>
  ${ready ? "" : `<div class="banner"><span>${t("need_setup_long")}</span>${btn("goto-models", t("goto_models"), { cls: "primary" })}</div>`}
  <div class="grid2">
    <div>
    ${card(t("input"), `${select(t("source"), "source.kind", opts([["system", t("system")], ["app", t("app_audio")], ["mic", t("mic")]], s.source.kind))}
      ${picker}
      <label class="chk"><input type="checkbox" id="review-audio-next"
        ${snap.review_audio_next ? "checked" : ""}
        ${snap.running || busy.has("review-audio-next") || busy.has("toggle") ? "disabled" : ""}>
        ${esc(t("review_audio_next"))}</label>
      ${snap.running ? `<p hidden data-explanation="" class="muted small">${t("input_restart_note")}</p>` : ""}`)}
    </div>
    ${card(t("languages"), `${select(t("src_lang"), "session.source_lang", langOpts(s.session.source_lang, [["", t("auto")]]), "nullable")}
      ${select(t("tgt_lang"), "session.target_lang", langOpts(s.session.target_lang, [], TARGET_LANGS))}
      ${select(t("alt_lang"), "session.alt_target_lang", langOpts(s.session.alt_target_lang, [], TARGET_LANGS))}`)}
  </div>
  ${vadCard()}
  ${reviewHeading("home")}
  <details class="card"><summary>${t("tuning")}</summary>
    ${select(t("form"), "session.form", opts([["", t("form_default")], ["plain", t("plain")], ["polite", t("polite")]], s.session.form), "nullable")}
    ${field(t("recover_short_turns"), "session.recover_short_turns", "check")}
    ${diarizeField()}
    ${field(t("topic"), "session.topic", "text", `placeholder="${esc(t("topic_ph"))}"`)}
    <label class="f top"><span>${t("glossary")}</span><textarea data-k="session.glossary" data-t="glossary" placeholder="source=target">${esc(glossary)}</textarea></label>

  </details>
  `;
}

/** Speaker colors, in builds that can tell speakers apart (the models ship with the app). */
function diarizeField() {
  if (!snap.diarize_build) return "";
  return `<label class="chk"><input type="checkbox" data-k="diarize" data-t="check" ${snap.settings.diarize ? "checked" : ""}> ${esc(t("diarize"))}</label>`;
}

const sourceUrl = () => `http://127.0.0.1:${snap.settings.browser_source_port}/`;


const captionLooks = {
  film: { showSource: false, fontSize: 32, lines: 2, capOpacity: 0 },
  bilingual: { showSource: true, fontSize: 28, lines: 2, capOpacity: 0.54 },
  dialogue: { showSource: true, fontSize: 22, lines: 4, capOpacity: 0.72 },
  minimal: { showSource: false, fontSize: 23, lines: 1, capOpacity: 0.28 },
};

function paintSample() {
  const sample = $("#sample-caption");
  if (!sample) return;
  const cfg = snap.settings.overlay;
  const stage = sample.parentElement;
  const alpha = n => Math.round(n * 255).toString(16).padStart(2, "0");
  stage.style.backgroundColor = cfg.bgColor + alpha(cfg.bgOpacity);
  stage.style.justifyContent = {left:"start",center:"center",right:"end"}[cfg.align];
  stage.style.alignItems = {top:"start",center:"center",bottom:"end"}[cfg.vAlign];
  Object.assign(sample.style, {
    backgroundColor: cfg.capBgColor + alpha(cfg.capOpacity),
    color: cfg.color, fontSize: cfg.fontSize + "px", fontFamily: cfg.font,
    textAlign: cfg.align, fontWeight: String(cfg.fontWeight), lineHeight: String(cfg.lineHeight)
  });
  const source = sample.querySelector("span");
  source.hidden = !cfg.showSource;
  source.style.fontSize = cfg.srcSize + "px";
  source.style.color = cfg.srcColor;
  for (const button of document.querySelectorAll('[data-act="look"]')) {
    const look = captionLooks[button.dataset.id];
    const selected = Object.entries(look).every(([k,v]) => cfg[k] === v);
    button.classList.toggle("on",selected);
    button.setAttribute("aria-pressed",String(selected));
  }
}

function overlayPage() {
  const s = snap.settings;
  const sampleLanguage = I18N[s.session.source_lang] || I18N.en;
  const sampleTarget = I18N[s.session.target_lang] || I18N[s.ui_lang] || I18N.en;
  return `
  <div class="sample-scene"><div><div id="sample-caption"><span>${esc(sampleLanguage.preview_tr_1)}</span><div>${esc(sampleTarget.preview_tr_1)}</div></div></div></div>
  <div class="looks row"><b id="styles-title">${t("styles")}</b>${Object.keys(captionLooks).map(id => btn("look", t(id), {id})).join("")}</div>
  <p hidden data-explanation="styles-title" class="muted small">${t("overlay_preview_note")}</p>
  <div class="row">${btn("overlay-reset", t("reset_position"))}${btn("overlay-reset-appearance", t("reset_appearance"))}</div>
  <div class="grid2">
    ${card(t("group_overlay"), `${colorField(t("overlay_bg_color"), "overlay.bgColor")}
      ${rangeField(t("overlay_bg_opacity"), "overlay.bgOpacity", 0, 1, 0.01, "pct")}`)}
    ${card(t("group_caption"), `${colorField(t("cap_bg_color"), "overlay.capBgColor")}
      ${rangeField(t("cap_bg_opacity"), "overlay.capOpacity", 0, 1, 0.01, "pct")}`)}
    ${card(t("group_text"), `${rangeField(t("font_size"), "overlay.fontSize", 12, 96, 1, "px")}
      ${colorField(t("text_color"), "overlay.color")}
      ${field(t("font"), "overlay.font")}
      ${select(t("font_weight"), "overlay.fontWeight", opts([[400, t("weight_normal")], [500, t("weight_medium")], [600, t("weight_semibold")], [700, t("weight_bold")]], s.overlay.fontWeight), "number")}
      ${rangeField(t("line_height"), "overlay.lineHeight", 1, 2.2, 0.05)}`)}
    ${card(t("group_source"), `${field(t("show_source"), "overlay.showSource", "check")}
      ${rangeField(t("src_size"), "overlay.srcSize", 8, 48, 1, "px")}
      ${colorField(t("src_color"), "overlay.srcColor")}`)}
  </div>
  ${card(t("group_layout"), `${rangeField(t("lines"), "overlay.lines", 1, 50, 1)}
    ${select(t("align"), "overlay.align", opts([["center", t("align_center")], ["left", t("align_left")], ["right", t("align_right")]], s.overlay.align))}
    ${select(t("valign"), "overlay.vAlign", opts([["bottom", t("valign_bottom")], ["center", t("valign_center")], ["top", t("valign_top")]], s.overlay.vAlign))}
    ${field(t("linger"), "overlay.linger", "number", 'min="1" max="60"')}
    ${field(t("click_through"), "overlay.clickThrough", "check")}`)}
  ${card(t("browser_source"), `<p hidden data-explanation="" class="muted small">${t("browser_source_note")}</p>
    ${field(t("browser_source_enable"), "browser_source", "check")}
    ${field(t("browser_source_port"), "browser_source_port", "number", 'min="1024" max="65535"')}
    ${s.browser_source ? `<div class="f"><span>${t("browser_source_url")}</span><div class="row"><code>${esc(sourceUrl())}</code>${btn("source-copy", t("copy"), { cls: "small" })}</div></div>` : ""}`)}
  `;
}

/** The sidebar switch mirrors the overlay window; patch it in place instead of a full render. */
function drawOverlayToggle() {
  const el = $("#overlay-toggle");
  if (!el || !snap) return;
  const on = !!snap.overlay_visible;
  el.classList.toggle("on", on);
  el.setAttribute("aria-checked", String(on));
  el.title = on ? t("hide_overlay") : t("show_overlay");
}

function historyPage() {
  if (historyReview) {
    const rows = historyReview.entries.map((entry, index) => historyReviewRow(entry, index)).reverse().join("");
    return `<h2>${t("review_title")}</h2>
    <div class="row">
      ${btn("review-export-zh", t("review_export_zh"))}
      ${btn("review-export-both", t("review_export_both"))}
      ${historyReview.playable.size ? btn("review-clear-audio", t("review_clear_audio")) : ""}
      ${btn("review-close", t("review_close"))}
    </div>

    ${card("", `<div class="review-list">${rows}</div>`)}`;
  }
  return `<div class="record-tools">${recordingPanel(setupState().ready)}</div>
  <h2>${t("history")}</h2>
  <div class="row">${btn("export-txt", t("export_txt"))}${btn("export-srt", t("export_srt"))}
    ${btn("review-open", t("review_title"), { disabled: snap.running || hist.length === 0 })}
  </div>

  ${card("", `<div class="hist" data-hist="200"></div>`)}`;
}

function historyReviewRow(entry, index) {
  const edit = historyReview.edits.get(index);
  const seconds = Math.floor(entry.start_ms / 1000);
  const time = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60]
    .map((part) => String(part).padStart(2, "0")).join(":");
  const playable = historyReview.playable.has(index);
  const playing = reviewPlayback?.index === index ? reviewPlayback : null;
  const audioButtonOptions = { cls: "small", id: String(index), disabled: busy.has("review-clear-audio") };
  const audioButtons = playable ? `
    ${btn("review-play", `${t(playing && !playing.withContext ? "review_stop_audio" : "review_play_audio")} ${time}`, audioButtonOptions)}
    ${btn("review-play-context", t(playing?.withContext ? "review_stop_audio" : "review_play_context"), audioButtonOptions)}`
    : `<time>${time}</time>`;
  return `<div class="review-row" data-review-row="${index}">
    <div class="review-source">
      ${audioButtons}
      ${esc(entry.source)}
    </div>
    <input type="text" data-review-text="${index}" value="${esc(edit?.translation ?? entry.translation)}"
      aria-label="${t("review_translation")} ${time}" ${edit?.excluded ? "disabled" : ""}>
    <div class="row">
      ${btn("review-exclude", t(edit?.excluded ? "review_include" : "review_exclude"), { cls: "small", id: String(index) })}
      ${btn("review-reset", t("review_reset"), { cls: "small", id: String(index), disabled: !edit })}
    </div>
  </div>`;
}

function updateHistoryReview(index, changes) {
  const edit = { index, translation: null, excluded: false, ...historyReview.edits.get(index), ...changes };
  if (edit.translation === historyReview.entries[index].translation) edit.translation = null;
  if (edit.translation === null && !edit.excluded) historyReview.edits.delete(index);
  else historyReview.edits.set(index, edit);
}

function stopReviewPlayback() {
  if (!reviewPlayback) return;
  const { audio, url } = reviewPlayback;
  reviewPlayback = null;
  audio.pause();
  if (url) URL.revokeObjectURL(url);
}

async function playReviewAudio(index, withContext) {
  const sessionId = historyReview?.session_id;
  if (!historyReview?.playable.has(index) || busy.has("review-clear-audio")) return;
  const sameClip = reviewPlayback?.index === index && reviewPlayback.withContext === withContext;
  stopReviewPlayback();
  if (sameClip) return;
  const playback = { index, withContext, audio: new Audio(), url: null };
  reviewPlayback = playback;
  try {
    const data = await invoke("history_review_audio", { sessionId, index, withContext });
    if (reviewPlayback !== playback) return;
    const wav = new Uint8Array(data);
    if (wav.length < 44) throw "E_REVIEW_AUDIO_MISSING";
    playback.url = URL.createObjectURL(new Blob([wav], { type: "audio/wav" }));
    playback.audio.src = playback.url;
    playback.audio.onended = () => {
      if (reviewPlayback === playback) {
        stopReviewPlayback();
        if (page === "history") render();
      }
    };
    await playback.audio.play();
  } catch (error) {
    if (reviewPlayback !== playback) return;
    stopReviewPlayback();
    throw error;
  }
}

async function loadLog() {
  const text = await invoke("read_log");
  const el = $("#log");
  if (!el) return;
  el.textContent = text;
  el.scrollTop = el.scrollHeight;
}

function aboutPage() {
  const themes = ["systemTheme", "lightTheme", "darkTheme"].map(id => [id, t(id)]);
  return `
  ${card(t("shortcuts"), `<label class="f"><span>${t("ui_lang")}</span><select data-k="ui_lang" data-t="str" aria-label="${t("ui_lang")}">${opts([["en", "English"], ["ja", "日本語"], ["zh-hant", "繁體中文"], ["zh-hans", "简体中文"]], snap.settings.ui_lang)}</select></label>
    <label class="f"><span>${t("theme")}</span>
    <select id="theme">${opts(themes, theme)}</select></label>
    ${field(t("hotkey"), "hotkey")}`)}
  ${card(uiCopy().license, `<p>OpenlySub · MIT License. <b>Built with PLaMo</b> (PLaMo 3 Translate, Preferred Networks). ${t("asr")} · whisper.cpp. ${t("vad")} · Silero / FireRed.</p>
    <p class="muted">${t("about_plamo_license")}</p>
    <p class="muted">${t("output_note")}</p>
    <p><a href="https://github.com/sp-yduck/overlaysubs" data-external>${t("upstream")}</a></p>`)}
  ${card(t("terms_title"), `<div class="seg">${btn("terms-en", "English", { cls: termsLang === "en" ? "on" : "" })}${btn("terms-ja", "日本語", { cls: termsLang === "ja" ? "on" : "" })}</div>
    <pre class="license" id="terms"></pre>`)}
  ${snap.updates_enabled ? card(t("updates"), `${field(t("auto_update"), "auto_update", "check")}<p hidden data-explanation="" class="muted small">${t("auto_update_note")}</p>`) : ""}
  ${card(t("logs"), `<p hidden data-explanation="" class="muted">${t("logs_intro")}</p>
    <div class="row">${btn("log-copy", t("copy"))}${btn("log-save", t("log_save"))}${btn("log-reload", t("log_reload"))}</div>
    <pre class="license" id="log"></pre>`)}`;
}

function updateBanner() {
  if (!updateInfo) return "";
  const ready = updateState === "ready";
  const msg = t(ready ? "update_ready" : "update_available").replace("{latest}", esc(updateInfo.latest)).replace("{current}", esc(updateInfo.current));
  const loading = updateState === "downloading";
  const p = updateProgress || { done: 0, total: 1 };
  // Shown when automatic download is off, and as the retry after a failed download.
  const download = updateInfo.downloadable && !loading;
  const main = ready
    ? btn("install-update", t("update_install"), { cls: "primary small" })
    : `${download ? btn("download-update", t("update_download"), { cls: "primary small" }) : ""}${btn("open-release", t("update_open"), { cls: download || loading ? "small" : "primary small" })}`;
  return `<div class="update-banner" role="status" aria-live="polite">
    <div class="msg"><b>${esc(t("update_title"))}</b> ${msg}${loading ? `<div class="row"><span class="muted">${esc(t("update_downloading"))}</span><progress data-uprog max="${p.total}" value="${p.done}" aria-label="${esc(t("update_downloading"))}"></progress><span class="muted" data-upct>${Math.floor((100 * p.done) / p.total)}%</span></div>` : ""}</div>
    <div class="row">${main}${btn("dismiss-update", t("update_later"), { cls: "small" })}</div>
  </div>`;
}

/** Insert or redraw the banner in place: the check and the download finish at any time, so a full render would steal focus. */
function showUpdateBanner() {
  const host = $("#page");
  if (!host) return;
  $(".update-banner")?.remove();
  host.insertAdjacentHTML("afterbegin", updateBanner());
}

const PAGES = { home: homePage, models: modelsPage, overlay: overlayPage, history: historyPage, about: aboutPage };

const workspaceIcons = {
  home: "M3 10v4m4-8v12m5-15v18m5-15v12m4-8v4",
  overlay: "M2 5h20v14H2z M6 12h5m2 0h5M6 15h12",
  history: "M4 4h16v16H4z M8 8h8m-8 4h8m-8 4h4",
  models: "M12 2 2 7l10 5 10-5zM2 12l10 5 10-5M2 17l10 5 10-5",
  about: "M4 6h6m4 0h6M4 12h10m4 0h2M4 18h2m4 0h10M10 4v4h4V4zM14 10v4h4v-4zM6 16v4h4v-4z",
};

function workspaceLink(id, ready) {
  const active = page === id ? 'class="on" aria-current="page"' : "";
  const warning = id === "models" && !ready ? '<span class="dot warn"></span>' : "";
  return `<button data-act="nav" data-id="${id}" ${active}>
    <svg aria-hidden="true" viewBox="0 0 24 24"><path d="${workspaceIcons[id]}"/></svg>
    ${esc(t("nav_" + id))}${warning}</button>`;
}

function render() {
  const s = snap.settings;
  document.documentElement.lang = s.ui_lang || "en";
  // The terms exist only in Japanese and English.
  termsLang ??= s.ui_lang === "ja" ? "ja" : "en";
  if (!snap.terms_accepted) {
    $("#app").className = "solo";
    $("#app").innerHTML = termsView();
    return loadTerms();
  }
  const { ready } = setupState();
  page ??= ready ? "home" : "models";
  const prev = $("#page");
  const justArmed = snap.armed_id != null && prev?.dataset.armed !== String(snap.armed_id);
  const keep = !justArmed && prev?.dataset.page === page ? prev.scrollTop : 0;
  // A settings change re-renders the page; sections the user opened (<details>) stay open, matched by position.
  const opened = prev?.dataset.page === page ? [...prev.querySelectorAll("details")].map((d) => d.open) : [];
  $("#app").className = "";
  $("#app").innerHTML = `
  <aside>
    <div class="brand"><img src="openlysub.png" alt="" width="28" height="28">OpenlySub</div>
    <nav>${Object.keys(workspaceIcons).map(id => workspaceLink(id, ready)).join("")}</nav>
    <div class="spacer"></div>
  </aside>
  <header class="workspace">
    <h1>${esc(t("nav_" + page))}</h1>
    <button ${snap.deferred ? "disabled" : ""} id="overlay-toggle" class="ovtoggle${snap.overlay_visible ? " on" : ""}" role="switch" aria-checked="${snap.overlay_visible ? "true" : "false"}" title="${esc(snap.overlay_visible ? t("hide_overlay") : t("show_overlay"))}"><span class="lbl">${t("overlay_toggle")}</span><span class="track"><span class="knob"></span></span></button>
    <p class="hint" role="status">${snap.armed_id != null ? esc(t("armed"))
      : snap.running ? `<span class="dot live"></span>${t(["starting", "stopping"].includes(snap.phase) ? snap.phase : snap.deferred ? "srt_listening" : snap.recording ? "record_active" : "live")}`
      : !ready ? t("need_setup") : page === "history" ? t("record_idle") : ""}</p>
    ${recordingHeader(ready)}
  </header>
  <section id="page" data-page="${page}" data-armed="${snap.armed_id ?? ""}">${snap.armed_id != null ? cueGuide() : ""}${updateBanner()}${PAGES[page]()}</section>`;
  attachHelp($("#page"));
  $("#page").querySelectorAll("details").forEach((d, i) => { if (opened[i]) d.open = true; });
  $("#page").scrollTop = keep;
  if (page === "overlay") paintSample();
  drawHistory();
  if (page === "about") { loadTerms(); loadLog(); }
  syncPreview();
}

/**
 * Keep a sample subtitle on the overlay while this page is open and translation is stopped,
 * so font size, font, background opacity and the other appearance settings can be checked live.
 * Real subtitles win: the overlay ignores the preview once a caption arrives.
 */
let previewOn = false, previewPending = false;
async function syncPreview() {
  const on = !!snap && snap.terms_accepted && page === "overlay" && !snap.running;
  if (previewPending || on === previewOn) return;
  previewPending = true;
  try {
    await invoke("set_overlay_preview", { on });
    previewOn = on;
  } catch (error) {
    toast(errText(error), "error");
    return;
  } finally {
    previewPending = false;
  }
  // The user may have navigated while the command was in flight.
  if (snap) syncPreview();
}

async function loadTerms() {
  const el = $("#terms");
  if (el) el.textContent = await invoke("terms_text", { lang: termsLang });
}

function drawHistory() {
  showCaption();
  const reviewButton = $('[data-act="review-open"]');
  if (reviewButton) reviewButton.disabled = snap.running || hist.length === 0;
  for (const el of document.querySelectorAll("[data-hist]")) {
    const rows = hist.slice(-Number(el.dataset.hist)).reverse();
    el.innerHTML = rows.length ? rows.map((e) => `<div><div class="src">${esc(e.source)}</div>${esc(e.translation)}</div>`).join("") : `<p class="muted">${t("no_history")}</p>`;
  }
}
function resetHistory(id) {
  if (id <= historySession) return;
  stopReviewPlayback();
  historyReview = null;
  if (latestCaption?.session_id < id) latestCaption = null;
  srtProgress = "";
  historySession = id;
  historyRevision = 0;
  hist = [];
  if (snap) drawHistory();
}

async function loadHistory() {
  const result = await invoke("history_snapshot");
  if (result.session_id < historySession) return;
  resetHistory(result.session_id);
  if (result.revision < historyRevision) return;
  historyRevision = result.revision;
  hist = result.entries;
  drawHistory();
}

// --- events ---
/**
 * Appearance sliders and color pickers emit an `input` event for every step of a drag. A full
 * refresh there would drop the control and a toast for every step would bury the screen, so they
 * are saved quietly at most once per interval; the overlay applies them live through the
 * `settings` event save_settings emits. The final value is flushed on `change`.
 */
const APPEARANCE_SAVE_MS = 80;
let appearanceTimer = null;
let appearanceSavedAt = 0;
let appearanceErrorShown = false;
// Every writer captures its own edit. A failed edit invalidates queued copies
// derived from it, including any pending drag. Restore the committed snapshot.
let writeTail = Promise.resolve(), writeEpoch = 0, editId = 0;
function saveSettings() {
  const settings = structuredClone(snap.settings);
  const epoch = writeEpoch;
  editId++;
  const write = writeTail.then(async () => {
    if (epoch !== writeEpoch) throw new Error("Settings changed. Retry the edit.");
    try {
      snap.settings_revision = await invoke("save_settings", { settings, expectedRevision: snap.settings_revision });
    } catch (error) {
      try {
        const current = await invoke("snapshot");
        snap.settings = current.settings;
        snap.settings.overlay = overlayConfig(snap.settings.overlay);
        snap.settings_revision = current.settings_revision;
        if (!snap.settings.ui_lang) snap.settings.ui_lang = detectUiLang(navigator.languages);
        render();
      } finally {
        writeEpoch++;
        if (appearanceTimer) { clearTimeout(appearanceTimer); appearanceTimer = null; }
      }
      throw error;
    }
  });
  writeTail = write.catch(() => {});
  return write;
}
function saveAppearance() {
  if (!snap) return;
  appearanceSavedAt = Date.now();
  saveSettings()
    .then(
      () => { appearanceErrorShown = false; },
      (e) => {
        // One toast per failure streak: a drag would otherwise bury the screen in errors.
        if (appearanceErrorShown) return;
        appearanceErrorShown = true;
        toast(errText(e), "error");
      },
    );
}
function saveAppearanceSoon() {
  editId++;
  if (appearanceTimer) return;
  appearanceTimer = setTimeout(() => { appearanceTimer = null; saveAppearance(); }, Math.max(0, APPEARANCE_SAVE_MS - (Date.now() - appearanceSavedAt)));
}
function flushAppearance() {
  if (appearanceTimer) { clearTimeout(appearanceTimer); appearanceTimer = null; }
  if (snap) saveAppearance();
}
/** Saves and waits for a pending appearance change, so a snapshot cannot overwrite a drag in progress. */
async function settleAppearance() {
  if (appearanceTimer) { clearTimeout(appearanceTimer); appearanceTimer = null; saveAppearance(); }
  const pending = writeTail;
  await pending;
  if (pending !== writeTail || appearanceTimer) return settleAppearance();
}
/** Applies one appearance control to the in-memory settings and updates its readout. */
function applyAppearance(el) {
  if (!snap) return;
  const v = el.dataset.t === "range" ? Number(el.value) : el.value;
  set(snap.settings, el.dataset.k, v);
  const shown = fmtValue(el.dataset.fmt, v);
  const out = el.closest(".ctl")?.querySelector("output, code");
  if (out) out.textContent = shown;
  if (el.type === "range") el.setAttribute("aria-valuetext", shown);
  paintSample();
  saveAppearanceSoon();
}
document.addEventListener("input", (ev) => {
  const el = ev.target;
  if (el.dataset.live) applyAppearance(el);
  if (el.dataset.reviewText !== undefined && historyReview) {
    const index = Number(el.dataset.reviewText);
    updateHistoryReview(index, { translation: el.value });
    el.closest("[data-review-row]").querySelector('[data-act="review-reset"]').disabled = !historyReview.edits.has(index);
  }
});
document.addEventListener("change", (ev) => {
  const el = ev.target;
  if (el.id === "theme") {
    theme = el.value;
    document.documentElement.dataset.theme = theme;
    try { localStorage.setItem("openlysub.theme", theme); } catch {}
    return;
  }
  if (el.id === "agree") return ((agreed = el.checked), ($('[data-act="accept"]').disabled = !agreed));
  if (el.id === "review-audio-next") {
    const enabled = el.checked;
    busy.add("review-audio-next");
    render();
    invoke("set_review_audio_next", { enabled })
      .then(refresh)
      .catch((error) => toast(errText(error), "error"))
      .finally(() => { busy.delete("review-audio-next"); render(); });
    return;
  }
  const k = el.dataset.k;
  if (!k) return;
  if (el.dataset.live) { applyAppearance(el); flushAppearance(); return; }
  const type = el.dataset.t;
  let v = el.value;
  if (k === "hotkey") {
    v = keyLabel(v).replaceAll(" + ", "+").replace(/\bWin\b/g, "Super");
    el.value = keyLabel(v);
  }
  if (type === "check") v = el.checked;
  else if (type === "number") {
    v = Number(v);
    if (el.value === "" || Number.isNaN(v)) return toast(t("invalid_number"), "error");
  } else if (type === "nullable-number") v = v === "" ? null : Number(v);
  else if (type === "nullable") v = v || null;
  else if (type === "glossary") v = v.split("\n").map((l) => l.split("=").map((x) => x.trim())).filter((p) => p.length === 2 && p[0] && p[1]);
  if (k === "vad.preset") {
    const scene = scenePreset(v);
    if (scene?.values) saveVad({ ...scene.values }, scene).catch((e) => toast(errText(e), "error"));
    return;
  }
  if (k.startsWith("vad.")) return saveVad({ ...snap.settings.vad, preset_id: null, [k.slice(4)]: v }).catch((e) => toast(errText(e), "error"));
  if (["selection.vad", "selection.asr", "session.source_lang"].includes(k)) {
    snap.settings.session.review_f1 = false;
  }
  if (k === "selection.vad") snap.settings.vad.preset_id = null;
  if (k === "source.kind") snap.settings.source = { kind: v, device: null };
  else set(snap.settings, k, v);
  // Number inputs accept typed values outside their min/max; normalize before saving so the file
  // holds the same values the overlay clamps to.
  if (k.startsWith("overlay.")) snap.settings.overlay = overlayConfig(snap.settings.overlay);
  persist();
});

function modelKey() {
  const s = snap.settings;
  return JSON.stringify([s.models_dir, s.selection, s.asr_device, s.translator_device, s.tier]);
}

async function act(name, id, el) {
  if (name === "calibrate") return calibrate();
  if (name === "cue-srt" || name === "cancel-arm") {
    await invoke(name === "cue-srt" ? "cue_srt" : "cancel_arm", {id:snap.armed_id});
    return refresh();
  }
  if (name === "start-srt" || name === "recover-srt") return saveRecording(name === "recover-srt");
  if (name === "complete-srt") return invoke("complete_srt", { sessionId: snap.session_id });
  if (name === "jump-catalog") {
    const list = $("#model-catalog");
    if (list) {
      $("#page").scrollTop += list.previousElementSibling.getBoundingClientRect().top - $("#page").getBoundingClientRect().top - 12;
      list.querySelector(".on").focus({preventScroll:true});
    }
    return;
  }
  if (name === "nav") { if (id !== "history") stopReviewPlayback(); page = id; return render(); }
  if (name === "review-open") {
    const review = await invoke("begin_history_review");
    if (snap.running || review.session_id !== historySession || review.revision < historyRevision) return;
    historyReview = { ...review, playable: new Set(review.playable), edits: new Map() };
    return;
  }
  if (name === "review-close") { stopReviewPlayback(); historyReview = null; return; }
  if (name === "review-play" || name === "review-play-context") {
    return playReviewAudio(Number(id), name === "review-play-context");
  }
  if (name === "review-clear-audio" && historyReview) {
    const review = historyReview;
    stopReviewPlayback();
    await invoke("clear_history_review_audio", { sessionId: review.session_id });
    review.playable.clear();
    return;
  }
  if (name === "review-exclude" || name === "review-reset") {
    const index = Number(id);
    if (name === "review-reset") historyReview?.edits.delete(index);
    else if (historyReview) updateHistoryReview(index, { excluded: !historyReview.edits.get(index)?.excluded });
    return;
  }
  if (name === "review-export-zh" || name === "review-export-both") {
    const review = historyReview;
    if (!review) return;
    const path = await saveDialog({ defaultPath: "openlysub-reviewed.srt", filters: [{ name: "SRT", extensions: ["srt"] }] });
    if (path) {
      await invoke("export_history_review", {
        path, sessionId: review.session_id, revision: review.revision, edits: [...review.edits.values()], withSource: name === "review-export-both",
      });
      toast(t("exported"));

    }
    return;
  }
  if (name === "book") return openBook();
  if (name === "goto-models") { page = "models"; return render(); }
  if (name === "vad-reset") return saveVad({ ...snap.vad_defaults }, scenePreset("default"));
  if (name === "terms-ja" || name === "terms-en") { termsLang = name.slice(6); return render(); }
  if (name === "accept") {
    await invoke("accept_terms");
    return refresh();
  }
  if (name === "detect") {
    const key = modelKey();
    const d = await invoke("detect");
    if (key !== modelKey()) return refresh();
    snap.settings.tier = d.tier;
    snap.settings.selection = d.selection;
    snap.settings.session.review_f1 = false;
    await saveSettings();
    toast(`${t("detected")}: ${t("tier")} ${tierLabel(d.tier)}`);
  }
  if (name === "download" || name === "download-sound") {
    if (activeDownload || (name === "download-sound" && snap.running)) return;
    const op = { id: crypto.randomUUID(), dir: snap.models_dir };
    activeDownload = op;
    try {
      await invoke("download", { ids: name === "download-sound" ? ["yamnet"] : setupState().downloadable, operation: op.id, directory: op.dir });
      if (snap.models_dir === op.dir) toast(t("download_done"));
    } finally {
      activeDownload = null;
      progress = {};
      await refresh();
    }
    return;
  }
  if (name === "overlay-reset") {
    await invoke("reset_overlay_position");
    toast(t("position_reset"));
  }
  if (name === "source-copy") {
    await navigator.clipboard.writeText(sourceUrl());
    toast(t("copied"));
  }
  if (name === "look" && Object.hasOwn(captionLooks,id)) {
    Object.assign(snap.settings.overlay,captionLooks[id]);
    await persist();
    return;
  }
  if (name === "overlay-reset-appearance") {
    // Click-through is an interaction setting, not a look, so resetting the appearance keeps it.
    const { clickThrough } = snap.settings.overlay;
    snap.settings.overlay = { ...OVERLAY_DEFAULTS, clickThrough };
    await saveSettings();
    toast(t("appearance_reset"));
  }
  if (name === "bench") {
    const key = modelKey();
    const b = await invoke("benchmark");
    if (key !== modelKey()) return refresh();
    benchMsg = `${t("rtf")} · ${b.rtf.toFixed(2)} ${b.rtf < 1 ? "✓" : ""}`;
    if (b.downgraded_to) {
      benchMsg += ` · ${t("downgrade")} → ${tierLabel(b.downgraded_to.tier)}`;
      snap.settings.tier = b.downgraded_to.tier;
      snap.settings.selection = b.downgraded_to.selection;
      snap.settings.session.review_f1 = false;
      await saveSettings();
    }
    toast(t("bench_done"));
  }
  if (name === "toggle") await invoke(snap.running ? "stop" : "start");
  if (name === "delete") { await invoke("delete_model", { id }); toast(t("deleted")); }
  if (name === "dir") {
    const d = await openDialog({ directory: true, defaultPath: snap.models_dir });
    if (d) { snap.settings.models_dir = d; await saveSettings(); toast(t("saved")); }
  }
  if (name === "export-txt" || name === "export-srt") {
    const sessionId = historySession;
    const format = name.slice(7);
    const path = await saveDialog({ defaultPath: `openlysub.${format}`, filters: [{ name: format, extensions: [format] }] });
    if (path) { await invoke("export_history", { path, format, sessionId, withSource: snap.settings.overlay.showSource }); toast(t("exported"));  }
  }
  if (name === "log-copy") {
    await navigator.clipboard.writeText(await invoke("read_log"));
    toast(t("copied"));
  }
  if (name === "log-save") {
    const path = await saveDialog({ defaultPath: "openlysub-log.txt", filters: [{ name: "txt", extensions: ["txt"] }] });
    if (path) { await invoke("save_log", { path }); toast(t("exported")); }
  }
  if (name === "open-release") return invoke("open_url", { url: updateInfo.url }).catch((e) => toast(errText(e), "error"));
  // Not awaited: the banner shows the progress, and the click handler must not hold the page busy meanwhile.
  if (name === "download-update") { downloadUpdate(true); return; }
  if (name === "install-update") return invoke("install_update");
  if (name === "dismiss-update") { updateInfo = null; return render(); }
  await refresh();
}

document.addEventListener("click", async (ev) => {
  const toggle = ev.target.closest("#overlay-toggle");
  if (!toggle || !snap) return;
  const show = !snap.overlay_visible;
  snap.overlay_visible = show;
  drawOverlayToggle();
  try { await invoke("show_overlay", { show }); }
  catch (e) { snap.overlay_visible = !show; drawOverlayToggle(); toast(errText(e), "error"); }
});

document.addEventListener("click", async (ev) => {
  const link = ev.target.closest("a[data-external]");
  if (link) {
    ev.preventDefault();
    invoke("open_url", { url: link.href }).catch((e) => toast(errText(e), "error"));
    return;
  }
  const el = ev.target.closest("[data-act]");
  if (!el || el.disabled) return;
  const { act: name, id } = el.dataset;
  await runAct(name, id, el);
});

/** Runs an action with the page marked busy for it, as a button click does. */
async function runAct(name, id, el) {
  const key = id && name !== "nav" ? `${name}:${id}` : name;
  if (busy.has(key)) return;
  busy.add(key);
  if (snap) render();
  try { await act(name, id, el); }
  catch (e) { toast(errText(e), "error"); }
  finally { busy.delete(key); if (snap) render(); }
}

listen("download", (e) => {
  const p = e.payload;
  if (!activeDownload || p.operation !== activeDownload.id || snap?.models_dir !== activeDownload.dir) return;
  // The last chunk is emitted before the checksum and the rename, so a late event can be delivered after a
  // refresh already lists the model as downloaded. Keep that row's "Downloaded" state instead of replacing
  // it with a progress bar that would stay until the next render.
  if (snap?.downloaded.includes(p.id)) return;
  progress[p.id] = p;
  // Progress is shown only on the models page. Re-rendering other pages on every chunk replaces the nav
  // buttons between mousedown and mouseup, so clicks are lost until the download ends.
  if (page !== "models") return;
  // Patch the status cell of the row that shows this model. The cell is keyed by model id, so a selection
  // change during the download removes it and leaves nothing to update; switching back re-renders from the
  // recorded progress. Never render() here: rebuilding the page between mousedown and mouseup swallows the
  // click, closes an open <select>, and resets the <details> sections.
  const cell = document.querySelector(`[data-mstatus="${CSS.escape(p.id)}"]`);
  if (!cell) return;
  const bar = cell.querySelector(`[data-prog="${CSS.escape(p.id)}"]`);
  if (!bar) { cell.innerHTML = progressView(p); return; }
  bar.value = p.done;
  const pct = cell.querySelector(`[data-pct="${CSS.escape(p.id)}"]`);
  if (pct) pct.textContent = `${Math.floor((100 * p.done) / p.total)}%`;
});
listen("update-download", (e) => {
  updateProgress = e.payload;
  // Patched in place like the model progress: a render between mousedown and mouseup swallows clicks.
  const bar = $("[data-uprog]");
  if (!bar) return;
  bar.max = e.payload.total;
  bar.value = e.payload.done;
  $("[data-upct]").textContent = `${Math.floor((100 * e.payload.done) / e.payload.total)}%`;
});
listen("srt-progress", ({ payload: [id, done, total] }) => {
  const el = $("#srt-progress");
  if (snap?.session_id !== id) return;
  srtProgress = done + " / " + total;
  if (el) el.textContent = srtProgress;
});
listen("srt-finished", e => toast(t("srt_saved") + " · " + e.payload));
listen("session-phase", () => refresh());
listen("session-reset", (e) => resetHistory(e.payload));
listen("running", () => refresh().then(loadHistory));
listen("overlay-visible", (e) => {
  if (!snap) return;
  snap.overlay_visible = e.payload;
  drawOverlayToggle();
});
listen("vad-fallback", () => toast(t("fire_fallback")));
listen("error", (e) => toast(errText(e.payload), "error"));
listen("caption", ({payload}) => receiveCaption(payload));
refresh().then(loadHistory);
invoke("startup_error").then((e) => e && toast(errText(e), "error"));
attachHelp(document.getElementById("book"));
