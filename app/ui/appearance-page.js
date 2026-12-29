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
