function fireNote() {
  if (snap.settings.selection?.vad !== "firered-stream-vad") return "";
  return `<p hidden data-explanation="" class="muted small">${t(snap.downloaded.includes("firered-stream-vad") ? "fire_min" : "fire_fallback")}</p>`;
}

// Resolve a user-selected scene once. Never change models on startup, when
// changing language, or when the user edits an individual endpoint value.
const sceneIds = ["default", "hybrid", "speed", "action"];

function scenePreset(id) {
  if (!sceneIds.includes(id)) return null;
  const standard = id === "default";
  const japanese = id === "hybrid" || id === "speed";
  const silero = "silero-vad-v6.2.0";
  const asr = id === "speed" ? "haas-ja-v1.0" : "whisper-large-v3-turbo";
  const vad = standard ? silero : "firered-stream-vad";
  // Keep preset IDs compatible with previously saved settings.
  const values = standard ? snap.vad_defaults :
    snap.fire_presets?.find(([name]) => name === (japanese ? "anime" : "action"))?.[1];
  const required = [...new Set([asr, vad, silero])];
  const missing = required.filter(key => !snap.downloaded?.includes(key));
  const disabled = !values || !snap.settings.selection || missing.length > 0 ||
    (japanese && snap.settings.session.source_lang !== "ja");
  return { id, values, asr, vad, diarize: !standard, japanese, missing, disabled };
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
  const presets = sceneIds.map(scenePreset);
  const matched = presets.find(({ id, values, asr, vad: detector, diarize, japanese, disabled }) =>
    !disabled && (!snap.diarize_build || diarize === snap.settings.diarize) &&
    Boolean(snap.settings.speed_priority) === (id === "speed") &&
    Boolean(snap.settings.session.review_f1) === japanese &&
    (vad.preset_id ?? null) === (values.preset_id ?? null) && !snap.settings.session.recover_short_turns &&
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
  const missing = [...new Set(presets.flatMap(p => p.missing))];
  const presetOpts = presets.map(({ id, disabled }) => [id, t("vad_preset_" + id), disabled]);
  if (!matched) presetOpts.push(["", t("vad_preset_custom"), true]);
  const numbers = (label, key, values, format) =>
    select(t(label), `vad.${key}`, opts(values.map((v) => [v ?? "", format(v)]), vad[key]), "nullable-number", locked);
  const disabled = t("vad_min_off");
  const technicalNotes = [
    t("scene_models"), snap.diarize_build && t("scene_speakers"),
    t("hybrid_requires"),
    ...presets.map(p => t("vad_preset_" + p.id) + " · " + [p.asr,p.vad].map(modelName).join(" + ")),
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
  if (scene) {
    snap.settings.speed_priority = scene.id === "speed";
    snap.settings.session.review_f1 = scene.japanese;
    snap.settings.session.recover_short_turns = false;
    if (snap.diarize_build) snap.settings.diarize = scene.diarize;
    if (snap.settings.selection) Object.assign(snap.settings.selection, { asr: scene.asr, vad: scene.vad });
  }
  render();
  try { await persist(); }
  finally { busy.delete("vad-save"); render(); }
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
