//! RevDelta's own light and dark themes, in `assets/theme.json`.
//!
//! Only the interface colors are ours: syntax colors come from the kit's
//! default themes, with the editor's own background, gutter and active line
//! moved onto ours so code sits on the same surface as everything else.

use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeConfig, ThemeRegistry, ThemeSet};
use gpui_kit::{App, Hsla, rgb, rgba};

const THEMES: &str = include_str!("../../assets/theme.json");

/// Makes RevDelta's themes the ones the app switches between with the
/// system appearance. Call before the first `Theme::sync_system_appearance`.
pub fn init(cx: &mut App) {
    let Ok(set) = serde_json::from_str::<ThemeSet>(THEMES) else {
        debug_assert!(false, "assets/theme.json does not parse");
        return;
    };
    let registry = ThemeRegistry::global(cx);
    let (default_light, default_dark) = (
        registry.default_light_theme().clone(),
        registry.default_dark_theme().clone(),
    );
    let mut light = None;
    let mut dark = None;
    for mut config in set.themes {
        let is_dark = config.mode.is_dark();
        let fallback = if is_dark {
            &default_dark
        } else {
            &default_light
        };
        config.highlight = editor_colors(fallback, is_dark);
        let config = Rc::new(config);
        if is_dark {
            dark = Some(config);
        } else {
            light = Some(config);
        }
    }
    let theme = Theme::global_mut(cx);
    if let Some(light) = light {
        theme.light_theme = light;
    }
    if let Some(dark) = dark {
        theme.dark_theme = dark;
    }
}

/// The kit's syntax colors for `mode`, on RevDelta's editor surface.
fn editor_colors(
    fallback: &ThemeConfig,
    is_dark: bool,
) -> Option<gpui_kit::component::highlighter::HighlightThemeStyle> {
    let mut style = fallback.highlight.clone()?;
    let color = |value: u32| -> Hsla { rgb(value).into() };
    let (background, active_line, line_number, active_number) = if is_dark {
        (
            color(0x15171c),
            color(0x1c1f25),
            color(0x5a606c),
            color(0xc9ced6),
        )
    } else {
        (
            color(0xffffff),
            rgba(0x2f6fed0d).into(),
            color(0xa3a9b4),
            color(0x3b414c),
        )
    };
    style.editor_background = Some(background);
    style.editor_gutter_background = Some(background);
    style.editor_active_line = Some(active_line);
    style.editor_line_number = Some(line_number);
    style.editor_active_line_number = Some(active_number);
    Some(style)
}
