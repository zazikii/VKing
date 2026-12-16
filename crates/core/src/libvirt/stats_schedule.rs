//! When the libvirt worker samples bulk domain stats: only while the window is visible and at
//! least one VM is active. Otherwise the worker blocks until the next command (~0% idle CPU).

use std::time::{Duration, Instant};

/// Bulk stats sampling period while sampling is wanted.
pub(crate) const STATS_INTERVAL: Duration = Duration::from_secs(1);

/// What the worker does right after a visibility or VM-activity change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatsAction {
    Nothing,
    /// Sampling just became wanted: sample now (the next tick is one interval later).
    SampleNow,
    /// The last active VM stopped: drop the rate history and send an empty snapshot, so no
    /// stopped VM keeps showing its last numbers.
    Clear,
}

#[derive(Debug)]
pub(crate) struct StatsSchedule {
    visible: bool,
    any_active: bool,
    /// Next tick; `None` while sampling is not wanted.
    next_at: Option<Instant>,
}

impl StatsSchedule {
    /// Window hidden, no active VM: nothing to sample.
    pub(crate) fn new() -> Self {
        Self {
            visible: false,
            any_active: false,
            next_at: None,
        }
    }

    pub(crate) fn set_visible(&mut self, visible: bool, now: Instant) -> StatsAction {
        let was_wanted = self.wanted();
        self.visible = visible;
        self.after_change(was_wanted, now)
    }

    pub(crate) fn set_any_active(&mut self, any_active: bool, now: Instant) -> StatsAction {
        let was_active = self.any_active;
        let was_wanted = self.wanted();
        self.any_active = any_active;
        let action = self.after_change(was_wanted, now);
        if was_active && !any_active {
            // Clear even while hidden: the rate history and last numbers belong to VMs that
            // stopped, and nothing samples again until one is active.
            StatsAction::Clear
        } else {
            action
        }
    }

    /// How long the worker may block: `None` means until the next command.
    pub(crate) fn wait(&self, now: Instant) -> Option<Duration> {
        self.next_at.map(|at| at.saturating_duration_since(now))
    }

    /// True when a sample is due at `now`; the next one is then scheduled one interval later.
    pub(crate) fn take_due(&mut self, now: Instant) -> bool {
        match self.next_at {
            Some(at) if now >= at => {
                self.next_at = Some(now + STATS_INTERVAL);
                true
            }
            _ => false,
        }
    }

    fn wanted(&self) -> bool {
        self.visible && self.any_active
    }

    fn after_change(&mut self, was_wanted: bool, now: Instant) -> StatsAction {
        match (was_wanted, self.wanted()) {
            (false, true) => {
                self.next_at = Some(now + STATS_INTERVAL);
                StatsAction::SampleNow
            }
            (true, false) => {
                self.next_at = None;
                StatsAction::Nothing
            }
            _ => StatsAction::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn hidden_window_blocks_without_timeout() {
        let t0 = Instant::now();
        let mut s = StatsSchedule::new();
        assert_eq!(s.set_any_active(true, t0), StatsAction::Nothing);
        assert_eq!(s.wait(t0), None);
    }

    #[test]
    fn visible_without_active_vm_never_ticks() {
        let t0 = Instant::now();
        let mut s = StatsSchedule::new();
        assert_eq!(s.set_visible(true, t0), StatsAction::Nothing);
        assert_eq!(s.wait(t0), None);
        assert!(!s.take_due(t0 + Duration::from_secs(5)));
    }

    #[test]
    fn becoming_wanted_samples_now_then_every_second() {
        let t0 = Instant::now();
        let mut s = StatsSchedule::new();
        s.set_visible(true, t0);
        assert_eq!(s.set_any_active(true, t0), StatsAction::SampleNow);
        assert!(!s.take_due(t0 + Duration::from_millis(999)));
        assert!(s.take_due(t0 + Duration::from_secs(1)));
        assert!(!s.take_due(t0 + Duration::from_millis(1500)));
        assert_eq!(
            s.wait(t0 + Duration::from_millis(1500)),
            Some(Duration::from_millis(500))
        );
    }

    #[test]
    fn last_active_vm_stopping_clears_stats() {
        let t0 = Instant::now();
        let mut s = StatsSchedule::new();
        s.set_visible(true, t0);
        s.set_any_active(true, t0);
        assert_eq!(s.set_any_active(false, t0), StatsAction::Clear);
        assert_eq!(s.wait(t0), None);
    }

    #[test]
    fn last_active_vm_stopping_while_hidden_still_clears_stats() {
        let t0 = Instant::now();
        let mut s = StatsSchedule::new();
        s.set_any_active(true, t0);
        assert_eq!(s.set_any_active(false, t0), StatsAction::Clear);
        assert_eq!(s.set_any_active(false, t0), StatsAction::Nothing);
        assert_eq!(s.set_visible(true, t0), StatsAction::Nothing);
    }

    #[test]
    fn hiding_window_keeps_stats() {
        let t0 = Instant::now();
        let mut s = StatsSchedule::new();
        s.set_visible(true, t0);
        s.set_any_active(true, t0);
        assert_eq!(s.set_visible(false, t0), StatsAction::Nothing);
        assert_eq!(s.wait(t0), None);
    }

    #[test]
    fn showing_window_with_active_vm_samples_now() {
        let t0 = Instant::now();
        let mut s = StatsSchedule::new();
        s.set_any_active(true, t0);
        assert_eq!(s.set_visible(true, t0), StatsAction::SampleNow);
    }
}
