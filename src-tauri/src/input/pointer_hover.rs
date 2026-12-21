//! Pure pointer hover / re-entry state machine.
//!
//! On XWayland the pointer sample freezes once the pointer leaves the shaped
//! input region, and KWin generates no EnterNotify when a region re-appears
//! around a stationary pointer. The state in this module preserves the rules
//! used to distinguish a genuine region rebuild from a physical exit:
//!
//! - `inside` is maintained by GDK crossing notifications and by region
//!   re-entry proven from the motion epoch.
//! - every relative or absolute pointer motion bumps the motion epoch.
//! - a leave snapshots the motion epoch, so an unchanged epoch means the
//!   frozen sample still equals the true pointer position.
//! - a re-entry also requires an uncovered witness: the sample was seen not
//!   covered by the then-effective input shape at the same motion epoch. The
//!   witness is tagged with the epoch instead of cleared on leave so a fast
//!   transition that completes before the leave reaches the GTK thread still
//!   counts, while a physical move invalidates it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// Sentinel for "no GDK leave has been processed yet". Until the first leave,
/// XWayland's reported position can be stale from before the window mapped,
/// so the region re-enter check must not trust it.
pub(crate) const POINTER_LEAVE_EPOCH_UNSET: u64 = u64::MAX;

#[derive(Debug)]
pub(crate) struct PointerHover {
    resync: AtomicBool,
    inside: AtomicBool,
    /// Bumped for every evdev pointer motion (relative or absolute).
    motion_epoch: AtomicU64,
    /// Motion epoch at the last GDK leave.
    leave_motion_epoch: AtomicU64,
    /// Latest CSS pointer sample inside the main window, frozen or live.
    css_sample: Mutex<Option<(f64, f64)>>,
    /// Motion epoch of the last observed uncovered sample.
    uncovered_motion_epoch: AtomicU64,
}

impl Default for PointerHover {
    fn default() -> Self {
        Self::new()
    }
}

impl PointerHover {
    pub(crate) fn new() -> Self {
        Self {
            resync: AtomicBool::new(false),
            inside: AtomicBool::new(false),
            motion_epoch: AtomicU64::new(0),
            leave_motion_epoch: AtomicU64::new(POINTER_LEAVE_EPOCH_UNSET),
            css_sample: Mutex::new(None),
            uncovered_motion_epoch: AtomicU64::new(POINTER_LEAVE_EPOCH_UNSET),
        }
    }

    pub(crate) fn inside(&self) -> bool {
        self.inside.load(Ordering::Acquire)
    }

    /// The pointer entered the shaped input region. Ask the polling loop to
    /// report the next sample even when its coordinates did not change:
    /// XWayland freezes the pointer position while it is outside the region,
    /// so a re-entry at the same pixel as the leave point would otherwise not
    /// end the cleared hover state.
    pub(crate) fn mark_entered(&self) {
        self.inside.store(true, Ordering::Release);
        self.resync.store(true, Ordering::Release);
    }

    /// The pointer left the shaped input region. Cancel a pending forced
    /// resync: when an enter is immediately followed by a leave, the forced
    /// report would replay XWayland's frozen last-inside position and re-open
    /// the hover that the leave handler has just cleared.
    ///
    /// The uncovered witness is not cleared here: a region churn may be
    /// applied before the leave reaches this thread, and that transition
    /// must still count. It is tagged with the motion epoch instead, so a
    /// physical move invalidates it before the next leave is evaluated.
    pub(crate) fn mark_left(&self) {
        self.inside.store(false, Ordering::Release);
        self.resync.store(false, Ordering::Release);
        self.leave_motion_epoch
            .store(self.motion_epoch.load(Ordering::Acquire), Ordering::Release);
    }

    /// Tag the uncovered witness with the current motion epoch.
    pub(crate) fn mark_uncovered(&self) {
        self.uncovered_motion_epoch
            .store(self.motion_epoch.load(Ordering::Acquire), Ordering::Release);
    }

    pub(crate) fn note_motion(&self) {
        self.motion_epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Consume a pending forced pointer resync.
    pub(crate) fn take_resync(&self) -> bool {
        self.resync.swap(false, Ordering::AcqRel)
    }

    #[cfg(test)]
    pub(crate) fn resync_pending(&self) -> bool {
        self.resync.load(Ordering::Acquire)
    }

    pub(crate) fn record_sample(&self, css_x: f64, css_y: f64) {
        if let Ok(mut slot) = self.css_sample.lock() {
            *slot = Some((css_x, css_y));
        }
    }

    pub(crate) fn sample(&self) -> Option<(f64, f64)> {
        self.css_sample.lock().ok().and_then(|slot| *slot)
    }

    #[cfg(test)]
    pub(crate) fn motion_epoch(&self) -> u64 {
        self.motion_epoch.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn leave_motion_epoch(&self) -> u64 {
        self.leave_motion_epoch.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn uncovered_motion_epoch(&self) -> u64 {
        self.uncovered_motion_epoch.load(Ordering::Acquire)
    }

    /// Whether the "no pointer motion since the leave" proof holds for a
    /// sample whose shape coverage is `covered`.
    pub(crate) fn reenter_proven(&self, covered: bool) -> bool {
        pointer_reenter_proven(
            self.motion_epoch.load(Ordering::Acquire),
            self.leave_motion_epoch.load(Ordering::Acquire),
            covered,
            self.uncovered_motion_epoch.load(Ordering::Acquire),
        )
    }

    /// Evaluate a fresh sample while outside the shaped region: an uncovered
    /// sample records the witness, then the standard re-entry proof decides.
    pub(crate) fn update_reenter_proof<F>(&self, css_x: f64, css_y: f64, covers: F) -> bool
    where
        F: FnOnce(f64, f64) -> bool,
    {
        let covered = covers(css_x, css_y);
        if !covered {
            self.mark_uncovered();
        }
        self.reenter_proven(covered)
    }
}

/// Whether the "no pointer motion since the leave" proof holds, the sample
/// lands inside the current input shape, and the shape went through an
/// uncovered moment since the leave. KWin only re-evaluates a window's
/// pointer focus when the pointer physically moves, so a region that appears
/// around a stationary pointer never generates EnterNotify; the polling loop
/// uses this to re-arm the inside state instead. The uncovered-moment
/// requirement separates a genuine region rebuild from a physical exit:
/// after a physical exit the frozen sample stays inside the unchanged pet
/// rect, and no region ever stopped covering it.
pub(crate) fn pointer_reenter_proven(
    motion_epoch: u64,
    leave_motion_epoch: u64,
    covered: bool,
    uncovered_motion_epoch: u64,
) -> bool {
    leave_motion_epoch != POINTER_LEAVE_EPOCH_UNSET
        && motion_epoch == leave_motion_epoch
        && covered
        && uncovered_motion_epoch == leave_motion_epoch
}

/// Whether a shape transition stops covering the pointer sample, i.e. whether
/// the region moved away from the pointer instead of the pointer moving away.
/// `empty` is the mode-0 ("ignore all input") transition, which covers nothing
/// by definition; `covers` mirrors the freshly applied mode-1 shape.
pub(crate) fn shape_uncovered(
    empty: bool,
    sample: Option<(f64, f64)>,
    covers: impl Fn(f64, f64) -> bool,
) -> bool {
    if empty {
        return true;
    }
    match sample {
        Some((x, y)) => !covers(x, y),
        None => false,
    }
}

/// Button events still drive the global click counter, but a press that lands
/// outside the shaped input region must not be interpreted as a UI hit. Only
/// the pointer-inside state (or an active swallow) may receive live
/// coordinates. Button events themselves are never swallowed here: the caller
/// still reports them with an out-of-region companion move.
pub(crate) fn button_targets_ui(pointer_inside: bool, swallow: bool) -> bool {
    pointer_inside || swallow
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_leave_and_reenter_key_path() {
        let hover = PointerHover::new();
        assert!(!hover.inside());
        hover.mark_entered();
        assert!(hover.inside());
        assert!(hover.take_resync());

        hover.note_motion();
        hover.mark_left();
        assert!(!hover.inside());
        assert!(!hover.resync_pending());
        assert_eq!(hover.leave_motion_epoch(), 1);

        // Region disappears from around the parked pointer, then comes back
        // without any physical motion: the uncovered witness proves re-entry.
        assert!(!hover.update_reenter_proof(10.0, 10.0, |_, _| false));
        assert_eq!(hover.uncovered_motion_epoch(), 1);
        assert!(hover.update_reenter_proof(10.0, 10.0, |_, _| true));
        hover.mark_entered();
        assert!(hover.inside());
        assert!(hover.take_resync());
    }

    #[test]
    fn physical_leave_cannot_reenter_without_an_uncovered_moment() {
        let hover = PointerHover::new();
        hover.mark_entered();
        hover.note_motion();
        hover.mark_left();
        // Frozen sample still lies inside the unchanged pet rect: no witness
        // at this epoch, so the hover stays cleared.
        assert!(!hover.update_reenter_proof(10.0, 10.0, |_, _| true));
        assert!(!hover.inside());
    }

    #[test]
    fn motion_after_leave_invalidates_the_frozen_sample_proof() {
        let hover = PointerHover::new();
        hover.mark_uncovered();
        hover.mark_left();
        assert_eq!(hover.leave_motion_epoch(), 0);
        assert!(hover.update_reenter_proof(0.0, 0.0, |_, _| true));
        assert!(hover.reenter_proven(true));
        hover.note_motion();
        assert!(!hover.reenter_proven(true));
        // A witness recorded before the motion also cannot prove re-entry.
        assert!(!hover.update_reenter_proof(0.0, 0.0, |_, _| true));
    }

    #[test]
    fn no_leave_yet_blocks_the_pointer_reenter_check() {
        let hover = PointerHover::new();
        assert_eq!(hover.leave_motion_epoch(), POINTER_LEAVE_EPOCH_UNSET);
        assert!(!hover.update_reenter_proof(0.0, 0.0, |_, _| true));
        assert!(!hover.update_reenter_proof(0.0, 0.0, |_, _| false));
    }

    #[test]
    fn quick_region_transition_before_leave_still_counts() {
        let hover = PointerHover::new();
        hover.note_motion();
        hover.mark_uncovered();
        hover.mark_left();
        assert_eq!(hover.leave_motion_epoch(), 1);
        assert_eq!(hover.uncovered_motion_epoch(), 1);
        assert!(hover.reenter_proven(true));
    }

    #[test]
    fn sample_and_resync_are_independent_of_crossing_flags() {
        let hover = PointerHover::new();
        assert_eq!(hover.sample(), None);
        hover.record_sample(12.5, 34.5);
        assert_eq!(hover.sample(), Some((12.5, 34.5)));
        hover.mark_left();
        assert_eq!(hover.sample(), Some((12.5, 34.5)));
        hover.record_sample(50.0, 60.0);
        assert_eq!(hover.sample(), Some((50.0, 60.0)));
    }

    #[test]
    fn button_targets_ui_keeps_swallow_but_never_drops_outside_buttons() {
        assert!(button_targets_ui(true, false));
        assert!(button_targets_ui(false, true));
        assert!(!button_targets_ui(false, false));
    }
}
