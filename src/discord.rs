//! Discord Rich Presence.
//!
//! The IPC pipe is blocking, so a worker thread owns the connection and the
//! UI thread only publishes the wanted state. Discord not running is normal:
//! the worker backs off and retries quietly.

use discord_rich_presence::{activity, DiscordIpc, DiscordIpcClient};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Public Discord application id for Doodl (not a secret).
const APP_ID: &str = "1565369653541478451";
/// Asset key of the large image uploaded in the Discord developer portal.
const LARGE_IMAGE: &str = "doodl";
/// Discord rejects text longer than this.
const MAX_TEXT: usize = 128;
const POLL: Duration = Duration::from_millis(250);
const MIN_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(120);

/// What the user's Discord status should show. Built only from the project's
/// file stem (no folder path), the tool and the brush name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presence {
    pub details: String,
    pub state: String,
    /// Unix time in milliseconds when the editing session began.
    pub started_at_ms: i64,
}

impl Presence {
    pub fn new(project: &str, tool: &str, brush: Option<&str>, started_at_ms: i64) -> Self {
        let state = match brush {
            Some(b) => format!("{tool} · {b}"),
            None => tool.to_string(),
        };
        Self {
            details: clip(&format!("Editing {project}")),
            state: clip(&state),
            started_at_ms,
        }
    }
}

fn clip(s: &str) -> String {
    s.chars().take(MAX_TEXT).collect()
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

enum Msg {
    /// `Some` shows the presence; `None` clears it.
    Set(Option<Presence>),
    Shutdown,
}

/// Handle used by the UI thread. Calls are cheap and never block.
pub struct DiscordPresence {
    tx: Option<Sender<Msg>>,
    last: Option<Presence>,
}

impl DiscordPresence {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel();
        let tx = thread::Builder::new()
            .name("discord-rpc".into())
            .spawn(move || worker(rx))
            .ok()
            .map(|_| tx);
        Self { tx, last: None }
    }

    /// Publishes the wanted state. Only changes reach the worker.
    pub fn set(&mut self, want: Option<Presence>) {
        if self.last == want {
            return;
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Set(want.clone()));
        }
        self.last = want;
    }
}

impl Drop for DiscordPresence {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Msg::Shutdown);
        }
    }
}

struct Link {
    client: Option<DiscordIpcClient>,
    applied: Option<Presence>,
    retry_at: Instant,
    backoff: Duration,
}

impl Link {
    fn sync(&mut self, desired: &Option<Presence>) {
        if desired == &self.applied {
            return;
        }
        match desired {
            None => {
                if let Some(c) = self.client.as_mut() {
                    if c.clear_activity().is_err() {
                        self.drop_connection();
                        return;
                    }
                }
                self.applied = None;
            }
            Some(p) => {
                if self.client.is_none() {
                    if Instant::now() < self.retry_at {
                        return;
                    }
                    match connect() {
                        Some(c) => {
                            self.client = Some(c);
                            self.backoff = MIN_RETRY;
                        }
                        None => {
                            self.retry_at = Instant::now() + self.backoff;
                            self.backoff = (self.backoff * 2).min(MAX_RETRY);
                            return;
                        }
                    }
                }
                let ok = match self.client.as_mut() {
                    Some(c) => show(c, p),
                    None => false,
                };
                if ok {
                    self.applied = Some(p.clone());
                } else {
                    self.drop_connection();
                }
            }
        }
    }

    fn drop_connection(&mut self) {
        self.client = None;
        self.applied = None;
        self.retry_at = Instant::now() + MIN_RETRY;
    }

    fn shutdown(&mut self) {
        if let Some(c) = self.client.as_mut() {
            let _ = c.clear_activity();
            let _ = c.close();
        }
    }
}

fn connect() -> Option<DiscordIpcClient> {
    let mut c = DiscordIpcClient::new(APP_ID);
    c.connect().ok().map(|_| c)
}

fn show(c: &mut DiscordIpcClient, p: &Presence) -> bool {
    let act = activity::Activity::new()
        .details(p.details.as_str())
        .state(p.state.as_str())
        // Discord expects Unix seconds here, not milliseconds.
        .timestamps(activity::Timestamps::new().start(p.started_at_ms / 1000))
        .assets(activity::Assets::new().large_image(LARGE_IMAGE).large_text("Doodl"));
    c.set_activity(act).is_ok()
}

fn worker(rx: Receiver<Msg>) {
    let mut link = Link {
        client: None,
        applied: None,
        retry_at: Instant::now(),
        backoff: MIN_RETRY,
    };
    let mut desired: Option<Presence> = None;
    loop {
        match rx.recv_timeout(POLL) {
            Ok(Msg::Set(p)) => desired = p,
            Ok(Msg::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                link.shutdown();
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        // Only the newest state matters; skip anything queued behind it.
        loop {
            match rx.try_recv() {
                Ok(Msg::Set(p)) => desired = p,
                Ok(Msg::Shutdown) | Err(TryRecvError::Disconnected) => {
                    link.shutdown();
                    return;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        link.sync(&desired);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_text_is_clipped_and_has_no_path() {
        let long = "x".repeat(300);
        let p = Presence::new(&long, "Brush", Some("Ink"), 1);
        assert!(p.details.chars().count() <= MAX_TEXT);
        assert_eq!(p.state, "Brush · Ink");
        let q = Presence::new("sketch", "Eraser", None, 2);
        assert_eq!(q.details, "Editing sketch");
        assert_eq!(q.state, "Eraser");
        assert!(!q.details.contains('\\') && !q.details.contains('/'));
    }
}
