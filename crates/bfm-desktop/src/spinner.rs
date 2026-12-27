//! A loading spinner that does not redraw the window.
//!
//! The kit's spinner animates by rendering the view that holds it again on
//! every frame, which here is the whole window, for as long as a scan, import
//! or backup runs. This one is painted once; GPUI then turns it in the scene
//! it already has.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::{
    Easing, Hsla, IntoElement, Pixels, Styled as _, TimedTransformation, Transformation, svg,
};

const TURN: Duration = Duration::from_millis(800);

pub fn spinner(size: Pixels, color: Hsla) -> impl IntoElement {
    svg()
        .path(IconName::Loader.path())
        .size(size)
        .flex_shrink_0()
        .text_color(color)
        .with_timed_transformation(
            TimedTransformation::rotation(TURN, Transformation::default())
                .with_easing(Easing::EaseInOut),
        )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui_kit::component::Sizable as _;
    use gpui_kit::component::spinner::Spinner;
    use gpui_kit::{
        AnyElement, AssetSource as _, Context, ParentElement as _, Render, TestAppContext, Window,
        div, px, red,
    };

    use super::*;

    struct Host {
        renders: Rc<Cell<usize>>,
        spinner: fn() -> AnyElement,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            div().child((self.spinner)())
        }
    }

    #[test]
    fn the_icon_is_bundled() {
        let icon = crate::assets::AppAssets.load(&IconName::Loader.path());
        assert!(icon.unwrap().is_some());
    }

    /// How often a view holding `spinner` renders again over ten frames.
    fn renders_over_ten_frames(spinner: fn() -> AnyElement, cx: &mut TestAppContext) -> usize {
        let renders = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let renders = renders.clone();
            move |_, _| Host { renders, spinner }
        });
        cx.run_until_parked();
        let first = renders.get();
        assert!(first > 0);
        for _ in 0..10 {
            cx.executor().advance_clock(Duration::from_millis(16));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        }
        renders.get() - first
    }

    #[gpui_kit::test]
    fn spinning_does_not_render_the_view_again(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let ours = renders_over_ten_frames(|| spinner(px(12.), red()).into_any_element(), cx);
        assert_eq!(ours, 0);
        // The same measure does see the kit's spinner.
        let kit = renders_over_ten_frames(|| Spinner::new().xsmall().into_any_element(), cx);
        assert_eq!(kit, 10);
    }
}
