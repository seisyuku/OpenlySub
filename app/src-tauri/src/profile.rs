use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

fn legacy_dir(dir: &Path) -> Option<PathBuf> {
    (dir.file_name()?.to_str()? == "io.github.openlysub")
        .then(|| dir.with_file_name("io.github.overlaysubs"))
}

pub(crate) fn import_config(config: &Path) -> io::Result<()> {
    let Some(legacy) = legacy_dir(config) else {
        return Ok(());
    };
    for name in ["settings.json", "models.json", "terms-accepted", "hardware.json", "overlay-position.json"] {
        let dest = config.join(name);
        // Also respect the backup left by the settings loader after it finds an invalid file.
        if dest.exists() || (name == "settings.json" && dest.with_extension("json.bak").exists()) {
            continue;
        }
        let bytes = match fs::read(legacy.join(name)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        fs::create_dir_all(config)?;
        let pending = config.join(format!(".{name}.{}.import", std::process::id()));
        let result = (|| {
            let mut file = fs::File::create(&pending)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            // Publish the complete file without replacing a destination created meanwhile.
            match fs::hard_link(&pending, &dest) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                result => result,
            }
        })();
        let _ = fs::remove_file(pending);
        result?;
    }
    Ok(())
}


fn contains_models(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut entries| entries.any(|entry| {
        entry.is_ok_and(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy().to_ascii_lowercase();
            !name.starts_with('.') && !matches!(name.as_str(), "desktop.ini" | "thumbs.db")
                && !name.ends_with(".part") && e.path().is_file()
        })
    }))
}

fn configured_models_dir(profile: &Path) -> Option<PathBuf> {
    let bytes = fs::read(profile.join("settings.json")).ok()?;
    let settings: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let dir = PathBuf::from(settings.get("models_dir")?.as_str()?);
    (dir.is_absolute() && dir.is_dir()).then_some(dir)
}

pub(crate) fn default_models_dir(data: &Path, local: &Path) -> PathBuf {
    let name = data.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let review = name.starts_with("io.github.openlysub.review");
    if !cfg!(windows) || (!review && name != "io.github.openlysub") {
        let models = data.join("models");
        if !models.exists() {
            if let Some(old) = legacy_dir(data).map(|p| p.join("models")).filter(|p| p.is_dir()) {
                return old;
            }
        }
        return models;
    }

    // Explicit settings for this profile are handled by models_dir in main.rs.
    // Review inherits only the installed location, never other stable settings.
    let stable = data.with_file_name("io.github.openlysub");
    let legacy = data.with_file_name("io.github.overlaysubs");
    if review {
        if let Some(custom) = configured_models_dir(&stable) {
            return custom;
        }
    }
    let shared = local.join("OpenlySub").join("Models");
    for dir in [shared.clone(), stable.join("models")] {
        if contains_models(&dir) {
            return dir;
        }
    }
    if review && !stable.join("settings.json").exists() {
        if let Some(custom) = configured_models_dir(&legacy) {
            return custom;
        }
    }
    for dir in [legacy.join("models"), data.join("models")] {
        if contains_models(&dir) {
            return dir;
        }
    }
    shared
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn review_inherits_installed_models_and_custom_location() {
        let root = std::env::temp_dir().join(format!("review-models-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let review = root.join("io.github.openlysub.review1224");
        let current = root.join("io.github.openlysub");
        let legacy = root.join("io.github.overlaysubs/models");
        for dir in [review.join("models"), current.join("models"), legacy.clone()] {
            fs::create_dir_all(dir).unwrap();
        }
        let shared = root.join("OpenlySub/Models");
        fs::write(legacy.join("desktop.ini"), b"shell").unwrap();
        assert_eq!(default_models_dir(&review, &root), shared);
        assert_eq!(default_models_dir(&current, &root), shared);
        fs::write(review.join("models/review.bin"), b"x").unwrap();
        assert_eq!(default_models_dir(&review, &root), review.join("models"));
        fs::write(legacy.join("model.bin"), b"model").unwrap();
        fs::write(current.join("models/model.part"), b"x").unwrap();
        assert_eq!(default_models_dir(&review, &root), legacy);
        fs::write(current.join("models/model.bin"), b"model").unwrap();
        assert_eq!(default_models_dir(&review, &root), current.join("models"));
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("installed.bin"), b"x").unwrap();
        for profile in [&current, &review, &current] {
            assert_eq!(default_models_dir(profile, &root), shared);
        }
        let custom = root.join("custom");
        fs::create_dir(&custom).unwrap();
        fs::write(current.join("settings.json"), serde_json::json!({"models_dir":custom}).to_string()).unwrap();
        assert_eq!(default_models_dir(&review, &root), custom);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn imports_legacy_profile_and_prefers_new_settings_and_models() {
        let root = std::env::temp_dir().join(format!("openlysub-profile-test-{}", std::process::id()));
        let legacy = root.join("io.github.overlaysubs");
        let current = root.join("io.github.openlysub");
        fs::create_dir_all(legacy.join("models")).unwrap();
        fs::write(legacy.join("models/old.bin"), b"x").unwrap();
        fs::write(legacy.join("settings.json"), b"legacy").unwrap();
        fs::write(legacy.join("terms-accepted"), b"4").unwrap();
        assert_eq!(default_models_dir(&current, &root), legacy.join("models"));

        import_config(&current).unwrap();
        assert_eq!(fs::read(current.join("settings.json")).unwrap(), b"legacy");
        assert_eq!(fs::read(current.join("terms-accepted")).unwrap(), b"4");
        fs::write(current.join("settings.json"), b"current").unwrap();
        fs::create_dir(current.join("models")).unwrap();
        fs::write(current.join("models/new.bin"), b"x").unwrap();
        import_config(&current).unwrap();
        assert_eq!(fs::read(current.join("settings.json")).unwrap(), b"current");
        assert_eq!(fs::read(legacy.join("settings.json")).unwrap(), b"legacy");
        assert_eq!(default_models_dir(&current, &root), current.join("models"));

        let other = root.join("test-profile");
        import_config(&other).unwrap();
        assert!(!other.exists());
        assert_eq!(default_models_dir(&other, &root), other.join("models"));
        fs::remove_dir_all(root).unwrap();
    }
}
