//! Windows as ScreenCaptureKit lists them, reduced to what the core's
//! Private-mode rules need. Pure, so it is tested on any OS.

use freefall_client_core::privacy::{ProcessProbe, TargetBinding, WindowInfo};

/// One SCWindow: number, owner pid, layer, frame in Quartz global points.
#[derive(Debug, Clone, PartialEq)]
pub struct MacWindow {
    pub id: u32,
    pub pid: u32,
    /// 0 is a normal window; menus, the Dock and overlays sit higher.
    pub layer: i64,
    pub frame: [f64; 4],
    pub on_screen: bool,
}

fn contains(r: [f64; 4], x: f64, y: f64) -> bool {
    x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]
}

/// Normal windows of live processes with their app instance. Freefall's own
/// windows (`own_pid`) are never a target's.
pub fn infos(windows: &[MacWindow], probe: &dyn ProcessProbe, own_pid: u32) -> Vec<WindowInfo> {
    windows
        .iter()
        .filter(|w| w.layer == 0 && w.pid != own_pid)
        .filter_map(|w| {
            Some(WindowInfo {
                owner: TargetBinding {
                    pid: w.pid,
                    start_time: probe.start_time(w.pid)?,
                },
                rect: w.frame,
                on_screen: w.on_screen,
            })
        })
        .collect()
}

/// The window a click posted to `pid` at a point goes to (CGEvent fields 91
/// and 92: events posted to a process skip the window server's hit test):
/// its on-screen normal window under the point, else its first one.
pub fn window_for_click(windows: &[MacWindow], pid: u32, x: f64, y: f64) -> Option<u32> {
    let mine: Vec<&MacWindow> = windows
        .iter()
        .filter(|w| w.pid == pid && w.layer == 0 && w.on_screen)
        .collect();
    mine.iter()
        .find(|w| contains(w.frame, x, y))
        .or(mine.first())
        .map(|w| w.id)
}

/// Whether a point is on one of `pid`'s on-screen normal windows.
pub fn on_window_of(windows: &[MacWindow], pid: u32, x: f64, y: f64) -> bool {
    windows
        .iter()
        .any(|w| w.pid == pid && w.layer == 0 && w.on_screen && contains(w.frame, x, y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Alive(HashMap<u32, u64>);
    impl ProcessProbe for Alive {
        fn start_time(&self, pid: u32) -> Option<u64> {
            self.0.get(&pid).copied()
        }
    }

    fn w(id: u32, pid: u32, layer: i64, frame: [f64; 4]) -> MacWindow {
        MacWindow {
            id,
            pid,
            layer,
            frame,
            on_screen: true,
        }
    }

    #[test]
    fn only_normal_windows_of_live_processes_and_never_our_own() {
        let list = [
            w(1, 10, 0, [0.0, 0.0, 100.0, 100.0]),
            w(2, 10, 25, [0.0, 0.0, 1440.0, 24.0]),
            w(3, 20, 0, [50.0, 50.0, 100.0, 100.0]),
            w(4, 99, 0, [0.0, 0.0, 10.0, 10.0]),
            w(5, 7, 0, [0.0, 0.0, 10.0, 10.0]),
        ];
        let probe = Alive(HashMap::from([(10, 1), (20, 2), (7, 3)]));
        let got = infos(&list, &probe, 7);
        let owners: Vec<u32> = got.iter().map(|i| i.owner.pid).collect();
        assert_eq!(owners, [10, 20]);
        assert_eq!(got[1].owner.start_time, 2);
        assert_eq!(window_for_click(&list, 20, 60.0, 60.0), Some(3));
        assert_eq!(
            window_for_click(&list, 10, 500.0, 500.0),
            Some(1),
            "falls back to its first window"
        );
        assert_eq!(window_for_click(&list, 30, 1.0, 1.0), None);
        assert!(on_window_of(&list, 20, 149.0, 149.0));
        assert!(!on_window_of(&list, 20, 150.0, 60.0));
        assert!(!on_window_of(&list, 10, 5.0, 300.0));
    }
}
