use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::ipc::IpcTransport;
use crate::protocol::{FrameError, handshake_payload, read_native_frame, write_native_frame};

pub const BACKOFF_DELAYS_MS: &[u64] = &[50, 100, 200, 400, 800, 1000];
pub const MAX_RPC_QUEUE_LEN: usize = 32;

pub fn is_rpc_frame(payload: &[u8]) -> bool {
    std::str::from_utf8(payload).is_ok_and(|text| text.contains("\"rpc\""))
}

pub fn extract_req_id(payload: &[u8]) -> String {
    let Ok(text) = std::str::from_utf8(payload) else {
        return "null".to_owned();
    };
    let mut search = text;
    while let Some(pos) = search.find("\"req_id\"") {
        let rest = search[pos + "\"req_id\"".len()..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            let value = after_colon.trim_start();
            if value.starts_with('"') {
                let mut out = String::from("\"");
                let mut escaped = false;
                for ch in value[1..].chars() {
                    out.push(ch);
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        return out;
                    }
                }
                return "null".to_owned();
            }
            if value.starts_with("null") {
                return "null".to_owned();
            }
            if value.starts_with("true") {
                return "true".to_owned();
            }
            if value.starts_with("false") {
                return "false".to_owned();
            }
            let num: String = value
                .chars()
                .take_while(|ch| {
                    ch.is_ascii_digit() || matches!(ch, '-' | '+' | '.' | 'e' | 'E')
                })
                .collect();
            if !num.is_empty() && num != "-" {
                return num;
            }
            return "null".to_owned();
        }
        search = &search[pos + "\"req_id\"".len()..];
    }
    "null".to_owned()
}

pub fn offline_rpc_error_response(payload: &[u8]) -> Vec<u8> {
    let req_id = extract_req_id(payload);
    format!(r#"{{"req_id":{req_id},"ok":false,"error":"SwitchInput desktop is not running"}}"#)
        .into_bytes()
}

enum PendingFrame {
    Rpc(Vec<u8>),
    Telemetry { seq: u64, payload: Vec<u8> },
}

#[derive(Default)]
struct SharedState {
    latest_frame: Option<Vec<u8>>,
    frame_seq: u64,
    rpc_queue: VecDeque<Vec<u8>>,
    stdin_closed: bool,
}

#[derive(Default)]
pub struct SharedInbox {
    state: Mutex<SharedState>,
    cv: Condvar,
}

impl SharedInbox {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_state(&self) -> MutexGuard<'_, SharedState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn push_frame(&self, frame: Vec<u8>) {
        let mut state = self.lock_state();
        if is_rpc_frame(&frame) {
            while state.rpc_queue.len() >= MAX_RPC_QUEUE_LEN {
                state.rpc_queue.pop_front();
            }
            state.rpc_queue.push_back(frame);
        } else {
            state.latest_frame = Some(frame);
            state.frame_seq = state.frame_seq.wrapping_add(1);
        }
        self.cv.notify_all();
    }

    pub fn mark_stdin_closed(&self) {
        let mut state = self.lock_state();
        state.stdin_closed = true;
        self.cv.notify_all();
    }

    pub fn wait_backoff(&self, delay: Duration) -> bool {
        let state = self.lock_state();
        if state.stdin_closed {
            return true;
        }
        let (state, _) = self
            .cv
            .wait_timeout(state, delay)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.stdin_closed
    }

    fn next_pending_or_wait(&self, last_sent_seq: u64) -> Option<PendingFrame> {
        let mut state = self.lock_state();
        loop {
            if let Some(frame) = state.rpc_queue.pop_front() {
                return Some(PendingFrame::Rpc(frame));
            }
            if state.frame_seq != last_sent_seq
                && let Some(frame) = state.latest_frame.clone()
            {
                return Some(PendingFrame::Telemetry {
                    seq: state.frame_seq,
                    payload: frame,
                });
            }
            if state.stdin_closed {
                return None;
            }
            state = self
                .cv
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn has_pending(&self, last_sent_seq: u64) -> bool {
        let state = self.lock_state();
        !state.rpc_queue.is_empty()
            || (state.frame_seq != last_sent_seq && state.latest_frame.is_some())
    }

    fn drain_rpc_queue(&self) -> Vec<Vec<u8>> {
        let mut state = self.lock_state();
        state.rpc_queue.drain(..).collect()
    }

    fn mark_sent(&self, sent_seq: u64) {
        let mut state = self.lock_state();
        if state.frame_seq == sent_seq {
            state.latest_frame = None;
        }
    }

    fn is_closed(&self) -> bool {
        self.lock_state().stdin_closed
    }
}

pub fn backoff_delay(attempt: u32) -> Duration {
    let idx = (attempt as usize).min(BACKOFF_DELAYS_MS.len() - 1);
    Duration::from_millis(BACKOFF_DELAYS_MS[idx])
}

pub fn run_stdin_reader<R: Read>(mut reader: R, inbox: &SharedInbox) -> Result<(), FrameError> {
    loop {
        match read_native_frame(&mut reader) {
            Ok(Some(frame)) => inbox.push_frame(frame),
            Ok(None) => {
                inbox.mark_stdin_closed();
                return Ok(());
            }
            Err(FrameError::Io(err)) if err.kind() == ErrorKind::BrokenPipe => {
                inbox.mark_stdin_closed();
                return Ok(());
            }
            Err(err) => {
                inbox.mark_stdin_closed();
                return Err(err);
            }
        }
    }
}

fn reply_offline_rpcs<WOut: Write>(inbox: &SharedInbox, response_writer: &mut WOut) {
    for rpc_frame in inbox.drain_rpc_queue() {
        let err_frame = offline_rpc_error_response(&rpc_frame);
        if let Err(err) = write_native_frame(response_writer, &err_frame) {
            eprintln!("switchinput-host: stdout response write failed: {err}");
        }
    }
}

pub fn run_forwarder<T, C, WOut>(
    inbox: &SharedInbox,
    host_version: &str,
    response_writer: WOut,
    connect: C,
) where
    T: IpcTransport,
    C: FnMut() -> io::Result<T>,
    WOut: Write,
{
    run_forwarder_with_hooks(
        inbox,
        host_version,
        response_writer,
        connect,
        |shared, delay| shared.wait_backoff(delay),
    );
}

pub fn run_forwarder_with_hooks<T, C, W, WOut>(
    inbox: &SharedInbox,
    host_version: &str,
    mut response_writer: WOut,
    mut connect: C,
    mut wait_backoff: W,
) where
    T: IpcTransport,
    C: FnMut() -> io::Result<T>,
    W: FnMut(&SharedInbox, Duration) -> bool,
    WOut: Write,
{
    let handshake = handshake_payload(host_version);
    let mut connection: Option<T> = None;
    let mut last_sent_seq = 0u64;
    let mut backoff_attempt = 0u32;
    let mut logged_offline = false;

    loop {
        if connection.is_none() {
            let closed = inbox.is_closed();
            let pending = inbox.has_pending(last_sent_seq);
            if closed && (!pending || backoff_attempt > 0) {
                reply_offline_rpcs(inbox, &mut response_writer);
                return;
            }

            match connect() {
                Ok(mut transport) => match transport.send_frame(&handshake) {
                    Ok(()) => {
                        connection = Some(transport);
                        logged_offline = false;
                    }
                    Err(err) => {
                        if !logged_offline {
                            eprintln!("switchinput-host: handshake write failed: {err}");
                            logged_offline = true;
                        }
                        reply_offline_rpcs(inbox, &mut response_writer);
                        if closed {
                            return;
                        }
                        let delay = backoff_delay(backoff_attempt);
                        backoff_attempt = backoff_attempt.saturating_add(1);
                        if wait_backoff(inbox, delay) {
                            reply_offline_rpcs(inbox, &mut response_writer);
                            return;
                        }
                        continue;
                    }
                },
                Err(err) => {
                    if !logged_offline {
                        eprintln!("switchinput-host: ipc connect failed: {err}");
                        logged_offline = true;
                    }
                    reply_offline_rpcs(inbox, &mut response_writer);
                    if closed {
                        return;
                    }
                    let delay = backoff_delay(backoff_attempt);
                    backoff_attempt = backoff_attempt.saturating_add(1);
                    if wait_backoff(inbox, delay) {
                        reply_offline_rpcs(inbox, &mut response_writer);
                        return;
                    }
                    continue;
                }
            }
        }

        let Some(pending) = inbox.next_pending_or_wait(last_sent_seq) else {
            return;
        };

        if let Some(transport) = connection.as_mut() {
            match pending {
                PendingFrame::Telemetry { seq, payload } => match transport.send_frame(&payload) {
                    Ok(()) => {
                        last_sent_seq = seq;
                        inbox.mark_sent(seq);
                        backoff_attempt = 0;
                        logged_offline = false;
                    }
                    Err(err) => {
                        connection = None;
                        if !logged_offline {
                            eprintln!("switchinput-host: ipc write failed: {err}");
                            logged_offline = true;
                        }
                        if inbox.is_closed() {
                            reply_offline_rpcs(inbox, &mut response_writer);
                            return;
                        }
                        let delay = backoff_delay(backoff_attempt);
                        backoff_attempt = backoff_attempt.saturating_add(1);
                        if wait_backoff(inbox, delay) {
                            reply_offline_rpcs(inbox, &mut response_writer);
                            return;
                        }
                    }
                },
                PendingFrame::Rpc(frame) => {
                    let rpc_result = transport
                        .send_frame(&frame)
                        .and_then(|()| transport.recv_frame());
                    match rpc_result {
                        Ok(reply) => {
                            if let Err(err) = write_native_frame(&mut response_writer, &reply) {
                                eprintln!(
                                    "switchinput-host: stdout response write failed: {err}"
                                );
                            }
                            backoff_attempt = 0;
                            logged_offline = false;
                        }
                        Err(err) => {
                            connection = None;
                            if !logged_offline {
                                eprintln!("switchinput-host: ipc rpc failed: {err}");
                                logged_offline = true;
                            }
                            let err_frame = offline_rpc_error_response(&frame);
                            if let Err(write_err) =
                                write_native_frame(&mut response_writer, &err_frame)
                            {
                                eprintln!(
                                    "switchinput-host: stdout response write failed: {write_err}"
                                );
                            }
                            if inbox.is_closed() {
                                reply_offline_rpcs(inbox, &mut response_writer);
                                return;
                            }
                            let delay = backoff_delay(backoff_attempt);
                            backoff_attempt = backoff_attempt.saturating_add(1);
                            if wait_backoff(inbox, delay) {
                                reply_offline_rpcs(inbox, &mut response_writer);
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::Cursor;
    use std::rc::Rc;

    struct MockTransport {
        sent: Rc<RefCell<Vec<Vec<u8>>>>,
        fail_on_send: Rc<RefCell<Option<usize>>>,
        total_sends: Rc<RefCell<usize>>,
        replies: Rc<RefCell<VecDeque<io::Result<Vec<u8>>>>>,
    }

    impl IpcTransport for MockTransport {
        fn send_frame(&mut self, payload: &[u8]) -> io::Result<()> {
            let mut total = self.total_sends.borrow_mut();
            *total += 1;
            let current = *total;
            drop(total);

            if self.fail_on_send.borrow().is_some_and(|target| target == current) {
                return Err(io::Error::new(ErrorKind::BrokenPipe, "mock disconnect"));
            }
            self.sent.borrow_mut().push(payload.to_vec());
            Ok(())
        }

        fn recv_frame(&mut self) -> io::Result<Vec<u8>> {
            self.replies
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| {
                    Err(io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "no mock reply queued",
                    ))
                })
        }
    }

    #[test]
    fn backoff_is_exponential_and_capped_at_one_second() {
        let seq: Vec<u64> = (0..10).map(|i| backoff_delay(i).as_millis() as u64).collect();
        assert_eq!(seq, vec![50, 100, 200, 400, 800, 1000, 1000, 1000, 1000, 1000]);
    }

    #[test]
    fn reconnects_with_capped_backoff_coalesces_latest_and_flushes_after_handshake() {
        let inbox = SharedInbox::new();
        let sent = Rc::new(RefCell::new(Vec::<Vec<u8>>::new()));
        let fail_on_send = Rc::new(RefCell::new(None));
        let total_sends = Rc::new(RefCell::new(0usize));
        let delays = Rc::new(RefCell::new(Vec::<u64>::new()));
        let mut connect_attempts = 0usize;

        inbox.push_frame(br#"{"seq":1}"#.to_vec());

        run_forwarder_with_hooks(
            &inbox,
            "0.1.0",
            Vec::new(),
            || {
                connect_attempts += 1;
                if connect_attempts <= 7 {
                    return Err(io::Error::new(ErrorKind::ConnectionRefused, "offline"));
                }
                inbox.mark_stdin_closed();
                Ok(MockTransport {
                    sent: Rc::clone(&sent),
                    fail_on_send: Rc::clone(&fail_on_send),
                    total_sends: Rc::clone(&total_sends),
                    replies: Rc::new(RefCell::new(VecDeque::new())),
                })
            },
            |shared, delay| {
                let attempt = delays.borrow().len();
                delays.borrow_mut().push(delay.as_millis() as u64);
                if attempt == 0 {
                    shared.push_frame(br#"{"seq":2}"#.to_vec());
                } else if attempt == 2 {
                    shared.push_frame(br#"{"seq":3}"#.to_vec());
                }
                false
            },
        );

        assert_eq!(
            *delays.borrow(),
            vec![50, 100, 200, 400, 800, 1000, 1000]
        );
        let recorded = sent.borrow();
        assert_eq!(recorded.len(), 2);
        assert_eq!(
            recorded[0],
            br#"{"proto":1,"host_version":"0.1.0"}"#.to_vec()
        );
        assert_eq!(recorded[1], br#"{"seq":3}"#.to_vec());
    }

    #[test]
    fn write_error_flushes_preserved_frame_once_reconnected() {
        let inbox = SharedInbox::new();
        let sent = Rc::new(RefCell::new(Vec::<Vec<u8>>::new()));
        let fail_on_send = Rc::new(RefCell::new(Some(2)));
        let total_sends = Rc::new(RefCell::new(0usize));
        let delays = Rc::new(RefCell::new(Vec::<u64>::new()));
        let mut connects = 0usize;

        inbox.push_frame(br#"{"seq":42}"#.to_vec());

        run_forwarder_with_hooks(
            &inbox,
            "0.1.0",
            Vec::new(),
            || {
                connects += 1;
                if connects == 2 {
                    inbox.mark_stdin_closed();
                }
                Ok(MockTransport {
                    sent: Rc::clone(&sent),
                    fail_on_send: Rc::clone(&fail_on_send),
                    total_sends: Rc::clone(&total_sends),
                    replies: Rc::new(RefCell::new(VecDeque::new())),
                })
            },
            |_shared, delay| {
                delays.borrow_mut().push(delay.as_millis() as u64);
                false
            },
        );

        assert_eq!(*delays.borrow(), vec![50]);
        let recorded = sent.borrow();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0], br#"{"proto":1,"host_version":"0.1.0"}"#.to_vec());
        assert_eq!(recorded[1], br#"{"proto":1,"host_version":"0.1.0"}"#.to_vec());
        assert_eq!(recorded[2], br#"{"seq":42}"#.to_vec());
    }

    #[test]
    fn clean_shutdown_on_stdin_eof_without_connecting() {
        let inbox = SharedInbox::new();
        let mut reader = Cursor::new(Vec::<u8>::new());
        run_stdin_reader(&mut reader, &inbox).expect("eof ok");

        let mut connects = 0usize;
        run_forwarder_with_hooks(
            &inbox,
            "0.1.0",
            Vec::new(),
            || {
                connects += 1;
                Err::<MockTransport, _>(io::Error::new(
                    ErrorKind::ConnectionRefused,
                    "should not connect",
                ))
            },
            |_shared, _delay| false,
        );
        assert_eq!(connects, 0);
    }

    #[test]
    fn stdin_reader_exits_and_closes_inbox_on_oversized_frame() {
        let inbox = SharedInbox::new();
        let oversized = (crate::protocol::MAX_FRAME_BYTES as u32 + 1).to_ne_bytes();
        let mut reader = Cursor::new(oversized);
        let result = run_stdin_reader(&mut reader, &inbox);
        assert!(matches!(
            result,
            Err(FrameError::TooLarge(len)) if len == crate::protocol::MAX_FRAME_BYTES + 1
        ));
        assert!(inbox.is_closed());
    }

    #[test]
    fn rpc_frames_preserve_fifo_under_telemetry_flood_and_roundtrip_to_stdout() {
        let inbox = SharedInbox::new();
        let rpc1 = br#"{"req_id":1,"rpc":"get_sites_snapshot"}"#.to_vec();
        let rpc2 = br#"{"req_id":"two","rpc":"set_site_rule","params":{"host":"feishu.cn"}}"#.to_vec();
        inbox.push_frame(br#"{"seq":1}"#.to_vec());
        inbox.push_frame(rpc1.clone());
        inbox.push_frame(br#"{"seq":2}"#.to_vec());
        inbox.push_frame(rpc2.clone());
        inbox.push_frame(br#"{"seq":3}"#.to_vec());
        inbox.mark_stdin_closed();

        let sent = Rc::new(RefCell::new(Vec::<Vec<u8>>::new()));
        let replies = Rc::new(RefCell::new(VecDeque::from(vec![
            Ok(br#"{"req_id":1,"ok":true,"data":{}}"#.to_vec()),
            Ok(br#"{"req_id":"two","ok":true,"data":{}}"#.to_vec()),
        ])));
        let mut stdout_bytes = Vec::new();
        let fail_on_send = Rc::new(RefCell::new(None));
        let total_sends = Rc::new(RefCell::new(0usize));

        run_forwarder_with_hooks(
            &inbox,
            "0.1.0",
            &mut stdout_bytes,
            || {
                Ok(MockTransport {
                    sent: Rc::clone(&sent),
                    fail_on_send: Rc::clone(&fail_on_send),
                    total_sends: Rc::clone(&total_sends),
                    replies: Rc::clone(&replies),
                })
            },
            |_shared, _delay| false,
        );

        let recorded = sent.borrow();
        assert_eq!(recorded.len(), 4);
        assert_eq!(recorded[0], br#"{"proto":1,"host_version":"0.1.0"}"#.to_vec());
        assert_eq!(recorded[1], rpc1);
        assert_eq!(recorded[2], rpc2);
        assert_eq!(recorded[3], br#"{"seq":3}"#.to_vec());

        let mut cursor = Cursor::new(stdout_bytes);
        let resp1 = read_native_frame(&mut cursor).expect("read 1").expect("frame 1");
        let resp2 = read_native_frame(&mut cursor).expect("read 2").expect("frame 2");
        assert!(read_native_frame(&mut cursor).expect("eof").is_none());
        assert_eq!(resp1, br#"{"req_id":1,"ok":true,"data":{}}"#);
        assert_eq!(resp2, br#"{"req_id":"two","ok":true,"data":{}}"#);
    }

    #[test]
    fn offline_rpc_replies_immediately_with_error_and_req_id() {
        let inbox = SharedInbox::new();
        inbox.push_frame(br#"{"req_id":42,"rpc":"get_sites_snapshot"}"#.to_vec());
        inbox.push_frame(br#"{"rpc":"apply_recommended_sites"}"#.to_vec());
        inbox.mark_stdin_closed();

        let mut stdout_bytes = Vec::new();
        run_forwarder_with_hooks(
            &inbox,
            "0.1.0",
            &mut stdout_bytes,
            || {
                Err::<MockTransport, _>(io::Error::new(
                    ErrorKind::ConnectionRefused,
                    "desktop offline",
                ))
            },
            |_shared, _delay| false,
        );

        let mut cursor = Cursor::new(stdout_bytes);
        let resp1 = read_native_frame(&mut cursor).expect("read 1").expect("frame 1");
        let resp2 = read_native_frame(&mut cursor).expect("read 2").expect("frame 2");
        assert!(read_native_frame(&mut cursor).expect("eof").is_none());
        assert_eq!(
            resp1,
            br#"{"req_id":42,"ok":false,"error":"SwitchInput desktop is not running"}"#
        );
        assert_eq!(
            resp2,
            br#"{"req_id":null,"ok":false,"error":"SwitchInput desktop is not running"}"#
        );
    }

    #[test]
    fn extract_req_id_handles_numbers_strings_null_and_missing() {
        assert_eq!(extract_req_id(br#"{"req_id":7,"rpc":"a"}"#), "7");
        assert_eq!(extract_req_id(br#"{"req_id":"abc\"1","rpc":"a"}"#), r#""abc\"1""#);
        assert_eq!(extract_req_id(br#"{"req_id": null, "rpc":"a"}"#), "null");
        assert_eq!(extract_req_id(br#"{"rpc":"a"}"#), "null");
    }

    #[test]
    #[cfg(unix)]
    fn unix_listener_receives_handshake_and_forwarded_site_frame() {
        use std::os::unix::net::UnixListener;
        use std::time::{SystemTime, UNIX_EPOCH};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let sock_path = std::env::temp_dir().join(format!(
            "si-host-test-{}-{unique}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&sock_path);

        let listener = UnixListener::bind(&sock_path).expect("bind unix socket");
        let endpoint = crate::ipc::IpcEndpoint::UnixSocket(sock_path.clone());

        let server_thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let first = crate::protocol::read_ipc_frame(&mut stream)
                .expect("read handshake")
                .expect("handshake frame");
            let second = crate::protocol::read_ipc_frame(&mut stream)
                .expect("read site frame")
                .expect("site frame");
            (first, second)
        });

        let site_frame = br#"{"v":1,"seq":7,"ts":1766565000123,"instance_id":"abc","window_id":1,"tab_id":2,"window_count":1,"window_focused":true,"page_focused":true,"host":"feishu.cn"}"#;
        let mut stdin_bytes = Vec::new();
        crate::protocol::write_native_frame(&mut stdin_bytes, site_frame).expect("encode native");

        let inbox = SharedInbox::new();
        let mut cursor = Cursor::new(stdin_bytes);
        run_stdin_reader(&mut cursor, &inbox).expect("read stdin");
        run_forwarder(&inbox, env!("CARGO_PKG_VERSION"), Vec::new(), || {
            crate::ipc::connect(&endpoint)
        });

        let (handshake, forwarded) = server_thread.join().expect("server thread");
        let _ = std::fs::remove_file(&sock_path);

        assert_eq!(
            handshake,
            crate::protocol::handshake_payload(env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(forwarded, site_frame);
    }
}
