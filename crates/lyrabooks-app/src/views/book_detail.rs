//! Book detail, export format selector, chapter list, and download actions (`key("download-card")`).

use std::borrow::Cow;

use lyrabooks_core::{BookMetadata, DownloadFormat};
use rune::{El, GrowthSpec, ScrollSpec, SurfaceFit, col, el, icon, row, spacer, text};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, Callout, Checkbox, ControlSize, Kit, Loader, State,
    Switch, TextInput, glyphs,
};

use crate::icons;
use crate::state::{AppState, ChapterPreset};
use crate::theme::LyraBooksTheme;
use crate::views::card_surface;

pub fn view(s: &AppState, theme: &LyraBooksTheme, kit: &Kit) -> El {
    let mut card = card_surface(theme, kit)
        .key("download-card")
        .grow(1.0)
        .shrink()
        .min_h(0.0);

    // Header
    let mut header = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(s.t("download.title"))
                .font(kit.ty.body_medium)
                .color(theme.text_primary),
        )
        .child(spacer());
    if s.book_loading {
        header = header.child(
            Badge::new(s.t("download.chapters.loading"))
                .variant(BadgeVariant::Neutral)
                .leading(Loader::new().size(12.0).build(kit))
                .build(kit),
        );
    }
    card = card.child(header);

    // Guided empty state when no book is selected
    let Some(meta) = &s.selected_metadata else {
        if let Some((code, message)) = &s.book_error {
            return card.child(
                Callout::danger()
                    .role("alert")
                    .title(s.t("errors.chapters_failed"))
                    .description(s.translate_err(code.as_ref(), message))
                    .build(kit),
            );
        }
        if s.selected_book_id.is_none() {
            let steps = s.translator.t_list("download.chapters.no_book_steps");
            let mut steps_col = col().w_full().gap(4.0);
            for (idx, step) in steps.iter().enumerate() {
                steps_col = steps_col.child(
                    text(format!("{}. {step}", idx + 1))
                        .font(kit.ty.small)
                        .color(theme.text_muted)
                        .wrap()
                        .w_full(),
                );
            }
            return card.child(
                Callout::neutral()
                    .title(s.t("download.chapters.no_book_title"))
                    .description(s.t("download.chapters.no_book_description"))
                    .child(steps_col)
                    .build(kit),
            );
        }
        return card.child(
            Callout::neutral()
                .description(s.t("download.chapters.loading"))
                .build(kit),
        );
    };

    card = card.child(selected_book_banner(s, theme, kit, meta));

    if let Some((code, msg)) = &s.book_error {
        let translated = s.translate_err(code.as_ref(), msg);
        card = card.child(
            Callout::danger()
                .role("alert")
                .title(s.t("errors.chapters_failed"))
                .description(translated)
                .build(kit),
        );
    }

    // Format selector
    card = card.child(format_selector(s, theme, kit));

    // Chapter selector
    card = card.child(chapter_selector(s, theme, kit));

    if let Some((code, msg)) = &s.download_error {
        let translated = s.translate_err(code.as_ref(), msg);
        card = card.child(
            Callout::danger()
                .role("alert")
                .title(s.t("download.notifications.download_error"))
                .description(translated)
                .build(kit),
        );
    }

    // Action bar
    let has_active = s.has_active_download();
    let start_label = if s.download_submitting {
        s.t("download.actions.starting")
    } else {
        s.t("download.actions.start")
    };

    let action_bar = row()
        .key("download-actions")
        .w_full()
        .pt(4.0)
        .gap(10.0)
        .center_y()
        .flex_wrap()
        .child(
            Switch::new(s.skip_images)
                .label(s.t("download.actions.skip_images"))
                .web()
                .on_toggle(|s: &mut AppState| s.toggle_skip_images(!s.skip_images))
                .build(kit)
                .key("skip-images"),
        )
        .child(spacer())
        .child(
            Button::new(s.t("download.actions.cancel"))
                .variant(ButtonVariant::Danger)
                .control_size(ControlSize::Regular)
                .disabled(!has_active)
                .on_press(|s: &mut AppState| s.cancel_active_download())
                .build(kit)
                .key("download-cancel"),
        )
        .child(
            Button::new(start_label)
                .variant(ButtonVariant::Submit)
                .control_size(ControlSize::Regular)
                .icon(&icons::DOWNLOAD)
                .disabled(!s.can_start_download())
                .on_press(|s: &mut AppState| s.start_download())
                .build(kit)
                .key("download-start"),
        );

    card.child(action_bar)
}

fn selected_book_banner(
    s: &AppState,
    theme: &LyraBooksTheme,
    kit: &Kit,
    meta: &BookMetadata,
) -> El {
    let cover = if let Some(url) = &meta.cover_url
        && let Some(img) = s.covers.get(url)
    {
        el().size(52.0, 68.0)
            .radius(kit.radius.md)
            .clip_rounded(kit.radius.md)
            .pixels_fit(img.pixels(), SurfaceFit::Fill)
            .a11y_hidden()
    } else {
        el().size(52.0, 68.0)
            .radius(kit.radius.md)
            .fill(theme.surface_input)
            .border(1.0, theme.border_subtle)
            .center()
            .child(icon(&icons::BOOK, 22.0).color(theme.brand_500))
            .a11y_hidden()
    };

    let authors = if meta.authors.is_empty() {
        s.t("search.book.unknown_author").to_string()
    } else {
        meta.authors.join(", ")
    };

    let mut meta_parts = Vec::new();
    if let Some(isbn) = &meta.isbn {
        meta_parts.push(format!("ISBN {isbn}"));
    }
    if !meta.language.is_empty() {
        meta_parts.push(meta.language.to_uppercase());
    }
    if let Some(pages) = meta.virtual_pages {
        meta_parts.push(format!("{pages} {}", s.t("common.pages")));
    }

    let mut info_col = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(
            text(meta.title.clone())
                .font(kit.ty.body_medium)
                .color(theme.text_primary)
                .wrap()
                .w_full(),
        )
        .child(
            text(authors)
                .font(kit.ty.small)
                .color(theme.text_muted)
                .truncate()
                .w_full(),
        );

    if !meta_parts.is_empty() {
        info_col = info_col.child(
            text(meta_parts.join(" · "))
                .font(kit.ty.small)
                .color(theme.text_faint)
                .truncate()
                .w_full(),
        );
    }

    if let Some(desc) = &meta.description
        && !desc.trim().is_empty()
    {
        info_col = info_col.child(
            text(desc.trim())
                .font(kit.ty.small)
                .color(theme.text_muted)
                .max_lines(2)
                .w_full(),
        );
    }

    row()
        .key("selected-book-banner")
        .w_full()
        .padding(10.0)
        .gap(12.0)
        .items_start()
        .radius(kit.radius.lg)
        .fill(theme.surface_elevated)
        .border(1.0, theme.border_subtle)
        .child(cover)
        .child(info_col)
}

fn format_selector(s: &AppState, theme: &LyraBooksTheme, kit: &Kit) -> El {
    let formats = [
        (
            DownloadFormat::Epub,
            "fmt-epub",
            s.t("download.format.epub_single"),
            s.t("download.format.badges.complete_book"),
        ),
        (
            DownloadFormat::Pdf,
            "fmt-pdf",
            s.t("download.format.pdf_combined"),
            s.t("download.format.badges.single_file"),
        ),
        (
            DownloadFormat::PdfChapters,
            "fmt-pdf-chapters",
            s.t("download.format.pdf_separate"),
            s.t("download.format.badges.chapter_files"),
        ),
    ];

    let mut row_el = row().w_full().gap(8.0).flex_wrap();
    for (fmt, key, title, badge_text) in formats {
        let active = s.selected_format == fmt;
        let bg = if active {
            theme.brand_50
        } else {
            theme.surface_elevated
        };
        let border = if active {
            theme.brand_500
        } else {
            theme.border_subtle
        };
        let badge_variant = if active {
            BadgeVariant::Accent
        } else {
            BadgeVariant::Neutral
        };
        row_el = row_el.child(
            kit.interactive(
                col()
                    .key(key)
                    .role("radio")
                    .label(title)
                    .checked(active)
                    .grow(1.0)
                    .shrink()
                    .min_w(140.0)
                    .padding(8.0)
                    .gap(4.0)
                    .radius(kit.radius.md)
                    .fill(bg)
                    .border(1.0, border)
                    .focusable(true)
                    .on_press(move |s: &mut AppState| s.set_format(fmt))
                    .child(
                        text(title)
                            .font(kit.ty.small_medium)
                            .color(theme.text_primary)
                            .wrap()
                            .w_full(),
                    )
                    .child(Badge::new(badge_text).variant(badge_variant).build(kit)),
            ),
        );
    }

    let mut container = col()
        .w_full()
        .gap(6.0)
        .child(
            text(s.t("download.format.label"))
                .font(kit.ty.small_medium)
                .color(theme.text_muted),
        )
        .child(row_el);

    if !s.selected_format.supports_chapter_selection() {
        container = container.child(
            Callout::info()
                .description(s.t("download.chapters.full_book_notice"))
                .build(kit),
        );
    }

    container
}

fn chapter_selector(s: &AppState, theme: &LyraBooksTheme, kit: &Kit) -> El {
    let selectable = s.selected_format.supports_chapter_selection();
    let total = s.chapters.len();
    let selected_count = if selectable {
        s.selected_chapters.len()
    } else {
        total
    };

    let selected_str = s
        .translator
        .t_count("download.chapters.selected_count", selected_count);
    let total_str = s.translator.t_vars(
        "download.chapters.total_count",
        &[("count", &total.to_string())],
    );

    let header = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(s.t("download.chapters.title"))
                .font(kit.ty.small_medium)
                .color(theme.text_muted),
        )
        .child(
            Badge::new(selected_str)
                .variant(if selectable {
                    BadgeVariant::Accent
                } else {
                    BadgeVariant::Subtle
                })
                .build(kit),
        )
        .child(
            Badge::new(total_str)
                .variant(BadgeVariant::Subtle)
                .build(kit),
        )
        .child(spacer());

    let bulk_controls = row()
        .w_full()
        .gap(6.0)
        .flex_wrap()
        .center_y()
        .child(
            Button::new(s.t("download.chapters.select_all"))
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(!selectable || total == 0)
                .on_press(|s: &mut AppState| s.select_all_chapters())
                .build(kit)
                .key("chapters-select-all"),
        )
        .child(
            Button::new(s.t("download.chapters.clear_selection"))
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(!selectable || total == 0)
                .on_press(|s: &mut AppState| s.clear_chapters())
                .build(kit)
                .key("chapters-clear"),
        )
        .child(
            Button::new(s.t("download.chapters.invert_selection"))
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(!selectable || total == 0)
                .on_press(|s: &mut AppState| s.invert_chapters())
                .build(kit)
                .key("chapters-invert"),
        )
        .child(
            Button::new(
                s.translator
                    .t_vars("download.chapters.first_n", &[("count", "5")]),
            )
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(!selectable || total == 0)
            .on_press(|s: &mut AppState| s.apply_chapter_preset(ChapterPreset::FirstFive))
            .build(kit)
            .key("chapters-preset-first5"),
        )
        .child(
            Button::new(
                s.translator
                    .t_vars("download.chapters.first_n", &[("count", "10")]),
            )
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(!selectable || total == 0)
            .on_press(|s: &mut AppState| s.apply_chapter_preset(ChapterPreset::FirstTen))
            .build(kit)
            .key("chapters-preset-first10"),
        )
        .child(
            Button::new(
                s.translator
                    .t_vars("download.chapters.last_n", &[("count", "5")]),
            )
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(!selectable || total == 0)
            .on_press(|s: &mut AppState| s.apply_chapter_preset(ChapterPreset::LastFive))
            .build(kit)
            .key("chapters-preset-last5"),
        );

    let filter_and_range = row()
        .w_full()
        .gap(8.0)
        .flex_wrap()
        .center_y()
        .child(
            TextInput::new(&s.chapter_filter)
                .label(s.t("download.chapters.search_label"))
                .placeholder(s.t("download.chapters.search_placeholder"))
                .leading_icon(&glyphs::SEARCH)
                .width(None)
                .on_edit(|s: &mut AppState| &mut s.chapter_filter)
                .on_change(|s: &mut AppState, _| s.bump_chapters_version())
                .build(kit)
                .grow(1.0)
                .shrink()
                .min_w(140.0)
                .key("chapters-filter"),
        )
        .child(
            row()
                .gap(4.0)
                .center_y()
                .child(
                    TextInput::new(&s.chapter_range_start)
                        .label(s.t("download.chapters.range_start"))
                        .placeholder(s.t("download.chapters.range_from"))
                        .width(Some(54.0))
                        .disabled(!selectable)
                        .on_edit(|s: &mut AppState| &mut s.chapter_range_start)
                        .build(kit)
                        .key("chapters-range-start"),
                )
                .child(
                    TextInput::new(&s.chapter_range_end)
                        .label(s.t("download.chapters.range_end"))
                        .placeholder(s.t("download.chapters.range_to"))
                        .width(Some(54.0))
                        .disabled(!selectable)
                        .on_edit(|s: &mut AppState| &mut s.chapter_range_end)
                        .build(kit)
                        .key("chapters-range-end"),
                )
                .child(
                    Button::new(s.t("download.chapters.apply_range"))
                        .variant(ButtonVariant::Neutral)
                        .control_size(ControlSize::Small)
                        .disabled(!selectable || total == 0)
                        .on_press(|s: &mut AppState| s.apply_chapter_range())
                        .build(kit)
                        .key("chapters-apply-range"),
                ),
        );

    let filtered = s.filtered_chapter_indices();
    let list_body = if s.chapters.is_empty() {
        el().w_full().py(12.0).center().child(
            text(s.t("download.chapters.loading"))
                .font(kit.ty.small)
                .color(theme.text_muted),
        )
    } else if filtered.is_empty() {
        let msg = s.translator.t_vars(
            "download.chapters.no_match",
            &[("query", s.chapter_filter.text.trim())],
        );
        el().w_full()
            .py(12.0)
            .center()
            .child(text(msg).font(kit.ty.small).color(theme.text_muted))
    } else {
        let dark = theme.dark;
        let theme_key: u8 = match s.theme_mode {
            lyrabooks_core::ThemeMode::System => 0,
            lyrabooks_core::ThemeMode::Light => 1,
            lyrabooks_core::ThemeMode::Dark => 2,
        };
        let version = (s.chapters_version, s.translator.language(), theme_key, dark);
        let filtered = std::rc::Rc::new(filtered);
        let keys = filtered.clone();
        col()
            .key("chapters-scroll")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("chapters-rows")
                    .w_full()
                    .gap(4.0)
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        filtered.len(),
                        38.0,
                        move |_: &AppState, row_idx| {
                            Cow::Owned(format!("chapter-row-{}", keys[row_idx]))
                        },
                        move |s: &AppState, row_idx| {
                            let (theme, kit) = LyraBooksTheme::resolve(s.theme_mode, dark);
                            chapter_row(s, &theme, &kit, filtered[row_idx])
                        },
                    )
                    .virtual_rows_version(version),
            )
    };

    col()
        .key("chapter-selector")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .gap(8.0)
        .child(header)
        .child(bulk_controls)
        .child(filter_and_range)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .padding(6.0)
                .radius(kit.radius.md)
                .clip_rounded(kit.radius.md)
                .fill(theme.surface_elevated)
                .border(1.0, theme.border_subtle)
                .child(list_body),
        )
}

fn chapter_row(s: &AppState, theme: &LyraBooksTheme, kit: &Kit, idx: usize) -> El {
    let Some(ch) = s.chapters.get(idx) else {
        return el();
    };
    let selectable = s.selected_format.supports_chapter_selection();
    let checked = !selectable || s.selected_chapters.contains(&idx);
    let cb_state = if selectable {
        State::Rest
    } else {
        State::Disabled
    };

    let mut meta_parts = Vec::new();
    if let Some(mins) = ch.minutes_required {
        if mins < 1.0 {
            meta_parts.push(s.t("common.reading_time_less_than_minute").to_string());
        } else {
            meta_parts.push(format!(
                "{} {}",
                mins.round() as u32,
                s.t("common.reading_time_minutes")
            ));
        }
    }
    if let Some(pages) = ch.virtual_pages {
        meta_parts.push(format!("{pages} {}", s.t("common.pages")));
    }

    let bg = if checked && selectable {
        theme.brand_50
    } else {
        theme.surface_card
    };

    let row_el = row()
        .key(format!("chapter-item-{idx}"))
        .w_full()
        .px(8.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.sm)
        .fill(bg)
        .child(
            text(format!("{:02}", idx + 1))
                .font(kit.ty.mono)
                .color(theme.text_faint)
                .w(24.0),
        )
        .child(
            Checkbox::new(checked)
                .label(ch.title.clone())
                .hide_label()
                .state(cb_state)
                .on_toggle(move |s: &mut AppState| s.toggle_chapter(idx))
                .build(kit)
                .key(format!("chapter-check-{idx}")),
        )
        .child(
            text(ch.title.clone())
                .font(kit.ty.ui)
                .color(theme.text_primary)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(
            text(meta_parts.join(" · "))
                .font(kit.ty.small)
                .color(theme.text_faint),
        );

    if selectable {
        kit.interactive(
            row_el
                .focusable(false)
                .on_press(move |s: &mut AppState| s.toggle_chapter(idx)),
        )
    } else {
        row_el
    }
}
