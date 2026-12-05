use crate::theme_tokens::{self, ArcColors};
use gpui_kit::*;

#[derive(Clone, Copy)]
pub struct Palette {
    pub background: Hsla,
    pub sidebar: Hsla,
    pub foreground: Hsla,
    pub muted: Hsla,
    pub border: Hsla,
    pub accent: Hsla,
    pub selected: Hsla,
    pub danger: Hsla,
}

impl Palette {
    fn from_tokens(tokens: &ArcColors) -> Self {
        Self {
            background: gpui_kit::rgba(tokens.background).into(),
            sidebar: gpui_kit::rgba(tokens.surface_muted).into(),
            foreground: gpui_kit::rgba(tokens.foreground).into(),
            muted: gpui_kit::rgba(tokens.text_secondary).into(),
            border: gpui_kit::rgba(tokens.border).into(),
            accent: gpui_kit::rgba(tokens.accent).into(),
            selected: gpui_kit::rgba(tokens.accent_subtle).into(),
            danger: gpui_kit::rgba(tokens.danger).into(),
        }
    }

    pub fn light() -> Self {
        Self::from_tokens(&theme_tokens::LIGHT)
    }

    pub fn dark() -> Self {
        Self::from_tokens(&theme_tokens::DARK)
    }
}

pub fn apply(dark: bool, window: &mut Window, cx: &mut App) {
    use gpui_kit::component::{Theme, ThemeMode};
    Theme::change(
        if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        Some(window),
        cx,
    );
    let palette = if dark {
        Palette::dark()
    } else {
        Palette::light()
    };
    Theme::update(cx, |theme| {
        theme.colors.background = palette.background;
        theme.colors.foreground = palette.foreground;
        theme.colors.border = palette.border;
        theme.colors.primary = palette.foreground;
        theme.colors.primary_hover = palette.foreground;
        theme.colors.primary_active = palette.foreground;
        theme.colors.primary_foreground = palette.background;
        theme.colors.button_primary = palette.foreground;
        theme.colors.button_primary_hover = palette.foreground;
        theme.colors.button_primary_active = palette.foreground;
        theme.colors.button_primary_foreground = palette.background;
        theme.colors.ring = palette.accent;
        theme.colors.accent = palette.selected;
        theme.colors.accent_foreground = palette.foreground;
        theme.radius = px(theme_tokens::RADIUS_CONTROL);
    });
}

#[cfg(test)]
mod tests {
    use super::Palette;
    use crate::theme_tokens::{self, ArcColors};

    fn assert_palette_matches(palette: Palette, tokens: &ArcColors) {
        assert_eq!(palette.background, gpui_kit::rgba(tokens.background).into());
        assert_eq!(palette.sidebar, gpui_kit::rgba(tokens.surface_muted).into());
        assert_eq!(palette.foreground, gpui_kit::rgba(tokens.foreground).into());
        assert_eq!(palette.muted, gpui_kit::rgba(tokens.text_secondary).into());
        assert_eq!(palette.border, gpui_kit::rgba(tokens.border).into());
        assert_eq!(palette.accent, gpui_kit::rgba(tokens.accent).into());
        assert_eq!(
            palette.selected,
            gpui_kit::rgba(tokens.accent_subtle).into()
        );
        assert_eq!(palette.danger, gpui_kit::rgba(tokens.danger).into());
    }

    #[test]
    fn palettes_derive_from_generated_arc_tokens() {
        assert_palette_matches(Palette::light(), &theme_tokens::LIGHT);
        assert_palette_matches(Palette::dark(), &theme_tokens::DARK);
    }
}
