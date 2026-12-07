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

pub(crate) fn default_models_dir(data: &Path) -> PathBuf {
    let models = data.join("models");
    if !models.exists() {
        if let Some(legacy) = legacy_dir(data).map(|path| path.join("models")).filter(|path| path.is_dir()) {
            // Reuse the existing weights in place instead of duplicating several gigabytes.
            return legacy;
        }
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_legacy_profile_and_prefers_new_settings_and_models() {
        let root = std::env::temp_dir().join(format!("openlysub-profile-test-{}", std::process::id()));
        let legacy = root.join("io.github.overlaysubs");
        let current = root.join("io.github.openlysub");
        fs::create_dir_all(legacy.join("models")).unwrap();
        fs::write(legacy.join("settings.json"), b"legacy").unwrap();
        fs::write(legacy.join("terms-accepted"), b"4").unwrap();
        assert_eq!(default_models_dir(&current), legacy.join("models"));

        import_config(&current).unwrap();
        assert_eq!(fs::read(current.join("settings.json")).unwrap(), b"legacy");
        assert_eq!(fs::read(current.join("terms-accepted")).unwrap(), b"4");
        fs::write(current.join("settings.json"), b"current").unwrap();
        fs::create_dir(current.join("models")).unwrap();
        import_config(&current).unwrap();
        assert_eq!(fs::read(current.join("settings.json")).unwrap(), b"current");
        assert_eq!(fs::read(legacy.join("settings.json")).unwrap(), b"legacy");
        assert_eq!(default_models_dir(&current), current.join("models"));

        let other = root.join("test-profile");
        import_config(&other).unwrap();
        assert!(!other.exists());
        assert_eq!(default_models_dir(&other), other.join("models"));
        fs::remove_dir_all(root).unwrap();
    }
}
