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
      ${playable ? btn("review-recheck", t("retry_audio"), {...audioButtonOptions, disabled: audioButtonOptions.disabled || edit?.excluded}) : ""}
      ${esc(edit?.source ?? entry.source)}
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
  if (edit.source === historyReview.entries[index].source) delete edit.source;
  if (!edit.source && edit.translation === null && !edit.excluded) historyReview.edits.delete(index);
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

async function recheckCaption(index) {
  const review = historyReview;
  if (!review?.playable.has(index) || review.edits.get(index)?.excluded) return;
  stopReviewPlayback();
  const original = review.entries[index];
  const edit = review.edits.get(index);
  const dialog = document.createElement("dialog");
  dialog.className = "recheck";
  dialog.setAttribute("aria-labelledby", "recheck-title");
  const pair = (title, row) => `<section><b>${esc(t(title))}</b><p>${esc(row.source)}</p><p>${esc(row.translation)}</p></section>`;
  dialog.innerHTML = `<h2 id="recheck-title">${esc(t("retry_audio"))}</h2>
    <div class="comparison">${pair("retry_original", original)}
      <div aria-live="polite">${esc(t("retry_wait"))}</div>
    </div>
    ${edit ? pair("retry_current", {source:edit.source ?? original.source, translation:edit.translation ?? original.translation}) : ""}
    <div class="row"><button autofocus data-keep>${esc(t("retry_cancel"))}</button>
    <button class="primary" data-apply disabled>${esc(t("retry_apply"))}</button></div>`;
  document.body.append(dialog);
  dialog.onclose = () => dialog.remove();
  dialog.querySelector("[data-keep]").onclick = () => dialog.close();
  const apply = dialog.querySelector("[data-apply]");
  const output = dialog.querySelector("[aria-live]");
  const valid = () => dialog.open && historyReview === review && review.playable.has(index)
    && review.edits.get(index) === edit && !snap.running;
  dialog.showModal();
  try {
    const result = await invoke("recheck_caption", { sessionId: review.session_id, revision: review.revision, index });
    if (!valid()) { dialog.close(); return; }
    if (!result?.source?.trim() || !result.translation?.trim()) throw Error();
    output.innerHTML = pair("retry_suggestion", result);
    apply.disabled = result.source === (edit?.source ?? original.source)
      && result.translation === (edit?.translation ?? original.translation);
    if (apply.disabled) output.append(t("retry_same"));
    apply.onclick = () => {
      if (valid()) {
        updateHistoryReview(index, {source: result.source, translation: result.translation});
        render();
      }
      dialog.close();
    };
  } catch {
    output.textContent = t("retry_failed");
  }
}
