use openlysub_core::cache::HardwareCache;
use openlysub_core::tier::{Gpu, Hardware};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// Cache of the last probe, next to settings.json. Derived data: safe to delete.
const CACHE_FILE: &str = "hardware.json";

/// Distinguishes back-to-back writers (e.g. a re-check while the benchmark probes). Each writer
/// renames its own complete file into place, so a reader never sees a partial cache.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let mut c = Command::new(cmd);
    c.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let o = c.output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

fn nvidia() -> Option<Gpu> {
    let out = run("nvidia-smi", &["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"])?;
    let (name, mb) = out.lines().next()?.rsplit_once(',')?;
    Some(Gpu { name: name.trim().into(), vram_mb: mb.trim().parse().ok()?, unified: false })
}

/// Win32_VideoController.AdapterRAM caps at 4 GB, so read the driver's 64-bit value instead.
#[cfg(windows)]
fn windows_gpu() -> Option<Gpu> {
    let ps = r"Get-ItemProperty 'HKLM:\SYSTEM\ControlSet001\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*' -ErrorAction SilentlyContinue | ForEach-Object { '{0}|{1}' -f $_.DriverDesc, $_.'HardwareInformation.qwMemorySize' }";
    let out = run("powershell", &["-NoProfile", "-Command", ps])?;
    out.lines()
        .filter_map(|l| {
            let (n, m) = l.split_once('|')?;
            Some(Gpu { name: n.into(), vram_mb: m.trim().parse::<u64>().ok()? / (1024 * 1024), unified: false })
        })
        .max_by_key(|g| g.vram_mb)
}

#[cfg(not(windows))]
fn windows_gpu() -> Option<Gpu> {
    None
}

/// Spawns nvidia-smi / PowerShell, so it only runs when [`detect`] is called.
fn probe() -> Hardware {
    // sysinfo 0.40 can fail on unsupported platforms; fall back to 0 RAM / no CPU name.
    let mut sys = sysinfo::System::new().map_err(|e| log::warn!("sysinfo: {e}")).ok();
    if let Some(s) = sys.as_mut() {
        s.refresh_memory();
        s.refresh_cpu_all();
    }
    let ram_mb = sys.as_ref().map_or(0, |s| s.total_memory()) / (1024 * 1024);
    let gpu = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some(Gpu { name: "Apple Silicon".into(), vram_mb: ram_mb, unified: true })
    } else {
        nvidia().or_else(windows_gpu)
    };
    Hardware {
        gpu,
        ram_mb,
        cpu_threads: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4),
        cpu_name: sys.as_ref().and_then(|s| s.cpus().first()).map(|c| c.brand().trim().to_string()).unwrap_or_default(),
    }
}

/// The last probe without touching the hardware, or `None` when there is no usable cache.
pub fn cached(dir: &Path) -> Option<HardwareCache> {
    HardwareCache::parse(&std::fs::read_to_string(dir.join(CACHE_FILE)).ok()?)
}

/// The cached hardware, or a fresh probe when there is none (e.g. after an update that added the cache).
pub fn cached_or_detect(dir: &Path) -> Hardware {
    cached(dir).map_or_else(|| detect(dir), |cache| cache.hardware)
}

/// Probes the machine and caches the result, so the setup screen can show it on later launches.
pub fn detect(dir: &Path) -> Hardware {
    let hardware = probe();
    log::info!("hardware: {hardware:?}");
    // Best effort: if the cache cannot be written, the next launch simply probes again.
    save(dir, &HardwareCache::new(hardware.clone()));
    hardware
}

fn save(dir: &Path, cache: &HardwareCache) {
    let tmp = dir.join(format!("{CACHE_FILE}.{}.{}.tmp", std::process::id(), TMP_SEQ.fetch_add(1, Ordering::Relaxed)));
    let written = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&tmp, cache.to_json()));
    // Rename rather than writing in place: `snapshot` may read the cache concurrently.
    if written.is_err() || std::fs::rename(&tmp, dir.join(CACHE_FILE)).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}
