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
