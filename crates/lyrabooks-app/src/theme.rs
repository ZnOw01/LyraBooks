//! OKLCH Light/Dark/System visual design system for LyraBooks (`SPEC.md` §6.1).

use lyrabooks_core::ThemeMode;
use rune::theme::srgb_decode;
use rune::{Color, Shadow, oklch, oklcha};
use rune_kit::{Kit, StateColors};

/// Construct a linear sRGB [`Color`] from 8-bit sRGB channels.
#[must_use]
pub fn srgb8(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: srgb_decode(f32::from(r) / 255.0),
        g: srgb_decode(f32::from(g) / 255.0),
        b: srgb_decode(f32::from(b) / 255.0),
        a: 1.0,
    }
}

/// LyraBooks OKLCH palette tokens extending `rune_kit::Kit`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct LyraBooksTheme {
    pub dark: bool,
    pub brand_50: Color,
    pub brand_100: Color,
    pub brand_200: Color,
    pub brand_500: Color,
    pub brand_600: Color,
    pub brand_700: Color,
    pub surface_base: Color,
    pub surface_elevated: Color,
    pub surface_card: Color,
    pub surface_input: Color,
    pub surface_hover: Color,
    pub surface_active: Color,
    pub border_subtle: Color,
    pub border_default: Color,
    pub text_primary: Color,
    pub text_muted: Color,
    pub text_faint: Color,
    pub success: StateColors,
    pub warning: StateColors,
    pub danger: StateColors,
    pub info: StateColors,
}

impl LyraBooksTheme {
    #[must_use]
    pub fn resolve(mode: ThemeMode, system_dark: bool) -> (Self, Kit) {
        let dark = match mode {
            ThemeMode::System => system_dark,
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
        };
        let theme = Self::new(dark);
        let kit = theme.build_kit();
        (theme, kit)
    }

    #[must_use]
    pub fn new(dark: bool) -> Self {
        let brand_50 = if dark {
            oklcha(0.24, 0.06, 20.0, 0.45)
        } else {
            oklch(0.97, 0.02, 20.0)
        };
        let brand_100 = if dark {
            oklcha(0.29, 0.08, 20.0, 0.60)
        } else {
            oklch(0.95, 0.03, 20.0)
        };
        let brand_200 = if dark {
            oklch(0.42, 0.12, 20.0)
        } else {
            oklch(0.91, 0.05, 20.0)
        };
        let brand_500 = oklch(0.68, 0.18, 20.0);
        let brand_600 = oklch(0.58, 0.20, 20.0);
        let brand_700 = oklch(0.48, 0.18, 20.0);

        let success = if dark {
            StateColors {
                bg: oklcha(0.26, 0.07, 150.0, 0.85),
                fg: oklch(0.76, 0.18, 150.0),
                border: oklch(0.40, 0.12, 150.0),
                icon: oklch(0.70, 0.20, 150.0),
            }
        } else {
            StateColors {
                bg: oklch(0.96, 0.03, 150.0),
                fg: oklch(0.40, 0.17, 150.0),
                border: oklch(0.84, 0.09, 150.0),
                icon: oklch(0.55, 0.20, 150.0),
            }
        };

        let warning = if dark {
            StateColors {
                bg: oklcha(0.28, 0.07, 80.0, 0.85),
                fg: oklch(0.80, 0.17, 80.0),
                border: oklch(0.45, 0.12, 80.0),
                icon: oklch(0.72, 0.20, 80.0),
            }
        } else {
            StateColors {
                bg: oklch(0.97, 0.04, 80.0),
                fg: oklch(0.44, 0.16, 75.0),
                border: oklch(0.86, 0.10, 80.0),
                icon: oklch(0.62, 0.20, 80.0),
            }
        };

        let danger = if dark {
            StateColors {
                bg: oklcha(0.26, 0.09, 358.0, 0.85),
                fg: oklch(0.76, 0.20, 358.0),
                border: oklch(0.45, 0.15, 358.0),
                icon: oklch(0.68, 0.22, 358.0),
            }
        } else {
            StateColors {
                bg: oklch(0.96, 0.03, 358.0),
                fg: oklch(0.45, 0.22, 358.0),
                border: oklch(0.85, 0.10, 358.0),
                icon: oklch(0.54, 0.24, 358.0),
            }
        };

        let info = if dark {
            StateColors {
                bg: oklcha(0.26, 0.07, 250.0, 0.85),
                fg: oklch(0.78, 0.15, 250.0),
                border: oklch(0.42, 0.11, 250.0),
                icon: oklch(0.68, 0.16, 250.0),
            }
        } else {
            StateColors {
                bg: oklch(0.96, 0.03, 250.0),
                fg: oklch(0.44, 0.15, 250.0),
                border: oklch(0.86, 0.08, 250.0),
                icon: oklch(0.58, 0.16, 250.0),
            }
        };

        if dark {
            Self {
                dark: true,
                brand_50,
                brand_100,
                brand_200,
                brand_500,
                brand_600,
                brand_700,
                surface_base: oklch(0.17, 0.015, 75.0),
                surface_elevated: oklch(0.21, 0.018, 75.0),
                surface_card: oklch(0.24, 0.02, 75.0),
                surface_input: oklch(0.27, 0.02, 75.0),
                surface_hover: oklch(0.29, 0.02, 75.0),
                surface_active: oklch(0.34, 0.022, 75.0),
                border_subtle: oklch(0.30, 0.02, 75.0),
                border_default: oklch(0.38, 0.025, 260.0),
                text_primary: oklch(0.95, 0.005, 75.0),
                text_muted: oklch(0.75, 0.03, 260.0),
                text_faint: oklch(0.63, 0.04, 260.0),
                success,
                warning,
                danger,
                info,
            }
        } else {
            Self {
                dark: false,
                brand_50,
                brand_100,
                brand_200,
                brand_500,
                brand_600,
                brand_700,
                surface_base: oklch(0.985, 0.006, 75.0),
                surface_elevated: srgb8(255, 253, 253),
                surface_card: Color::WHITE,
                surface_input: oklch(0.97, 0.008, 75.0),
                surface_hover: oklch(0.955, 0.01, 75.0),
                surface_active: oklch(0.92, 0.01, 75.0),
                border_subtle: oklch(0.92, 0.01, 75.0),
                border_default: oklch(0.85, 0.04, 260.0),
                text_primary: oklch(0.20, 0.03, 260.0),
                // #5f6672 meets WCAG AA 4.56:1 on neutral-200
                text_muted: srgb8(95, 102, 114),
                text_faint: oklch(0.55, 0.05, 260.0),
                success,
                warning,
                danger,
                info,
            }
        }
    }

    #[must_use]
    pub fn build_kit(&self) -> Kit {
        let mut k = Kit::neutral(self.dark);

        k.c.page = self.surface_base;
        k.c.bg_deep = self.surface_base;
        k.c.bg_base = self.surface_card;
        k.c.layer_01 = self.surface_elevated;
        k.c.layer_02 = self.surface_input;
        k.c.layer_03 = self.surface_active;
        k.c.layer_04 = self.border_default;

        k.c.bg_button_neutral = self.surface_elevated;
        k.c.bg_accent = self.brand_500;
        k.c.bg_contrast = self.brand_600;
        k.c.bg_icon_button_contrast = self.brand_600;
        k.c.submit_fg = Color::WHITE;
        k.c.submit_icon = Color::WHITE;
        k.c.text_contrast = Color::WHITE;
        k.c.icon_contrast = Color::WHITE;
        k.c.text_accent = if self.dark {
            self.brand_500
        } else {
            self.brand_700
        };
        k.c.icon_accent = self.brand_500;

        k.c.text_base = self.text_primary;
        k.c.std_text = self.text_primary;
        k.c.text_strong = self.text_primary;
        k.c.text_muted = self.text_muted;
        k.c.text_weak = self.text_muted;
        k.c.text_faint = self.text_faint;

        k.c.icon_base = self.text_primary;
        k.c.icon_muted = self.text_muted;
        k.c.icon_faint = self.text_faint;
        k.c.std_icon = self.text_muted;
        k.c.std_icon_strong = self.brand_600;

        k.c.border_muted = self.border_subtle;
        k.c.border_base = self.border_subtle;
        k.c.border_weak = self.border_default;
        k.c.border_strong = self.border_default;
        k.c.border_hover = self.brand_500;
        k.c.border_active = self.brand_600;
        k.c.border_focus = self.brand_500;
        k.c.std_border = self.border_default;

        k.c.hover = if self.dark {
            Color::WHITE.alpha(0.06)
        } else {
            Color::BLACK.alpha(0.04)
        };
        k.c.pressed = if self.dark {
            Color::WHITE.alpha(0.11)
        } else {
            Color::BLACK.alpha(0.08)
        };

        k.c.surface_base = self.surface_input;
        k.c.surface_weak = self.surface_input;
        k.c.surface_hover = self.surface_hover;
        k.c.surface_raised = self.surface_card;
        k.c.surface_raised_base = self.surface_card;
        k.c.surface_raised_hover = self.surface_hover;

        k.c.success = self.success;
        k.c.warning = self.warning;
        k.c.danger = self.danger;
        k.c.info = self.info;

        let ring_color = self.border_subtle;
        let shadow_color = if self.dark {
            Color::BLACK.alpha(0.40)
        } else {
            Color::BLACK.alpha(0.06)
        };
        k.elevation.raised = vec![
            Shadow {
                y: 1.0,
                blur: 3.0,
                color: shadow_color,
                ..Shadow::default()
            },
            Shadow {
                spread: 1.0,
                color: ring_color,
                ..Shadow::default()
            },
        ];
        k.elevation = k.elevation.clone().with_input(vec![Shadow {
            spread: 1.0,
            color: self.border_default,
            ..Shadow::default()
        }]);
        k.radius.sm = 4.0;
        k.radius.md = 6.0;
        k.radius.lg = 8.0;
        k.radius.xl = 12.0;

        k.segments_fit_labels = true;
        k
    }
}
