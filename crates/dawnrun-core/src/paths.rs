//! Queue folder layout (English names; layouts from before 0.4 are moved over by `migrate`).

use std::path::{Path, PathBuf};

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
    /// Antigravity's model list (`agy models`), like `models` for Codex.
    pub models_antigravity: PathBuf,
    /// Antigravity's Gemini pool limits.
    pub antigravity_gemini_limits: PathBuf,
    /// Antigravity's third-party pool limits (Claude models run through Antigravity).
    pub antigravity_third_limits: PathBuf,
    pub settings: PathBuf,
    /// Where each agent program was last found.
    pub agent_paths: PathBuf,
    pub lock: PathBuf,
    pub stop_after: PathBuf,
    pub stop_now: PathBuf,
}

impl QueuePaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root: PathBuf = root.into();
        let log = root.join("Logs");
        let data = log.join(".data");
        QueuePaths {
            wait: root.join("Waiting"),
            run: root.join("Running"),
            done: root.join("Done"),
            work: root.join("Projects"),
            live: data.join("live"),
            status: root.join("STATUS.md"),
            manifest: data.join("queue.json"),
            models: data.join("models.json"),
            board: data.join("progress.json"),
            live_quota: data.join("quota-live.json"),
            claude_limits: data.join("quota-claude.json"),
            models_antigravity: data.join("models-antigravity.json"),
            antigravity_gemini_limits: data.join("quota-antigravity-gemini.json"),
            antigravity_third_limits: data.join("quota-antigravity-3p.json"),
            settings: data.join("settings.json"),
            agent_paths: data.join("agent-paths.json"),
            lock: data.join("running.lock"),
            stop_after: data.join("STOP-AFTER"),
            stop_now: data.join("STOP-NOW"),
            log,
            data,
            root,
        }
    }

    /// Creates the folder layout, hides `.data` on Windows and removes stray `*.tmp` files in the root.
    pub fn init(&self) -> std::io::Result<()> {
        self.migrate();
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

/// Names used before 0.4 (Turkish), relative to the queue root.
const LEGACY_ROOT: [(&str, &str); 6] = [
    ("1 - BEKLEYEN", "Waiting"),
    ("2 - DEVAM EDİYOR", "Running"),
    ("3 - BİTTİ", "Done"),
    ("4 - KAYITLAR", "Logs"),
    ("Projeler", "Projects"),
    ("DURUM.md", "STATUS.md"),
];
/// … and inside the data folder.
const LEGACY_DATA: [(&str, &str); 17] = [
    ("canli", "live"),
    ("sira.json", "queue.json"),
    ("sira.lock", "queue.lock"),
    ("modeller.json", "models.json"),
    ("modeller-claude.json", "models-claude.json"),
    ("İLERLEME.json", "progress.json"),
    ("kota-canli.json", "quota-live.json"),
    ("kota-claude.json", "quota-claude.json"),
    ("kota-codex.json", "quota-codex.json"),
    ("kota-codex-yoklama", "quota-codex-probe"),
    ("ayarlar.json", "settings.json"),
    ("ekler", "attachments"),
    ("yedek", "backup"),
    ("ekip", "team"),
    ("ekipler.json", "teams.json"),
    ("ekip-olaylar.jsonl", "team-events.jsonl"),
    ("yapistirilan", "pasted"),
];

fn move_if_new(from: &Path, to: &Path) -> bool {
    from.exists() && !to.exists() && std::fs::rename(from, to).is_ok()
}

impl QueuePaths {
    /// Moves a pre-0.4 layout (Turkish folder and file names) to the English names.
    /// Each entry moves only when its new name is still free, so running it twice is harmless;
    /// an entry that is in use stays put and is tried again at the next start.
    pub fn migrate(&self) {
        let mut moved_work = false;
        for (old, new) in LEGACY_ROOT {
            let done = move_if_new(&self.root.join(old), &self.root.join(new));
            moved_work |= done && new == "Projects";
        }
        move_if_new(&self.log.join(".veri"), &self.data);
        for (old, new) in LEGACY_DATA {
            move_if_new(&self.data.join(old), &self.data.join(new));
        }
        let team = self.data.join("team");
        if let Ok(rd) = std::fs::read_dir(&team) {
            for e in rd.flatten() {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if let Some(stem) = name.strip_suffix("-gorevler.json") {
                    move_if_new(&p, &team.join(format!("{stem}-tasks.json")));
                } else if p.is_dir() {
                    move_if_new(&p.join("istek"), &p.join("requests"));
                    move_if_new(&p.join("sonuc"), &p.join("results"));
                }
            }
        }
        // Jobs whose folder was made under `Projeler` keep an absolute path to it in the manifest.
        if moved_work {
            let esc = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap_or_default().trim_matches('"').to_string();
            let (from, to) = (esc(&self.root.join("Projeler")), esc(&self.work));
            if let Ok(text) = std::fs::read_to_string(&self.manifest) {
                if text.contains(&from) {
                    let _ = std::fs::write(&self.manifest, text.replace(&from, &to));
                }
            }
        }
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
