function openBook() {
  const dialog = document.getElementById("book");
  if (!dialog.dataset.ready) {
    initializeBook(dialog);
    dialog.dataset.ready = "true";
  }
  document.getElementById("book-example").open = false;
  dialog.showModal();
  dialog.scrollTop = 0;
  dialog.updatePreview();
}

function initializeBook(dialog) {
  const el = id => dialog.querySelector("#" + id);
  const draftKey = "openlysub.review.glossary.draft";
  const backupKey = "openlysub.review.glossary.previous";
  const current = () => (snap.settings.session.glossary || []).map(pair => pair.join("=")).join("\n");
  let saving = false;
  const example = "ライオス=萊歐斯\nマルシル=瑪露希爾\nチルチャック=奇爾查克\nセンシ=先西\nファリン=法琳\nグリフィン=獅鷲\n使い魔=使魔\n迷宮=迷宮\n魔物=魔物";
  function request(title){
  return `請為動畫《${title}》整理日文語音即時翻譯使用的日文→台灣繁體中文詞彙表。
優先收錄作品範圍內確有出現的人名、地名、組織、物種、道具及特殊術語。沿用日文台詞中的實際字形及片假名，避免把一般詞或同音詞當作人名。只收錄有把握的條目，不確定的請略過，勿為湊數加入其他集數的內容。優先採用可確認的台灣授權版本譯名，無法確認時略過。若我另有指定譯法，優先採用我的版本。
只輸出純文字，每行一組「日文原文=繁中譯名」，使用一個半形等號。每個原文只給一個譯名，不加標題、編號、註解、讀音、引號、Markdown 或程式碼框。不同原文字形須各列一行。不要輸出整句台詞或劇情摘要。`;}
  function merge(base,manual){
   const entries=new Map(),issues=[],audit=[];
   for(const [label,raw,custom] of [['AI 助手回覆',base,false],['自訂',manual,true]]){
    const seen=new Map();
    raw.split(/\r\n?|\n/).forEach((line,i)=>{
     line=line.trim();
     if(!line||/^```(?:txt|text|plaintext)?$/i.test(line))return;
     const where=label+'第 '+(i+1)+' 行';
     const remove=custom&&line.startsWith('-')&&!line.includes('=');
     const parts=remove?[line.slice(1).trim(),null]:line.split('=').map(x=>x.trim());
     const [key,value]=parts;
     if(parts.length!==2||!key||(!remove&&!value)||/[＝\u0000-\u001f]|<\|plamo:|^([-*•]\s|\d+[.)、]\s*)/i.test(line)){
      issues.push(where+' 請使用 原文=譯文，並移除編號及多餘符號。');return;
     }
     if(seen.has(key)){
      if(seen.get(key)!==value)issues.push(where+' 「'+key+'」在同一區有不同設定，請保留一條。');
      else audit.push('合併重複詞「'+key+'」');
      return;
     }
     seen.set(key,value);
     if(remove){entries.delete(key);audit.push('排除「'+key+'」');return;}
     if(custom&&entries.has(key)&&entries.get(key)!==value)audit.push(key+'：'+entries.get(key)+' → '+value);
     entries.set(key,value);
    });
   }
   return {issues,audit,size:entries.size,text:Array.from(entries,([k,v])=>k+'='+v).join('\n')};
  }
  function showCorrection() {
   const session = snap.settings.session;
   const entry = (session.glossary || []).find(([key, value]) => key === "センシ" && value.trim());
   const control = el("example-correction");
   control.checked = !!session.senshi_correction;
   control.disabled = saving || snap.running;
   el("example-label").textContent = t("senshi");
   el("example-state").textContent = !entry ? t("senshi_missing") :
     session.target_lang !== "zh-hant" ? t("senshi_lang") :
     `センシ → ${entry[1]} · ${t("senshi_note")}`;
  }
  dialog.syncCorrection = showCorrection;
  function render(){
   showCorrection();
   el('status').textContent='';
   const title=el('title').value.trim();
   el('prompt').value=request(title);el('ask').disabled=!title;
   const result=merge(el('base').value,el('manual').value);
   el('issues').textContent=result.issues.join('\n');
   el('applied-count').textContent='目前套用 '+(snap.settings.session.glossary || []).length+' 詞';
   el('count').textContent=result.size+' 詞';
   el('audit').textContent=result.audit.join('　');
   el('result').value=result.issues.length?'':result.text;
   el('copy').disabled=el('download').disabled=!el('result').value;
   el('use').disabled=saving||!el('result').value;
   el('undo').disabled=saving||!localStorage.getItem(backupKey);
   try { localStorage.setItem(draftKey,JSON.stringify(state())); }
   catch { el('status').textContent='無法儲存本機草稿，請另存詞彙表（JSON）。'; }
  }
  function state(){return {format:'OpenlySub-glossary-v1',title:el('title').value,base:el('base').value,manual:el('manual').value};}
  function replaceAllFields(data){
   if(data?.format!=='OpenlySub-glossary-v1'||!['title','base','manual'].every(k=>typeof data[k]==='string'))throw Error('請選擇本頁另存的詞彙表（JSON）。');
   if((el('base').value||el('manual').value)&&!confirm('將替換目前作品和兩區內容。已儲存需要保留的編輯嗎？'))return;
   for(const k of ['title','base','manual'])el(k).value=data[k];
   render();
  }
  function download(content,ext){
   const a=document.createElement('a');
   a.href=URL.createObjectURL(new Blob([content],{type:'text/plain;charset=utf-8'}));
   a.download=(el('title').value.trim()||'OpenlySub').replace(/[\\/:*?"<>|]/g,'_')+'.'+ext;
   a.click();setTimeout(()=>URL.revokeObjectURL(a.href),3000);
  }
  async function copy(id){
   try{await navigator.clipboard.writeText(el(id).value);el('status').textContent='已複製';}
   catch{if(id==='prompt')el('details').open=true;el(id).focus();el(id).select();el('status').textContent='已選取內容，請按 Ctrl + C 複製。';}
  }
  for(const k of ['title','base','manual'])el(k).oninput=render;
  el('sample').onclick=()=>replaceAllFields({format:'OpenlySub-glossary-v1',title:'迷宮飯 第 22 集',base:example,manual:''});
  el('ask').onclick=()=>copy('prompt');
  el('copy').onclick=()=>copy('result');
  el('download').onclick=()=>download(el('result').value,'txt');
  el('save').onclick=()=>download(JSON.stringify(state(),null,2),'json');
  for(const [button,id] of [['open','file'],['importText','txt']]){
   el(button).onclick=()=>el(id).click();
   el(id).onchange=async()=>{
    const file=el(id).files[0];if(!file)return;
    try{
     const text=await file.text();
     if(id==='file')replaceAllFields(JSON.parse(text));
     else if(!el('base').value||confirm('用檔案內容替換AI 助手回覆區？自訂詞條會保留。')){el('base').value=text;render();}
    }catch(e){el('status').textContent='無法載入檔案。'+e.message;}
    finally{el(id).value='';}
   };
  }

  el("current").onclick = () => {
    if (el("manual").value && !confirm("以目前詞彙表取代自訂區內容？")) return;
    el("manual").value = current();
    render();
  };
  el("dismiss").onclick = () => dialog.close();
  dialog.oncancel = event => { if (saving) event.preventDefault(); };
  dialog.updatePreview = render;
  async function apply(undo) {
    if (saving) return;
    if (snap.running) {
      el("status").textContent = "請先停止翻譯再變更作品詞彙表。";
      return;
    }
    const before = structuredClone(snap.settings.session.glossary || []);
    const next = undo ? JSON.parse(localStorage.getItem(backupKey)) :
      el("result").value.split("\n").map(line => line.split("="));
    if (!Array.isArray(next) || !next.every(p => Array.isArray(p) && p.length===2 && p.every(x=>typeof x==="string" && x.trim()))) return;
    if (!confirm("將目前的 " + before.length + " 詞替換成 " + next.length + " 詞？")) return;
    saving = true;
    showCorrection();
    el("dismiss").disabled = el("use").disabled = el("undo").disabled = true;
    try {
      if (!undo) localStorage.setItem(backupKey, JSON.stringify(before));
      snap.settings.session.glossary = next;
      await saveSettings();
      if (undo) localStorage.removeItem(backupKey);
      dialog.close();
      toast(t("saved"));
      await refresh();
    } catch (error) {
      el("status").textContent = errText(error);
    } finally {
      saving = false;
      showCorrection();
      el("dismiss").disabled = false;
      el("use").disabled = !el("result").value;
      el("undo").disabled = !localStorage.getItem(backupKey);
    }
  }
  el("use").onclick = () => apply(false);
  el("undo").onclick = () => apply(true);
  const draft = localStorage.getItem(draftKey);
  if (draft) {
    try { replaceAllFields(JSON.parse(draft)); }
    catch { el("status").textContent = "草稿無法讀取，請重新開啟詞彙表。"; }
  } else {
    el("manual").value = current();
  }
}
