//! Top header bar (`key("app-header")`).

use lyrabooks_core::ThemeMode;
use lyrabooks_i18n::Language;
use rune::{Color, El, el, row, spacer, text};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit,
};

use crate::icons;
use crate::state::AppState;
use crate::theme::LyraBooksTheme;

pub fn view(s: &AppState, theme: &LyraBooksTheme, kit: &Kit) -> El {
    let status_dot_color = if s.auth_status.valid {
        theme.success.icon
    } else if s.auth_loading {
        theme.warning.icon
    } else {
        theme.danger.icon
    };

    let brand_badge = el()
        .key("brand-badge")
        .size(34.0, 34.0)
        .radius(kit.radius.lg)
        .fill(theme.brand_600)
        .center()
        .child(
            text("L")
                .font(rune::TextStyle {
                    size: 16.0,
                    weight: 700.0,
                    line_height: 18.0,
                    ..kit.ty.ui_medium
                })
                .color(Color::WHITE)
                .a11y_hidden(),
        )
        .child(
            el().key("header-status-dot")
                .size(9.0, 9.0)
                .radius(5.0)
                .fill(status_dot_color)
                .border(1.5, theme.surface_elevated)
                .pin(None, Some(-2.0), Some(-2.0), None)
                .a11y_hidden(),
        );

    let title_block = row().gap(10.0).center_y().child(brand_badge).child(
        rune::col()
            .gap(1.0)
            .child(
                row()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text(s.t("app.title"))
                            .font(rune::TextStyle {
                                size: 16.0,
                                weight: 600.0,
                                line_height: 20.0,
                                ..kit.ty.ui_medium
                            })
                            .color(theme.text_primary),
                    )
                    .child(
                        Badge::new("v3.0")
                            .variant(BadgeVariant::Subtle)
                            .mono()
                            .build(kit),
                    ),
            )
            .child(
                text(s.t("app.subtitle"))
                    .font(kit.ty.small)
                    .color(theme.text_muted),
            ),
    );

    let lang_label = match s.translator.language() {
        Language::Es => "ES",
        Language::En => "EN",
    };

    let theme_icon = match s.theme_mode {
        ThemeMode::Dark => &icons::MOON,
        ThemeMode::Light => &icons::SUN,
        ThemeMode::System => {
            if theme.dark {
                &icons::MOON
            } else {
                &icons::SUN
            }
        }
    };

    let controls = row()
        .key("header-controls")
        .gap(8.0)
        .center_y()
        .child(
            IconButton::new(&icons::HELP)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .label(s.t("keyboard_shortcuts.title"))
                .help(s.t("keyboard_shortcuts.show_help"))
                .on_press(|s: &mut AppState| s.open_shortcuts())
                .build(kit)
                .key("shortcuts-open"),
        )
        .child(
            Button::new(lang_label)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .icon(&icons::GLOBE)
                .help(s.t("shortcuts.toggle_language"))
                .on_press(|s: &mut AppState| s.toggle_language())
                .build(kit)
                .key("lang-toggle"),
        )
        .child(
            IconButton::new(theme_icon)
                .variant(IconButtonVariant::Neutral)
                .control_size(ControlSize::Regular)
                .label(s.t("theme.toggle"))
                .help(s.t("theme.toggle"))
                .on_press_tx(|s: &mut AppState, tx| s.cycle_theme(tx))
                .build(kit)
                .key("theme-toggle"),
        )
        .child(
            Button::new(s.t("settings.title"))
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Regular)
                .icon(&icons::SETTINGS)
                .help(s.t("settings.open"))
                .on_press(|s: &mut AppState| s.open_settings())
                .build(kit)
                .key("settings-open"),
        );

    row()
        .key("app-header")
        .role("banner")
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .fill(theme.surface_elevated)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(title_block)
        .child(spacer())
        .child(controls)
}
