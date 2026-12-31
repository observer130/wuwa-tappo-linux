use crate::geometry::HitRegion;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock},
};

/// Main-window geometry published by the main thread for input dispatch.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct MainGeometry {
    /// Tauri logical window origin, in the units of `tauri_scale`.
    pub(crate) origin_x: f64,
    pub(crate) origin_y: f64,
    pub(crate) tauri_scale: f64,
    /// WebKit device pixel ratio reported through `report_webview_metrics`.
    pub(crate) dpr: f64,
    pub(crate) available: bool,
}

impl MainGeometry {
    /// Only snapshots published with valid numbers may be consumed by the
    /// input worker; the initial default value and failed refreshes stay hidden.
    pub(crate) fn published(self) -> Option<Self> {
        (self.available
            && self.origin_x.is_finite()
            && self.origin_y.is_finite()
            && self.tauri_scale.is_finite()
            && self.tauri_scale > 0.0
            && self.dpr.is_finite()
            && self.dpr > 0.0)
            .then_some(self)
    }

    /// Convert a payload position in Tauri logical units to the CSS position
    /// used by the frontend hit regions.
    pub(crate) fn payload_to_css(self, x: f64, y: f64) -> (f64, f64) {
        let scale = self.tauri_scale.max(f64::EPSILON);
        (
            x / scale - self.origin_x / scale,
            y / scale - self.origin_y / scale,
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HitUpdate {
    pub(crate) regions: Vec<HitRegion>,
    #[serde(default)]
    pub(crate) input_regions: Vec<HitRegion>,
    #[serde(default)]
    pub(crate) update_native_input: bool,
    #[serde(default)]
    pub(crate) window_passthrough: bool,
    #[serde(default)]
    pub(crate) chest_only_input: bool,
}

/// Mutable hit/input decision state. It is copied into an immutable
/// [`InteractionSnapshot`] on every publication.
#[derive(Clone, Debug, Default)]
pub(crate) struct HitState {
    pub(crate) regions: Arc<[HitRegion]>,
    pub(crate) input_regions: Arc<[HitRegion]>,
    pub(crate) window_passthrough: bool,
    /// Official chest-only input flag: while a treasure chest is ready in game mode the
    /// frontend narrows `input_regions` to the reward buttons. The XShape must
    /// follow that set even though `window_passthrough` stays false; otherwise
    /// the full pet silhouette keeps swallowing clicks outside the buttons.
    pub(crate) chest_only_input: bool,
    pub(crate) force_ignore: bool,
    pub(crate) monitor_ignore: bool,
    pub(crate) swallow: bool,
}

impl HitState {
    /// Whether the shape must drop every input rectangle. Only the monitor
    /// latch qualifies. The frontend's `set_main_force_cursor_ignore(true)`
    /// marks the fullscreen shell as passthrough and relies on its global hook
    /// stream, which reports true pointer coordinates even outside the window,
    /// to deliver the next interaction. Wayland has no equivalent stream, so
    /// the XShape region stays interactive — it is the only source of pointer
    /// truth over the pet — and the flag is kept for bookkeeping only.
    pub(crate) fn ignores_input(&self) -> bool {
        self.monitor_ignore
    }

    /// The region set that drives the main window's XShape.
    ///
    /// `input_regions` is the frontend's input-only set. It is authoritative
    /// when the window is passthrough or when the official chest-only input
    /// mode restricts interaction to the reward buttons; otherwise the full
    /// visual `regions` are used.
    pub(crate) fn active_input_regions(&self) -> &[HitRegion] {
        if self.window_passthrough || self.chest_only_input {
            &self.input_regions
        } else {
            &self.regions
        }
    }

    /// Whether the applied main-window input shape covers this window-relative
    /// CSS coordinate. Mirrors the mode-1 branch of `apply_main_input_shape`.
    pub(crate) fn shape_covers(&self, css_x: f64, css_y: f64) -> bool {
        if self.swallow || self.monitor_ignore {
            return false;
        }
        self.active_input_regions()
            .iter()
            .any(|region| region.is_valid() && region.contains(css_x, css_y))
    }

    pub(crate) fn apply_update(&mut self, update: HitUpdate) -> (usize, usize) {
        self.regions = update.regions.into();
        if update.update_native_input {
            self.input_regions = update.input_regions.into();
        }
        self.window_passthrough = update.window_passthrough;
        self.chest_only_input = update.chest_only_input;
        // The first region sync after startup, or after a drag restored
        // passthrough, re-enables the interactive shape. Monitor switching has
        // its own latch, so this must not be confused with it.
        self.force_ignore = false;
        (self.regions.len(), self.input_regions.len())
    }

    /// Log deduplication key for `set_main_hit_region`. Region counts alone miss
    /// state-only changes such as toggling chest-only mode while the shape stays
    /// the same size.
    pub(crate) fn log_signature(&self, counts: (usize, usize)) -> (usize, usize, bool, bool) {
        (
            counts.0,
            counts.1,
            self.window_passthrough,
            self.chest_only_input,
        )
    }
}

/// One immutable, internally consistent version of all interaction state used
/// by the main window and the input worker.
///
/// Consumers load the `Arc` once through an [`InteractionReader`]; every field
/// of that value belongs to the same publication even while the main thread
/// publishes newer versions. Region and auxiliary sets are `Arc`-shared, so a
/// cursor or geometry update only copies a few scalars and reference counts.
#[derive(Clone, Debug, Default)]
pub(crate) struct InteractionSnapshot {
    geometry: MainGeometry,
    cursor: Option<(f64, f64)>,
    webview_scale: Option<f64>,
    hit: HitState,
    auxiliary: Arc<BTreeMap<String, HitRegion>>,
}

impl InteractionSnapshot {
    /// Validated main-window geometry, or `None` before the first successful
    /// publication or after a failed refresh.
    pub(crate) fn main_geometry(&self) -> Option<MainGeometry> {
        self.geometry.published()
    }

    /// Last pointer position sampled on the main thread; the input worker's
    /// fallback when its X11 pointer query is unavailable.
    pub(crate) fn cursor_position(&self) -> Option<(f64, f64)> {
        self.cursor
    }

    /// WebKit CSS-pixel scale reported by the frontend, when available.
    pub(crate) fn webview_scale(&self) -> Option<f64> {
        self.webview_scale
            .filter(|value| value.is_finite() && *value > 0.0)
    }

    pub(crate) fn hit_state(&self) -> &HitState {
        &self.hit
    }

    pub(crate) fn regions(&self) -> &[HitRegion] {
        &self.hit.regions
    }

    /// Whether the frontend temporarily swallowed the whole window (dock drag
    /// or native click forwarding). Live pointer coordinates are valid then even
    /// when the pointer is outside the normal hit regions.
    pub(crate) fn swallow_active(&self) -> bool {
        self.hit.swallow
    }

    /// Whether the XShape must drop every input rectangle (monitor latch only).
    pub(crate) fn ignores_input(&self) -> bool {
        self.hit.ignores_input()
    }

    pub(crate) fn window_passthrough(&self) -> bool {
        self.hit.window_passthrough
    }

    pub(crate) fn chest_only_input(&self) -> bool {
        self.hit.chest_only_input
    }

    /// Active XShape region set for this snapshot.
    pub(crate) fn active_input_regions(&self) -> &[HitRegion] {
        self.hit.active_input_regions()
    }

    /// Whether the applied main-window input shape covers this window-relative
    /// CSS coordinate.
    pub(crate) fn main_shape_covers(&self, css_x: f64, css_y: f64) -> bool {
        self.hit.shape_covers(css_x, css_y)
    }

    /// Whether any auxiliary window region contains the given global CSS point.
    pub(crate) fn auxiliary_contains(&self, css_x: f64, css_y: f64) -> bool {
        self.auxiliary
            .values()
            .any(|region| region.contains(css_x, css_y))
    }

    pub(crate) fn contains_auxiliary(&self, label: &str) -> bool {
        self.auxiliary.contains_key(label)
    }

    /// Resolve the hit member for a payload-space position using the geometry
    /// carried by this same snapshot.
    pub(crate) fn member_at_payload(&self, x: f64, y: f64) -> Option<u64> {
        let geometry = self.main_geometry()?;
        let (x, y) = geometry.payload_to_css(x, y);
        self.hit
            .input_regions
            .iter()
            .chain(self.hit.regions.iter())
            .rev()
            .find(|region| region.contains(x, y))
            .and_then(|region| region.member_id)
    }
}

/// Cheap read handle for the input worker. Cloning it shares the same
/// publication slot; `snapshot()` holds the read lock only for the `Arc` clone.
#[derive(Clone, Debug)]
pub(crate) struct InteractionReader {
    current: Arc<RwLock<Arc<InteractionSnapshot>>>,
}

impl InteractionReader {
    /// Load the latest complete snapshot. Keep the returned value for a whole
    /// decision instead of loading repeatedly, so related fields (geometry,
    /// cursor fallback, hit shape, auxiliary hit test) come from one
    /// publication.
    pub(crate) fn snapshot(&self) -> Arc<InteractionSnapshot> {
        Arc::clone(
            &self
                .current
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

/// Main-thread publisher for [`InteractionSnapshot`].
///
/// Every mutation goes through `update`: it clones the latest snapshot, applies
/// one complete transition, and swaps the new immutable snapshot in under the
/// write lock. Readers therefore observe either the previous or the next
/// complete version, never a half-applied combination.
#[derive(Debug)]
pub(crate) struct InteractionStore {
    current: Arc<RwLock<Arc<InteractionSnapshot>>>,
}

impl Default for InteractionStore {
    fn default() -> Self {
        Self {
            current: Arc::new(RwLock::new(Arc::new(InteractionSnapshot::default()))),
        }
    }
}

impl InteractionStore {
    pub(crate) fn reader(&self) -> InteractionReader {
        InteractionReader {
            current: Arc::clone(&self.current),
        }
    }

    pub(crate) fn snapshot(&self) -> Arc<InteractionSnapshot> {
        Arc::clone(
            &self
                .current
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn update<R>(&self, mutate: impl FnOnce(&mut InteractionSnapshot) -> R) -> R {
        let mut guard = self
            .current
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = (**guard).clone();
        let result = mutate(&mut next);
        *guard = Arc::new(next);
        result
    }

    pub(crate) fn publish_main_geometry(&self, geometry: MainGeometry) {
        self.update(|snapshot| snapshot.geometry = geometry);
    }

    pub(crate) fn publish_webview_scale(&self, scale: f64) -> bool {
        self.update(|snapshot| {
            let changed = snapshot
                .webview_scale
                .is_none_or(|value| (value - scale).abs() > f64::EPSILON);
            snapshot.webview_scale = Some(scale);
            if changed {
                snapshot.geometry.dpr = scale;
            }
            changed
        })
    }

    pub(crate) fn publish_cursor(&self, position: Option<(f64, f64)>) {
        self.update(|snapshot| snapshot.cursor = position);
    }

    pub(crate) fn publish_hit_update(&self, update: HitUpdate) -> (usize, usize) {
        self.update(|snapshot| snapshot.hit.apply_update(update))
    }

    pub(crate) fn set_force_ignore(&self, enabled: bool) -> bool {
        self.update(|snapshot| {
            let changed = snapshot.hit.force_ignore != enabled;
            snapshot.hit.force_ignore = enabled;
            changed
        })
    }

    pub(crate) fn set_monitor_ignore(&self, enabled: bool) {
        self.update(|snapshot| snapshot.hit.monitor_ignore = enabled);
    }

    pub(crate) fn set_swallow(&self, enabled: bool) {
        self.update(|snapshot| snapshot.hit.swallow = enabled);
    }

    pub(crate) fn insert_auxiliary(&self, label: &str, region: HitRegion) {
        self.update(|snapshot| {
            Arc::make_mut(&mut snapshot.auxiliary).insert(label.to_string(), region);
        });
    }

    pub(crate) fn remove_auxiliary(&self, label: &str) {
        self.update(|snapshot| {
            if snapshot.auxiliary.contains_key(label) {
                Arc::make_mut(&mut snapshot.auxiliary).remove(label);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            Barrier,
        },
        thread,
    };

    fn region(left: f64, top: f64, width: f64, height: f64, member_id: Option<u64>) -> HitRegion {
        HitRegion {
            left,
            top,
            width,
            height,
            member_id,
        }
    }

    fn update(
        regions: Vec<HitRegion>,
        input_regions: Vec<HitRegion>,
        update_native_input: bool,
        window_passthrough: bool,
        chest_only_input: bool,
    ) -> HitUpdate {
        HitUpdate {
            regions,
            input_regions,
            update_native_input,
            window_passthrough,
            chest_only_input,
        }
    }

    fn geometry(origin_x: f64, origin_y: f64, tauri_scale: f64, dpr: f64) -> MainGeometry {
        MainGeometry {
            origin_x,
            origin_y,
            tauri_scale,
            dpr,
            available: true,
        }
    }

    #[test]
    fn default_snapshot_is_complete_and_empty() {
        let store = InteractionStore::default();
        let snapshot = store.reader().snapshot();
        assert!(snapshot.main_geometry().is_none());
        assert!(snapshot.cursor_position().is_none());
        assert!(snapshot.webview_scale().is_none());
        assert!(snapshot.regions().is_empty());
        assert!(snapshot.hit_state().input_regions.is_empty());
        assert!(!snapshot.swallow_active());
        assert!(!snapshot.ignores_input());
        assert!(!snapshot.window_passthrough());
        assert!(!snapshot.chest_only_input());
        assert!(!snapshot.main_shape_covers(0.0, 0.0));
        assert!(!snapshot.auxiliary_contains(0.0, 0.0));
        assert!(!snapshot.contains_auxiliary("main"));
        assert_eq!(snapshot.member_at_payload(10.0, 10.0), None);
    }

    #[test]
    fn geometry_publication_keeps_fractional_css_conversions() {
        let store = InteractionStore::default();
        let published = geometry(-3840.0, 75.0, 1.25, 1.5);
        store.publish_main_geometry(published);
        let snapshot = store.reader().snapshot();
        let geometry = snapshot.main_geometry().expect("valid geometry");
        assert_eq!(geometry, published);

        // Payload (Tauri logical) -> CSS used by frontend hit regions.
        let (css_x, css_y) = geometry.payload_to_css(
            geometry.origin_x + 200.0 * geometry.tauri_scale,
            geometry.origin_y + 180.0 * geometry.tauri_scale,
        );
        assert!((css_x - 200.0).abs() < 1e-9);
        assert!((css_y - 180.0).abs() < 1e-9);

        // Physical pointer -> CSS uses WebKit's fractional DPR, not Tauri's
        // scale, and keeps negative origins working.
        let cursor_x = geometry.origin_x + 300.75 * geometry.dpr;
        let cursor_y = geometry.origin_y + 90.25 * geometry.dpr;
        let (pointer_css_x, pointer_css_y) = crate::geometry::physical_to_css(
            cursor_x,
            cursor_y,
            geometry.origin_x,
            geometry.origin_y,
            geometry.dpr,
        );
        assert!((pointer_css_x - 300.75).abs() < 1e-9);
        assert!((pointer_css_y - 90.25).abs() < 1e-9);

        // CSS -> payload uses Tauri's scale and origin.
        let (payload_x, payload_y) = crate::geometry::css_to_payload(
            pointer_css_x,
            pointer_css_y,
            geometry.origin_x,
            geometry.origin_y,
            geometry.tauri_scale,
        );
        assert!((payload_x - (geometry.origin_x + 300.75 * geometry.tauri_scale)).abs() < 1e-9);
        assert!((payload_y - (geometry.origin_y + 90.25 * geometry.tauri_scale)).abs() < 1e-9);

        store.publish_main_geometry(MainGeometry {
            origin_x: f64::NAN,
            ..published
        });
        assert!(store.reader().snapshot().main_geometry().is_none());
    }

    #[test]
    fn webview_scale_publication_updates_dpr_without_losing_geometry() {
        let store = InteractionStore::default();
        store.publish_main_geometry(geometry(-3840.0, 75.0, 1.25, 1.0));
        assert!(store.publish_webview_scale(1.5));
        let snapshot = store.reader().snapshot();
        assert_eq!(snapshot.webview_scale(), Some(1.5));
        let published = snapshot.main_geometry().expect("valid geometry");
        assert_eq!(published.dpr, 1.5);
        assert_eq!(published.origin_x, -3840.0);
        assert_eq!(published.tauri_scale, 1.25);

        assert!(!store.publish_webview_scale(1.5));
        assert_eq!(store.reader().snapshot().main_geometry().unwrap().dpr, 1.5);
        assert!(store.publish_webview_scale(2.0));
        assert_eq!(store.reader().snapshot().main_geometry().unwrap().dpr, 2.0);

        let invalid = MainGeometry {
            origin_x: f64::NAN,
            ..published
        };
        store.publish_main_geometry(invalid);
        let snapshot = store.reader().snapshot();
        assert!(snapshot.main_geometry().is_none());
        assert_eq!(snapshot.webview_scale(), Some(2.0));
    }

    #[test]
    fn hit_update_publishes_regions_and_flags_as_one_version() {
        let store = InteractionStore::default();
        assert!(store.set_force_ignore(true));
        assert_eq!(
            store.publish_hit_update(update(
                vec![region(0.0, 0.0, 100.5, 80.25, Some(1))],
                vec![region(40.0, 10.0, 20.0, 30.0, Some(7))],
                true,
                false,
                false,
            )),
            (1, 1)
        );
        let snapshot = store.reader().snapshot();
        assert_eq!(snapshot.regions().len(), 1);
        assert_eq!(snapshot.hit_state().input_regions.len(), 1);
        assert_eq!(snapshot.active_input_regions()[0].width, 100.5);
        assert!(!snapshot.hit_state().force_ignore);
        assert!(snapshot.main_shape_covers(0.0, 0.0));
        assert!(snapshot.main_shape_covers(100.49, 80.24));
        // XShape/rect hit tests are half-open on the right/bottom edges.
        assert!(!snapshot.main_shape_covers(100.5, 10.0));
        assert!(!snapshot.main_shape_covers(10.0, 80.25));

        // Without `update_native_input`, the previous input-only set is kept.
        assert_eq!(
            store.publish_hit_update(update(
                vec![region(0.0, 0.0, 100.0, 10.0, None)],
                Vec::new(),
                false,
                false,
                true,
            )),
            (1, 1)
        );
        let snapshot = store.reader().snapshot();
        assert!(snapshot.chest_only_input());
        assert_eq!(snapshot.active_input_regions()[0].left, 40.0);
        assert_eq!(snapshot.active_input_regions()[0].width, 20.0);
        assert!(!snapshot.main_shape_covers(5.0, 5.0));
        assert!(snapshot.main_shape_covers(45.0, 15.0));
    }

    #[test]
    fn chest_only_and_passthrough_select_input_regions() {
        let store = InteractionStore::default();
        store.publish_hit_update(update(
            vec![region(0.0, 0.0, 100.0, 10.0, None)],
            vec![region(40.0, 0.0, 20.0, 10.0, None)],
            true,
            false,
            false,
        ));
        assert_eq!(
            store.reader().snapshot().active_input_regions()[0].left,
            0.0
        );

        store.publish_hit_update(update(
            vec![region(0.0, 0.0, 100.0, 10.0, None)],
            vec![region(40.0, 0.0, 20.0, 10.0, None)],
            false,
            false,
            true,
        ));
        assert_eq!(
            store.reader().snapshot().active_input_regions()[0].left,
            40.0
        );

        store.publish_hit_update(update(
            vec![region(0.0, 0.0, 100.0, 10.0, None)],
            vec![region(40.0, 0.0, 20.0, 10.0, None)],
            false,
            true,
            false,
        ));
        let snapshot = store.reader().snapshot();
        assert!(snapshot.window_passthrough());
        assert!(!snapshot.chest_only_input());
        assert_eq!(snapshot.active_input_regions()[0].left, 40.0);
    }

    #[test]
    fn only_monitor_ignore_drops_the_shape_and_swallow_breaks_shape_coverage() {
        let store = InteractionStore::default();
        store.publish_hit_update(update(
            vec![region(0.0, 0.0, 100.0, 100.0, None)],
            Vec::new(),
            true,
            false,
            false,
        ));
        assert!(store.reader().snapshot().main_shape_covers(10.0, 10.0));

        // force_ignore is bookkeeping: it keeps the shape interactive.
        assert!(store.set_force_ignore(true));
        let snapshot = store.reader().snapshot();
        assert!(snapshot.hit_state().force_ignore);
        assert!(!snapshot.ignores_input());
        assert!(snapshot.main_shape_covers(10.0, 10.0));
        assert!(!store.set_force_ignore(true));

        store.set_monitor_ignore(true);
        let snapshot = store.reader().snapshot();
        assert!(snapshot.ignores_input());
        assert!(!snapshot.main_shape_covers(10.0, 10.0));
        store.set_monitor_ignore(false);
        assert!(store.reader().snapshot().main_shape_covers(10.0, 10.0));

        store.set_swallow(true);
        let snapshot = store.reader().snapshot();
        assert!(snapshot.swallow_active());
        assert!(!snapshot.ignores_input());
        assert!(!snapshot.main_shape_covers(10.0, 10.0));
        store.set_swallow(false);
        assert!(store.reader().snapshot().main_shape_covers(10.0, 10.0));
    }

    #[test]
    fn auxiliary_regions_publish_and_clear_without_touching_main_hit_state() {
        let store = InteractionStore::default();
        store.publish_main_geometry(geometry(100.0, 50.0, 1.0, 2.0));
        store.publish_hit_update(update(
            vec![
                region(0.0, 0.0, 10.0, 10.0, Some(1)),
                region(50.0, 50.0, 10.0, 10.0, Some(2)),
            ],
            vec![
                region(0.0, 0.0, 10.0, 10.0, Some(9)),
                region(20.0, 20.0, 10.0, 10.0, Some(8)),
            ],
            true,
            false,
            false,
        ));
        store.insert_auxiliary("panel", region(200.0, 300.0, 50.0, 60.0, None));
        store.insert_auxiliary("login", region(500.0, 600.0, 20.0, 20.0, None));

        let snapshot = store.reader().snapshot();
        assert!(snapshot.contains_auxiliary("panel"));
        assert!(snapshot.contains_auxiliary("login"));
        assert!(snapshot.auxiliary_contains(200.0, 300.0));
        assert!(snapshot.auxiliary_contains(519.99, 619.99));
        assert!(!snapshot.auxiliary_contains(520.0, 600.0));

        // Member lookup uses the snapshot's own geometry to convert payload ->
        // window CSS, then searches visual regions before input-only regions.
        assert_eq!(snapshot.member_at_payload(105.0, 55.0), Some(1));
        assert_eq!(snapshot.member_at_payload(125.0, 75.0), Some(8));
        assert_eq!(snapshot.member_at_payload(155.0, 105.0), Some(2));
        assert_eq!(snapshot.member_at_payload(250.0, 200.0), None);

        store.remove_auxiliary("panel");
        let snapshot = store.reader().snapshot();
        assert!(!snapshot.contains_auxiliary("panel"));
        assert!(snapshot.contains_auxiliary("login"));
        assert!(!snapshot.auxiliary_contains(200.0, 300.0));
        assert_eq!(snapshot.regions().len(), 2);

        store.remove_auxiliary("login");
        let snapshot = store.reader().snapshot();
        assert!(!snapshot.auxiliary_contains(500.0, 600.0));
        assert_eq!(snapshot.regions().len(), 2);
    }

    #[test]
    fn a_loaded_snapshot_is_not_mutated_by_later_publications() {
        let store = InteractionStore::default();
        store.publish_main_geometry(geometry(10.0, 20.0, 1.0, 1.0));
        let old = store.reader().snapshot();

        store.publish_main_geometry(geometry(80.0, 90.0, 1.0, 1.0));
        store.insert_auxiliary("panel", region(1.0, 2.0, 3.0, 4.0, None));

        assert_eq!(old.main_geometry().unwrap().origin_x, 10.0);
        assert!(!old.contains_auxiliary("panel"));
        let new = store.reader().snapshot();
        assert_eq!(new.main_geometry().unwrap().origin_x, 80.0);
        assert!(new.contains_auxiliary("panel"));
    }

    #[test]
    fn concurrent_readers_only_observe_complete_snapshots() {
        let store = InteractionStore::default();
        let reader = store.reader();
        let barrier = Barrier::new(5);
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            let mut readers = Vec::new();
            for _ in 0..4 {
                let reader = reader.clone();
                let barrier = &barrier;
                let done = &done;
                readers.push(scope.spawn(move || {
                    barrier.wait();
                    loop {
                        let snapshot = reader.snapshot();
                        if let Some(published) = snapshot.main_geometry() {
                            let index = published.origin_x as u64;
                            assert_eq!(published.origin_y, (index * 2) as f64);
                            assert_eq!(published.tauri_scale, 1.25);
                            assert_eq!(published.dpr, 1.5);
                            assert_eq!(
                                snapshot.cursor_position(),
                                Some((index as f64, (index * 3) as f64))
                            );
                            assert_eq!(snapshot.regions().len(), 1);
                            assert_eq!(snapshot.regions()[0].left, published.origin_x);
                            assert_eq!(snapshot.regions()[0].member_id, Some(index));
                            assert!(snapshot.auxiliary_contains(
                                published.origin_x + 1.0,
                                published.origin_y + 1.0
                            ));
                        } else {
                            assert_eq!(snapshot.cursor_position(), None);
                            assert!(snapshot.regions().is_empty());
                            assert!(!snapshot.auxiliary_contains(0.0, 0.0));
                        }
                        if done.load(Ordering::Acquire) {
                            break;
                        }
                    }
                }));
            }

            barrier.wait();
            for index in 1..=5_000u64 {
                let left = index as f64;
                let top = (index * 2) as f64;
                let cursor = (left, (index * 3) as f64);
                let mut auxiliary = BTreeMap::new();
                auxiliary.insert(
                    "panel".to_string(),
                    region(left + 1.0, top + 1.0, 2.0, 2.0, None),
                );
                store.update(|snapshot| {
                    snapshot.geometry = geometry(left, top, 1.25, 1.5);
                    snapshot.cursor = Some(cursor);
                    snapshot.hit.regions = Arc::from([region(left, top, 2.0, 2.0, Some(index))]);
                    snapshot.auxiliary = Arc::new(auxiliary);
                });
            }
            done.store(true, Ordering::Release);
            for handle in readers {
                handle.join().expect("reader thread");
            }
        });
    }
}
