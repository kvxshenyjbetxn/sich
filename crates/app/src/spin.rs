//! Always-rotating spinner element. Unlike GPUI's `with_animation`, it ignores the OS "reduce
//! motion" preference: the agent status spinner conveys state, so it must keep turning (macOS
//! system spinners do the same). Other animations in the app still honour reduce_motion.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, App, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, Window, Bounds,
};

/// Redraw rate of the spinner (frames per second); keeps CPU use low.
const SPIN_FPS: f32 = 30.;

/// Shared epoch so every spinner is in phase and re-created elements don't restart the turn.
static EPOCH: OnceLock<Instant> = OnceLock::new();

/// Fraction of a full turn in `[0, 1)` after `elapsed` for a spinner with the given `period`.
/// A zero period gives 0. Reduced modulo in nanoseconds first so f32 stays precise for large elapsed.
pub fn spin_fraction(elapsed: Duration, period: Duration) -> f32 {
    let period_ns = period.as_nanos();
    if period_ns == 0 {
        return 0.;
    }
    let rem = (elapsed.as_nanos() % period_ns) as f64;
    ((rem / period_ns as f64) as f32).clamp(0., 1. - f32::EPSILON)
}

/// Builds a child from the current turn fraction and keeps requesting frames.
pub struct Spin {
    id: ElementId,
    period: Duration,
    build: Option<Box<dyn FnOnce(f32) -> AnyElement>>,
}

impl Spin {
    pub fn new(
        id: impl Into<ElementId>,
        period: Duration,
        build: impl FnOnce(f32) -> AnyElement + 'static,
    ) -> Self {
        Self { id: id.into(), period, build: Some(Box::new(build)) }
    }
}

impl IntoElement for Spin {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for Spin {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        window.with_element_state(global_id.unwrap(), |state: Option<Rc<Cell<bool>>>, window| {
            let pending = state.unwrap_or_default();
            let now = cx.background_executor().now();
            let epoch = *EPOCH.get_or_init(|| now);
            let fraction = spin_fraction(now.saturating_duration_since(epoch), self.period);
            let build = self.build.take().expect("request_layout called once");
            let mut child = build(fraction);

            // Timer-driven redraw, throttled; independent of reduce_motion.
            if !pending.get() {
                pending.set(true);
                let flag = pending.clone();
                let view = window.current_view();
                let interval = Duration::from_secs_f32(1.0 / SPIN_FPS);
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(interval).await;
                        flag.set(false);
                        cx.update(move |_, cx| cx.notify(view)).ok();
                    })
                    .detach();
            }
            let layout = child.request_layout(window, cx);
            ((layout, child), pending)
        })
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        child: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        child: &mut AnyElement,
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: Duration = Duration::from_millis(1000);

    #[test]
    fn zero_elapsed_is_zero() {
        assert_eq!(spin_fraction(Duration::ZERO, P), 0.);
    }

    #[test]
    fn half_period_is_half() {
        assert!((spin_fraction(Duration::from_millis(500), P) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn full_period_wraps_to_zero() {
        assert_eq!(spin_fraction(P, P), 0.);
        assert_eq!(spin_fraction(P * 3, P), 0.);
    }

    #[test]
    fn large_elapsed_keeps_precision() {
        let e = Duration::from_secs(10 * 86_400) + Duration::from_millis(250);
        assert!((spin_fraction(e, P) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn zero_period_is_zero_without_nan() {
        let f = spin_fraction(Duration::from_secs(5), Duration::ZERO);
        assert_eq!(f, 0.);
        assert!(f.is_finite());
    }

    #[test]
    fn always_below_one() {
        let f = spin_fraction(Duration::from_nanos(999_999_999), P);
        assert!((0. ..1.).contains(&f));
    }
}
