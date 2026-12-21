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
const esc = (s) => String(s ?? "").replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);
/** Backend errors may be codes such as E_MACOS_PERMISSION or E_MACOS_AUDIO|detail; localize known codes and keep unknown ones verbatim. */
function errText(e) {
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
  return `<label class="f"><span>${esc(label)}</span><input type="${kind}" data-k="${path}" data-t="${kind}" value="${esc(v)}" ${extra}></label>`;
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
  const missing = sel ? [sel.vad, sel.asr, sel.translator].filter((id) => !snap.downloaded.includes(id)) : [];
  return { sel, downloadable: missing, ready: !!sel && missing.length === 0 };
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

function modelsPage() {
  const { sel, downloadable, ready } = setupState();
  const s = snap.settings;
  const total = downloadable.reduce((a, id) => a + model(id).size, 0);
  const cached = snap.hardware;
  const hw = cached?.hardware;
  const checked = cached?.detected_at > 0 ? `${t("last_checked")} ${new Date(cached.detected_at * 1000).toLocaleDateString(s.ui_lang || "en")} · ` : "";
  const step = (n, done, locked, title, body) =>
    `<div class="step ${done ? "done" : ""} ${locked ? "locked" : ""}"><div class="num">${done ? "✓" : n}</div><div class="body"><h3>${esc(title)}</h3>${body}</div></div>`;
  return `<h2>${t("models")}</h2><p class="muted">${t("models_intro")}</p>
  ${step(1, !!sel, false, t("step_detect"), `<p class="muted">${t("step_detect_desc")}</p>
    <div class="row">${btn("detect", sel ? t("redetect") : t("detect"), { cls: sel ? "" : "primary" })}
    ${s.tier ? `<span class="badge">${t("tier")}: ${esc(s.tier)}</span>` : ""}</div>
    ${hw ? `<p class="muted small">${esc(checked + hw.cpu_name)} · ${hw.cpu_threads} threads · RAM ${(hw.ram_mb / 1024).toFixed(0)} GB · GPU ${esc(hw.gpu ? `${hw.gpu.name} (${(hw.gpu.vram_mb / 1024).toFixed(1)} GB${hw.gpu.unified ? ", unified" : ""})` : "none")}</p>` : ""}`)}
  ${step(2, ready, !sel, t("step_download"), sel
    ? `<p class="muted">${t("step_download_desc")}</p>
      ${modelRow("asr", "asr")}${modelRow("translator", "translator")}${modelRow("vad", "vad")}
      ${snap.gpu_build ? "" : `<p class="muted small">${t("gpu_build_cpu")}</p>`}
      ${snap.running ? `<p class="muted small">${t("model_restart_note")}</p>` : ""}
      ${downloadable.length ? `<div class="row">${btn("download", busy.has("download") ? t("downloading") : `${t("download")} (${gb(total)})`, { cls: "primary" })}</div>` : ""}`
    : `<p class="muted">${t("step_locked")}</p>`)}
  ${step(3, !!benchMsg, !ready, t("step_bench"), `<p class="muted">${t("step_bench_desc")}</p>
    <div class="row">${btn("bench", busy.has("bench") ? t("benchmarking") : t("benchmark"), { disabled: !ready })}${benchMsg ? `<span>${esc(benchMsg)}</span>` : ""}</div>`)}
  <details class="card"><summary>${t("advanced")}</summary>
    <div class="f"><span>${t("models_dir")}</span><div class="row"><code>${esc(snap.models_dir)}</code>${btn("dir", t("change"), { cls: "small" })}</div></div>
  </details>`;
}

function vadCard() {
  const vad = snap.settings.vad;
  const { silence_ms, threshold_percent } = vad;
  const defaults = snap.vad_defaults;
  const locked = snap.running || busy.has("toggle") || busy.has("vad-save");
  const threshold = (percent) => (percent / 100).toFixed(2);
  const defaultLabel = (label, isDefault) => isDefault ? `${label} (${t("default_dev")})` : label;
  const silences = snap.vad_silence_options.map((ms) => [ms, defaultLabel(`${ms} ms`, ms === defaults.silence_ms)]);
  const thresholds = snap.vad_threshold_options.map((pct) => [pct, defaultLabel(threshold(pct), pct === defaults.threshold_percent)]);
  const presets = [["default", defaults], ...snap.vad_presets];
  const recovery = snap.settings.session.recover_short_turns;
  const matches = ([id, values]) =>
    (id !== "anime" || recovery) && (id !== "default" || !recovery) &&
    Object.keys(defaults).every((key) => key === "preset_id" || values[key] === vad[key]);
  const matched = presets.find((preset) => preset[0] === vad.preset_id && matches(preset)) ?? presets.find(matches);
  const presetOpts = presets.map(([id]) => [id, t(`vad_preset_${id}`)]);
  if (!matched) presetOpts.push(["", t("vad_preset_custom")]);
  const numbers = (label, key, values, format) =>
    select(t(label), `vad.${key}`, opts(values.map((v) => [v ?? "", format(v)]), vad[key]), "nullable-number", locked);
  const disabled = t("vad_min_off");
  return card(t("vad_tuning"), `
    ${select(t("vad_preset"), "vad.preset", opts(presetOpts, matched?.[0]), "str", locked)}
    ${select(t("vad_silence"), "vad.silence_ms", opts(silences, silence_ms), "number", locked)}
    ${select(t("vad_threshold"), "vad.threshold_percent", opts(thresholds, threshold_percent), "number", locked)}
    <p class="muted small"><code>${silence_ms} ms · ${esc(t("vad_start"))} ${threshold(threshold_percent)} · ${esc(t("vad_continue"))} ${threshold(threshold_percent - 15)}</code></p>
    <details${vadDetailsOpen ? " open" : ""} data-vad-details><summary>${esc(t("vad_advanced"))}</summary>
      ${numbers("vad_min_speech", "min_speech_ms", snap.vad_min_speech_options, (ms) => ms ? `${ms} ms` : disabled)}
      ${numbers("vad_pad", "pad_ms", snap.vad_pad_options, (ms) => ms === null ? t("vad_pad_legacy") : `${ms} ms`)}
      ${numbers("vad_max", "max_speech_s", snap.vad_max_options, (seconds) => `${seconds} s`)}
      ${numbers("vad_batch", "batch_frames", snap.vad_batch_options, (frames) => `${frames * 32} ms`)}
    </details>
    <p class="muted small">${esc(t(snap.running ? "vad_stop_to_edit" : "vad_next_start"))}</p>
    ${btn("vad-reset", t("vad_reset"), { cls: "small", disabled: locked || matched?.[0] === "default" })}`);
}

let vadDetailsOpen = false;
document.addEventListener("toggle", (event) => {
  if (event.target.hasAttribute("data-vad-details")) vadDetailsOpen = event.target.open;
}, true);

async function saveVad(vad, recoverShortTurns = snap.settings.session.recover_short_turns) {
  if (snap.running || busy.has("toggle") || busy.has("vad-save")) return;
  busy.add("vad-save");
  snap.settings.vad = vad;
  snap.settings.session.recover_short_turns = recoverShortTurns;
  render();
  try { await persist(); }
  finally { busy.delete("vad-save"); render(); }
}

const srt = { deferred: false, name: "", offset_ms: "0", translated: true, bilingual: true };
let srtFolder = "";
document.addEventListener("input", ({ target }) => {
  const key = target.dataset.srt;
  if (key && Object.hasOwn(srt, key)) srt[key] = target.type === "checkbox" ? target.checked : target.value;
  if (key === "deferred") $("#srt-help").textContent = t(srt.deferred ? "srt_explain" : "srt_help");
});

function finishSrtLabel() {
  if (!snap.deferred) return t(snap.phase === "stopping" ? "stopping" : "srt_finish");
  return t(snap.phase === "stopping" ? "srt_processing" : "srt_output");
}

function recordingPanel(ready) {
  if (snap.recording) {
    return card(t("srt_title"), `<p>${esc(srtFolder)}</p><p class="muted small">${t(snap.deferred ? "srt_wait" : "srt_stop_note")}</p>
      ${btn("complete-srt", finishSrtLabel(), { cls: "primary", disabled: snap.phase !== "running" })}`);
  }
  if (snap.running) return "";
  return `<details class="card" id="srt-options" ${srtExpanded ? "open" : ""}>
    <summary>${t("srt_title")}</summary>
    <label class="chk"><input type="checkbox" data-srt="deferred" ${srt.deferred ? "checked" : ""}> ${t("srt_experimental")}</label>
    <p id="srt-help" class="muted small">${t(srt.deferred ? "srt_explain" : "srt_help")}</p>
    <label class="f"><span>${t("srt_name")}</span><input type="text" data-srt="name" value="${esc(srt.name)}" placeholder="OpenlySub"></label>
    <label class="f"><span>${t("srt_offset")}</span><input type="number" data-srt="offset_ms" value="${esc(srt.offset_ms)}" step="1"></label>
    <div class="row">
      <label class="chk"><input type="checkbox" data-srt="translated" ${srt.translated ? "checked" : ""}> ${t("srt_translated")}</label>
      <label class="chk"><input type="checkbox" data-srt="bilingual" ${srt.bilingual ? "checked" : ""}> ${t("srt_both")}</label>
    </div>
    <div class="row">
      ${btn("start-srt", t("srt_start"), { cls: "primary", disabled: !ready || busy.has("vad-save") })}
      ${btn("recover-srt", t("srt_recover"))}
    </div>
    <p class="muted small">${t("srt_restore_help")}</p>
  </details>`;
}
let srtExpanded = false;
document.addEventListener("toggle", ({ target }) => {
  if (target.id === "srt-options") srtExpanded = target.open;
}, true);

async function saveRecording(recover) {
  const offset_ms = Number(srt.offset_ms);
  if (!Number.isInteger(offset_ms) || Math.abs(offset_ms) > 86400000 || !(srt.translated || srt.bilingual)) {
    throw "E_SRT_OPTIONS";
  }
  const path = recover && await openDialog({ filters: [{ name: "captions.jsonl / source.jsonl", extensions: ["jsonl"] }] });
  if (recover && !path) return;
  const directory = await openDialog({ directory: true });
  if (!directory) return;
  const name = srt.name.trim() || "OpenlySub-" + new Date().toISOString().replace(/[:.]/g, "-");
  const options = { ...srt, name, directory, offset_ms };
  if (recover) {
    const count = await invoke("recover_srt", { path, options });
    toast(t("srt_saved") + " · " + count);
  } else {
    await settleAppearance();
    srtFolder = directory + "/" + name;
    await invoke("start_srt", { options });
    srt.deferred = false;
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
  const picker = s.source.kind === "app" ? `${select(t("app"), "source.device", opts(appOpts, s.source.device), "nullable")}<p class="muted small">${t("app_audio_note")}</p>`
    : macSystem ? `<p class="muted small">${t("system_audio_note")}</p>`
    : select(t("device"), "source.device", opts([["", t("default_dev")], ...devs.map((d) => [d, d])], s.source.device), "nullable");
  const glossary = (s.session.glossary || []).map(([a, b]) => `${a}=${b}`).join("\n");
  return `<h2>${t("home")}</h2>
  ${ready ? "" : `<div class="banner"><span>${t("need_setup_long")}</span>${btn("goto-models", t("goto_models"), { cls: "primary" })}</div>`}
  <div class="grid2">
    <div>
    ${card(t("input"), `${select(t("source"), "source.kind", opts([["system", t("system")], ["app", t("app_audio")], ["mic", t("mic")]], s.source.kind))}
      ${picker}
      <label class="chk"><input type="checkbox" id="review-audio-next"
        ${snap.review_audio_next ? "checked" : ""}
        ${snap.running || busy.has("review-audio-next") || busy.has("toggle") ? "disabled" : ""}>
        ${esc(t("review_audio_next"))}</label>
      ${snap.running ? `<p class="muted small">${t("input_restart_note")}</p>` : ""}`)}
    ${vadCard()}
    </div>
    ${card(t("languages"), `${select(t("src_lang"), "session.source_lang", langOpts(s.session.source_lang, [["", t("auto")]]), "nullable")}
      ${select(t("tgt_lang"), "session.target_lang", langOpts(s.session.target_lang, [], TARGET_LANGS))}
      ${select(t("alt_lang"), "session.alt_target_lang", langOpts(s.session.alt_target_lang, [], TARGET_LANGS))}`)}
  </div>
  ${recordingPanel(ready)}
  <details class="card"><summary>${t("tuning")}</summary>
    ${select(t("form"), "session.form", opts([["", t("form_default")], ["plain", t("plain")], ["polite", t("polite")]], s.session.form), "nullable")}
    ${field(t("context"), "session.use_context", "check")}
    ${field(t("recover_short_turns"), "session.recover_short_turns", "check")}
    ${diarizeField()}
    ${field(t("topic"), "session.topic", "text", `placeholder="${esc(t("topic_ph"))}"`)}
    <label class="f top"><span>${t("glossary")}</span><textarea data-k="session.glossary" data-t="glossary" placeholder="source=target">${esc(glossary)}</textarea></label>
  </details>
  ${card(t("recent"), `<div class="hist" data-hist="6"></div>`)}`;
}

/** Speaker colors, in builds that can tell speakers apart (the models ship with the app). */
function diarizeField() {
  if (!snap.diarize_build) return "";
  return `<label class="chk"><input type="checkbox" data-k="diarize" data-t="check" ${snap.settings.diarize ? "checked" : ""}> ${esc(t("diarize"))}</label>`;
}

const sourceUrl = () => `http://127.0.0.1:${snap.settings.browser_source_port}/`;

function overlayPage() {
  const s = snap.settings;
  return `<h2>${t("overlay")}</h2>
  <p class="muted small">${t("overlay_preview_note")}</p>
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
  ${card(t("browser_source"), `<p class="muted small">${t("browser_source_note")}</p>
    ${field(t("browser_source_enable"), "browser_source", "check")}
    ${field(t("browser_source_port"), "browser_source_port", "number", 'min="1024" max="65535"')}
    ${s.browser_source ? `<div class="f"><span>${t("browser_source_url")}</span><div class="row"><code>${esc(sourceUrl())}</code>${btn("source-copy", t("copy"), { cls: "small" })}</div></div>` : ""}`)}
  ${card("", field(t("hotkey"), "hotkey"))}`;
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
    <p class="muted small">${t("output_note")}</p>
    ${card("", `<div class="review-list">${rows}</div>`)}`;
  }
  return `<h2>${t("history")}</h2>
  <div class="row">${btn("export-txt", t("export_txt"))}${btn("export-srt", t("export_srt"))}
    ${btn("review-open", t("review_title"), { disabled: snap.running || hist.length === 0 })}
  </div>
  <p class="muted small">${t("output_note")}</p>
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
  return `<h2>${t("about")}</h2>
  ${card("", `<p>OpenlySub · MIT License. Translation: <b>Built with PLaMo</b> (PLaMo 3 Translate, Preferred Networks). Speech: whisper.cpp. VAD: Silero.</p>
    <p class="muted">${t("about_plamo_license")}</p>
    <p><a href="https://github.com/sp-yduck/overlaysubs" data-external>${t("upstream")}</a></p>`)}
  ${snap.updates_enabled ? card(t("updates"), `${field(t("auto_update"), "auto_update", "check")}<p class="muted small">${t("auto_update_note")}</p>`) : ""}
  ${card(t("logs"), `<p class="muted">${t("logs_intro")}</p>
    <div class="row">${btn("log-copy", t("copy"))}${btn("log-save", t("log_save"))}${btn("log-reload", t("log_reload"))}</div>
    <pre class="license" id="log"></pre>`)}
  ${card(t("terms_title"), `<div class="seg">${btn("terms-en", "English", { cls: termsLang === "en" ? "on" : "" })}${btn("terms-ja", "日本語", { cls: termsLang === "ja" ? "on" : "" })}</div>
    <pre class="license" id="terms"></pre>`)}`;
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
  const keep = prev?.dataset.page === page ? prev.scrollTop : 0;
  // A settings change re-renders the page; sections the user opened (<details>) stay open, matched by position.
  const opened = prev?.dataset.page === page ? [...prev.querySelectorAll("details")].map((d) => d.open) : [];
  $("#app").className = "";
  $("#app").innerHTML = `
  <aside>
    <div class="brand">OpenlySub</div>
    <nav>${Object.keys(PAGES).map((p) => `<button data-act="nav" data-id="${p}" class="${p === page ? "on" : ""}">${t("nav_" + p)}${p === "models" && !ready ? ' <span class="dot warn"></span>' : ""}</button>`).join("")}</nav>
    <div class="spacer"></div>
    <button ${snap.deferred ? "disabled" : ""} id="overlay-toggle" class="ovtoggle${snap.overlay_visible ? " on" : ""}" role="switch" aria-checked="${snap.overlay_visible ? "true" : "false"}" title="${esc(snap.overlay_visible ? t("hide_overlay") : t("show_overlay"))}"><span class="lbl">${t("overlay_toggle")}</span><span class="track"><span class="knob"></span></span></button>
    ${snap.recording ? btn("complete-srt", finishSrtLabel(), { cls: "primary", disabled: snap.phase !== "running" }) : ""}
    ${snap.deferred ? '<div id="srt-progress" aria-live="polite"></div>' : btn("toggle", snap.running ? t("stop") : t("start"), { cls: `start ${snap.running ? "running" : "primary"}`, disabled: snap.running ? snap.phase === "stopping" : (!ready || busy.has("vad-save") || busy.has("review-audio-next")) })}
    <p class="hint">${snap.running ? `<span class="dot live"></span>${t(["starting", "stopping"].includes(snap.phase) ? snap.phase : snap.deferred ? "srt_listening" : "live")}` : ready ? `${t("hotkey")}: <code>${esc(s.hotkey)}</code>` : t("need_setup")}</p>
    <select data-k="ui_lang" data-t="str" aria-label="${t("ui_lang")}">${opts([["en", "English"], ["ja", "日本語"], ["zh-hant", "繁體中文"], ["zh-hans", "简体中文"]], s.ui_lang)}</select>
  </aside>
  <section id="page" data-page="${page}">${updateBanner()}${PAGES[page]()}</section>`;
  $("#page").querySelectorAll("details").forEach((d, i) => { if (opened[i]) d.open = true; });
  $("#page").scrollTop = keep;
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
  if (type === "check") v = el.checked;
  else if (type === "number") {
    v = Number(v);
    if (el.value === "" || Number.isNaN(v)) return toast(t("invalid_number"), "error");
  } else if (type === "nullable-number") v = v === "" ? null : Number(v);
  else if (type === "nullable") v = v || null;
  else if (type === "glossary") v = v.split("\n").map((l) => l.split("=").map((x) => x.trim())).filter((p) => p.length === 2 && p[0] && p[1]);
  if (k === "vad.preset") {
    const preset = v === "default" ? snap.vad_defaults : snap.vad_presets.find(([id]) => id === v)?.[1];
    const recoverShortTurns = v === "anime" ? true : v === "default" ? false : undefined;
    if (preset) saveVad({ ...preset }, recoverShortTurns).catch((e) => toast(errText(e), "error"));
    return;
  }
  if (k.startsWith("vad.")) return saveVad({ ...snap.settings.vad, [k.slice(4)]: v }).catch((e) => toast(errText(e), "error"));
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
  if (name === "start-srt" || name === "recover-srt") return saveRecording(name === "recover-srt");
  if (name === "complete-srt") return invoke("complete_srt", { sessionId: snap.session_id });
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
      toast(t("output_note"), "warn");
    }
    return;
  }
  if (name === "goto-models") { page = "models"; return render(); }
  if (name === "vad-reset") return saveVad({ ...snap.vad_defaults }, false);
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
    await saveSettings();
    toast(`${t("detected")}: ${t("tier")} ${d.tier}`);
  }
  if (name === "download") {
    const op = { id: crypto.randomUUID(), dir: snap.models_dir };
    activeDownload = op;
    try {
      await invoke("download", { ids: setupState().downloadable, operation: op.id, directory: op.dir });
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
    benchMsg = `${t("rtf")}: ${b.rtf.toFixed(2)} ${b.rtf < 1 ? "✓" : ""}`;
    if (b.downgraded_to) {
      benchMsg += ` · ${t("downgrade")} → ${b.downgraded_to.tier}`;
      snap.settings.tier = b.downgraded_to.tier;
      snap.settings.selection = b.downgraded_to.selection;
      await saveSettings();
    }
    toast(t("bench_done"));
  }
  if (name === "toggle") await invoke(snap.running ? "stop" : "start");
  if (name === "delete") { await invoke("delete_model", { id }); toast(t("deleted")); }
  if (name === "dir") {
    const d = await openDialog({ directory: true });
    if (d) { snap.settings.models_dir = d; await saveSettings(); toast(t("saved")); }
  }
  if (name === "export-txt" || name === "export-srt") {
    const sessionId = historySession;
    const format = name.slice(7);
    const path = await saveDialog({ defaultPath: `openlysub.${format}`, filters: [{ name: format, extensions: [format] }] });
    if (path) { await invoke("export_history", { path, format, sessionId, withSource: snap.settings.overlay.showSource }); toast(t("exported")); toast(t("output_note"), "warn"); }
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
  if (el && snap?.session_id === id) el.textContent = done + " / " + total;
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
listen("error", (e) => toast(errText(e.payload), "error"));
listen("caption", (e) => { if (e.payload.stage === "final") loadHistory(); });
refresh().then(loadHistory);
invoke("startup_error").then((e) => e && toast(errText(e), "error"));
