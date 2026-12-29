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
