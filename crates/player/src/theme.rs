//! The look of the player: a deep dark theme (and a light one in the same language) with a
//! soft light in the colours of the cover behind everything, floating glass for what lies
//! above the page ([`crate::glass`]), rounded shapes, one vivid red-pink accent, and the Inter
//! typeface in real weights.

use std::sync::Arc;

use eframe::egui::epaint::text::{FontData, FontDefinitions, FontTweak, VariationCoords};
use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Stroke, TextStyle, Vec2, Visuals,
};

use crate::settings::Theme;

/// Inter (variable), the interface font. SIL Open Font License 1.1, see
/// `assets/fonts/Inter-LICENSE.txt`.
pub const INTER: &[u8] = include_bytes!("../../../assets/fonts/InterVariable.ttf");

/// The colours of one theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Behind everything (the main area).
    pub background: Color32,
    /// The sidebar and the queue panel.
    pub surface: Color32,
    /// Cards and groups of settings, and popups without glass.
    pub raised: Color32,
    /// One step above `raised`.
    pub raised2: Color32,
    /// Buttons, fields and tracks of sliders (translucent, so that they suit any ground).
    pub control: Color32,
    /// The thin light along the top of a button.
    pub glint: Color32,
    /// Under the pointer (translucent).
    pub hover: Color32,
    /// A selected row or sidebar item (translucent).
    pub selected: Color32,
    pub text: Color32,
    pub weak_text: Color32,
    /// Tertiary text (unplayable tracks, counts).
    pub faint_text: Color32,
    /// The accent as a fill (main button, slider fill, marks).
    pub accent: Color32,
    /// The accent as text on the background.
    pub accent_text: Color32,
    /// Text on the accent fill.
    pub on_accent: Color32,
    /// Hairlines.
    pub separator: Color32,
    pub placeholder: Color32,
    pub warning: Color32,
    /// Something that works (an extension that is online), as a mark or as text.
    pub positive: Color32,
    /// Shadows under cards and the player bar.
    pub shadow: Color32,
    /// The floating player where there is no glass.
    pub pill: Color32,
    /// The light behind the page when no cover gives a colour.
    pub glow: Color32,
}

impl Palette {
    pub const DARK: Self = Self {
        background: Color32::from_rgb(0x0a, 0x0a, 0x0c),
        surface: Color32::from_rgb(0x16, 0x16, 0x19),
        raised: Color32::from_rgb(0x1c, 0x1c, 0x1e),
        raised2: Color32::from_rgb(0x2c, 0x2c, 0x2e),
        control: Color32::from_rgba_premultiplied(27, 27, 29, 29),
        glint: Color32::from_rgba_premultiplied(30, 30, 30, 30),
        hover: Color32::from_rgba_premultiplied(15, 15, 15, 15),
        selected: Color32::from_rgba_premultiplied(26, 26, 26, 26),
        text: Color32::from_rgb(0xf5, 0xf5, 0xf7),
        weak_text: Color32::from_rgb(0xad, 0xad, 0xb5),
        faint_text: Color32::from_rgb(0x8e, 0x8e, 0x94),
        accent: Color32::from_rgb(0xdc, 0x1f, 0x3a),
        accent_text: Color32::from_rgb(0xff, 0x70, 0x82),
        on_accent: Color32::from_rgb(0xff, 0xff, 0xff),
        separator: Color32::from_rgba_premultiplied(24, 24, 24, 24),
        placeholder: Color32::from_rgb(0x1c, 0x1c, 0x1e),
        warning: Color32::from_rgb(0xff, 0xb3, 0x40),
        positive: Color32::from_rgb(0x30, 0xd1, 0x58),
        shadow: Color32::from_black_alpha(120),
        pill: Color32::from_rgb(0x1e, 0x1e, 0x21),
        glow: Color32::from_rgb(0x2a, 0x1c, 0x3c),
    };

    pub const LIGHT: Self = Self {
        background: Color32::from_rgb(0xff, 0xff, 0xff),
        surface: Color32::from_rgb(0xf2, 0xf2, 0xf7),
        raised: Color32::from_rgb(0xf2, 0xf2, 0xf7),
        raised2: Color32::from_rgb(0xe5, 0xe5, 0xea),
        control: Color32::from_black_alpha(15),
        glint: Color32::from_rgba_premultiplied(150, 150, 150, 150),
        hover: Color32::from_black_alpha(13),
        selected: Color32::from_black_alpha(20),
        text: Color32::from_rgb(0x1d, 0x1d, 0x1f),
        weak_text: Color32::from_rgb(0x4c, 0x4c, 0x52),
        faint_text: Color32::from_rgb(0x64, 0x64, 0x69),
        accent: Color32::from_rgb(0xd0, 0x21, 0x3a),
        accent_text: Color32::from_rgb(0xbe, 0x1a, 0x30),
        on_accent: Color32::from_rgb(0xff, 0xff, 0xff),
        separator: Color32::from_black_alpha(26),
        placeholder: Color32::from_rgb(0xe5, 0xe5, 0xea),
        warning: Color32::from_rgb(0x78, 0x3f, 0x00),
        positive: Color32::from_rgb(0x1a, 0x7f, 0x37),
        shadow: Color32::from_black_alpha(36),
        pill: Color32::from_rgb(0xf6, 0xf6, 0xf8),
        glow: Color32::from_rgb(0xd9, 0xd3, 0xf2),
    };

    pub fn of(theme: Theme) -> Self {
        match theme {
            Theme::Dark => Self::DARK,
            Theme::Light => Self::LIGHT,
        }
    }
}

/// Rounding of the floating panels (the sidebar, the queue) and of dialogs.
pub const PANEL_RADIUS: u8 = 22;
/// Rounding of album covers in grids and shelves, of groups of settings and of menus.
pub const CARD_RADIUS: u8 = 16;
/// Rounding of rows, of small covers' grounds and of what lies inside a card.
pub const ROW_RADIUS: u8 = 10;
/// Rounding of the small covers in rows and in the player.
pub const THUMB_RADIUS: u8 = 7;
/// How long a hover, a press or a switch takes to settle, in seconds.
pub const MOTION: f32 = 0.14;

/// A weight of the interface font.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    Regular,
    Medium,
    Semibold,
    Bold,
    /// Bold, with the optical size meant for large titles.
    Display,
}

impl Weight {
    fn family_name(self) -> &'static str {
        match self {
            Self::Regular => "inter-regular",
            Self::Medium => "inter-medium",
            Self::Semibold => "inter-semibold",
            Self::Bold => "inter-bold",
            Self::Display => "inter-display",
        }
    }
}

/// The interface font at a weight and size.
pub fn font(weight: Weight, size: f32) -> FontId {
    match weight {
        Weight::Regular => FontId::new(size, FontFamily::Proportional),
        other => FontId::new(size, FontFamily::Name(other.family_name().into())),
    }
}

/// The font definitions: Inter in five styles, each falling back on egui's own fonts (and,
/// through the system font provider, on the system's fonts for other scripts).
pub fn font_definitions() -> FontDefinitions {
    let mut definitions = FontDefinitions::default();
    let fallbacks: Vec<String> = definitions
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let styles = [
        (Weight::Regular, 400.0, 14.0),
        (Weight::Medium, 500.0, 14.0),
        (Weight::Semibold, 600.0, 14.0),
        (Weight::Bold, 700.0, 18.0),
        (Weight::Display, 700.0, 32.0),
    ];
    for (weight, wght, opsz) in styles {
        let name = weight.family_name().to_owned();
        let data = FontData::from_static(INTER).tweak(FontTweak {
            coords: VariationCoords::new([(b"wght", wght), (b"opsz", opsz)]),
            ..FontTweak::default()
        });
        definitions.font_data.insert(name.clone(), Arc::new(data));
        let family = match weight {
            Weight::Regular => FontFamily::Proportional,
            other => FontFamily::Name(other.family_name().into()),
        };
        let mut list = vec![name];
        list.extend(fallbacks.iter().cloned());
        definitions.families.insert(family, list);
    }
    definitions
}

fn visuals(theme: Theme) -> Visuals {
    let palette = Palette::of(theme);
    let mut visuals = match theme {
        Theme::Dark => Visuals::dark(),
        Theme::Light => Visuals::light(),
    };
    // The pointing hand over egui's own buttons (the project's widgets use
    // `widgets::hand_on_hover`); egui gives no hover to disabled ones, so they keep the arrow.
    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
    visuals.panel_fill = palette.background;
    visuals.window_fill = palette.raised;
    visuals.window_stroke = Stroke::new(1.0, palette.separator);
    visuals.window_corner_radius = CornerRadius::same(PANEL_RADIUS);
    visuals.menu_corner_radius = CornerRadius::same(CARD_RADIUS);
    visuals.window_shadow = egui::Shadow {
        offset: [0, 10],
        blur: 30,
        spread: 0,
        color: palette.shadow,
    };
    visuals.popup_shadow = visuals.window_shadow;
    visuals.extreme_bg_color = palette.raised;
    visuals.faint_bg_color = palette.surface;
    visuals.text_edit_bg_color = Some(palette.control);
    visuals.hyperlink_color = palette.accent_text;
    visuals.override_text_color = Some(palette.text);
    visuals.weak_text_color = Some(palette.weak_text);
    visuals.selection.bg_fill = palette.accent.gamma_multiply(0.45);
    visuals.selection.stroke = Stroke::new(1.0, palette.accent_text);
    visuals.warn_fg_color = palette.warning;
    visuals.slider_trailing_fill = true;

    // Half of the height of a button: capsules.
    let radius = CornerRadius::same(15);
    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.separator);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text);
    for (state, fill) in [
        (&mut widgets.inactive, palette.control),
        (&mut widgets.hovered, palette.control),
        (&mut widgets.active, palette.selected),
        (&mut widgets.open, palette.selected),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.corner_radius = radius;
        state.bg_stroke = Stroke::NONE;
        state.fg_stroke = Stroke::new(1.5, palette.text);
        state.expansion = 0.0;
    }
    widgets.hovered.bg_stroke = Stroke::new(1.0, palette.separator);
    widgets.active.bg_stroke = Stroke::new(1.0, palette.accent);
    visuals
}

/// Applies the fonts and both themes to the context and selects `theme`.
pub fn apply(ctx: &egui::Context, theme: Theme) {
    ctx.set_fonts(font_definitions());
    ctx.set_visuals_of(egui::Theme::Dark, visuals(Theme::Dark));
    ctx.set_visuals_of(egui::Theme::Light, visuals(Theme::Light));
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, font(Weight::Regular, 12.5)),
            (TextStyle::Body, font(Weight::Regular, 14.5)),
            (TextStyle::Button, font(Weight::Medium, 14.5)),
            (TextStyle::Heading, font(Weight::Display, 34.0)),
            (
                TextStyle::Monospace,
                FontId::new(13.0, FontFamily::Monospace),
            ),
        ]
        .into();
        style.spacing.item_spacing = Vec2::new(10.0, 8.0);
        style.spacing.button_padding = Vec2::new(14.0, 7.0);
        style.spacing.interact_size.y = 30.0;
        style.spacing.window_margin = Margin::same(20);
        style.spacing.slider_rail_height = 3.0;
        style.spacing.scroll = scroll_style();
        style.interaction.selectable_labels = false;
    });
    ctx.set_theme(match theme {
        Theme::Dark => egui::Theme::Dark,
        Theme::Light => egui::Theme::Light,
    });
}

/// How far the scroll bars sit from the edge of their area (the page area, or the queue
/// panel), in points.
pub const SCROLL_BAR_EDGE: f32 = 4.0;
/// Width of a scroll bar under the pointer; at rest it is thinner ([`SCROLL_BAR_REST`]).
pub const SCROLL_BAR_WIDTH: f32 = 6.0;
/// Width of a scroll bar at rest.
pub const SCROLL_BAR_REST: f32 = 2.0;

/// The scroll bars: a thin rounded handle floating over the content (it takes no room), with
/// no track behind it, near the edge of its area. It appears faintly while the pointer is over
/// the scroll area or the content scrolls, grows and brightens a little under the pointer, and
/// fades away otherwise. Its colour is the text colour at a low opacity, quieter than egui's.
fn scroll_style() -> egui::style::ScrollStyle {
    egui::style::ScrollStyle {
        floating: true,
        bar_width: SCROLL_BAR_WIDTH,
        floating_width: SCROLL_BAR_REST,
        floating_allocated_width: 0.0,
        handle_min_length: 24.0,
        bar_inner_margin: 0.0,
        bar_outer_margin: SCROLL_BAR_EDGE,
        foreground_color: true,
        dormant_background_opacity: 0.0,
        active_background_opacity: 0.0,
        interact_background_opacity: 0.0,
        dormant_handle_opacity: 0.0,
        active_handle_opacity: 0.3,
        interact_handle_opacity: 0.55,
        // A page fades under the bar at the top by itself; the rest scrolls on glass, which has
        // no one colour to fade into.
        fade: egui::style::ScrollFadeStyle {
            strength: 0.0,
            ..Default::default()
        },
        ..egui::style::ScrollStyle::floating()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Relative luminance of a colour (WCAG).
    fn luminance(colour: Color32) -> f64 {
        let channel = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.039_28 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(colour.r()) + 0.7152 * channel(colour.g()) + 0.0722 * channel(colour.b())
    }

    pub(crate) fn contrast(a: Color32, b: Color32) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn text_is_readable_in_both_themes() {
        for palette in [Palette::DARK, Palette::LIGHT] {
            let grounds = [palette.background, palette.surface, palette.raised];
            for ground in grounds {
                assert!(contrast(palette.text, ground) >= 7.0, "{palette:?}");
                assert!(contrast(palette.weak_text, ground) >= 4.5, "{palette:?}");
                assert!(contrast(palette.faint_text, ground) >= 4.5, "{palette:?}");
                assert!(contrast(palette.accent_text, ground) >= 4.5, "{palette:?}");
                assert!(contrast(palette.warning, ground) >= 4.5, "{palette:?}");
                assert!(contrast(palette.positive, ground) >= 4.5, "{palette:?}");
            }
            assert!(
                contrast(palette.text, palette.raised2) >= 7.0,
                "{palette:?}"
            );
            assert!(
                contrast(palette.accent_text, palette.raised2) >= 4.5,
                "{palette:?}"
            );
            assert!(
                contrast(palette.on_accent, palette.accent) >= 4.5,
                "{palette:?}"
            );
            // The accent as a mark (slider fill, playing glyph) stands out from the ground.
            assert!(
                contrast(palette.accent, palette.background) >= 3.0,
                "{palette:?}"
            );
            // The sidebar icons are accent marks on the floating panel.
            assert!(
                contrast(palette.accent_text, palette.surface) >= 3.0,
                "{palette:?}"
            );
        }
    }

    #[test]
    fn the_player_without_glass_is_readable() {
        for palette in [Palette::DARK, Palette::LIGHT] {
            // The playing track's text sits on the player itself.
            let ground = palette.pill;
            assert!(contrast(palette.text, ground) >= 7.0, "{palette:?}");
            assert!(contrast(palette.weak_text, ground) >= 4.5, "{palette:?}");
            assert!(contrast(palette.warning, ground) >= 4.5, "{palette:?}");
            // The mode switches (shuffle, repeat, queue) are accent glyphs on it.
            assert!(contrast(palette.accent_text, ground) >= 3.0, "{palette:?}");
            // The position line on the player: the part not yet played shows, the part played
            // stands out; the square of a missing cover shows too.
            let rail = fill_over(palette.text.gamma_multiply(0.14), ground);
            let played = fill_over(palette.text.gamma_multiply(0.62), ground);
            assert!(contrast(rail, ground) >= 1.25, "{palette:?}");
            assert!(contrast(played, ground) >= 3.0, "{palette:?}");
            assert!(contrast(palette.raised2, ground) >= 1.05, "{palette:?}");
        }
    }

    #[test]
    fn buttons_are_readable() {
        for palette in [Palette::DARK, Palette::LIGHT] {
            for ground in [palette.background, palette.surface, palette.raised] {
                let button = fill_over(palette.control, ground);
                assert!(contrast(palette.text, button) >= 7.0, "{palette:?}");
                assert!(contrast(palette.accent_text, button) >= 4.5, "{palette:?}");
                assert!(contrast(palette.weak_text, button) >= 4.5, "{palette:?}");
            }
        }
    }

    /// A translucent (premultiplied) fill painted over an opaque ground.
    fn fill_over(fill: Color32, ground: Color32) -> Color32 {
        let keep = 1.0 - f32::from(fill.a()) / 255.0;
        let mix = |a: u8, b: u8| (f32::from(a) + f32::from(b) * keep).round().min(255.0) as u8;
        Color32::from_rgb(
            mix(fill.r(), ground.r()),
            mix(fill.g(), ground.g()),
            mix(fill.b(), ground.b()),
        )
    }

    #[test]
    fn hovered_and_selected_rows_are_readable() {
        for palette in [Palette::DARK, Palette::LIGHT] {
            // Titles on any row of any surface, menus (`raised`) included.
            for ground in [palette.background, palette.surface, palette.raised] {
                for fill in [palette.hover, palette.selected] {
                    let shown = fill_over(fill, ground);
                    assert!(contrast(palette.text, shown) >= 7.0, "{palette:?}");
                }
            }
            // Grey details: track rows on the page, queue rows on the floating panel.
            for (fill, ground) in [
                (palette.selected, palette.background),
                (palette.hover, palette.background),
                (palette.hover, palette.surface),
            ] {
                let shown = fill_over(fill, ground);
                assert!(contrast(palette.weak_text, shown) >= 4.5, "{palette:?}");
            }
        }
    }
}
