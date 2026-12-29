use super::*;
use std::path::Path;

/// Salvage independently typed fields when an old enum value or type is no longer accepted.
/// Keep the original bytes until the next explicit save, with a separate backup for recovery.
fn recover_fields(path: &Path, body: &str) -> std::io::Result<Option<Settings>> {
    use serde_json::{Map, Value};
    use std::io::Write;
    let Ok(Value::Object(fields)) = serde_json::from_str(body) else { return Ok(None) };
    let mut valid = Map::new();
    for (key, value) in fields {
        if matches!(key.as_str(), "session" | "vad") && value.is_object() {
            let mut group = Map::new();
            for (name, item) in value.as_object().unwrap() {
                let probe = serde_json::json!({ (key.clone()): { (name.clone()): item } });
                if serde_json::from_value::<Settings>(probe).is_ok() {
                    group.insert(name.clone(), item.clone());
                }
            }
            valid.insert(key, Value::Object(group));
        } else if serde_json::from_value::<Settings>(serde_json::json!({ (key.clone()): value })).is_ok() {
            valid.insert(key, value);
        }
    }
    let Ok(settings) = serde_json::from_value(Value::Object(valid)) else { return Ok(None) };
    for index in 0.. {
        let ext = if index == 0 { "json.bak".into() } else { format!("json.bak.{index}") };
        let file = path.with_extension(ext);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&file) {
            Ok(mut out) => {
                out.write_all(body.as_bytes())?;
                out.sync_all()?;
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::read(&file).is_ok_and(|old| old == body.as_bytes()) { break; }
            }
            Err(e) => return Err(e),
        }
    }
    log::warn!("Recovered readable settings and preserved a backup.");
    Ok(Some(settings))
}



pub(super) fn load(path: &Path) -> std::io::Result<Settings> {
    let mut s: Settings = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => return Err(e),
        Ok(j) => match serde_json::from_str(&j) {
            Ok(s) => s,
            Err(e) => {
                if let Some(valid) = recover_fields(path, &j)? { valid } else {
                // Keep the unreadable file instead of silently overwriting it on the next save.
                let mut backup = path.with_extension("json.bak");
                let mut index = 0;
                while backup.try_exists()? {
                    index += 1;
                    backup = path.with_extension(format!("json.bak.{index}"));
                }
                std::fs::rename(path, backup)?;
                log::error!("settings.json: {e}; invalid file backed up");
                Settings::default()
                }
            }
        },
    };
    // One-time: turn the removed GPU settings into the per-model choice before anything uses them.
    s.migrate();
    s.vad.normalize();
    if let Some(selection) = s.selection.as_mut() {
        if !speech_asr::SUPPORTED_ASR.contains(&selection.asr.as_str()) {
            selection.asr = speech_asr::WHISPER.into();
        }
    }
    Ok(s)
}

pub(super) fn prepare(st: &App, s: &Settings) -> Result<Option<browser_source::Prepared>, String> {
    if !s.browser_source || st.source_server.lock().unwrap().as_ref().map(browser_source::Server::port) == Some(s.browser_source_port) {
        return Ok(None);
    }
    if s.browser_source_port == 0 { return Err("Invalid browser source port".into()); }
    browser_source::prepare(s.browser_source_port, SOURCE_FILES, st.source_hub.clone())
        .map(Some).map_err(|e| format!("Browser source: 127.0.0.1:{}: {e}", s.browser_source_port))
}

pub(super) fn publish(st: &App, s: &Settings, prepared: Option<browser_source::Prepared>) {
    let mut server = st.source_server.lock().unwrap();
    if !s.browser_source || prepared.is_some() { *server = None; }
    st.source_hub.set_settings(serde_json::json!({ "overlay": s.overlay, "ui_lang": s.ui_lang }).to_string());
    if let Some(pending) = prepared { *server = Some(pending.activate()); }
}

// Do not hold the session settings lock across main-thread shortcut operations.
pub(super) fn commit(
    st: &App, mut s: Settings, expected: u64, dir: &Path,
    registered: impl Fn(&str) -> bool,
    register: impl Fn(&str) -> Result<(), String>,
    unregister: impl Fn(&str) -> Result<(), String>,
    notify: impl FnOnce(&Settings) -> Result<(), String>,
) -> Result<u64, String> {
    let _writer = st.settings_write.try_lock().map_err(|_| "Settings busy")?;
    if let Some(error) = st.settings_read_error.lock().unwrap().clone() {
        return Err(error);
    }
    if expected != st.settings_revision.load(Ordering::Relaxed) {
        return Err("Settings changed. Reload and try again.".into());
    }
    s.vad.normalize();
    let old = st.settings.lock().unwrap().hotkey.clone();
    let server = prepare(st, &s)?;
    let body = serde_json::to_string_pretty(&s).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let remove_old = old != s.hotkey && registered(&old);
    let add_new = !registered(&s.hotkey);
    if add_new { register(&s.hotkey)?; }
    let undo_new = |mut error: String| {
        if add_new {
            if let Err(e) = unregister(&s.hotkey) {
                error.push_str(&format!("; hotkey rollback failed (new): {e}"));
            }
        }
        error
    };
    if remove_old { unregister(&old).map_err(undo_new)?; }
    if let Err(e) = write_export(&dir.join("settings.json"), &body) {
        let mut error = undo_new(e.to_string());
        if remove_old {
            if let Err(e) = register(&old) {
                error.push_str(&format!("; hotkey rollback failed (old): {e}"));
            }
        }
        return Err(error);
    }
    {
        let mut current = st.settings.lock().unwrap();
        publish(st, &s, server);
        *current = s.clone();
        st.settings_revision.store(expected + 1, Ordering::Relaxed);
    }
    notify(&s).map_err(|e| format!("Settings saved, overlay notification failed: {e}"))?;
    Ok(expected + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, fs, net::TcpListener};

    fn isolated(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("os-{}-{name}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn conflict_busy_port_disk_failure_and_retry() {
        let dir = isolated("transaction");
        let path = dir.join("settings.json");
        let st = App::default();
        let old = Settings::default().hotkey;
        let keys = RefCell::new(vec![old.clone()]);
        let attempt = |s, rev| commit(&st, s, rev, &dir,
            |key| keys.borrow().iter().any(|k| k == key),
            |key| {
                if key == "conflict" { return Err("taken".into()); }
                keys.borrow_mut().push(key.to_owned());
                Ok(())
            },
            |key| { keys.borrow_mut().retain(|k| k != key); Ok(()) },
            |s| {
                assert_eq!(load(&path).unwrap().hotkey, s.hotkey);
                assert_eq!(st.settings.lock().unwrap().hotkey, s.hotkey);
                Ok(())
            });
        let mut s = Settings { hotkey: "conflict".into(), ..Settings::default() };
        assert_eq!(attempt(s.clone(), 0).unwrap_err(), "taken");
        let busy = TcpListener::bind("127.0.0.1:0").unwrap();
        s.hotkey = "new".into();
        s.browser_source = true;
        s.browser_source_port = busy.local_addr().unwrap().port();
        assert!(attempt(s.clone(), 0).unwrap_err().contains("Browser source"));
        assert!(!path.exists());
        s.browser_source = false;
        fs::create_dir(&path).unwrap();
        assert!(attempt(s.clone(), 0).is_err());
        assert_eq!(*keys.borrow(), [old.clone()]);
        assert_eq!(st.settings.lock().unwrap().hotkey, old);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir(&path).unwrap();
        assert_eq!(attempt(s.clone(), 0), Ok(1));
        assert!(attempt(Settings::default(), 0).is_err());
        #[cfg(windows)]
        {
            let mut perm = fs::metadata(&path).unwrap().permissions();
            perm.set_readonly(true);
            fs::set_permissions(&path, perm).unwrap();
            assert!(attempt(Settings::default(), 1).is_err());
            assert_eq!(load(&path).unwrap().hotkey, "new");
            let mut perm = fs::metadata(&path).unwrap().permissions();
            perm.set_readonly(false);
            fs::set_permissions(&path, perm).unwrap();
        }
        assert_eq!(attempt(s, 1), Ok(2));
        assert_eq!(*keys.borrow(), ["new"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_compensation_and_committed_notification_error_are_distinct() {
        let dir = isolated("rollback");
        let st = App::default();
        let next = Settings { hotkey: "new".into(), ..Settings::default() };
        let path = dir.join("settings.json");
        let result = commit(&st, next.clone(), 0, &dir, |k| k != "new",
            |_| Ok(()), |_| Err("unregister failed".into()), |_| panic!("published early"));
        assert!(result.unwrap_err().contains("rollback failed (new)"));
        assert!(!path.exists());
        fs::create_dir(&path).unwrap();
        let result = commit(&st, next.clone(), 0, &dir, |k| k != "new",
            |k| if k == "new" { Ok(()) } else { Err("taken".into()) },
            |_| Ok(()), |_| panic!("published early"));
        assert!(result.unwrap_err().contains("rollback failed (old)"));
        assert_eq!(st.settings_revision.load(Ordering::Relaxed), 0);
        fs::remove_dir(&path).unwrap();
        let result = commit(&st, next, 0, &dir, |_| false, |_| Ok(()), |_| Ok(()),
            |_| Err("closed".into()));
        assert!(result.unwrap_err().contains("Settings saved"));
        assert_eq!(st.settings_revision.load(Ordering::Relaxed), 1);
        assert_eq!(load(&path).unwrap().hotkey, "new");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn imported_custom_settings_survive_two_restarts_and_corrupt_input_is_preserved() {
        let root = isolated("migration");
        let dir = root.join("io.github.openlysub");
        let legacy = root.join("io.github.overlaysubs");
        fs::create_dir(&legacy).unwrap();
        fs::write(legacy.join("settings.json"), r#"{"whisper_gpu":false,"vad":{"silence_ms":450,"threshold_percent":45}}"#).unwrap();
        let path = dir.join("settings.json");
        profile::import_config(&dir).unwrap();
        let s = load(&path).unwrap();
        assert_eq!(s.vad.silence_ms, 450);
        let body = serde_json::to_string_pretty(&s).unwrap();
        println!("MIGRATION {} -> {}", fs::read_to_string(&path).unwrap(), serde_json::to_string(&s).unwrap());
        write_export(&path, &body).unwrap();
        for _ in 0..2 {
            profile::import_config(&dir).unwrap();
            assert_eq!(serde_json::to_string_pretty(&load(&path).unwrap()).unwrap(), body);
        }
        fs::write(&path, "{").unwrap();
        assert_eq!(load(&path).unwrap().vad.silence_ms, 350);
        profile::import_config(&dir).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(path.with_extension("json.bak")).unwrap(), "{");
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn damaged_fields_do_not_reset_other_preferences() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("repair-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&dir).unwrap();
    let p = dir.join("settings.json");
    let raw = r#"{"asr_device":"invalid","translator_device":"cpu","models_dir":"D:/模型","hotkey":"F8","ui_lang":"ja","session":{"target_lang":"zh","review_progressive":false,"form":123,"glossary":[["A","B"]]},"vad":{"preset_id":"deprecated","silence_ms":450}}"#;
    fs::write(&p, raw).unwrap();
    fs::write(p.with_extension("json.bak"), "older").unwrap();
    for _ in 0..2 {
        let s = load(&p).unwrap();
        assert_eq!(s.asr_device, Device::Auto);
        assert_eq!(s.translator_device, Device::Cpu);
        assert_eq!(s.hotkey,"F8");
        assert_eq!(s.ui_lang,"ja");
        assert_eq!(s.models_dir,Some(PathBuf::from("D:/模型")));
        assert!(!s.session.review_progressive);
        assert_eq!(s.session.target_lang, "zh-hant");
        assert_eq!(s.session.glossary.len(),1);
        assert_eq!(s.vad.silence_ms,450);
    }
    assert_eq!(fs::read_to_string(&p).unwrap(),raw);
    assert_eq!(fs::read_to_string(p.with_extension("json.bak")).unwrap(),"older");
    assert_eq!(fs::read_to_string(p.with_extension("json.bak.1")).unwrap(),raw);
    assert!(!p.with_extension("json.bak.2").exists());
    fs::remove_dir_all(dir).unwrap();
}
