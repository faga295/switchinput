use std::io::{self, ErrorKind, Read};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::ipc::IpcTransport;
use crate::protocol::{FrameError, handshake_payload, read_native_frame};

pub const BACKOFF_DELAYS_MS: &[u64] = &[50, 100, 200, 400, 800, 1000];

#[derive(Default)]
struct SharedState {
    latest_frame: Option<Vec<u8>>,
    frame_seq: u64,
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
        state.latest_frame = Some(frame);
        state.frame_seq = state.frame_seq.wrapping_add(1);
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

    fn next_pending_or_wait(&self, last_sent_seq: u64) -> Option<(u64, Vec<u8>)> {
        let mut state = self.lock_state();
        loop {
            if state.frame_seq != last_sent_seq
                && let Some(frame) = state.latest_frame.clone()
            {
                return Some((state.frame_seq, frame));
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

    fn peek_pending(&self, last_sent_seq: u64) -> Option<(u64, Vec<u8>)> {
        let state = self.lock_state();
        if state.frame_seq != last_sent_seq {
            state
                .latest_frame
                .as_ref()
                .map(|frame| (state.frame_seq, frame.clone()))
        } else {
            None
        }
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

pub fn run_forwarder<T, C>(inbox: &SharedInbox, host_version: &str, connect: C)
where
    T: IpcTransport,
    C: FnMut() -> io::Result<T>,
{
    run_forwarder_with_hooks(inbox, host_version, connect, |shared, delay| {
        shared.wait_backoff(delay)
    });
}

pub fn run_forwarder_with_hooks<T, C, W>(
    inbox: &SharedInbox,
    host_version: &str,
    mut connect: C,
    mut wait_backoff: W,
) where
    T: IpcTransport,
    C: FnMut() -> io::Result<T>,
    W: FnMut(&SharedInbox, Duration) -> bool,
{
    let handshake = handshake_payload(host_version);
    let mut connection: Option<T> = None;
    let mut last_sent_seq = 0u64;
    let mut backoff_attempt = 0u32;
    let mut logged_offline = false;

    loop {
        if connection.is_none() {
            let closed = inbox.is_closed();
            let pending = inbox.peek_pending(last_sent_seq);
            if closed && (pending.is_none() || backoff_attempt > 0) {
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
                        if closed {
                            return;
                        }
                        let delay = backoff_delay(backoff_attempt);
                        backoff_attempt = backoff_attempt.saturating_add(1);
                        if wait_backoff(inbox, delay) {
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
                    if closed {
                        return;
                    }
                    let delay = backoff_delay(backoff_attempt);
                    backoff_attempt = backoff_attempt.saturating_add(1);
                    if wait_backoff(inbox, delay) {
                        return;
                    }
                    continue;
                }
            }
        }

        let Some((seq, frame)) = inbox.next_pending_or_wait(last_sent_seq) else {
            return;
        };

        if let Some(transport) = connection.as_mut() {
            match transport.send_frame(&frame) {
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
                        return;
                    }
                    let delay = backoff_delay(backoff_attempt);
                    backoff_attempt = backoff_attempt.saturating_add(1);
                    if wait_backoff(inbox, delay) {
                        return;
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
            || {
                connects += 1;
                if connects == 2 {
                    inbox.mark_stdin_closed();
                }
                Ok(MockTransport {
                    sent: Rc::clone(&sent),
                    fail_on_send: Rc::clone(&fail_on_send),
                    total_sends: Rc::clone(&total_sends),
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
        assert!(matches!(result, Err(FrameError::TooLarge(4097))));
        assert!(inbox.is_closed());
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
        run_forwarder(&inbox, env!("CARGO_PKG_VERSION"), || {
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
