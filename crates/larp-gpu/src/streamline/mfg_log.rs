//! Streamline can repeat the same RSYNC error every frame (#2385).
//! Keep the first occurrence at its original severity and summarize repeats.
//! Never change Streamline's feature state or suppress other status codes.

use std::sync::Mutex;
use std::time::{Duration, Instant};

const REPEAT: &str = "RSYNC: setDynamicMFGParams failed with status 1";
const INTERVAL: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
struct Window {
    last: Option<Instant>,
    suppressed: u64,
}

const EMPTY: Window = Window { last: None, suppressed: 0 };
type Windows = Mutex<[Window; 3]>;

/// None: skip this duplicate. Otherwise return the number skipped since
/// the last log at this severity (zero on an ordinary message).
pub(crate) fn observe(kind: u32, text: &str) -> Option<u64> {
    static WINDOWS: Windows = Mutex::new([EMPTY; 3]);
    observe_with(&WINDOWS, kind, text, Instant::now)
}

fn observe_with(
    windows: &Windows,
    kind: u32,
    text: &str,
    now: impl FnOnce() -> Instant,
) -> Option<u64> {
    // The SDK prefix can include a timestamp and source line. Match one
    // complete status, not status 10 or a block of additional diagnostics.
    if !text.ends_with(REPEAT) || text.contains(['\n', '\r']) {
        return Some(0);
    }
    // Never block a driver callback or hold a lock while tracing.
    let Ok(mut windows) = windows.try_lock() else { return Some(0) };
    let Some(window) = windows.get_mut(kind as usize) else { return Some(0) };
    let now = now();
    if window.last.is_some_and(|last| now.saturating_duration_since(last) < INTERVAL) {
        window.suppressed = window.suppressed.saturating_add(1);
        return None;
    }
    window.last = Some(now);
    Some(std::mem::take(&mut window.suppressed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_report_per_window_and_severity_with_a_repeat_count() {
        let windows = Windows::new([EMPTY; 3]);
        let start = Instant::now();
        let log = |kind, ms| {
            let text = format!("[{ms}] rsync.cpp:660[setDynamicMFGParams] {REPEAT}");
            observe_with(&windows, kind, &text, || start + Duration::from_millis(ms))
        };
        assert_eq!(log(1, 0), Some(0));
        for n in 1..600 {
            assert_eq!(log(1, n * 1000 / 60), None);
        }
        assert_eq!(log(2, 9_999), Some(0));
        assert_eq!(log(1, 10_000), Some(599));
        assert_eq!(log(1, 20_000), Some(0));
    }

    #[test]
    fn preserve_other_diagnostics_and_never_block_a_callback() {
        let windows = Windows::new([EMPTY; 3]);
        let now = Instant::now();
        assert_eq!(observe_with(&windows, 2, REPEAT, || now), Some(0));
        for text in [
            "RSYNC: setDynamicMFGParams failed with status 10",
            "RSYNC: setDynamicMFGParams failed with status 2",
            "device removed\nRSYNC: setDynamicMFGParams failed with status 1",
        ] {
            assert_eq!(observe_with(&windows, 2, text, || panic!("not a repeat")), Some(0));
        }
        assert_eq!(observe_with(&windows, 99, REPEAT, || now), Some(0));
        let _busy = windows.lock().unwrap();
        assert_eq!(observe_with(&windows, 2, REPEAT, || now), Some(0));
    }
}
