//! Keeps the computer awake while the queue runs.
//!
//! Windows: a dedicated thread holds `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED |
//! ES_DISPLAY_REQUIRED)` until the guard is dropped. macOS: `caffeinate -dimsu -w <pid>`.
//! Linux: `systemd-inhibit … sleep infinity`. Missing tools make it a no-op.

/// Guard: sleep stays blocked until it is dropped. System power settings are never changed.
pub struct KeepAwake {
    #[cfg(windows)]
    thread: Option<(std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>)>,
    #[cfg(not(windows))]
    child: Option<std::process::Child>,
}

#[cfg(windows)]
mod win {
    #[link(name = "kernel32")]
    extern "system" {
        pub fn SetThreadExecutionState(flags: u32) -> u32;
    }
    pub const ES_CONTINUOUS: u32 = 0x8000_0000;
    pub const ES_SYSTEM_REQUIRED: u32 = 0x1;
    pub const ES_DISPLAY_REQUIRED: u32 = 0x2;
}

impl KeepAwake {
    #[cfg(windows)]
    pub fn start() -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let handle = std::thread::Builder::new().name("dawnrun-keep-awake".into()).spawn(move || {
            let flags = win::ES_CONTINUOUS | win::ES_SYSTEM_REQUIRED | win::ES_DISPLAY_REQUIRED;
            // SAFETY: plain kernel32 call; the state belongs to this thread and is cleared below.
            unsafe { win::SetThreadExecutionState(flags) };
            // Re-assert once a minute (extra safety), until dropped.
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                rx.recv_timeout(std::time::Duration::from_secs(60))
            {
                // SAFETY: as above.
                unsafe { win::SetThreadExecutionState(flags) };
            }
            // SAFETY: as above.
            unsafe { win::SetThreadExecutionState(win::ES_CONTINUOUS) };
        });
        KeepAwake { thread: handle.ok().map(|h| (tx, h)) }
    }

    #[cfg(not(windows))]
    pub fn start() -> Self {
        use std::process::{Command, Stdio};
        let mut cmd = if cfg!(target_os = "macos") {
            let mut c = Command::new("caffeinate");
            c.args(["-dimsu", "-w", &std::process::id().to_string()]);
            c
        } else {
            let mut c = Command::new("systemd-inhibit");
            c.args(["--what=idle:sleep", "--who=Dawnrun", "--why=queue", "sleep", "infinity"]);
            c
        };
        let child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok();
        KeepAwake { child }
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some((tx, h)) = self.thread.take() {
            let _ = tx.send(());
            let _ = h.join();
        }
        #[cfg(not(windows))]
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
