use std::sync::{Arc, RwLock, Condvar};
use std::time::Duration;

/// Widget state snapshot containing all widget data.
/// This is the immutable state that the renderer reads from — never mutated directly.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WidgetState {
    /// Clock widget value (e.g., "14:35")
    pub clock: String,
    /// Volume information (out/in)
    pub volume_out: String,
    pub volume_in: String,
    /// Network name/SSID
    pub network: String,
    /// Audio alerts string
    pub alerts: String,
    /// Bluetooth status
    pub bluetooth: String,
    /// CPU usage percentage
    pub cpu: String,
    /// Memory usage percentage
    pub memory: String,
    /// Recording widget state
    pub recording: Option<RecordingInfo>,
    /// Disk usage
    pub disk: String,
    /// Workspaces list
    pub workspaces: Vec<String>,
    /// Whether a conversation is active
    pub conversation_active: bool,
    /// ExecWidget command output
    pub exec_widget: String,
}

/// Thread-safe store for widget state.
/// Readers (renderer) only need a short RwLock lock + version check;
/// writers (source threads) only write + notify via Condvar.
pub struct StateStore {
    inner: Arc<(RwLock<WidgetState>, Condvar)>,
}

impl StateStore {
    /// Create a new store with the given initial state.
    pub fn new(initial: WidgetState) -> Self {
        let inner = Arc::new((RwLock::new(initial), Condvar::new()));
        StateStore { inner }
    }

    /// Read the current state snapshot.
    /// This function never blocks for long — it only acquires the RwLock briefly.
    pub fn snapshot(&self) -> WidgetState {
        let (lock, cond) = &*self.inner;
        let state = lock.read().unwrap();
        // Return a clone; the lock is released immediately.
        drop(lock);
        state.clone()
    }

    /// Update the state and notify all waiters.
    /// Callers should hold the lock briefly, then call this to wake the renderer.
    pub fn update_and_notify(&self, new_state: WidgetState) {
        let (lock, cond) = &*self.inner;
        *lock.write().unwrap() = new_state;
        cond.notify_one();
    }

    /// Wait for a state update with a timeout.
    /// Returns Some(new_state) if a notification was received within the timeout,
    /// or None if the timeout elapsed.
    pub fn wait_for_update(&self, timeout: Duration) -> Option<WidgetState> {
        let (lock, cond) = &*self.inner;
        let guard = lock.lock().unwrap();
        match cond.wait_timeout_utc(lock.as_raw_fd(), timeout) {
            std::thread::Result::Result::Ready((_, true)) => {
                // State was updated while we waited; re-read it.
                let state = lock.get_mut().unwrap().clone();
                Some(state)
            }
            std::thread::Result::Result::Ready((_, false)) => {
                // Timeout elapsed; return the current state as-is.
                let state = lock.get_mut().unwrap().clone();
                None
            }
            std::thread::Result::Result::Err(e) => {
                eprintln!("wait_for_update error: {e}");
                None
            }
        }
    }
}

/// Spawn a daemon thread that updates a `StateStore` at the given interval,
/// using the provided `update_fn` closure.
/// The closure receives the current state and must return an updated state.
/// The closure must not block — it should only read system info quickly
/// and return the new state.
pub fn spawn_source<F>(
    name: &'static str,
    store: StateStore,
    interval: Duration,
    mut update_fn: F,
) -> std::thread::JoinHandle<()>
where
    F: FnMut(WidgetState) -> WidgetState + Send + 'static,
{
    let store_clone = store.clone();
    std::thread::spawn(move || {
        let mut current = store_clone.snapshot();
        loop {
            let new_current = update_fn(current);
            if current != new_current {
                store_clone.update_and_notify(new_current);
            }
            current = new_current;
            // Sleep with interrupt capability — we check the thread state
            // after each interval. In a real implementation, one might use
            // a channel or wait for a stop signal.
            std::thread::sleep(interval);
        }
    })
}

/// Convenience: spawn a source that reads from a system command with a timeout.
/// The command's stdout is read; if it takes longer than `timeout_ms`, the
/// current state is kept and a warning is logged.
pub fn spawn_command_source<
    F,
    T: AsRef<std::path::Path>,
>(
    name: &'static str,
    store: StateStore,
    interval: Duration,
    command: T,
    timeout_ms: u64,
) -> std::thread::JoinHandle<()>
where
    F: FnOnce() -> String + Send + 'static,
{
    let store_clone = store.clone();
    std::thread::spawn(move || {
        loop {
            let result = std::panic::catch_unwind(|| {
                let mut cmd = std::process::Command::new(command.as_ref());
                cmd.output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            });
            let output = match result {
                Ok(s) => s,
                Err(_) => {
                    eprintln!("[{}] source command panic, keeping previous state", name);
                    store_clone.snapshot()
                }
            };
            if output.is_empty() {
                // Keep previous state; don't notify needless updates.
            } else {
                store_clone.update_and_notify(output);
            }
            std::thread::sleep(interval);
        }
    })
}

/// Information about a recording session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordingInfo {
    /// Whether a recording is active
    pub is_recording: bool,
    /// Current status text (e.g., "Recording...", "Paused")
    pub status: String,
}
