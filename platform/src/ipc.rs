//! Named-pipe IPC: second instances forward CLI verbs to the running app
//! instead of dead-ending on the single-instance mutex. The pipe's DACL
//! grants the current user and LocalSystem only, and
//! PIPE_REJECT_REMOTE_CLIENTS refuses remote connections.

use std::io::{Read, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_PIPE_CONNECTED, GetLastError, HANDLE, HLOCAL, LocalFree, CloseHandle,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, PCWSTR, PWSTR};

pub const PIPE_NAME: &str = r"\\.\pipe\SleepTimer3";

/// One CLI verb, parsed from argv or received over the pipe.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    Show,
    Cancel,
    PauseToggle,
    Quit,
}

impl Command {
    pub fn as_str(self) -> &'static str {
        match self {
            Command::Show => "show",
            Command::Cancel => "cancel",
            Command::PauseToggle => "pause",
            Command::Quit => "quit",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "show" => Some(Command::Show),
            "cancel" | "abort" => Some(Command::Cancel),
            "pause" => Some(Command::PauseToggle),
            "quit" => Some(Command::Quit),
            _ => None,
        }
    }
}

/// Try to deliver `cmd` to a running instance. Ok(false) = nobody home.
/// The pipe is INBOUND (server reads), so the client opens write-only;
/// a read+write open is denied by the pipe direction, not the DACL.
pub fn send(cmd: Command) -> Result<bool, String> {
    send_to(PIPE_NAME, cmd)
}

fn send_to(pipe_name: &str, cmd: Command) -> Result<bool, String> {
    // The server closes and recreates the pipe only on errors, but a
    // concurrent client can briefly hit ERROR_PIPE_BUSY or FILE_NOT_FOUND.
    for attempt in 0..10 {
        match std::fs::OpenOptions::new().write(true).open(pipe_name) {
            Ok(mut file) => {
                writeln!(file, "{}", cmd.as_str()).map_err(|e| e.to_string())?;
                let _ = file.flush();
                return Ok(true);
            }
            Err(_) if attempt < 9 => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return Err("pipe-not-there".to_owned()),
        }
    }
    Err("pipe-not-there".to_owned())
}

/// Serve pipe clients until `stop` is set.
pub fn serve(stop: Arc<AtomicBool>, dispatch: impl Fn(Command) + Send + 'static) -> std::thread::JoinHandle<()> {
    serve_named(PIPE_NAME, stop, dispatch)
}

fn serve_named(
    pipe_name: &str,
    stop: Arc<AtomicBool>,
    dispatch: impl Fn(Command) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    let name = pipe_name.to_owned();
    std::thread::spawn(move || unsafe {
        while !stop.load(Ordering::SeqCst) {
            let Some(pipe) = create_pipe(&name) else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            // Keep one pipe instance alive across clients so there is no
            // create/close gap between commands.
            loop {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if ConnectNamedPipe(pipe, None).is_err() && GetLastError() != ERROR_PIPE_CONNECTED {
                    break;
                }
                let mut file = std::mem::ManuallyDrop::new(file_from_handle(pipe));
                let mut line = String::new();
                let mut buf = [0u8; 64];
                let n = file.read(&mut buf).unwrap_or(0);
                if n > 0 {
                    line.push_str(&String::from_utf8_lossy(&buf[..n]));
                }
                if let Some(cmd) = Command::parse(&line) {
                    dispatch(cmd);
                }
                let _ = DisconnectNamedPipe(pipe);
            }
            let _ = CloseHandle(pipe);
        }
    })
}

unsafe fn create_pipe(pipe_name: &str) -> Option<HANDLE> {
    unsafe {
        let sd = restricted_sd()?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let name = HSTRING::from(pipe_name);
        let pipe = CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_INBOUND,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1, // one instance at a time
            64,
            64,
            0,
            Some(&sa),
        );
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        if pipe.is_invalid() {
            return None;
        }
        Some(pipe)
    }
}

unsafe fn file_from_handle(handle: HANDLE) -> std::fs::File {
    unsafe { std::fs::File::from_raw_handle(handle.0) }
}

/// Explicit DACL: the current user and LocalSystem get read/write. The
/// default NULL SD only grants Everyone read, so a client in the same user
/// account could not write; granting Authenticated Users would let every
/// local user cancel someone else's timer.
unsafe fn restricted_sd() -> Option<PSECURITY_DESCRIPTOR> {
    unsafe {
        let sid = current_user_sid_string()?;
        let sddl = HSTRING::from(format!("D:P(A;;FA;;;SY)(A;;FRFW;;;{sid})"));
        let mut out = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut out,
            None,
        )
        .ok()?;
        Some(out)
    }
}

unsafe fn current_user_sid_string() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            needed,
            &mut needed,
        );
        let _ = CloseHandle(token);
        ok.ok()?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_ptr = PWSTR(std::ptr::null_mut());
        ConvertSidToStringSidW(user.User.Sid, &mut sid_ptr).ok()?;
        if sid_ptr.0.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *sid_ptr.0.add(len) != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(sid_ptr.0, len));
        let _ = LocalFree(Some(HLOCAL(sid_ptr.0 as *mut core::ffi::c_void)));
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn pipe_delivers_command_between_same_user_processes() {
        let pipe_name = format!(r"\\.\pipe\SleepTimer3Test-{}", std::process::id());
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let handle = serve_named(&pipe_name, Arc::clone(&stop), move |cmd| {
            let _ = tx.send(cmd);
        });

        let sent = (0..50).any(|_| {
            if matches!(send_to(&pipe_name, Command::PauseToggle), Ok(true)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
            false
        });
        assert!(sent, "client should connect and write to the pipe");
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).expect("server dispatches"),
            Command::PauseToggle
        );

        stop.store(true, Ordering::SeqCst);
        let _ = send_to(&pipe_name, Command::Show);
        let _ = rx.recv_timeout(Duration::from_millis(500));
        handle.join().expect("server stops after stop flag");
    }
}
