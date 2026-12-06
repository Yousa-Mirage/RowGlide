//! Interface zoom: scales every window by changing GPUI Kit's base font size.
//!
//! GPUI Kit's root element sets each window's rem size from `Theme::font_size`, and
//! its controls and Rowglide's fixed layout sizes are expressed in rems, so changing
//! the base font size scales text, controls and layout together. Sizes the user
//! dragged (panel widths, column widths, the SQL editor height) are kept in pixels and
//! rescaled by the workspace when the level changes. The level is an application
//! global, persisted through the injected preference store.

use gpui_kit::component::{Size, Theme};
use gpui_kit::*;
use rowglide_core::Setting;

/// Selectable zoom levels in percent, from smallest to largest; 100 is actual size.
pub(crate) const LEVELS: [u16; 11] = [50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200];

/// Actual size in percent, used when no valid level is saved.
pub(crate) const ACTUAL: u16 = 100;

/// Common levels the View menu lists for direct selection, a subset of [`LEVELS`].
pub(crate) const PRESETS: [u16; 8] = [75, 90, 100, 110, 125, 150, 175, 200];

/// GPUI Kit's default interface font size at 100 %.
const BASE_FONT: f32 = 16.;

/// GPUI Kit's default monospace font size at 100 %.
const BASE_MONO: f32 = 13.;

/// Enlarge the interface to the next zoom level.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct ZoomIn;

/// Shrink the interface to the previous zoom level.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct ZoomOut;

/// Return the interface to actual size (100 %).
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct ResetZoom;

/// Switch the interface to one level in percent, as listed by the View menu.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct SetZoom(
    /// Requested level; values outside [`LEVELS`] snap to the nearest one.
    pub(crate) u16,
);

/// Application-global zoom level shared by the theme, menus and workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Zoom {
    /// Current level in percent; always one of [`LEVELS`].
    pub(crate) percent: u16,
}

impl Global for Zoom {}

/// Load the saved level, register the zoom commands (including [`SetZoom`] for the
/// View menu's preset levels) and their shortcuts.
///
/// Cmd on macOS and Ctrl elsewhere, with `=` or `+` to zoom in, `-` to zoom out and
/// `0` for actual size. The bindings have no key context, so they work while text
/// inputs or the SQL editor have focus. Call before the first window opens so its
/// first frame uses the saved level.
pub(crate) fn init(cx: &mut App) {
    let percent = crate::preferences::get(cx)
        .read(Setting::Zoom)
        .and_then(|value| value.trim().parse::<u16>().ok())
        .map_or(ACTUAL, nearest);
    cx.set_global(Zoom { percent });
    cx.on_action(|_: &ZoomIn, cx| set(step(percent_of(cx), true), cx));
    cx.on_action(|_: &ZoomOut, cx| set(step(percent_of(cx), false), cx));
    cx.on_action(|_: &ResetZoom, cx| set(ACTUAL, cx));
    cx.on_action(|action: &SetZoom, cx| set(action.0, cx));
    let keys: [&'static str; 4] = if cfg!(target_os = "macos") {
        ["cmd-=", "cmd-+", "cmd--", "cmd-0"]
    } else {
        ["ctrl-=", "ctrl-+", "ctrl--", "ctrl-0"]
    };
    cx.bind_keys([
        KeyBinding::new(keys[0], ZoomIn, None),
        KeyBinding::new(keys[1], ZoomIn, None),
        KeyBinding::new(keys[2], ZoomOut, None),
        KeyBinding::new(keys[3], ResetZoom, None),
    ]);
}

/// Current level in percent, or actual size in headless sessions without [`init`].
pub(crate) fn percent_of(cx: &App) -> u16 {
    cx.try_global::<Zoom>().map_or(ACTUAL, |zoom| zoom.percent)
}

/// Current zoom as a multiplier, where 1.0 is actual size.
pub(crate) fn factor(cx: &App) -> f32 {
    f32::from(percent_of(cx)) / 100.
}

/// Scale a size designed at 100 % to the current zoom, for APIs that need pixels.
pub(crate) fn scale(cx: &App, pixels: f32) -> Pixels {
    px(pixels * factor(cx))
}

/// Table size for the current zoom.
///
/// GPUI Kit's preset table sizes use fixed pixel row heights and paddings, so other
/// levels use a custom row height scaled from the small preset's 30 px. Custom sizes
/// set no text size, so callers wrap the table in a `text_sm` container and give each
/// column [`table_cell_padding`].
pub(crate) fn table_size(cx: &App) -> Size {
    if percent_of(cx) == ACTUAL {
        Size::Small
    } else {
        Size::Size(scale(cx, 30.))
    }
}

/// Cell padding of GPUI Kit's small table preset (3 px vertical, 6 px horizontal),
/// scaled to the current zoom.
pub(crate) fn table_cell_padding(cx: &App) -> Edges<Pixels> {
    let (vertical, horizontal) = (scale(cx, 3.), scale(cx, 6.));
    Edges {
        top: vertical,
        bottom: vertical,
        left: horizontal,
        right: horizontal,
    }
}

/// Write the current level into GPUI Kit's theme font sizes.
///
/// Theme loading resets the font sizes, so the theme module calls this after every
/// light/dark change. `Theme::update` refreshes every window.
pub(crate) fn apply(cx: &mut App) {
    let factor = factor(cx);
    Theme::update(cx, |theme| {
        theme.font_size = px(BASE_FONT * factor);
        theme.mono_font_size = px(BASE_MONO * factor);
    });
}

/// Switch to `percent`, apply it to every window and persist it.
///
/// Levels outside [`LEVELS`] snap to the nearest one. Unchanged levels do nothing.
/// Persistence failures are logged and leave the new level in effect for this run.
pub(crate) fn set(percent: u16, cx: &mut App) {
    let percent = nearest(percent);
    if percent == percent_of(cx) {
        return;
    }
    cx.set_global(Zoom { percent });
    apply(cx);
    if let Err(error) = crate::preferences::get(cx).write(Setting::Zoom, &percent.to_string()) {
        eprintln!("failed to persist zoom level: {error}");
    }
}

/// The next larger (`larger`) or smaller level after `percent`, staying at the ends.
pub(crate) fn step(percent: u16, larger: bool) -> u16 {
    let next = if larger {
        LEVELS.iter().copied().find(|level| *level > percent)
    } else {
        LEVELS.iter().rev().copied().find(|level| *level < percent)
    };
    next.unwrap_or_else(|| nearest(percent))
}

/// The level in [`LEVELS`] closest to `percent`, preferring the smaller one on ties.
pub(crate) fn nearest(percent: u16) -> u16 {
    LEVELS
        .iter()
        .copied()
        .min_by_key(|level| level.abs_diff(percent))
        .unwrap_or(ACTUAL)
}

/// Largest rem size at which GPUI Kit's fixed-height tab bars still fit their labels
/// (the 125 % level); used with [`limit_rems`].
pub(crate) const TAB_REM_LIMIT: Pixels = px(20.);

/// Lays out and paints a child with the rem size limited to `max`.
///
/// For GPUI Kit controls whose heights are fixed pixels but whose text uses rems, such
/// as Folder Tabs: below the limit the child zooms with the rest of the interface,
/// above it the text stays at the largest size that fits the fixed height.
pub(crate) struct RemLimit {
    /// Largest rem size the child is drawn with.
    max: Pixels,
    /// The wrapped content, drawn in the same bounds as this element.
    child: AnyElement,
}

/// Wrap `child` so it is never drawn with a rem size above `max`.
pub(crate) fn limit_rems(max: Pixels, child: impl IntoElement) -> RemLimit {
    RemLimit {
        max,
        child: child.into_any_element(),
    }
}

impl RemLimit {
    /// The rem size for this frame: the window's current size, capped at `max`.
    fn rem_size(&self, window: &Window) -> Pixels {
        window.rem_size().min(self.max)
    }
}

impl Element for RemLimit {
    type RequestLayoutState = ();
    type PrepaintState = ();

    /// No identity of its own; the child keeps its element IDs and accessibility nodes.
    fn id(&self) -> Option<ElementId> {
        None
    }

    /// No inspector source location; the child reports its own.
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    /// Lay out the child under the capped rem size and use its layout as this one.
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let rem_size = self.rem_size(window);
        let layout = window.with_rem_size(Some(rem_size), |window| {
            self.child.request_layout(window, cx)
        });
        (layout, ())
    }

    /// Prepaint the child under the same capped rem size.
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let rem_size = self.rem_size(window);
        window.with_rem_size(Some(rem_size), |window| {
            self.child.prepaint(window, cx);
        });
    }

    /// Paint the child under the same capped rem size.
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let rem_size = self.rem_size(window);
        window.with_rem_size(Some(rem_size), |window| self.child.paint(window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::{ACTUAL, LEVELS, PRESETS, nearest, step};

    /// Steps walk the level list in both directions and stop at its ends; values
    /// between levels move to the next level in the requested direction.
    #[test]
    fn steps_follow_levels_and_clamp() {
        assert_eq!(step(100, true), 110);
        assert_eq!(step(100, false), 90);
        assert_eq!(step(200, true), 200);
        assert_eq!(step(50, false), 50);
        assert_eq!(step(105, true), 110);
        assert_eq!(step(105, false), 100);
        let mut level = LEVELS[0];
        for expected in LEVELS.iter().skip(1) {
            level = step(level, true);
            assert_eq!(level, *expected);
        }
    }

    /// Saved or requested values snap to the closest supported level.
    #[test]
    fn nearest_level_snaps_saved_values() {
        assert_eq!(nearest(100), ACTUAL);
        assert_eq!(nearest(0), 50);
        assert_eq!(nearest(999), 200);
        assert_eq!(nearest(112), 110);
        assert_eq!(nearest(118), 125);
    }

    /// Every preset the View menu lists is a supported level, so choosing it is exact.
    #[test]
    fn presets_are_levels() {
        assert!(PRESETS.iter().all(|preset| LEVELS.contains(preset)));
        assert!(PRESETS.contains(&ACTUAL));
        assert!(PRESETS.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
