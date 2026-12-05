//! Settings modal dialog (`key("settings-dialog")`).

use lyrabooks_core::{DownloadFormat, ThemeMode};
use lyrabooks_i18n::Language;
use rune::{El, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Dialog, Kit, SegmentedControl, Switch};

use crate::state::AppState;
use crate::theme::LyraBooksTheme;

pub fn push_dialog(s: &AppState, theme: &LyraBooksTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.settings_open {
        return;
    }

    let is_es = s.translator.language() == Language::Es;
    let language_row = col()
        .w_full()
        .gap(6.0)
        .child(
            text(s.t("settings.language"))
                .font(kit.ty.small_medium)
                .color(theme.text_muted),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    Button::new(s.t("settings.language_es"))
                        .variant(if is_es {
                            ButtonVariant::Submit
                        } else {
                            ButtonVariant::Outline
                        })
                        .control_size(ControlSize::Regular)
                        .pressed(is_es)
                        .on_press(|s: &mut AppState| s.set_language(Language::Es))
                        .build(kit)
                        .key("settings-lang-es"),
                )
                .child(
                    Button::new(s.t("settings.language_en"))
                        .variant(if !is_es {
                            ButtonVariant::Submit
                        } else {
                            ButtonVariant::Outline
                        })
                        .control_size(ControlSize::Regular)
                        .pressed(!is_es)
                        .on_press(|s: &mut AppState| s.set_language(Language::En))
                        .build(kit)
                        .key("settings-lang-en"),
                ),
        );

    let theme_labels = [
        s.t("settings.theme_system"),
        s.t("settings.theme_light"),
        s.t("settings.theme_dark"),
    ];
    let theme_idx = match s.theme_mode {
        ThemeMode::System => 0,
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
    };
    let theme_row = col()
        .w_full()
        .gap(6.0)
        .child(
            text(s.t("settings.theme"))
                .font(kit.ty.small_medium)
                .color(theme.text_muted),
        )
        .child(
            SegmentedControl::new(&theme_labels, Some(theme_idx))
                .label(s.t("settings.theme"))
                .width(None)
                .on_pick(|s: &mut AppState, idx, tx| {
                    let mode = match idx {
                        1 => ThemeMode::Light,
                        2 => ThemeMode::Dark,
                        _ => ThemeMode::System,
                    };
                    s.set_theme(mode, tx);
                })
                .build(kit)
                .key("settings-theme"),
        );

    let output_path_str = s.output_dir.to_string_lossy().into_owned();
    let output_row = col()
        .w_full()
        .gap(6.0)
        .child(
            text(s.t("settings.output_dir"))
                .font(kit.ty.small_medium)
                .color(theme.text_muted),
        )
        .child(
            row()
                .w_full()
                .padding(8.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(theme.surface_input)
                .border(1.0, theme.border_subtle)
                .child(
                    text(output_path_str)
                        .font(kit.ty.mono)
                        .color(theme.text_primary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    Button::new(s.t("settings.browse"))
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press_tx(|s: &mut AppState, tx| s.browse_output_dir(tx))
                        .build(kit)
                        .key("settings-browse"),
                )
                .child(
                    Button::new(s.t("settings.open_output_folder"))
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press_tx(|s: &mut AppState, tx| s.open_output_folder(tx))
                        .build(kit)
                        .key("settings-open-output"),
                ),
        );

    let format_labels = ["EPUB", "PDF", "PDF (chapters)"];
    let format_idx = match s.preferences.default_format {
        DownloadFormat::Epub => 0,
        DownloadFormat::Pdf => 1,
        DownloadFormat::PdfChapters => 2,
    };
    let default_fmt_row = col()
        .w_full()
        .gap(6.0)
        .child(
            text(s.t("settings.default_format"))
                .font(kit.ty.small_medium)
                .color(theme.text_muted),
        )
        .child(
            SegmentedControl::new(&format_labels, Some(format_idx))
                .label(s.t("settings.default_format"))
                .width(None)
                .on_pick(|s: &mut AppState, idx, _| {
                    let fmt = match idx {
                        1 => DownloadFormat::Pdf,
                        2 => DownloadFormat::PdfChapters,
                        _ => DownloadFormat::Epub,
                    };
                    s.set_default_format(fmt);
                })
                .build(kit)
                .key("settings-default-format"),
        );

    let skip_row = Switch::new(s.preferences.skip_images)
        .label(s.t("settings.skip_images"))
        .web()
        .on_toggle(|s: &mut AppState| s.toggle_default_skip_images(!s.preferences.skip_images))
        .build(kit)
        .key("settings-skip-images");

    let body = col()
        .w_full()
        .px(16.0)
        .pb(16.0)
        .gap(14.0)
        .child(language_row)
        .child(theme_row)
        .child(output_row)
        .child(default_fmt_row)
        .child(skip_row);

    let footer = row().w_full().child(spacer()).child(
        Button::new(s.t("common.close"))
            .variant(ButtonVariant::Submit)
            .control_size(ControlSize::Regular)
            .on_press(|s: &mut AppState| s.close_settings())
            .build(kit)
            .key("settings-close"),
    );

    Dialog::new("settings", s.t("settings.title"))
        .open(s.settings_open)
        .width(500.0)
        .fit()
        .close_label(s.t("settings.close"))
        .on_close(|s: &mut AppState| s.close_settings())
        .child(body)
        .footer(footer)
        .build(kit, overlays);
}
