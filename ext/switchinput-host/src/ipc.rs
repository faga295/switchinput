use std::env;
use std::io;
use std::path::{Path, PathBuf};

pub trait IpcTransport {
    fn send_frame(&mut self, payload: &[u8]) -> io::Result<()>;
    fn recv_frame(&mut self) -> io::Result<Vec<u8>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcEndpoint {
    #[cfg(unix)]
    UnixSocket(PathBuf),
    #[cfg(windows)]
    NamedPipe(String),
}

pub fn detect_dev_mode(
    is_debug_build: bool,
    env_dev: Option<&str>,
    args: &[String],
    exe_path: Option<&Path>,
) -> bool {
    if is_debug_build {
        return true;
    }
    if let Some(explicit) = detect_explicit_dev_mode(env_dev, args) {
        return explicit;
    }
    if exe_path
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().contains("-dev"))
    {
        return true;
    }
    false
}

pub fn detect_explicit_dev_mode(env_dev: Option<&str>, args: &[String]) -> Option<bool> {
    if env_dev == Some("1") || args.iter().any(|arg| arg == "--dev") {
        return Some(true);
    }
    if env_dev == Some("0") {
        return Some(false);
    }
    None
}

pub fn current_dev_mode() -> bool {
    let env_dev = env::var("SWITCHINPUT_IPC_DEV").ok();
    let args: Vec<String> = env::args().skip(1).collect();
    let exe_path = env::current_exe().ok();
    detect_dev_mode(
        cfg!(debug_assertions),
        env_dev.as_deref(),
        &args,
        exe_path.as_deref(),
    )
}

#[cfg(any(unix, test))]
fn resolve_unix_ipc_paths(
    override_path: Option<&str>,
    is_dev: bool,
    allow_fallback: bool,
    is_macos: bool,
    home: Option<&str>,
    xdg_runtime_dir: Option<&str>,
) -> io::Result<Vec<PathBuf>> {
    if let Some(path) = override_path.filter(|value| !value.is_empty()) {
        return Ok(vec![PathBuf::from(path)]);
    }

    if is_macos {
        let home = home
            .filter(|value| !value.is_empty())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        let base = PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("SwitchInput");
        let primary = base.join(if is_dev { "ipc-dev.sock" } else { "ipc.sock" });
        if !allow_fallback {
            return Ok(vec![primary]);
        }
        let alternate = base.join(if is_dev { "ipc.sock" } else { "ipc-dev.sock" });
        return Ok(vec![primary, alternate]);
    }

    let base = if let Some(runtime_dir) = xdg_runtime_dir.filter(|value| !value.is_empty()) {
        PathBuf::from(runtime_dir)
    } else {
        PathBuf::from("/tmp")
    };
    let primary = base.join(if is_dev {
        "switchinput-ipc-dev.sock"
    } else {
        "switchinput-ipc.sock"
    });
    if !allow_fallback {
        return Ok(vec![primary]);
    }
    let alternate = base.join(if is_dev {
        "switchinput-ipc.sock"
    } else {
        "switchinput-ipc-dev.sock"
    });
    Ok(vec![primary, alternate])
}

#[cfg(any(windows, test))]
fn resolve_windows_pipe_names(
    override_path: Option<&str>,
    user_sid: &str,
    is_dev: bool,
    allow_fallback: bool,
) -> Vec<String> {
    if let Some(path) = override_path.filter(|value| !value.is_empty()) {
        return vec![path.to_owned()];
    }
    let pipe_for = |dev: bool| {
        if dev {
            format!(r"\\.\pipe\SwitchInput-{user_sid}-browser-dev-v1")
        } else {
            format!(r"\\.\pipe\SwitchInput-{user_sid}-browser-v1")
        }
    };
    let primary = pipe_for(is_dev);
    if !allow_fallback {
        return vec![primary];
    }
    vec![primary, pipe_for(!is_dev)]
}

#[cfg(unix)]
pub fn resolve_endpoints() -> io::Result<Vec<IpcEndpoint>> {
    let override_path = env::var("SWITCHINPUT_IPC_PATH").ok();
    let env_dev = env::var("SWITCHINPUT_IPC_DEV").ok();
    let args: Vec<String> = env::args().skip(1).collect();
    let allow_fallback = override_path.as_deref().is_none_or(str::is_empty)
        && detect_explicit_dev_mode(env_dev.as_deref(), &args).is_none();
    let is_dev = current_dev_mode();
    let home = env::var("HOME").ok();
    let xdg_runtime_dir = env::var("XDG_RUNTIME_DIR").ok();
    let paths = resolve_unix_ipc_paths(
        override_path.as_deref(),
        is_dev,
        allow_fallback,
        cfg!(target_os = "macos"),
        home.as_deref(),
        xdg_runtime_dir.as_deref(),
    )?;
    Ok(paths.into_iter().map(IpcEndpoint::UnixSocket).collect())
}

#[cfg(unix)]
pub fn connect(endpoint: &IpcEndpoint) -> io::Result<UnixTransport> {
    let IpcEndpoint::UnixSocket(path) = endpoint;
    let stream = std::os::unix::net::UnixStream::connect(path)?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    Ok(UnixTransport { stream })
}

#[cfg(unix)]
pub fn connect_any(endpoints: &[IpcEndpoint]) -> io::Result<UnixTransport> {
    let mut last_err = None;
    for endpoint in endpoints {
        match connect(endpoint) {
            Ok(transport) => return Ok(transport),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No IPC endpoints")))
}

#[cfg(unix)]
pub struct UnixTransport {
    stream: std::os::unix::net::UnixStream,
}

#[cfg(unix)]
impl IpcTransport for UnixTransport {
    fn send_frame(&mut self, payload: &[u8]) -> io::Result<()> {
        crate::protocol::write_ipc_frame(&mut self.stream, payload)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    fn recv_frame(&mut self) -> io::Result<Vec<u8>> {
        match crate::protocol::read_ipc_frame(&mut self.stream) {
            Ok(Some(payload)) => Ok(payload),
            Ok(None) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "IPC peer closed connection",
            )),
            Err(crate::protocol::FrameError::Io(err)) => Err(err),
            Err(err) => Err(io::Error::new(io::ErrorKind::InvalidData, err)),
        }
    }
}

#[cfg(windows)]
pub fn resolve_endpoints() -> io::Result<Vec<IpcEndpoint>> {
    let override_path = env::var("SWITCHINPUT_IPC_PATH").ok();
    if let Some(path) = override_path.filter(|value| !value.is_empty()) {
        return Ok(vec![IpcEndpoint::NamedPipe(path)]);
    }
    let env_dev = env::var("SWITCHINPUT_IPC_DEV").ok();
    let args: Vec<String> = env::args().skip(1).collect();
    let allow_fallback = detect_explicit_dev_mode(env_dev.as_deref(), &args).is_none();
    let is_dev = current_dev_mode();
    let sid_buf = win32::current_user_token_user_buf()?;
    let user_sid = win32::token_user_sid_string(&sid_buf)?;
    Ok(resolve_windows_pipe_names(None, &user_sid, is_dev, allow_fallback)
        .into_iter()
        .map(IpcEndpoint::NamedPipe)
        .collect())
}

#[cfg(windows)]
pub fn connect(endpoint: &IpcEndpoint) -> io::Result<NamedPipeTransport> {
    let IpcEndpoint::NamedPipe(pipe_name) = endpoint;
    let file = win32::open_verified_pipe(pipe_name)?;
    Ok(NamedPipeTransport { file })
}

#[cfg(windows)]
pub fn connect_any(endpoints: &[IpcEndpoint]) -> io::Result<NamedPipeTransport> {
    let mut last_err = None;
    for endpoint in endpoints {
        match connect(endpoint) {
            Ok(transport) => return Ok(transport),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No IPC endpoints")))
}

#[cfg(windows)]
pub struct NamedPipeTransport {
    file: std::fs::File,
}

#[cfg(windows)]
impl IpcTransport for NamedPipeTransport {
    fn send_frame(&mut self, payload: &[u8]) -> io::Result<()> {
        crate::protocol::write_ipc_frame(&mut self.file, payload)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    fn recv_frame(&mut self) -> io::Result<Vec<u8>> {
        match crate::protocol::read_ipc_frame(&mut self.file) {
            Ok(Some(payload)) => Ok(payload),
            Ok(None) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "IPC peer closed connection",
            )),
            Err(crate::protocol::FrameError::Io(err)) => Err(err),
            Err(err) => Err(io::Error::new(io::ErrorKind::InvalidData, err)),
        }
    }
}

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::ptr;

    type Handle = *mut c_void;

    const INVALID_HANDLE_VALUE: Handle = (-1isize) as Handle;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER_CLASS: u32 = 1;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const ERROR_INSUFFICIENT_BUFFER: i32 = 122;

    #[repr(C)]
    struct SidAndAttributes {
        sid: *mut c_void,
        attributes: u32,
    }

    #[repr(C)]
    struct TokenUser {
        user: SidAndAttributes,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
        fn GetNamedPipeServerProcessId(pipe: Handle, server_process_id: *mut u32) -> i32;
        fn CreateFileW(
            file_name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attributes: *const c_void,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: Handle,
        ) -> Handle;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(
            process_handle: Handle,
            desired_access: u32,
            token_handle: *mut Handle,
        ) -> i32;
        fn GetTokenInformation(
            token_handle: Handle,
            token_information_class: u32,
            token_information: *mut c_void,
            token_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *const c_void, string_sid: *mut *mut u16) -> i32;
        fn EqualSid(sid1: *const c_void, sid2: *const c_void) -> i32;
    }

    struct OwnedHandle(Handle);

    impl OwnedHandle {
        fn as_raw(&self) -> Handle {
            self.0
        }

        fn into_raw(self) -> Handle {
            let raw = self.0;
            std::mem::forget(self);
            raw
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct LocalMem(*mut c_void);

    impl Drop for LocalMem {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    fn process_token_user_buf(process: Handle) -> io::Result<Vec<u64>> {
        let mut token_raw: Handle = ptr::null_mut();
        let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token_raw) };
        if opened == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle(token_raw);

        let mut needed: u32 = 0;
        let probe = unsafe {
            GetTokenInformation(
                token.as_raw(),
                TOKEN_USER_CLASS,
                ptr::null_mut(),
                0,
                &mut needed,
            )
        };
        if probe != 0 || needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let last_err = io::Error::last_os_error();
        if last_err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER) {
            return Err(last_err);
        }

        let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
        let min_words = std::mem::size_of::<TokenUser>().div_ceil(std::mem::size_of::<u64>());
        if words < min_words {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "TOKEN_USER buffer smaller than struct size",
            ));
        }
        let mut buffer = vec![0u64; words];
        let byte_len = (words * std::mem::size_of::<u64>()) as u32;
        let ok = unsafe {
            GetTokenInformation(
                token.as_raw(),
                TOKEN_USER_CLASS,
                buffer.as_mut_ptr() as *mut c_void,
                byte_len,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buffer)
    }

    fn token_user_sid(buffer: &[u64]) -> *const c_void {
        let token_user = buffer.as_ptr() as *const TokenUser;
        unsafe { (*token_user).user.sid }
    }

    pub fn current_user_token_user_buf() -> io::Result<Vec<u64>> {
        let current_process = unsafe { GetCurrentProcess() };
        process_token_user_buf(current_process)
    }

    pub fn token_user_sid_string(buffer: &[u64]) -> io::Result<String> {
        let sid = token_user_sid(buffer);
        let mut string_sid_ptr: *mut u16 = ptr::null_mut();
        let ok = unsafe { ConvertSidToStringSidW(sid, &mut string_sid_ptr) };
        if ok == 0 || string_sid_ptr.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _guard = LocalMem(string_sid_ptr as *mut c_void);

        let mut len = 0usize;
        unsafe {
            while *string_sid_ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(string_sid_ptr, len);
            Ok(String::from_utf16_lossy(slice))
        }
    }

    fn verify_pipe_server_same_user(pipe: Handle) -> io::Result<()> {
        let mut server_pid: u32 = 0;
        let got_pid = unsafe { GetNamedPipeServerProcessId(pipe, &mut server_pid) };
        if got_pid == 0 {
            return Err(io::Error::last_os_error());
        }

        let server_proc_raw =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, server_pid) };
        if server_proc_raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let server_proc = OwnedHandle(server_proc_raw);

        let server_buf = process_token_user_buf(server_proc.as_raw())?;
        let current_buf = current_user_token_user_buf()?;
        let server_sid = token_user_sid(&server_buf);
        let current_sid = token_user_sid(&current_buf);

        let equal = unsafe { EqualSid(server_sid, current_sid) };
        if equal == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "IPC pipe server SID does not match current user",
            ));
        }
        Ok(())
    }

    pub fn open_verified_pipe(pipe_name: &str) -> io::Result<File> {
        let wide: Vec<u16> = std::ffi::OsStr::new(pipe_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let raw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let handle = OwnedHandle(raw);
        verify_pipe_server_same_user(handle.as_raw())?;
        let file = unsafe { File::from_raw_handle(handle.into_raw()) };
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_mode_detection_rules() {
        assert!(!detect_dev_mode(false, None, &[], Some(Path::new("/bin/switchinput-host"))));
        assert!(detect_dev_mode(true, None, &[], Some(Path::new("/bin/switchinput-host"))));
        assert!(detect_dev_mode(false, Some("1"), &[], Some(Path::new("/bin/switchinput-host"))));
        assert!(!detect_dev_mode(false, Some("0"), &[], Some(Path::new("/bin/switchinput-host"))));
        assert_eq!(detect_explicit_dev_mode(None, &[]), None);
        assert_eq!(detect_explicit_dev_mode(Some("1"), &[]), Some(true));
        assert_eq!(detect_explicit_dev_mode(Some("0"), &[]), Some(false));
        assert_eq!(
            detect_explicit_dev_mode(None, &["--dev".to_owned()]),
            Some(true)
        );
        assert!(detect_dev_mode(
            false,
            None,
            &["--dev".to_owned()],
            Some(Path::new("/bin/switchinput-host"))
        ));
        assert!(detect_dev_mode(
            false,
            None,
            &[],
            Some(Path::new("/bin/switchinput-host-dev"))
        ));
        assert!(detect_dev_mode(
            false,
            None,
            &[],
            Some(Path::new(r"C:\bin\switchinput-host-dev.exe"))
        ));
    }

    #[test]
    fn unix_paths_cover_macos_linux_dev_release_and_override() {
        let override_path = resolve_unix_ipc_paths(
            Some("/custom/test.sock"),
            false,
            true,
            true,
            Some("/Users/alice"),
            None,
        )
        .expect("override");
        assert_eq!(override_path, vec![PathBuf::from("/custom/test.sock")]);

        let mac_release =
            resolve_unix_ipc_paths(None, false, true, true, Some("/Users/alice"), None)
                .expect("mac");
        assert_eq!(
            mac_release,
            vec![
                PathBuf::from("/Users/alice/Library/Application Support/SwitchInput/ipc.sock"),
                PathBuf::from("/Users/alice/Library/Application Support/SwitchInput/ipc-dev.sock"),
            ]
        );

        let mac_dev =
            resolve_unix_ipc_paths(None, true, true, true, Some("/Users/alice"), None)
                .expect("mac dev");
        assert_eq!(
            mac_dev,
            vec![
                PathBuf::from("/Users/alice/Library/Application Support/SwitchInput/ipc-dev.sock"),
                PathBuf::from("/Users/alice/Library/Application Support/SwitchInput/ipc.sock"),
            ]
        );

        let mac_explicit =
            resolve_unix_ipc_paths(None, true, false, true, Some("/Users/alice"), None)
                .expect("mac explicit");
        assert_eq!(
            mac_explicit,
            vec![PathBuf::from(
                "/Users/alice/Library/Application Support/SwitchInput/ipc-dev.sock"
            )]
        );

        let linux_xdg = resolve_unix_ipc_paths(
            None,
            false,
            false,
            false,
            Some("/home/a"),
            Some("/run/user/1000"),
        )
        .expect("linux xdg");
        assert_eq!(
            linux_xdg,
            vec![PathBuf::from("/run/user/1000/switchinput-ipc.sock")]
        );

        let linux_xdg_dev = resolve_unix_ipc_paths(
            None,
            true,
            true,
            false,
            Some("/home/a"),
            Some("/run/user/1000"),
        )
        .expect("linux xdg dev");
        assert_eq!(
            linux_xdg_dev,
            vec![
                PathBuf::from("/run/user/1000/switchinput-ipc-dev.sock"),
                PathBuf::from("/run/user/1000/switchinput-ipc.sock"),
            ]
        );

        let linux_tmp = resolve_unix_ipc_paths(None, false, false, false, Some("/home/a"), None)
            .expect("linux tmp");
        assert_eq!(linux_tmp, vec![PathBuf::from("/tmp/switchinput-ipc.sock")]);
    }

    #[test]
    fn windows_pipe_names_cover_dev_release_and_override() {
        assert_eq!(
            resolve_windows_pipe_names(Some(r"\\.\pipe\custom"), "S-1-5-21-1", false, true),
            vec![r"\\.\pipe\custom".to_owned()]
        );
        assert_eq!(
            resolve_windows_pipe_names(None, "S-1-5-21-1", false, true),
            vec![
                r"\\.\pipe\SwitchInput-S-1-5-21-1-browser-v1".to_owned(),
                r"\\.\pipe\SwitchInput-S-1-5-21-1-browser-dev-v1".to_owned(),
            ]
        );
        assert_eq!(
            resolve_windows_pipe_names(None, "S-1-5-21-1", true, false),
            vec![r"\\.\pipe\SwitchInput-S-1-5-21-1-browser-dev-v1".to_owned()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn connect_any_falls_back_to_alternate_and_prefers_primary() {
        use std::os::unix::net::UnixListener;
        use std::time::{SystemTime, UNIX_EPOCH};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("si-ipc-fb-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create dir");
        let primary_path = dir.join("primary.sock");
        let alt_path = dir.join("alt.sock");

        let alt_listener = UnixListener::bind(&alt_path).expect("bind alt");
        let endpoints = vec![
            IpcEndpoint::UnixSocket(primary_path.clone()),
            IpcEndpoint::UnixSocket(alt_path.clone()),
        ];

        let mut transport = connect_any(&endpoints).expect("connect alt fallback");
        let (mut accepted_alt, _) = alt_listener.accept().expect("accept alt");
        transport.send_frame(b"alt").expect("send alt");
        let received = crate::protocol::read_ipc_frame(&mut accepted_alt)
            .expect("read alt")
            .expect("alt frame");
        assert_eq!(received, b"alt");

        let primary_listener = UnixListener::bind(&primary_path).expect("bind primary");
        let mut transport2 = connect_any(&endpoints).expect("connect primary preferred");
        let (mut accepted_primary, _) = primary_listener.accept().expect("accept primary");
        transport2.send_frame(b"pri").expect("send primary");
        let received_primary = crate::protocol::read_ipc_frame(&mut accepted_primary)
            .expect("read primary")
            .expect("primary frame");
        assert_eq!(received_primary, b"pri");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
