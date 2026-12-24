use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::model::{
    AppEntry, BrowserHostDisconnect, BrowserSiteEvent, InputSource, KeyEventInfo, PermissionStatus,
};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_permission_panel;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(any(target_os = "windows", test))]
mod windows_helpers;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod linux;

#[derive(Debug, Clone)]
pub enum PlatformEvent {
    AppActivated(AppEntry),
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    InputSourceChanged(Option<String>),
    KeyPressed(KeyEventInfo),
    BrowserSiteChanged(BrowserSiteEvent),
    BrowserHostDisconnected(BrowserHostDisconnect),
    DeadlineTick,
    IdleTick,
}

pub type EventCallback = Arc<dyn Fn(PlatformEvent) + Send + Sync>;
pub type DeadlineProvider = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

pub const IDLE_TICK_INTERVAL: Duration = Duration::from_millis(200);

#[cfg_attr(not(any(target_os = "macos", target_os = "windows", test)), allow(dead_code))]
pub(crate) fn current_wall_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows", test)), allow(dead_code))]
pub(crate) fn run_event_worker<P, N>(
    rx: mpsc::Receiver<PlatformEvent>,
    stop_flag: Arc<AtomicBool>,
    deadline_provider: Arc<Mutex<Option<DeadlineProvider>>>,
    now_ms_fn: N,
    mut preprocess: P,
    callback: EventCallback,
) where
    P: FnMut(PlatformEvent) -> PlatformEvent,
    N: Fn() -> u64,
{
    let mut lookahead: Option<PlatformEvent> = None;
    let mut last_event_at = Instant::now();

    while !stop_flag.load(Ordering::SeqCst) {
        let next_event = if let Some(pending) = lookahead.take() {
            pending
        } else {
            let deadline_wait = deadline_provider
                .lock()
                .ok()
                .and_then(|slot| slot.as_ref().map(Arc::clone))
                .and_then(|provider| provider())
                .map(|deadline| Duration::from_millis(deadline.saturating_sub(now_ms_fn())));
            let idle_remaining = IDLE_TICK_INTERVAL.saturating_sub(last_event_at.elapsed());
            let timeout = match deadline_wait {
                Some(wait) => wait.min(idle_remaining).min(IDLE_TICK_INTERVAL),
                None => idle_remaining.min(IDLE_TICK_INTERVAL),
            };
            match rx.recv_timeout(timeout) {
                Ok(event) => event,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if stop_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    if last_event_at.elapsed() >= IDLE_TICK_INTERVAL {
                        last_event_at = Instant::now();
                        callback(PlatformEvent::IdleTick);
                    } else {
                        callback(PlatformEvent::DeadlineTick);
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };

        if stop_flag.load(Ordering::SeqCst) {
            break;
        }
        last_event_at = Instant::now();

        let event_to_emit = match next_event {
            PlatformEvent::BrowserSiteChanged(mut latest) => {
                loop {
                    match rx.try_recv() {
                        Ok(PlatformEvent::BrowserSiteChanged(next))
                            if next.browser_app_id == latest.browser_app_id
                                && next.instance_id == latest.instance_id =>
                        {
                            if next.conn_id == 0
                                || latest.conn_id == 0
                                || next.conn_id >= latest.conn_id
                            {
                                latest = next;
                            }
                        }
                        Ok(other) => {
                            lookahead = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                PlatformEvent::BrowserSiteChanged(latest)
            }
            other => other,
        };

        let processed = preprocess(event_to_emit);
        callback(processed);
    }
}

pub trait PlatformBackend: Send + Sync {
    fn list_input_sources(&self) -> Vec<InputSource>;
    fn current_input_source_id(&self) -> Option<String>;
    fn select_input_source(&self, input_id: &str) -> Result<(), String>;
    fn frontmost_app(&self) -> Option<AppEntry>;
    fn self_app_id(&self) -> Option<String>;
    fn list_installed_apps(&self) -> Vec<AppEntry>;
    fn permission_status(&self) -> PermissionStatus;
    fn request_input_monitoring_permission(&self) -> bool;
    fn request_accessibility_permission(&self) -> bool;
    fn sync_permission_panel(&self, _permission: &PermissionStatus) {}
    fn close_permission_panel(&self) {}
    fn relaunch_app(&self) -> bool {
        false
    }
    fn start_monitoring(&self, callback: EventCallback) -> Result<(), String>;
    fn stop_monitoring(&self);
    fn is_monitoring(&self) -> bool;
    fn has_key_listener(&self) -> bool {
        self.is_monitoring()
    }
    fn has_focus_listener(&self) -> bool {
        self.is_monitoring()
    }
    fn pushes_input_source_changes(&self) -> bool {
        false
    }
    fn inject_event(&self, _event: PlatformEvent) {}
    fn set_deadline_provider(&self, _provider: Option<DeadlineProvider>) {}
}

pub fn create_platform_backend() -> Arc<dyn PlatformBackend> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos::MacOsBackend::new())
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(windows::WindowsBackend::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Arc::new(linux::LinuxStubBackend::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn site_event(browser: &str, instance: &str, seq: u64, host: &str) -> BrowserSiteEvent {
        BrowserSiteEvent {
            conn_id: 0,
            browser_app_id: browser.to_owned(),
            instance_id: instance.to_owned(),
            seq,
            ts: 1_000 + seq,
            window_id: 1,
            tab_id: Some(1),
            window_count: 1,
            window_focused: true,
            page_focused: Some(true),
            host: Some(host.to_owned()),
        }
    }

    fn key_event() -> KeyEventInfo {
        KeyEventInfo {
            is_char_key: true,
            has_cmd: false,
            has_ctrl: false,
            has_alt: false,
            is_autorepeat: false,
        }
    }

    #[test]
    fn worker_coalesces_only_strictly_adjacent_same_instance_site_events() {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let provider = Arc::new(Mutex::new(None));
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        // Queue before spawning so events arrive in one contiguous batch.
        tx.send(PlatformEvent::BrowserSiteChanged(site_event(
            "chrome",
            "i1",
            1,
            "a.com",
        )))
        .unwrap();
        tx.send(PlatformEvent::BrowserSiteChanged(site_event(
            "chrome",
            "i1",
            2,
            "b.com",
        )))
        .unwrap();
        tx.send(PlatformEvent::BrowserSiteChanged(site_event(
            "chrome",
            "i2",
            1,
            "other.com",
        )))
        .unwrap();
        tx.send(PlatformEvent::BrowserSiteChanged(site_event(
            "chrome",
            "i1",
            3,
            "c.com",
        )))
        .unwrap();
        tx.send(PlatformEvent::KeyPressed(key_event())).unwrap();
        tx.send(PlatformEvent::BrowserSiteChanged(site_event(
            "chrome",
            "i1",
            4,
            "d.com",
        )))
        .unwrap();
        tx.send(PlatformEvent::InputSourceChanged(Some("abc".into())))
            .unwrap();
        tx.send(PlatformEvent::BrowserSiteChanged(site_event(
            "chrome",
            "i1",
            5,
            "e.com",
        )))
        .unwrap();
        drop(tx);

        let seen_cb = Arc::clone(&seen);
        run_event_worker(
            rx,
            stop,
            provider,
            current_wall_time_ms,
            |ev| ev,
            Arc::new(move |ev| {
                let tag = match ev {
                    PlatformEvent::BrowserSiteChanged(site) => {
                        format!(
                            "site:{}:{}:{}",
                            site.instance_id,
                            site.seq,
                            site.host.unwrap_or_default()
                        )
                    }
                    PlatformEvent::KeyPressed(_) => "key".to_owned(),
                    PlatformEvent::InputSourceChanged(_) => "input".to_owned(),
                    PlatformEvent::AppActivated(_) => "app".to_owned(),
                    PlatformEvent::BrowserHostDisconnected(_) => "disc".to_owned(),
                    PlatformEvent::DeadlineTick => "deadline".to_owned(),
                    PlatformEvent::IdleTick => "idle".to_owned(),
                };
                seen_cb.lock().expect("seen lock").push(tag);
            }),
        );

        let recorded = seen.lock().expect("seen lock").clone();
        assert_eq!(
            recorded,
            vec![
                "site:i1:2:b.com",
                "site:i2:1:other.com",
                "site:i1:3:c.com",
                "key",
                "site:i1:4:d.com",
                "input",
                "site:i1:5:e.com",
            ]
        );
    }

    #[test]
    fn worker_fires_dynamic_deadline_before_idle_tick() {
        let (_tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let deadline: Arc<Mutex<Option<u64>>> =
            Arc::new(Mutex::new(Some(current_wall_time_ms().saturating_add(40))));
        let provider_state = Arc::clone(&deadline);
        let provider: Arc<Mutex<Option<DeadlineProvider>>> = Arc::new(Mutex::new(Some(Arc::new(
            move || *provider_state.lock().expect("deadline lock"),
        ))));

        let ticks: Arc<Mutex<Vec<(String, Duration)>>> = Arc::new(Mutex::new(Vec::new()));
        let start = Instant::now();
        let ticks_cb = Arc::clone(&ticks);
        let deadline_cb = Arc::clone(&deadline);
        let stop_cb = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            run_event_worker(
                rx,
                stop_cb,
                provider,
                current_wall_time_ms,
                |ev| ev,
                Arc::new(move |ev| {
                    let mut list = ticks_cb.lock().expect("ticks lock");
                    match ev {
                        PlatformEvent::DeadlineTick => {
                            list.push(("deadline".to_owned(), start.elapsed()));
                            *deadline_cb.lock().expect("deadline lock") = None;
                        }
                        PlatformEvent::IdleTick => {
                            list.push(("idle".to_owned(), start.elapsed()));
                        }
                        _ => {}
                    }
                }),
            );
        });

        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_secs(2) {
            if ticks.lock().expect("ticks lock").len() >= 2 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        stop.store(true, Ordering::SeqCst);
        handle.join().expect("worker join");

        let list = ticks.lock().expect("ticks lock").clone();
        assert!(list.len() >= 2, "expected deadline + idle tick, got {list:?}");
        assert_eq!(list[0].0, "deadline");
        assert!(
            list[0].1 < Duration::from_millis(150),
            "deadline fired too late: {:?}",
            list[0].1
        );
        assert_eq!(list[1].0, "idle");
        assert!(
            list[1].1 >= Duration::from_millis(180),
            "idle fired too early: {:?}",
            list[1].1
        );
    }
}
