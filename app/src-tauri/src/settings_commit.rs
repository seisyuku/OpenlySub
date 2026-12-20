use super::*;
use std::path::Path;

pub(super) fn load(path: &Path) -> std::io::Result<Settings> {
    let mut s: Settings = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => return Err(e),
        Ok(j) => match serde_json::from_str(&j) {
            Ok(s) => s,
            Err(e) => {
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
