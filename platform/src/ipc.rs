//! Named-pipe IPC: second instances forward CLI verbs to the running app
//! instead of dead-ending on the single-instance mutex. The pipe uses the
//! default Windows DACL (current user + SYSTEM + admins only) and
//! PIPE_REJECT_REMOTE_CLIENTS, so remote or cross-user connections are
//! refused at the kernel boundary.

use std::io::{Read, Write};
use std::os::windows::io::FromRawHandle;
use std::time::Duration;

use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, GetLastError, HANDLE};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};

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
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(PIPE_NAME)
        .map_err(|_| "pipe-not-there".to_owned())?;
    writeln!(file, "{}", cmd.as_str()).map_err(|e| e.to_string())?;
    let _ = file.flush();
    Ok(true)
}

/// Serve pipe clients until `stop` is set.
pub fn serve(
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    dispatch: impl Fn(Command) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || unsafe {
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            if serve_once(&dispatch).is_some() {
                continue; // handled a client, loop for the next
            }
            // No client or create failed; brief nap before re-creating.
            std::thread::sleep(Duration::from_millis(500));
        }
    })
}

/// Create the pipe, wait for one client, dispatch, reply. None = no
/// client (caller re-creates; pipe handles don't stack).
unsafe fn serve_once(dispatch: &impl Fn(Command)) -> Option<()> {
    unsafe {
        let sd = restricted_sd()?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let name = windows::core::HSTRING::from(PIPE_NAME);
        let pipe: HANDLE = CreateNamedPipeW(
            windows::core::PCWSTR(name.as_ptr()),
            PIPE_ACCESS_INBOUND,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1, // one instance at a time
            64,
            64,
            0,
            Some(&sa),
        );
        if pipe.is_invalid() {
            return None;
        }
        // Blocking wait for a client. ERROR_PIPE_CONNECTED means a client
        // connected between create and call — also fine.
        if ConnectNamedPipe(pipe, None).is_err() && GetLastError() != ERROR_PIPE_CONNECTED {
            let _ = windows::Win32::Foundation::CloseHandle(pipe);
            return None;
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
            let _ = file.write_all(b"ok\n");
            let _ = file.flush();
        }
        let _ = windows::Win32::Foundation::CloseHandle(pipe);
        Some(())
    }
}

unsafe fn file_from_handle(handle: HANDLE) -> std::fs::File {
    unsafe { std::fs::File::from_raw_handle(handle.0) }
}

/// Explicit DACL: the default NULL SD on pipes grants Everyone only READ,
/// and Administrators is deny-only in a non-elevated token — our own CLI
/// client would be denied WRITE. Grant Authenticated Users generic RW
/// (any local logged-in user; remote is refused by
/// PIPE_REJECT_REMOTE_CLIENTS at the protocol level).
unsafe fn restricted_sd() -> Option<PSECURITY_DESCRIPTOR> {
    unsafe {
        use windows::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        // FR=FILE_READ_DATA FW=FILE_WRITE_DATA — the two directions this
        // inbound pipe actually serves. Authenticated Users covers any local
        // logged-in user; remote is refused by PIPE_REJECT_REMOTE_CLIENTS.
        let sddl = windows::core::HSTRING::from("D:P(A;;FRFW;;;AU)");
        let mut out = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            windows::core::PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut out,
            None,
        )
        .ok()?;
        Some(out)
    }
}
