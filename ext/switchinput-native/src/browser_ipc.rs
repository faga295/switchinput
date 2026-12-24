//! Local IPC server and OS-verified browser peer-identity resolution.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use serde::{Deserialize, Serialize};

use crate::browser_install::is_dev_mode;
use crate::model::{BrowserHostDisconnect, BrowserSiteEvent};
use crate::platform::{EventCallback, PlatformEvent};

pub const IPC_PROTOCOL_VERSION: u32 = 1;
pub const IPC_FRAME_VERSION: u32 = 1;
pub const MAX_IPC_FRAME_BYTES: usize = 512 * 1024;
const MAX_PARTIAL_READ_TIMEOUTS: usize = 8;

pub type RpcHandler = Arc<dyn Fn(&PeerIdentity, &[u8]) -> Vec<u8> + Send + Sync>;

#[cfg(target_os = "macos")]
const MAX_SUN_PATH_BYTES: usize = 104;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostHandshake {
    pub proto: u32,
    pub host_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSiteFrame {
    pub v: u32,
    pub seq: u64,
    pub ts: u64,
    pub instance_id: String,
    pub window_id: i64,
    #[serde(default)]
    pub tab_id: Option<i64>,
    pub window_count: u32,
    pub window_focused: bool,
    #[serde(default)]
    pub page_focused: Option<bool>,
    #[serde(default)]
    pub host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    pub browser_app_id: String,
    pub browser_pid: Option<u32>,
}

#[cfg(any(target_os = "windows", test))]
pub fn format_windows_pipe_name(override_path: Option<&str>, sid: &str, dev: bool) -> String {
    if let Some(path) = override_path.map(str::trim).filter(|value| !value.is_empty()) {
        return path.to_owned();
    }
    let suffix = if dev { "dev-v1" } else { "v1" };
    format!(r"\\.\pipe\SwitchInput-{sid}-browser-{suffix}")
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn read_ipc_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, String> {
    read_ipc_frame_with_stop(reader, None)
}

fn read_ipc_frame_with_stop<R: Read>(
    reader: &mut R,
    stop_flag: Option<&AtomicBool>,
) -> Result<Option<Vec<u8>>, String> {
    let mut len_buf = [0u8; 4];
    let mut offset = 0usize;
    let mut partial_timeouts = 0usize;
    while offset < len_buf.len() {
        match reader.read(&mut len_buf[offset..]) {
            Ok(0) => {
                if offset == 0 {
                    return Ok(None);
                }
                return Err("Truncated IPC frame length prefix".to_owned());
            }
            Ok(read) => {
                offset += read;
                partial_timeouts = 0;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                if offset == 0 {
                    return Err("IPC_READ_TIMEOUT".to_owned());
                }
                if stop_flag.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                    return Ok(None);
                }
                partial_timeouts += 1;
                if partial_timeouts > MAX_PARTIAL_READ_TIMEOUTS {
                    return Err("Timed out reading partial IPC frame length".to_owned());
                }
                continue;
            }
            Err(err) => return Err(format!("Failed reading IPC frame length: {err}")),
        }
    }

    let frame_len = u32::from_le_bytes(len_buf) as usize;
    if frame_len == 0 || frame_len > MAX_IPC_FRAME_BYTES {
        return Err(format!(
            "Invalid IPC frame length {frame_len} (must be 1..={MAX_IPC_FRAME_BYTES})"
        ));
    }

    let mut payload = vec![0u8; frame_len];
    let mut filled = 0usize;
    partial_timeouts = 0;
    while filled < frame_len {
        match reader.read(&mut payload[filled..]) {
            Ok(0) => return Err("Truncated IPC frame payload".to_owned()),
            Ok(read) => {
                filled += read;
                partial_timeouts = 0;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                if stop_flag.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                    return Ok(None);
                }
                partial_timeouts += 1;
                if partial_timeouts > MAX_PARTIAL_READ_TIMEOUTS {
                    return Err("Timed out reading partial IPC frame payload".to_owned());
                }
                continue;
            }
            Err(err) => return Err(format!("Failed reading IPC frame payload: {err}")),
        }
    }
    Ok(Some(payload))
}

pub fn write_ipc_frame<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), String> {
    if payload.is_empty() || payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(format!(
            "Invalid outbound IPC frame length {} (must be 1..={MAX_IPC_FRAME_BYTES})",
            payload.len()
        ));
    }
    let len_bytes = (payload.len() as u32).to_le_bytes();
    writer
        .write_all(&len_bytes)
        .and_then(|()| writer.write_all(payload))
        .and_then(|()| writer.flush())
        .map_err(|err| format!("Failed writing IPC frame: {err}"))
}

pub fn parse_handshake(bytes: &[u8]) -> Result<HostHandshake, String> {
    let handshake: HostHandshake = serde_json::from_slice(bytes)
        .map_err(|err| format!("Invalid IPC handshake JSON: {err}"))?;
    if handshake.proto != IPC_PROTOCOL_VERSION {
        return Err(format!(
            "Unsupported IPC protocol version {} (expected {IPC_PROTOCOL_VERSION})",
            handshake.proto
        ));
    }
    if handshake.host_version.trim().is_empty() {
        return Err("IPC handshake host_version is empty".to_owned());
    }
    Ok(handshake)
}

pub fn parse_site_frame(bytes: &[u8]) -> Result<HostSiteFrame, String> {
    let frame: HostSiteFrame = serde_json::from_slice(bytes)
        .map_err(|err| format!("Invalid IPC site frame JSON: {err}"))?;
    if frame.v != IPC_FRAME_VERSION {
        return Err(format!(
            "Unsupported IPC site frame version {} (expected {IPC_FRAME_VERSION})",
            frame.v
        ));
    }
    if frame.instance_id.trim().is_empty() {
        return Err("IPC site frame instance_id is empty".to_owned());
    }
    Ok(frame)
}

/// Constructs a `BrowserSiteEvent` using ONLY the OS-resolved `browser_app_id`.
pub fn site_frame_to_event(frame: HostSiteFrame, browser_app_id: &str) -> BrowserSiteEvent {
    BrowserSiteEvent {
        conn_id: 0,
        browser_app_id: browser_app_id.to_owned(),
        instance_id: frame.instance_id,
        seq: frame.seq,
        ts: frame.ts,
        window_id: frame.window_id,
        tab_id: frame.tab_id,
        window_count: frame.window_count,
        window_focused: frame.window_focused,
        page_focused: frame.page_focused,
        host: frame.host,
    }
}

fn record_live_state(
    live_states: &Arc<Mutex<BTreeMap<(String, String), BrowserSiteEvent>>>,
    event: &BrowserSiteEvent,
) {
    let key = (event.browser_app_id.clone(), event.instance_id.clone());
    if let Ok(mut map) = live_states.lock() {
        let should_replace = match map.get(&key) {
            None => true,
            Some(existing)
                if event.conn_id != 0
                    && existing.conn_id != 0
                    && event.conn_id < existing.conn_id =>
            {
                false
            }
            Some(existing) if event.conn_id > existing.conn_id => true,
            Some(existing) => {
                event.conn_id == existing.conn_id
                    && (event.ts > existing.ts
                        || (event.ts == existing.ts && event.seq >= existing.seq))
            }
        };
        if should_replace {
            map.insert(key, event.clone());
        }
    }
}

fn remove_live_state_for_conn(
    live_states: &Arc<Mutex<BTreeMap<(String, String), BrowserSiteEvent>>>,
    browser_app_id: &str,
    instance_id: &str,
    conn_id: u64,
) {
    let key = (browser_app_id.to_owned(), instance_id.to_owned());
    if let Ok(mut map) = live_states.lock() {
        if map
            .get(&key)
            .is_some_and(|existing| existing.conn_id == conn_id)
        {
            map.remove(&key);
        }
    }
}

#[cfg(unix)]
type UdsPeerResolver =
    Arc<dyn Fn(&std::os::unix::net::UnixStream) -> Result<PeerIdentity, String> + Send + Sync>;

struct ServerHandle {
    stop_flag: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    #[cfg(unix)]
    socket_path: Option<PathBuf>,
    #[cfg(target_os = "windows")]
    pipe_name: Option<String>,
}

pub struct IpcServer {
    live_states: Arc<Mutex<BTreeMap<(String, String), BrowserSiteEvent>>>,
    connected_clients: Arc<Mutex<BTreeMap<u64, String>>>,
    connection_revision: Arc<AtomicU64>,
    next_conn_id: Arc<AtomicU64>,
    handle: Mutex<Option<ServerHandle>>,
    #[cfg(unix)]
    custom_socket_path: Option<PathBuf>,
    #[cfg(unix)]
    custom_peer_resolver: Option<UdsPeerResolver>,
}

impl IpcServer {
    pub fn new() -> Self {
        Self {
            live_states: Arc::new(Mutex::new(BTreeMap::new())),
            connected_clients: Arc::new(Mutex::new(BTreeMap::new())),
            connection_revision: Arc::new(AtomicU64::new(0)),
            next_conn_id: Arc::new(AtomicU64::new(1)),
            handle: Mutex::new(None),
            #[cfg(unix)]
            custom_socket_path: None,
            #[cfg(unix)]
            custom_peer_resolver: None,
        }
    }

    #[cfg(unix)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_custom_uds(path: PathBuf, peer_resolver: UdsPeerResolver) -> Self {
        Self {
            live_states: Arc::new(Mutex::new(BTreeMap::new())),
            connected_clients: Arc::new(Mutex::new(BTreeMap::new())),
            connection_revision: Arc::new(AtomicU64::new(0)),
            next_conn_id: Arc::new(AtomicU64::new(1)),
            handle: Mutex::new(None),
            custom_socket_path: Some(path),
            custom_peer_resolver: Some(peer_resolver),
        }
    }

    pub fn replay_states(&self) -> Vec<BrowserSiteEvent> {
        self.live_states
            .lock()
            .map(|map| map.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn connected_browsers(&self) -> Vec<String> {
        let Ok(map) = self.connected_clients.lock() else {
            return Vec::new();
        };
        let unique: BTreeSet<String> = map.values().cloned().collect();
        unique.into_iter().collect()
    }

    pub fn is_connected(&self) -> bool {
        self.connected_clients
            .lock()
            .is_ok_and(|map| !map.is_empty())
    }

    pub fn connection_revision(&self) -> u64 {
        self.connection_revision.load(Ordering::SeqCst)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn start(&self, on_event: EventCallback) -> Result<(), String> {
        self.start_with_rpc(on_event, None)
    }

    pub fn start_with_rpc(
        &self,
        on_event: EventCallback,
        on_rpc: Option<RpcHandler>,
    ) -> Result<(), String> {
        let mut guard = self
            .handle
            .lock()
            .map_err(|_| "IPC server lock poisoned".to_owned())?;
        if guard.is_some() {
            return Ok(());
        }

        #[cfg(target_os = "macos")]
        {
            let socket_path = match self.custom_socket_path.clone() {
                Some(path) => path,
                None => default_macos_socket_path(is_dev_mode())?,
            };
            let resolver = match self.custom_peer_resolver.clone() {
                Some(resolver) => resolver,
                None => Arc::new(macos::resolve_macos_peer),
            };
            let server_handle = self.start_uds(socket_path, resolver, on_event, on_rpc)?;
            *guard = Some(server_handle);
            return Ok(());
        }

        #[cfg(target_os = "windows")]
        {
            let pipe_name = windows_pipe::default_pipe_name(is_dev_mode())?;
            let server_handle = windows_pipe::start_named_pipe(
                pipe_name,
                Arc::clone(&self.live_states),
                Arc::clone(&self.connected_clients),
                Arc::clone(&self.connection_revision),
                Arc::clone(&self.next_conn_id),
                on_event,
                on_rpc,
            )?;
            *guard = Some(server_handle);
            return Ok(());
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            #[cfg(unix)]
            if let (Some(socket_path), Some(resolver)) = (
                self.custom_socket_path.clone(),
                self.custom_peer_resolver.clone(),
            ) {
                let server_handle = self.start_uds(socket_path, resolver, on_event, on_rpc)?;
                *guard = Some(server_handle);
            }
            let _ = on_event;
            let _ = on_rpc;
            Ok(())
        }
    }

    pub fn stop(&self) {
        let handle = self.handle.lock().ok().and_then(|mut guard| guard.take());
        let Some(mut handle) = handle else {
            return;
        };
        handle.stop_flag.store(true, Ordering::SeqCst);

        #[cfg(unix)]
        if let Some(socket_path) = handle.socket_path.as_ref() {
            let _ = std::os::unix::net::UnixStream::connect(socket_path);
        }
        #[cfg(target_os = "windows")]
        if let Some(pipe_name) = handle.pipe_name.as_deref() {
            windows_pipe::wake_accept_loop(pipe_name);
        }

        if let Some(thread) = handle.accept_thread.take() {
            let _ = thread.join();
        }

        #[cfg(unix)]
        if let Some(socket_path) = handle.socket_path.take() {
            let _ = std::fs::remove_file(socket_path);
        }
    }

    #[cfg(unix)]
    fn start_uds(
        &self,
        socket_path: PathBuf,
        resolver: UdsPeerResolver,
        on_event: EventCallback,
        on_rpc: Option<RpcHandler>,
    ) -> Result<ServerHandle, String> {
        use std::os::unix::net::UnixListener;

        let listener: UnixListener = bind_uds_probe_before_unlink(&socket_path)?;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let accept_stop = Arc::clone(&stop_flag);
        let live_states = Arc::clone(&self.live_states);
        let connected_clients = Arc::clone(&self.connected_clients);
        let connection_revision = Arc::clone(&self.connection_revision);
        let next_conn_id = Arc::clone(&self.next_conn_id);
        let accept_thread = thread::Builder::new()
            .name("switchinput-ipc-accept".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if accept_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let stream = match incoming {
                        Ok(stream) => stream,
                        Err(_) => {
                            if accept_stop.load(Ordering::SeqCst) {
                                break;
                            }
                            continue;
                        }
                    };
                    let client_stop = Arc::clone(&accept_stop);
                    let client_resolver = Arc::clone(&resolver);
                    let client_states = Arc::clone(&live_states);
                    let client_connected = Arc::clone(&connected_clients);
                    let client_conn_rev = Arc::clone(&connection_revision);
                    let conn_id = next_conn_id.fetch_add(1, Ordering::Relaxed);
                    let client_cb = Arc::clone(&on_event);
                    let client_rpc = on_rpc.clone();
                    let _ = thread::Builder::new()
                        .name("switchinput-ipc-client".into())
                        .spawn(move || {
                            let _ = stream
                                .set_read_timeout(Some(std::time::Duration::from_millis(250)));
                            let peer = match client_resolver(&stream) {
                                Ok(peer) => peer,
                                Err(_) => return,
                            };
                            serve_client_stream(
                                stream,
                                peer,
                                client_stop,
                                client_states,
                                client_connected,
                                client_conn_rev,
                                conn_id,
                                client_cb,
                                client_rpc,
                                is_pid_alive_unix,
                            );
                        });
                }
            })
            .map_err(|err| {
                let _ = std::fs::remove_file(&socket_path);
                format!("Failed to spawn IPC accept thread: {err}")
            })?;

        Ok(ServerHandle {
            stop_flag,
            accept_thread: Some(accept_thread),
            socket_path: Some(socket_path),
            #[cfg(target_os = "windows")]
            pipe_name: None,
        })
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.stop();
    }
}

struct ConnectedClientGuard {
    connected_clients: Arc<Mutex<BTreeMap<u64, String>>>,
    connection_revision: Arc<AtomicU64>,
    conn_id: u64,
}

impl Drop for ConnectedClientGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.connected_clients.lock() {
            map.remove(&self.conn_id);
        }
        self.connection_revision.fetch_add(1, Ordering::SeqCst);
    }
}

fn is_rpc_frame(bytes: &[u8]) -> Option<serde_json::Value> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    value.as_object()?.get("rpc")?.as_str()?;
    Some(value)
}

fn serve_client_stream<S: Read + Write>(
    mut stream: S,
    peer: PeerIdentity,
    stop_flag: Arc<AtomicBool>,
    live_states: Arc<Mutex<BTreeMap<(String, String), BrowserSiteEvent>>>,
    connected_clients: Arc<Mutex<BTreeMap<u64, String>>>,
    connection_revision: Arc<AtomicU64>,
    conn_id: u64,
    on_event: EventCallback,
    on_rpc: Option<RpcHandler>,
    pid_alive: fn(u32) -> bool,
) {
    let handshake_bytes = loop {
        if stop_flag.load(Ordering::SeqCst) {
            return;
        }
        match read_ipc_frame_with_stop(&mut stream, Some(&stop_flag)) {
            Ok(Some(bytes)) => break bytes,
            Ok(None) => return,
            Err(err) if err == "IPC_READ_TIMEOUT" => continue,
            Err(_) => return,
        }
    };
    if parse_handshake(&handshake_bytes).is_err() {
        return;
    }
    if let Ok(mut map) = connected_clients.lock() {
        map.insert(conn_id, peer.browser_app_id.clone());
    }
    connection_revision.fetch_add(1, Ordering::SeqCst);
    let _connected_guard = ConnectedClientGuard {
        connected_clients,
        connection_revision,
        conn_id,
    };

    let mut seen_instances: Vec<String> = Vec::new();
    loop {
        if stop_flag.load(Ordering::SeqCst) {
            return;
        }
        let frame_bytes = match read_ipc_frame_with_stop(&mut stream, Some(&stop_flag)) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => break,
            Err(err) if err == "IPC_READ_TIMEOUT" => continue,
            Err(_) => break,
        };
        if let Some(rpc_value) = is_rpc_frame(&frame_bytes) {
            let reply = if let Some(handler) = on_rpc.as_ref() {
                handler(&peer, &frame_bytes)
            } else {
                let req_id = rpc_value
                    .get("req_id")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                serde_json::to_vec(&serde_json::json!({
                    "req_id": req_id,
                    "ok": false,
                    "error": "RPC handler unavailable"
                }))
                .unwrap_or_default()
            };
            if write_ipc_frame(&mut stream, &reply).is_err() {
                break;
            }
            continue;
        }
        let Ok(frame) = parse_site_frame(&frame_bytes) else {
            break;
        };
        if !seen_instances.iter().any(|id| id == &frame.instance_id) {
            seen_instances.push(frame.instance_id.clone());
        }
        let mut event = site_frame_to_event(frame, &peer.browser_app_id);
        event.conn_id = conn_id;
        record_live_state(&live_states, &event);
        on_event(PlatformEvent::BrowserSiteChanged(event));
    }

    if stop_flag.load(Ordering::SeqCst) {
        return;
    }
    let browser_exited = peer.browser_pid.is_some_and(|pid| !pid_alive(pid));
    for instance_id in seen_instances {
        remove_live_state_for_conn(&live_states, &peer.browser_app_id, &instance_id, conn_id);
        on_event(PlatformEvent::BrowserHostDisconnected(
            BrowserHostDisconnect {
                conn_id,
                browser_app_id: peer.browser_app_id.clone(),
                instance_id,
                browser_exited,
            },
        ));
    }
}

#[cfg(unix)]
pub fn ensure_socket_dir_0700(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)
        .map_err(|err| format!("Failed to create IPC directory {}: {err}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|err| {
        format!(
            "Failed to set 0700 permissions on IPC directory {}: {err}",
            dir.display()
        )
    })?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn validate_uds_path_len(path: &Path) -> Result<(), String> {
    let len = path.as_os_str().as_encoded_bytes().len();
    if len >= MAX_SUN_PATH_BYTES {
        return Err(format!(
            "IPC socket path exceeds macOS sun_path limit ({len} >= {MAX_SUN_PATH_BYTES}): {}",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn validate_uds_path_len(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
pub fn bind_uds_probe_before_unlink(
    path: &Path,
) -> Result<std::os::unix::net::UnixListener, String> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    validate_uds_path_len(path)?;
    if let Some(parent) = path.parent() {
        ensure_socket_dir_0700(parent)?;
    }
    if std::fs::symlink_metadata(path).is_ok() {
        if UnixStream::connect(path).is_ok() {
            return Err(format!(
                "Another SwitchInput IPC server is already listening on {}",
                path.display()
            ));
        }
        std::fs::remove_file(path)
            .map_err(|err| format!("Failed to remove stale socket {}: {err}", path.display()))?;
    }
    let listener = UnixListener::bind(path)
        .map_err(|err| format!("Failed to bind IPC socket {}: {err}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|err| {
        let _ = std::fs::remove_file(path);
        format!(
            "Failed to set 0600 permissions on IPC socket {}: {err}",
            path.display()
        )
    })?;
    Ok(listener)
}

#[cfg(target_os = "macos")]
pub fn default_macos_socket_path(dev: bool) -> Result<PathBuf, String> {
    if let Ok(override_path) = std::env::var("SWITCHINPUT_IPC_PATH")
        && !override_path.trim().is_empty()
    {
        let path = PathBuf::from(override_path.trim());
        validate_uds_path_len(&path)?;
        return Ok(path);
    }
    let home = dirs::home_dir().ok_or_else(|| "Unable to locate home directory".to_owned())?;
    let socket_dir = home
        .join("Library")
        .join("Application Support")
        .join("SwitchInput");
    ensure_socket_dir_0700(&socket_dir)?;
    let file_name = if dev { "ipc-dev.sock" } else { "ipc.sock" };
    let path = socket_dir.join(file_name);
    validate_uds_path_len(&path)?;
    Ok(path)
}

#[cfg(unix)]
fn is_pid_alive_unix(pid: u32) -> bool {
    const EPERM: i32 = 1;
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    let rc = unsafe { kill(pid as i32, 0) };
    if rc == 0 {
        true
    } else {
        io::Error::last_os_error().raw_os_error() == Some(EPERM)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::UnixStream;

    use objc2::rc::autoreleasepool;
    use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication};

    use super::PeerIdentity;

    const SOL_LOCAL: i32 = 0;
    const LOCAL_PEERPID: i32 = 0x002;
    const LOCAL_PEERTOKEN: i32 = 0x006;
    const PROC_PIDTBSDINFO: i32 = 3;
    const MAXCOMLEN: usize = 16;
    const MAX_PARENT_HOPS: usize = 6;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AuditToken {
        val: [u32; 8],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ProcBsdInfo {
        pbi_flags: u32,
        pbi_status: u32,
        pbi_xstatus: u32,
        pbi_pid: u32,
        pbi_ppid: u32,
        pbi_uid: u32,
        pbi_gid: u32,
        pbi_ruid: u32,
        pbi_rgid: u32,
        pbi_svuid: u32,
        pbi_svgid: u32,
        rfu_1: u32,
        pbi_comm: [u8; MAXCOMLEN],
        pbi_name: [u8; 2 * MAXCOMLEN],
        pbi_nfiles: u32,
        pbi_pgid: u32,
        pbi_pjobc: u32,
        e_tdev: u32,
        e_tpgid: u32,
        pbi_nice: i32,
        pbi_start_tvsec: u64,
        pbi_start_tvusec: u64,
    }

    const _: () = assert!(size_of::<ProcBsdInfo>() == 136);

    unsafe extern "C" {
        fn geteuid() -> u32;
        fn getpeereid(s: i32, euid: *mut u32, egid: *mut u32) -> i32;
        fn getsockopt(
            socket: i32,
            level: i32,
            option_name: i32,
            option_value: *mut c_void,
            option_len: *mut u32,
        ) -> i32;
        fn proc_pidinfo(
            pid: i32,
            flavor: i32,
            arg: u64,
            buffer: *mut c_void,
            buffersize: i32,
        ) -> i32;
    }

    fn read_bsd_info(pid: i32) -> Option<ProcBsdInfo> {
        let mut info: ProcBsdInfo = unsafe { std::mem::zeroed() };
        let size = size_of::<ProcBsdInfo>() as i32;
        let ret = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut ProcBsdInfo).cast::<c_void>(),
                size,
            )
        };
        (ret == size).then_some(info)
    }

    fn is_helper_process(
        bundle_id: Option<&str>,
        bundle_path: Option<&str>,
        exe_path: Option<&str>,
    ) -> bool {
        if let Some(id) = bundle_id {
            let lower = id.to_ascii_lowercase();
            if lower.ends_with(".helper") || lower.contains(".helper.") {
                return true;
            }
        }
        for path in [bundle_path, exe_path].into_iter().flatten() {
            if path.contains("/Helpers/") || path.contains("/Contents/Frameworks/") {
                return true;
            }
        }
        false
    }

    fn resolve_peer_host_pid(stream: &UnixStream) -> Result<i32, String> {
        let fd = stream.as_raw_fd();
        let my_euid = unsafe { geteuid() };
        let mut peer_euid = u32::MAX;
        let mut peer_egid = u32::MAX;
        if unsafe { getpeereid(fd, &mut peer_euid, &mut peer_egid) } != 0 {
            return Err("getpeereid failed for IPC peer".to_owned());
        }
        if peer_euid != my_euid {
            return Err(format!(
                "Rejected IPC peer with mismatched euid {peer_euid} (expected {my_euid})"
            ));
        }

        let mut audit_token = AuditToken { val: [0; 8] };
        let mut token_len = size_of::<AuditToken>() as u32;
        let token_rc = unsafe {
            getsockopt(
                fd,
                SOL_LOCAL,
                LOCAL_PEERTOKEN,
                (&mut audit_token as *mut AuditToken).cast::<c_void>(),
                &mut token_len,
            )
        };
        if token_rc == 0 && token_len as usize == size_of::<AuditToken>() {
            if audit_token.val[1] != my_euid {
                return Err(format!(
                    "Rejected IPC peer with mismatched audit token euid {}",
                    audit_token.val[1]
                ));
            }
            let pid = audit_token.val[5] as i32;
            if pid > 0 {
                return Ok(pid);
            }
        }

        let mut peer_pid: i32 = 0;
        let mut pid_len = size_of::<i32>() as u32;
        let pid_rc = unsafe {
            getsockopt(
                fd,
                SOL_LOCAL,
                LOCAL_PEERPID,
                (&mut peer_pid as *mut i32).cast::<c_void>(),
                &mut pid_len,
            )
        };
        if pid_rc == 0 && peer_pid > 0 {
            Ok(peer_pid)
        } else {
            Err("Failed to obtain IPC peer PID".to_owned())
        }
    }

    pub fn resolve_macos_peer(stream: &UnixStream) -> Result<PeerIdentity, String> {
        let host_pid = resolve_peer_host_pid(stream)?;
        let mut chain: Vec<i32> = Vec::with_capacity(MAX_PARENT_HOPS);
        let mut current = read_bsd_info(host_pid)
            .ok_or_else(|| format!("proc_pidinfo failed for host pid {host_pid}"))?;

        for _ in 0..MAX_PARENT_HOPS {
            let ppid = current.pbi_ppid as i32;
            if ppid <= 1 || ppid == current.pbi_pid as i32 {
                break;
            }
            let Some(parent) = read_bsd_info(ppid) else {
                break;
            };
            let parent_start = (parent.pbi_start_tvsec, parent.pbi_start_tvusec);
            let child_start = (current.pbi_start_tvsec, current.pbi_start_tvusec);
            if parent_start > child_start {
                break;
            }
            chain.push(ppid);
            current = parent;
        }

        autoreleasepool(|_| {
            let mut outermost_app_fallback: Option<PeerIdentity> = None;
            for pid in chain {
                let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
                else {
                    continue;
                };
                let bundle_id = app.bundleIdentifier().map(|value| value.to_string());
                let bundle_path = app
                    .bundleURL()
                    .and_then(|url| url.path())
                    .map(|value| value.to_string());
                let exe_path = app
                    .executableURL()
                    .and_then(|url| url.path())
                    .map(|value| value.to_string());
                if is_helper_process(
                    bundle_id.as_deref(),
                    bundle_path.as_deref(),
                    exe_path.as_deref(),
                ) {
                    continue;
                }
                let app_id = bundle_id
                    .clone()
                    .filter(|value| !value.trim().is_empty())
                    .or_else(|| exe_path.clone().filter(|value| !value.trim().is_empty()));
                let Some(app_id) = app_id else {
                    continue;
                };
                if app.activationPolicy() == NSApplicationActivationPolicy::Regular {
                    return Ok(PeerIdentity {
                        browser_app_id: app_id,
                        browser_pid: Some(pid as u32),
                    });
                }
                if bundle_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(".app"))
                {
                    outermost_app_fallback = Some(PeerIdentity {
                        browser_app_id: app_id,
                        browser_pid: Some(pid as u32),
                    });
                }
            }
            outermost_app_fallback
                .ok_or_else(|| format!("Could not resolve enclosing browser for host pid {host_pid}"))
        })
    }
}

#[cfg(target_os = "windows")]
mod windows_pipe {
    use std::collections::{BTreeMap, HashMap};
    use std::ffi::OsString;
    use std::io::{self, Read, Write};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, FILETIME,
        HANDLE, INVALID_HANDLE_VALUE, LocalFree, STILL_ACTIVE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING,
        PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
        PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
        PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
        PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    use super::{PeerIdentity, RpcHandler, ServerHandle, serve_client_stream};
    use crate::model::BrowserSiteEvent;
    use crate::platform::EventCallback;
    use crate::platform::windows_helpers::canonical_windows_app_id;

    const MAX_PARENT_HOPS: usize = 4;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;

    struct OwnedHandle(HANDLE);
    unsafe impl Send for OwnedHandle {}

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    struct PipeStream(HANDLE);

    impl Read for PipeStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut bytes_read = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.0,
                    buf.as_mut_ptr(),
                    buf.len().min(u32::MAX as usize) as u32,
                    &mut bytes_read,
                    ptr::null_mut(),
                )
            };
            if ok != 0 {
                return Ok(bytes_read as usize);
            }
            let err = io::Error::last_os_error();
            if matches!(
                err.raw_os_error().map(|v| v as u32),
                Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA)
            ) {
                Ok(0)
            } else {
                Err(err)
            }
        }
    }

    impl Write for PipeStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut bytes_written = 0u32;
            let ok = unsafe {
                WriteFile(
                    self.0,
                    buf.as_ptr(),
                    buf.len().min(u32::MAX as usize) as u32,
                    &mut bytes_written,
                    ptr::null_mut(),
                )
            };
            if ok != 0 {
                Ok(bytes_written as usize)
            } else {
                Err(io::Error::last_os_error())
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn to_wide_null(value: &str) -> Vec<u16> {
        std::ffi::OsStr::new(value)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn current_user_sid_string() -> Result<String, String> {
        let mut token: HANDLE = ptr::null_mut();
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if ok == 0 || token.is_null() {
            return Err("OpenProcessToken failed for current process".to_owned());
        }
        let _token_guard = OwnedHandle(token);
        let mut required = 0u32;
        unsafe { GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut required) };
        if required == 0 {
            return Err("GetTokenInformation returned empty buffer size".to_owned());
        }
        let mut buffer = vec![0u8; required as usize];
        let ok2 = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                required,
                &mut required,
            )
        };
        if ok2 == 0 {
            return Err("GetTokenInformation failed for TokenUser".to_owned());
        }
        let token_user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
        let mut sid_w: *mut u16 = ptr::null_mut();
        let ok3 = unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_w) };
        if ok3 == 0 || sid_w.is_null() {
            return Err("ConvertSidToStringSidW failed".to_owned());
        }
        let mut len = 0usize;
        unsafe {
            while *sid_w.add(len) != 0 {
                len += 1;
            }
        }
        let slice = unsafe { std::slice::from_raw_parts(sid_w, len) };
        let sid = OsString::from_wide(slice).to_string_lossy().into_owned();
        unsafe { LocalFree(sid_w.cast()) };
        Ok(sid)
    }

    pub fn default_pipe_name(dev: bool) -> Result<String, String> {
        let override_path = std::env::var("SWITCHINPUT_IPC_PATH").ok();
        if let Some(path) = override_path.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
            return Ok(path.to_owned());
        }
        let sid = current_user_sid_string()?;
        Ok(super::format_windows_pipe_name(None, &sid, dev))
    }

    fn create_pipe_instance(pipe_name: &str, sid: &str, first: bool) -> Result<OwnedHandle, String> {
        let sddl = format!("D:P(A;;GA;;;{sid})");
        let sddl_w = to_wide_null(&sddl);
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let sd_ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_w.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if sd_ok == 0 {
            return Err("ConvertStringSecurityDescriptorToSecurityDescriptorW failed".to_owned());
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let open_mode = if first {
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            PIPE_ACCESS_DUPLEX
        };
        let pipe_w = to_wide_null(pipe_name);
        let handle = unsafe {
            CreateNamedPipeW(
                pipe_w.as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                65536,
                65536,
                0,
                &sa,
            )
        };
        unsafe { LocalFree(sd.cast()) };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(format!(
                "CreateNamedPipeW failed for {pipe_name}: {}",
                io::Error::last_os_error()
            ));
        }
        Ok(OwnedHandle(handle))
    }

    fn process_creation_time(pid: u32) -> Option<u64> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let _guard = OwnedHandle(handle);
        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = creation;
        let mut kernel = creation;
        let mut user = creation;
        let ok = unsafe {
            GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
        };
        (ok != 0).then(|| ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64))
    }

    fn process_image_path(pid: u32) -> Option<String> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let _guard = OwnedHandle(handle);
        let mut buffer = vec![0u16; 1024];
        let mut size = buffer.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size) };
        if ok == 0 || size == 0 {
            return None;
        }
        Some(OsString::from_wide(&buffer[..size as usize]).to_string_lossy().into_owned())
    }

    fn snapshot_parent_map() -> HashMap<u32, u32> {
        let mut map = HashMap::new();
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return map;
        }
        let _guard = OwnedHandle(snap);
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
        while ok != 0 {
            map.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            ok = unsafe { Process32NextW(snap, &mut entry) };
        }
        map
    }

    fn resolve_windows_peer(pipe: HANDLE) -> Result<PeerIdentity, String> {
        let mut host_pid = 0u32;
        let ok = unsafe { GetNamedPipeClientProcessId(pipe, &mut host_pid) };
        if ok == 0 || host_pid == 0 {
            return Err("GetNamedPipeClientProcessId failed".to_owned());
        }
        let parent_map = snapshot_parent_map();
        let mut current_pid = host_pid;
        let mut current_start = process_creation_time(current_pid);

        for _ in 0..MAX_PARENT_HOPS {
            let Some(&parent_pid) = parent_map.get(&current_pid) else {
                break;
            };
            if parent_pid == 0 || parent_pid == current_pid {
                break;
            }
            let Some(parent_start) = process_creation_time(parent_pid) else {
                break;
            };
            if let Some(child_start) = current_start
                && parent_start > child_start
            {
                break;
            }
            let Some(image_path) = process_image_path(parent_pid) else {
                current_pid = parent_pid;
                current_start = Some(parent_start);
                continue;
            };
            let lower = image_path.to_ascii_lowercase();
            if lower.ends_with("\\cmd.exe") {
                current_pid = parent_pid;
                current_start = Some(parent_start);
                continue;
            }
            if let Some(app_id) = canonical_windows_app_id(&image_path) {
                return Ok(PeerIdentity {
                    browser_app_id: app_id,
                    browser_pid: Some(parent_pid),
                });
            }
            current_pid = parent_pid;
            current_start = Some(parent_start);
        }
        Err(format!(
            "Could not resolve enclosing browser for host pid {host_pid}"
        ))
    }

    fn is_pid_alive_windows(pid: u32) -> bool {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let _guard = OwnedHandle(handle);
        let mut exit_code = 0u32;
        let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
        ok != 0 && exit_code == STILL_ACTIVE as u32
    }

    pub fn wake_accept_loop(pipe_name: &str) {
        let pipe_w = to_wide_null(pipe_name);
        let handle = unsafe {
            CreateFileW(
                pipe_w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(handle) };
        }
    }

    pub fn start_named_pipe(
        pipe_name: String,
        live_states: Arc<Mutex<BTreeMap<(String, String), BrowserSiteEvent>>>,
        connected_clients: Arc<Mutex<BTreeMap<u64, String>>>,
        connection_revision: Arc<AtomicU64>,
        next_conn_id: Arc<AtomicU64>,
        on_event: EventCallback,
        on_rpc: Option<RpcHandler>,
    ) -> Result<ServerHandle, String> {
        let sid = current_user_sid_string()?;
        let first_pipe = create_pipe_instance(&pipe_name, &sid, true)?;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let accept_stop = Arc::clone(&stop_flag);
        let accept_pipe_name = pipe_name.clone();

        let accept_thread = thread::Builder::new()
            .name("switchinput-pipe-accept".into())
            .spawn(move || {
                let mut pending_pipe = Some(first_pipe);
                while !accept_stop.load(Ordering::SeqCst) {
                    let pipe = match pending_pipe.take() {
                        Some(pipe) => pipe,
                        None => match create_pipe_instance(&accept_pipe_name, &sid, false) {
                            Ok(pipe) => pipe,
                            Err(_) => break,
                        },
                    };
                    let connected = unsafe { ConnectNamedPipe(pipe.0, ptr::null_mut()) };
                    let ok = connected != 0
                        || io::Error::last_os_error().raw_os_error()
                            == Some(ERROR_PIPE_CONNECTED as i32);
                    if !ok || accept_stop.load(Ordering::SeqCst) {
                        unsafe { DisconnectNamedPipe(pipe.0) };
                        if accept_stop.load(Ordering::SeqCst) {
                            break;
                        }
                        continue;
                    }
                    let client_stop = Arc::clone(&accept_stop);
                    let client_states = Arc::clone(&live_states);
                    let client_connected = Arc::clone(&connected_clients);
                    let client_conn_rev = Arc::clone(&connection_revision);
                    let conn_id = next_conn_id.fetch_add(1, Ordering::Relaxed);
                    let client_cb = Arc::clone(&on_event);
                    let client_rpc = on_rpc.clone();
                    let _ = thread::Builder::new()
                        .name("switchinput-pipe-client".into())
                        .spawn(move || {
                            let peer = match resolve_windows_peer(pipe.0) {
                                Ok(peer) => peer,
                                Err(_) => {
                                    unsafe { DisconnectNamedPipe(pipe.0) };
                                    return;
                                }
                            };
                            serve_client_stream(
                                PipeStream(pipe.0),
                                peer,
                                client_stop,
                                client_states,
                                client_connected,
                                client_conn_rev,
                                conn_id,
                                client_cb,
                                client_rpc,
                                is_pid_alive_windows,
                            );
                            unsafe { DisconnectNamedPipe(pipe.0) };
                        });
                }
            })
            .map_err(|err| format!("Failed to spawn Named Pipe accept thread: {err}"))?;

        Ok(ServerHandle {
            stop_flag,
            accept_thread: Some(accept_thread),
            pipe_name: Some(pipe_name),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for<F: Fn() -> bool>(timeout: Duration, predicate: F) {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if predicate() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("Timed out waiting for condition");
    }

    #[test]
    fn framing_roundtrip_and_bounds_validation() {
        let mut buf = Vec::new();
        let payload = br#"{"proto":1,"host_version":"0.1.0"}"#;
        write_ipc_frame(&mut buf, payload).expect("write frame");
        let decoded = read_ipc_frame(&mut &buf[..])
            .expect("read frame")
            .expect("some frame");
        assert_eq!(decoded, payload);
        assert_eq!(read_ipc_frame(&mut &buf[buf.len()..]).expect("eof"), None);

        let oversized = vec![b'a'; MAX_IPC_FRAME_BYTES + 1];
        assert!(write_ipc_frame(&mut Vec::new(), &oversized).is_err());
        let bad_len = ((MAX_IPC_FRAME_BYTES + 1) as u32).to_le_bytes();
        assert!(read_ipc_frame(&mut &bad_len[..]).is_err());
        let zero_len = 0u32.to_le_bytes();
        assert!(read_ipc_frame(&mut &zero_len[..]).is_err());
    }

    #[test]
    fn windows_pipe_name_formatting_matches_host_contract() {
        assert_eq!(
            format_windows_pipe_name(Some(r"\\.\pipe\custom"), "S-1-5-21-1", false),
            r"\\.\pipe\custom"
        );
        assert_eq!(
            format_windows_pipe_name(None, "S-1-5-21-1", false),
            r"\\.\pipe\SwitchInput-S-1-5-21-1-browser-v1"
        );
        assert_eq!(
            format_windows_pipe_name(None, "S-1-5-21-1", true),
            r"\\.\pipe\SwitchInput-S-1-5-21-1-browser-dev-v1"
        );
    }

    #[test]
    fn partial_frame_read_recovers_from_timeout_and_respects_stop_flag() {
        struct ChunkedTimeoutReader {
            chunks: Vec<Result<Vec<u8>, io::ErrorKind>>,
            index: usize,
        }

        impl Read for ChunkedTimeoutReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.index >= self.chunks.len() {
                    return Ok(0);
                }
                let step = self.chunks[self.index].clone();
                self.index += 1;
                match step {
                    Ok(bytes) => {
                        let len = bytes.len().min(buf.len());
                        buf[..len].copy_from_slice(&bytes[..len]);
                        Ok(len)
                    }
                    Err(kind) => Err(io::Error::new(kind, "simulated timeout")),
                }
            }
        }

        let payload = br#"{"ok":true}"#;
        let len_bytes = (payload.len() as u32).to_le_bytes();
        let mut reader = ChunkedTimeoutReader {
            chunks: vec![
                Ok(len_bytes[..2].to_vec()),
                Err(io::ErrorKind::WouldBlock),
                Ok(len_bytes[2..].to_vec()),
                Err(io::ErrorKind::TimedOut),
                Ok(payload[..4].to_vec()),
                Err(io::ErrorKind::WouldBlock),
                Ok(payload[4..].to_vec()),
            ],
            index: 0,
        };
        let stop = AtomicBool::new(false);
        let decoded = read_ipc_frame_with_stop(&mut reader, Some(&stop))
            .expect("recover partial timeouts")
            .expect("frame present");
        assert_eq!(decoded, payload);

        let mut stalled_reader = ChunkedTimeoutReader {
            chunks: vec![
                Ok(len_bytes[..2].to_vec()),
                Err(io::ErrorKind::WouldBlock),
            ],
            index: 0,
        };
        stop.store(true, Ordering::SeqCst);
        assert_eq!(
            read_ipc_frame_with_stop(&mut stalled_reader, Some(&stop)).expect("stop returns None"),
            None
        );
    }

    #[test]
    fn handshake_and_site_frame_ignore_spoofed_browser_id() {
        let hs = parse_handshake(br#"{"proto":1,"host_version":"0.1.0"}"#).expect("handshake");
        assert_eq!(hs.proto, 1);
        assert!(parse_handshake(br#"{"proto":2,"host_version":"0.1.0"}"#).is_err());

        let raw_site = br#"{
            "v": 1,
            "seq": 7,
            "ts": 1000,
            "instance_id": "inst-1",
            "window_id": 10,
            "tab_id": 20,
            "window_count": 1,
            "window_focused": true,
            "page_focused": true,
            "host": "feishu.cn",
            "browser_app_id": "com.evil.spoofed"
        }"#;
        let frame = parse_site_frame(raw_site).expect("site frame");
        let event = site_frame_to_event(frame, "com.google.Chrome");
        assert_eq!(event.browser_app_id, "com.google.Chrome");
        assert_eq!(event.host.as_deref(), Some("feishu.cn"));
        assert_eq!(event.tab_id, Some(20));
    }

    #[cfg(unix)]
    #[test]
    fn uds_server_probe_before_unlink_handshake_replay_and_disconnect() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixStream;

        let base = std::env::temp_dir().join(format!("si-ipc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sock_path = base.join("ipc.sock");

        let events: Arc<Mutex<Vec<PlatformEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        let server = IpcServer::with_custom_uds(
            sock_path.clone(),
            Arc::new(|_stream| {
                Ok(PeerIdentity {
                    browser_app_id: "com.google.Chrome".to_owned(),
                    browser_pid: Some(u32::MAX - 1),
                })
            }),
        );
        server
            .start(Arc::new(move |ev| {
                events_cb.lock().expect("events lock").push(ev);
            }))
            .expect("start server");

        let dir_mode = std::fs::metadata(&base).expect("dir meta").permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let sock_mode =
            std::fs::metadata(&sock_path).expect("sock meta").permissions().mode() & 0o777;
        assert_eq!(sock_mode, 0o600);

        // Second server MUST refuse to hijack the live socket.
        let second = IpcServer::with_custom_uds(
            sock_path.clone(),
            Arc::new(|_stream| {
                Ok(PeerIdentity {
                    browser_app_id: "com.other".to_owned(),
                    browser_pid: None,
                })
            }),
        );
        assert!(second.start(Arc::new(|_| {})).is_err());

        // Connect real client, send handshake + spoofed site frame.
        let mut client = UnixStream::connect(&sock_path).expect("connect");
        write_ipc_frame(&mut client, br#"{"proto":1,"host_version":"0.1.0"}"#)
            .expect("send handshake");
        write_ipc_frame(
            &mut client,
            br#"{"v":1,"seq":1,"ts":100,"instance_id":"i1","window_id":1,"tab_id":2,"window_count":1,"window_focused":true,"page_focused":true,"host":"github.com","browser_app_id":"com.spoofed"}"#,
        )
        .expect("send site frame");

        wait_for(Duration::from_secs(2), || {
            !server.replay_states().is_empty()
        });

        let replay = server.replay_states();
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].browser_app_id, "com.google.Chrome");
        assert_eq!(replay[0].host.as_deref(), Some("github.com"));

        // Disconnect client; fake non-existent PID triggers browser_exited = true and clears replay.
        drop(client);
        wait_for(Duration::from_secs(2), || {
            events
                .lock()
                .expect("events")
                .iter()
                .any(|ev| matches!(ev, PlatformEvent::BrowserHostDisconnected(d) if d.browser_exited))
        });
        assert!(server.replay_states().is_empty());

        server.stop();
        assert!(!sock_path.exists());

        // Create a stale dead socket file; new server should clean and bind cleanly.
        let _ = std::os::unix::net::UnixListener::bind(&sock_path).expect("create stale sock");
        let restarted = IpcServer::with_custom_uds(
            sock_path.clone(),
            Arc::new(|_stream| {
                Ok(PeerIdentity {
                    browser_app_id: "com.google.Chrome".to_owned(),
                    browser_pid: Some(std::process::id()),
                })
            }),
        );
        restarted.start(Arc::new(|_| {})).expect("bind over stale socket");
        restarted.stop();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn uds_server_tracks_connected_clients_and_handles_rpc_without_disconnect() {
        use std::os::unix::net::UnixStream;

        let base = std::env::temp_dir().join(format!("si-ipc-rpc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sock_path = base.join("ipc.sock");

        let server = IpcServer::with_custom_uds(
            sock_path.clone(),
            Arc::new(|_stream| {
                Ok(PeerIdentity {
                    browser_app_id: "com.google.Chrome".to_owned(),
                    browser_pid: Some(std::process::id()),
                })
            }),
        );
        assert!(!server.is_connected());
        assert!(server.connected_browsers().is_empty());

        server
            .start_with_rpc(
                Arc::new(|_| {}),
                Some(Arc::new(|peer, raw| {
                    let req: serde_json::Value = serde_json::from_slice(raw).expect("rpc json");
                    let req_id = req.get("req_id").cloned().unwrap_or(serde_json::Value::Null);
                    if req.get("rpc").and_then(|v| v.as_str()) == Some("fail") {
                        return serde_json::to_vec(&serde_json::json!({
                            "req_id": req_id,
                            "ok": false,
                            "error": "boom"
                        }))
                        .unwrap();
                    }
                    serde_json::to_vec(&serde_json::json!({
                        "req_id": req_id,
                        "ok": true,
                        "browser": peer.browser_app_id
                    }))
                    .unwrap()
                })),
            )
            .expect("start server");

        let mut client = UnixStream::connect(&sock_path).expect("connect");
        write_ipc_frame(&mut client, br#"{"proto":1,"host_version":"0.1.0"}"#)
            .expect("handshake");

        wait_for(Duration::from_secs(2), || server.is_connected());
        assert_eq!(server.connected_browsers(), vec!["com.google.Chrome"]);

        write_ipc_frame(&mut client, br#"{"req_id":1,"rpc":"fail"}"#).expect("send fail rpc");
        let reply1: serde_json::Value = serde_json::from_slice(
            &read_ipc_frame(&mut client)
                .expect("read reply1")
                .expect("reply1 frame"),
        )
        .expect("reply1 json");
        assert_eq!(reply1["req_id"], 1);
        assert_eq!(reply1["ok"], false);

        // Connection MUST stay open after an RPC error reply.
        write_ipc_frame(&mut client, br#"{"req_id":2,"rpc":"ping"}"#).expect("send ping rpc");
        let reply2: serde_json::Value = serde_json::from_slice(
            &read_ipc_frame(&mut client)
                .expect("read reply2")
                .expect("reply2 frame"),
        )
        .expect("reply2 json");
        assert_eq!(reply2["req_id"], 2);
        assert_eq!(reply2["ok"], true);
        assert_eq!(reply2["browser"], "com.google.Chrome");

        drop(client);
        wait_for(Duration::from_secs(2), || !server.is_connected());
        assert!(server.connected_browsers().is_empty());

        server.stop();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn c8_non_exit_disconnect_clears_live_state_without_evicting_newer_conn() {
        use std::os::unix::net::UnixStream;

        let base = std::env::temp_dir().join(format!("si-ipc-c8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sock_path = base.join("ipc.sock");

        let events: Arc<Mutex<Vec<PlatformEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        let server = IpcServer::with_custom_uds(
            sock_path.clone(),
            Arc::new(|_stream| {
                Ok(PeerIdentity {
                    browser_app_id: "com.google.Chrome".to_owned(),
                    browser_pid: Some(std::process::id()),
                })
            }),
        );
        server
            .start(Arc::new(move |ev| {
                events_cb.lock().expect("events lock").push(ev);
            }))
            .expect("start server");

        // Non-browser-exit disconnect (pid is alive) MUST remove live_states entry.
        let mut client1 = UnixStream::connect(&sock_path).expect("connect c1");
        write_ipc_frame(&mut client1, br#"{"proto":1,"host_version":"0.1.0"}"#).expect("hs1");
        write_ipc_frame(
            &mut client1,
            br#"{"v":1,"seq":5,"ts":500,"instance_id":"i1","window_id":1,"tab_id":1,"window_count":1,"window_focused":true,"page_focused":true,"host":"old.example.com"}"#,
        )
        .expect("frame1");
        wait_for(Duration::from_secs(2), || {
            server
                .replay_states()
                .iter()
                .any(|s| s.host.as_deref() == Some("old.example.com"))
        });
        let old_conn_id = server.replay_states()[0].conn_id;
        assert!(old_conn_id > 0);

        drop(client1);
        wait_for(Duration::from_secs(2), || {
            events.lock().expect("events").iter().any(|ev| {
                matches!(
                    ev,
                    PlatformEvent::BrowserHostDisconnected(d)
                        if !d.browser_exited && d.conn_id == old_conn_id
                )
            })
        });
        assert!(server.replay_states().is_empty());

        // Concurrent reconnect: delayed disconnect of conn_a MUST NOT remove conn_b's state.
        let mut conn_a = UnixStream::connect(&sock_path).expect("connect a");
        write_ipc_frame(&mut conn_a, br#"{"proto":1,"host_version":"0.1.0"}"#).expect("hs a");
        write_ipc_frame(
            &mut conn_a,
            br#"{"v":1,"seq":10,"ts":600,"instance_id":"i1","window_id":1,"tab_id":1,"window_count":1,"window_focused":true,"page_focused":true,"host":"a.example.com"}"#,
        )
        .expect("frame a");
        wait_for(Duration::from_secs(2), || {
            server
                .replay_states()
                .iter()
                .any(|s| s.host.as_deref() == Some("a.example.com"))
        });
        let conn_a_id = server.replay_states()[0].conn_id;

        let mut conn_b = UnixStream::connect(&sock_path).expect("connect b");
        write_ipc_frame(&mut conn_b, br#"{"proto":1,"host_version":"0.1.0"}"#).expect("hs b");
        write_ipc_frame(
            &mut conn_b,
            br#"{"v":1,"seq":1,"ts":550,"instance_id":"i1","window_id":1,"tab_id":1,"window_count":1,"window_focused":true,"page_focused":true,"host":"b.example.com"}"#,
        )
        .expect("frame b");
        wait_for(Duration::from_secs(2), || {
            server
                .replay_states()
                .iter()
                .any(|s| s.host.as_deref() == Some("b.example.com"))
        });
        let conn_b_id = server.replay_states()[0].conn_id;
        assert!(conn_b_id > conn_a_id);

        drop(conn_a);
        wait_for(Duration::from_secs(2), || {
            events.lock().expect("events").iter().any(|ev| {
                matches!(
                    ev,
                    PlatformEvent::BrowserHostDisconnected(d) if d.conn_id == conn_a_id
                )
            })
        });
        let replay = server.replay_states();
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].conn_id, conn_b_id);
        assert_eq!(replay[0].host.as_deref(), Some("b.example.com"));

        server.stop();
        let _ = std::fs::remove_dir_all(&base);
    }
}
