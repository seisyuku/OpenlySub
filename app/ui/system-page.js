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
