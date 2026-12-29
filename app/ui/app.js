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
  return pairs.map(([v, l, unavailable]) => `<option value="${esc(v)}" ${unavailable ? "disabled" : ""} ${String(v) === String(cur ?? "") ? "selected" : ""}>${esc(l)}</option>`).join("");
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

/** The sidebar switch mirrors the overlay window; patch it in place instead of a full render. */
function drawOverlayToggle() {
  const el = $("#overlay-toggle");
  if (!el || !snap) return;
  const on = !!snap.overlay_visible;
  el.classList.toggle("on", on);
  el.setAttribute("aria-checked", String(on));
  el.title = on ? t("hide_overlay") : t("show_overlay");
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
    if (scene?.values && !scene.disabled) saveVad({ ...scene.values }, scene).catch((e) => toast(errText(e), "error"));
    return;
  }
  if (k.startsWith("vad.")) return saveVad({ ...snap.settings.vad, preset_id: null, [k.slice(4)]: v }).catch((e) => toast(errText(e), "error"));
  if (["selection.vad", "selection.asr", "session.source_lang"].includes(k)) {
    snap.settings.speed_priority = false; snap.settings.session.review_f1 = false;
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
  if (name === "review-recheck") return recheckCaption(Number(id));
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
  if (name === "vad-reset") {
    const standard = scenePreset("default");
    return saveVad({ ...snap.vad_defaults }, standard.disabled ? null : standard);
  }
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
    snap.settings.speed_priority = false; snap.settings.session.review_f1 = false;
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
      snap.settings.speed_priority = false; snap.settings.session.review_f1 = false;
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
