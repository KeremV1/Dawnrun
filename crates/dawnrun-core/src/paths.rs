//! Queue folder layout. Folder names are Turkish (the interface language today).

use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuePaths {
    pub root: PathBuf,
    pub wait: PathBuf,
    pub run: PathBuf,
    pub done: PathBuf,
    pub log: PathBuf,
    pub data: PathBuf,
    pub work: PathBuf,
    pub live: PathBuf,
    pub status: PathBuf,
    pub manifest: PathBuf,
    pub models: PathBuf,
    pub board: PathBuf,
    pub live_quota: PathBuf,
    pub claude_limits: PathBuf,
    pub settings: PathBuf,
    pub lock: PathBuf,
    pub stop_after: PathBuf,
    pub stop_now: PathBuf,
}

impl QueuePaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root: PathBuf = root.into();
        let log = root.join("4 - KAYITLAR");
        let data = log.join(".veri");
        QueuePaths {
            wait: root.join("1 - BEKLEYEN"),
            run: root.join("2 - DEVAM EDİYOR"),
            done: root.join("3 - BİTTİ"),
            work: root.join("Projeler"),
            live: data.join("canli"),
            status: root.join("DURUM.md"),
            manifest: data.join("sira.json"),
            models: data.join("modeller.json"),
            board: data.join("İLERLEME.json"),
            live_quota: data.join("kota-canli.json"),
            claude_limits: data.join("kota-claude.json"),
            settings: data.join("ayarlar.json"),
            lock: data.join("calisiyor"),
            stop_after: data.join("DURDUR-SONRA"),
            stop_now: data.join("DURDUR-HEMEN"),
            log,
            data,
            root,
        }
    }

    /// Creates the folder layout, hides `.veri` on Windows and removes stray `*.tmp` files in the root.
    pub fn init(&self) -> std::io::Result<()> {
        for d in [
            &self.root, &self.wait, &self.run, &self.done, &self.log, &self.data, &self.live,
        ] {
            std::fs::create_dir_all(d)?;
        }
        hide(&self.data);
        if let Ok(rd) = std::fs::read_dir(&self.root) {
            for e in rd.flatten() {
                let p = e.path();
                let is_tmp = p
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("tmp"));
                if is_tmp && p.is_file() {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn hide(p: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn SetFileAttributesW(name: *const u16, attrs: u32) -> i32;
    }
    const HIDDEN: u32 = 0x2;
    const DIRECTORY: u32 = 0x10;
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string that outlives the call.
    unsafe {
        SetFileAttributesW(wide.as_ptr(), HIDDEN | DIRECTORY);
    }
}

#[cfg(not(windows))]
fn hide(_p: &std::path::Path) {}

/// `%USERPROFILE%\Dawnrun` on Windows, `$HOME/Dawnrun` elsewhere.
pub fn default_queue_dir() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(var)
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Dawnrun")
}
