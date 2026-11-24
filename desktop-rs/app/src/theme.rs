//! v5's design tokens (assets/theme.json) as gpui-component light/dark themes. Setting `ui.theme`: system|light|dark.
use gpui_kit::component::theme::{Theme, ThemeMode, ThemeRegistry};
use gpui_kit::*;

pub fn init(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    registry.load_themes_from_str(include_str!("../assets/theme.json")).expect("valid theme.json");
    let pick = |name: &str| registry.themes().get(name).cloned().expect("theme in theme.json");
    let (light, dark) = (pick("CogNotez Light"), pick("CogNotez Dark"));
    let theme = Theme::global_mut(cx);
    theme.light_theme = light;
    theme.dark_theme = dark;
    theme.font_size = px(13.);
    theme.radius = px(7.);
}

pub fn apply(pref: &str, window: &mut Window, cx: &mut App) {
    let mode = match pref {
        "light" => ThemeMode::Light,
        "dark" => ThemeMode::Dark,
        _ => window.appearance().into(),
    };
    Theme::change(mode, Some(window), cx);
}

/// Serif for note text, like v5's Source Serif 4 → Georgia fallback.
// ponytail: system serif; bundle Source Serif 4 / Fraunces TTFs at packaging time (R5).
pub const READ_FONT: &str = if cfg!(target_os = "linux") { "Noto Serif" } else { "Georgia" };
