// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenG3 contributors

//! Thin wrapper around the Android `adb` executable.
//!
//! The caller provides the path to an `adb` binary: [`bundled`] (with the
//! `bundled-adb` feature, Windows embeds the redistributable from
//! `third_party/adb/win`, Apache-2.0), or [`locate`] (next to the exe — inside
//! a macOS app bundle, `Contents/MacOS/adb` — in the OS's usual places, or on
//! `PATH`).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use crate::proc;

pub struct Adb {
    exe: PathBuf,
    serial: Mutex<Option<String>>,
}

impl Adb {
    /// Wrap the `adb` executable at `exe`.
    pub fn new(exe: impl Into<PathBuf>) -> Self {
        Self { exe: exe.into(), serial: Mutex::new(None) }
    }

    /// Target a specific device serial (`None` = the single connected device).
    pub fn set_serial(&self, serial: Option<String>) {
        *self.serial.lock().unwrap() = serial;
    }

    fn cmd(&self) -> Command {
        let mut c = proc::command(&self.exe);
        if let Some(s) = self.serial.lock().unwrap().as_ref() {
            c.args(["-s", s]);
        }
        c
    }

    /// Start the adb server with every handle on the null device, so later
    /// piped calls never inherit a pipe into the long-lived server.
    pub fn start_server(&self) {
        let mut c = proc::command(&self.exe);
        c.arg("start-server");
        let _ = proc::run_detached(c, Duration::from_secs(20));
    }

    pub fn kill_server(&self) {
        let mut c = proc::command(&self.exe);
        c.arg("kill-server");
        let _ = proc::run_detached(c, Duration::from_secs(10));
    }

    /// `"device"`, `"offline"`, `"unauthorized"`… or `None` when adb sees nothing.
    pub fn state(&self) -> Option<String> {
        let mut c = self.cmd();
        c.arg("get-state");
        let o = proc::run(c, Duration::from_secs(6)).ok()?;
        let t = o.text().trim().to_string();
        if t.is_empty() {
            let e = o.err_text();
            if e.contains("unauthorized") {
                return Some("unauthorized".into());
            }
            if e.contains("offline") {
                return Some("offline".into());
            }
            return None;
        }
        Some(t)
    }

    /// Run a one-line script in the device shell and return its stdout.
    pub fn shell(&self, script: &str, timeout_s: u64) -> Result<String, String> {
        let mut c = self.cmd();
        c.arg("shell").arg(script);
        let o = proc::run(c, Duration::from_secs(timeout_s))?;
        if o.code != Some(0) && o.stdout.is_empty() {
            let e = o.err_text();
            if !e.is_empty() {
                return Err(e);
            }
        }
        Ok(o.text())
    }

    pub fn push(&self, local: &Path, remote: &str) -> Result<(), String> {
        let mut c = self.cmd();
        c.arg("push").arg(local).arg(remote);
        let o = proc::run(c, Duration::from_secs(60))?;
        if o.code == Some(0) {
            Ok(())
        } else {
            Err(format!("push {remote}: {} {}", o.err_text(), o.text().trim()))
        }
    }

    pub fn pull(&self, remote: &str, local: &Path) -> Result<(), String> {
        let mut c = self.cmd();
        c.arg("pull").arg(remote).arg(local);
        let o = proc::run(c, Duration::from_secs(60))?;
        if o.code == Some(0) {
            Ok(())
        } else {
            Err(format!("pull {remote}: {} {}", o.err_text(), o.text().trim()))
        }
    }

    /// Long-lived command fed through its stdin (`adb shell -T`, no PTY).
    pub fn spawn_with_stdin(&self, script: &str) -> Result<Child, String> {
        let mut c = self.cmd();
        c.args(["shell", "-T"]).arg(script);
        c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        c.spawn().map_err(|e| format!("adb shell: {e}"))
    }

    /// Long-lived request/reply session: stdin and stdout piped (`adb shell -T`).
    pub fn spawn_duplex(&self, script: &str) -> Result<Child, String> {
        let mut c = self.cmd();
        c.args(["shell", "-T"]).arg(script);
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        c.spawn().map_err(|e| format!("adb shell: {e}"))
    }

    /// `adb forward tcp:local tcp:remote`: PC `127.0.0.1:local` tunnels to the
    /// device's `127.0.0.1:remote`. Reliable for a continuous stream, unlike
    /// the shell's stdin.
    pub fn forward(&self, local: u16, remote: u16) -> Result<(), String> {
        let mut c = self.cmd();
        c.args(["forward", &format!("tcp:{local}"), &format!("tcp:{remote}")]);
        let o = proc::run(c, Duration::from_secs(10))?;
        if o.code == Some(0) {
            Ok(())
        } else {
            Err(format!("adb forward: {}", o.err_text()))
        }
    }

    pub fn forward_remove(&self, local: u16) {
        let mut c = self.cmd();
        c.args(["forward", "--remove", &format!("tcp:{local}")]);
        let _ = proc::run(c, Duration::from_secs(10));
    }
}

/// The Windows adb redistributable, staged by build.rs for the `bundled-adb`
/// feature. Third-party (Apache-2.0); see third_party/adb/win/NOTICE.txt.
#[cfg(all(feature = "bundled-adb", windows))]
static BUNDLED: &[(&str, &[u8])] = &[
    ("adb.exe", include_bytes!(concat!(env!("OUT_DIR"), "/adb.exe"))),
    ("AdbWinApi.dll", include_bytes!(concat!(env!("OUT_DIR"), "/AdbWinApi.dll"))),
    ("AdbWinUsbApi.dll", include_bytes!(concat!(env!("OUT_DIR"), "/AdbWinUsbApi.dll"))),
];

/// The adb the apps use: with the `bundled-adb` feature on Windows, the embedded
/// one, extracted into `<data_dir>/adb/` (written only when the bytes differ, so
/// a running adb server is not disturbed) — the user needs nothing else
/// installed. Elsewhere, or if the extraction fails, [`locate`].
pub fn bundled() -> PathBuf {
    #[cfg(all(feature = "bundled-adb", windows))]
    {
        match extract_bundled() {
            Ok(p) => return p,
            Err(e) => eprintln!("OpenG3: bundled adb extraction failed ({e}); falling back to PATH"),
        }
    }
    locate()
}

#[cfg(all(feature = "bundled-adb", windows))]
fn extract_bundled() -> Result<PathBuf, String> {
    let dir = crate::data_dir().join("adb");
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    for (name, data) in BUNDLED {
        let path = dir.join(name);
        let needs_write = match std::fs::read(&path) {
            Ok(cur) => cur != *data,
            Err(_) => true,
        };
        if needs_write {
            std::fs::write(&path, data).map_err(|e| format!("write {}: {e}", path.display()))?;
        }
    }
    Ok(dir.join("adb.exe"))
}

/// Locate an `adb` executable: next to the current exe (optionally under a
/// `third_party/adb` subfolder), else in the usual install places of the OS
/// (see [`system_candidates`]), else fall back to `adb` on `PATH`.
pub fn locate() -> PathBuf {
    let name = if cfg!(windows) { "adb.exe" } else { "adb" };
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            for cand in [dir.join(name), dir.join("third_party").join("adb").join(name)] {
                if cand.is_file() {
                    return cand;
                }
            }
        }
    }
    system_candidates().into_iter().find(|c| c.is_file()).unwrap_or_else(|| PathBuf::from(name))
}

/// Where adb usually is on this OS outside `PATH`. A macOS app started from the
/// Finder or the Dock does not get the shell's `PATH`, so Homebrew's adb
/// (`brew install --cask android-platform-tools`) and the Android SDK's are
/// looked for by name.
fn system_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if cfg!(target_os = "macos") {
        v.push(PathBuf::from("/opt/homebrew/bin/adb"));
        v.push(PathBuf::from("/usr/local/bin/adb"));
    }
    if !cfg!(windows) {
        let sdk = std::env::var_os("ANDROID_HOME").or_else(|| std::env::var_os("ANDROID_SDK_ROOT")).map(PathBuf::from);
        let home_sdk = std::env::var_os("HOME").map(|h| {
            let h = PathBuf::from(h);
            if cfg!(target_os = "macos") {
                h.join("Library/Android/sdk")
            } else {
                h.join("Android/Sdk")
            }
        });
        v.extend(sdk.into_iter().chain(home_sdk).map(|s| s.join("platform-tools").join("adb")));
    }
    v
}
