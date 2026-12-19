//! Keep the computer awake while a task runs.
//!
//! When a Mac sleeps it suspends USB, and an iPod or Walkman in disk mode
//! drops off as if it had been pulled out. A [`KeepAwake`] held for the length
//! of a task stops idle sleep until it is dropped. The display may still turn
//! off; only system sleep is held off.
//!
//! - macOS: a `caffeinate -i -s -w <pid>` child, killed on drop. `-w` makes it
//!   exit by itself if Media Ferry dies first.
//! - Windows: `SetThreadExecutionState` on the thread that holds the guard.
//! - Linux: a `systemd-inhibit` child where systemd is present.
//!
//! If none of these is available the guard does nothing: a task still runs.

#[cfg(not(windows))]
use std::process::{Child, Command, Stdio};

pub struct KeepAwake {
    #[cfg(not(windows))]
    child: Option<Child>,
}

impl KeepAwake {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Power::{
                SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
            };
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
            }
            KeepAwake {}
        }
        #[cfg(not(windows))]
        {
            KeepAwake {
                child: spawn_inhibitor(),
            }
        }
    }
}

impl Default for KeepAwake {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
fn spawn_inhibitor() -> Option<Child> {
    let pid = std::process::id().to_string();
    // -i: no idle sleep; -s: no system sleep on AC power; -w: exit with us.
    quiet(Command::new("/usr/bin/caffeinate").args(["-i", "-s", "-w", &pid]))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn spawn_inhibitor() -> Option<Child> {
    quiet(Command::new("systemd-inhibit").args([
        "--what=sleep:idle",
        "--who=Media Ferry",
        "--why=Copying to a music player",
        "--mode=block",
        "sleep",
        "infinity",
    ]))
}

#[cfg(not(windows))]
fn quiet(cmd: &mut Command) -> Option<Child> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS};
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS);
            }
        }
        #[cfg(not(windows))]
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn caffeinate_runs_while_held_and_stops_on_drop() {
        let mut guard = KeepAwake::new();
        let child = guard.child.as_mut().expect("caffeinate should start");
        assert!(
            child.try_wait().unwrap().is_none(),
            "caffeinate exited early"
        );
        let pid = child.id();
        drop(guard);
        // After drop the child is reaped; signal 0 to its pid must fail.
        let alive = unsafe { libc::kill(pid as i32, 0) } == 0;
        assert!(!alive, "caffeinate still running after drop");
    }
}
