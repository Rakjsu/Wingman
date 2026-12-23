//! Restarting Wingman with administrator rights.
//!
//! Windows cannot raise a live process, so a second, elevated copy is started
//! and this one exits. The two must not overlap: `tauri-plugin-single-instance`
//! makes a copy that finds another one running focus it and quit, which would
//! leave the user with neither. The elevated copy is therefore told which
//! process it replaces and waits for it before starting anything else.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_CANCELLED, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows_sys::Win32::System::Threading::{
    OpenMutexW, OpenProcess, WaitForSingleObject, MUTEX_ALL_ACCESS, PROCESS_SYNCHRONIZE,
};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetWindowThreadProcessId, IsIconic, PostMessageW,
    SetForegroundWindow, SC_RESTORE, SW_SHOWNORMAL, WM_SYSCOMMAND,
};

/// Must match `identifier` in tauri.conf.json: the single-instance plugin builds
/// its mutex and window names from it.
const IDENTIFIER: &str = "com.rakjs.wingman";
/// Must match the window title in tauri.conf.json.
const WINDOW_TITLE: &str = "Wingman";

const WAIT_FLAG: &str = "--wait-for-pid=";

/// The old copy only has to stop its operations and close its window.
const HANDOVER_TIMEOUT: Duration = Duration::from_secs(15);

/// WebView2 outlives the window by a moment.
const WEBVIEW_TIMEOUT: Duration = Duration::from_secs(10);

/// Start an elevated copy of `exe` that waits for this process to end.
///
/// Blocks until the user answers the consent prompt. `Ok(false)` means they
/// declined.
pub fn launch_elevated(exe: &Path) -> io::Result<bool> {
    let params = format!("{WAIT_FLAG}{}", std::process::id());
    match shell_execute("runas", exe.as_os_str(), &params, SW_SHOWNORMAL) {
        Ok(()) => Ok(true),
        Err(e) if e.raw_os_error() == Some(ERROR_CANCELLED as i32) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Called first thing at startup: if this copy replaces another one, let that
/// one finish.
pub fn wait_for_previous_instance() {
    if let Some(pid) = pid_to_wait_for(std::env::args()) {
        if wait_for_exit(pid, HANDOVER_TIMEOUT) {
            let released =
                webview_lock().is_none_or(|lock| wait_until_gone(&lock, WEBVIEW_TIMEOUT));
            tracing::info!(
                pid,
                released,
                "previous instance is gone; starting elevated"
            );
        } else {
            tracing::warn!(pid, "previous instance is still running");
        }
    }
}

/// If an elevated copy is already open, bring it forward and return true.
///
/// The single-instance plugin cannot see that copy from here: it asks for full
/// access to the other copy's mutex, Windows refuses, and it takes anything but
/// "already exists" to mean there is no other copy.
pub fn defer_to_elevated_instance() -> bool {
    if !mutex_is_out_of_reach(&format!("{IDENTIFIER}-sim")) {
        return false;
    }
    tracing::info!("an elevated copy is already running; focusing it");
    focus_running_instance();
    true
}

fn mutex_is_out_of_reach(name: &str) -> bool {
    let name = wide(OsStr::new(name));
    // SAFETY: `name` is NUL-terminated and outlives the call; the handle is
    // closed once, and only if there is one.
    unsafe {
        let handle = OpenMutexW(MUTEX_ALL_ACCESS, 0, name.as_ptr());
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        // Within reach, so the plugin will find it too.
        CloseHandle(handle);
        false
    }
}

/// Best effort: any window may be called "Wingman", an Explorer folder included,
/// so only one owned by the process holding the plugin's hidden window counts.
fn focus_running_instance() {
    let class = wide(OsStr::new(&format!("{IDENTIFIER}-sic")));
    let hidden = wide(OsStr::new(&format!("{IDENTIFIER}-siw")));
    let title = wide(OsStr::new(WINDOW_TITLE));
    // SAFETY: the names are NUL-terminated and outlive the calls, and a stale
    // window handle only makes the call that uses it fail.
    unsafe {
        let mut owner = 0;
        GetWindowThreadProcessId(FindWindowW(class.as_ptr(), hidden.as_ptr()), &mut owner);
        if owner == 0 {
            return;
        }
        let mut window = std::ptr::null_mut();
        loop {
            window = FindWindowExW(
                std::ptr::null_mut(),
                window,
                std::ptr::null(),
                title.as_ptr(),
            );
            if window.is_null() {
                return;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(window, &mut pid);
            if pid == owner {
                if IsIconic(window) != 0 {
                    // ShowWindow is refused on the window of an elevated process;
                    // asking it to restore itself is not.
                    PostMessageW(window, WM_SYSCOMMAND, SC_RESTORE as usize, 0);
                }
                SetForegroundWindow(window);
                return;
            }
        }
    }
}

fn pid_to_wait_for(args: impl IntoIterator<Item = String>) -> Option<u32> {
    args.into_iter()
        .find_map(|arg| arg.strip_prefix(WAIT_FLAG)?.parse().ok())
}

/// The file WebView2 keeps in its data folder while something is using it.
///
/// Opening the folder while the previous browser process is still shutting down
/// works, but the window took from 2 to over 20 seconds to show up, against half
/// a second once this file is gone.
fn webview_lock() -> Option<PathBuf> {
    let data = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    Some(data.join(IDENTIFIER).join("EBWebView").join("lockfile"))
}

fn wait_until_gone(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while path.exists() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// True once the process has ended (or had already).
fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: plain Win32 calls; the handle is checked before use and closed once.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            // No such process any more.
            return true;
        }
        let result = WaitForSingleObject(handle, millis);
        CloseHandle(handle);
        result == WAIT_OBJECT_0
    }
}

fn shell_execute(verb: &str, file: &OsStr, params: &str, show: i32) -> io::Result<()> {
    let verb = wide(OsStr::new(verb));
    let file = wide(file);
    let params = wide(OsStr::new(params));

    // SAFETY: every pointer refers to a NUL-terminated buffer that outlives the
    // call, and COM is released only if it was initialised here.
    unsafe {
        // The shell may hand the launch to an extension that needs COM.
        let com = CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );

        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        // This thread has no message loop and the process is about to exit, so
        // the call must not finish in the background. Nor may it open its own
        // error box, which blocks until closed and then reports "cancelled";
        // the app shows the error itself. The consent prompt is not affected.
        info.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = show;

        let result = if ShellExecuteExW(&mut info) != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        };
        if com >= 0 {
            CoUninitialize();
        }
        result
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HANDLE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reads_the_pid_to_wait_for() {
        assert_eq!(
            pid_to_wait_for(args(&["Wingman.exe", "--wait-for-pid=4242"])),
            Some(4242)
        );
        assert_eq!(pid_to_wait_for(args(&["Wingman.exe"])), None);
        assert_eq!(
            pid_to_wait_for(args(&["Wingman.exe", "--wait-for-pid=nope"])),
            None
        );
    }

    /// `ping` is the portable way to have a process that lives for a while
    /// without needing a console for input.
    fn sleeper(seconds: u32) -> std::process::Child {
        Command::new("ping")
            .args(["-n", &(seconds + 1).to_string(), "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .expect("ping should start")
    }

    #[test]
    fn waits_until_the_process_ends() {
        let mut child = sleeper(1);
        let started = Instant::now();
        assert!(wait_for_exit(child.id(), Duration::from_secs(20)));
        assert!(started.elapsed() >= Duration::from_millis(500));
        let _ = child.wait();
    }

    #[test]
    fn gives_up_on_a_process_that_stays() {
        let mut child = sleeper(20);
        assert!(!wait_for_exit(child.id(), Duration::from_millis(100)));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn a_process_that_is_already_gone_needs_no_wait() {
        let mut child = sleeper(0);
        let pid = child.id();
        let _ = child.wait();
        drop(child);
        assert!(wait_for_exit(pid, Duration::from_millis(100)));
    }

    #[test]
    fn waits_for_a_file_to_disappear() {
        let path = std::env::temp_dir().join(format!("wingman-lock-{}", std::process::id()));
        assert!(wait_until_gone(&path, Duration::ZERO), "it never existed");

        std::fs::write(&path, "").unwrap();
        assert!(!wait_until_gone(&path, Duration::from_millis(120)));

        let other = path.clone();
        let remover = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            std::fs::remove_file(other).unwrap();
        });
        assert!(wait_until_gone(&path, Duration::from_secs(10)));
        remover.join().unwrap();
    }

    /// Everything but the consent prompt: same call, ordinary verb. Checks that
    /// the path and the argument really reach the new process, which is exactly
    /// what the PowerShell version got wrong.
    #[test]
    fn launches_with_the_given_argument() {
        let dir = std::env::temp_dir().join(format!("wingman launch {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("probe [1].cmd");
        let output = dir.join("out.txt");
        std::fs::write(&script, "@echo %~1> \"%~dp0out.txt\"\r\n").unwrap();

        shell_execute("open", script.as_os_str(), "hello-arg", SW_HIDE).unwrap();

        let deadline = Instant::now() + Duration::from_secs(20);
        let mut text = String::new();
        while Instant::now() < deadline && text.trim().is_empty() {
            std::thread::sleep(Duration::from_millis(50));
            text = std::fs::read_to_string(&output).unwrap_or_default();
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(text.trim(), "hello-arg");
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let missing = std::env::temp_dir().join("wingman-does-not-exist.exe");
        let error = shell_execute("open", missing.as_os_str(), "", SW_HIDE).unwrap_err();
        // The exact code matters: an error box would hang this test and then
        // come back as "cancelled", which reads as the user declining.
        assert_eq!(error.raw_os_error(), Some(ERROR_FILE_NOT_FOUND as i32));
    }

    #[test]
    fn names_match_the_tauri_config() {
        let config = include_str!("../tauri.conf.json");
        assert!(config.contains(&format!("\"identifier\": \"{IDENTIFIER}\"")));
        assert!(config.contains(&format!("\"title\": \"{WINDOW_TITLE}\"")));
    }

    /// A mutex with the access list given in SDDL, or the default one.
    fn create_mutex(name: &str, sddl: Option<&str>) -> HANDLE {
        let name = wide(OsStr::new(name));
        unsafe {
            let mut attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: std::ptr::null_mut(),
                bInheritHandle: 0,
            };
            if let Some(sddl) = sddl {
                let sddl = wide(OsStr::new(sddl));
                assert_ne!(
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        sddl.as_ptr(),
                        SDDL_REVISION_1,
                        &mut attributes.lpSecurityDescriptor,
                        std::ptr::null_mut(),
                    ),
                    0
                );
            }
            let handle = CreateMutexW(&attributes, 0, name.as_ptr());
            assert!(!handle.is_null());
            handle
        }
    }

    #[test]
    fn only_a_copy_out_of_reach_counts_as_elevated() {
        let name = format!("wingman-test-{}", std::process::id());
        assert!(!mutex_is_out_of_reach(&name), "nothing is running");

        let ordinary = create_mutex(&name, None);
        assert!(!mutex_is_out_of_reach(&name), "the plugin handles this one");
        unsafe { CloseHandle(ordinary) };

        // What a process without elevation gets from an elevated one: read and
        // execute, nothing more.
        let elevated = create_mutex(&name, Some("D:(A;;GXGR;;;WD)"));
        assert!(mutex_is_out_of_reach(&name));
        unsafe { CloseHandle(elevated) };
    }
}
