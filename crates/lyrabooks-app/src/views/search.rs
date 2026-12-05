//! Book search, direct ISBN/URL detection, scope pills, and results list (`key("search-card")`).

use lyrabooks_core::{BookSummary, DirectBookRef, SearchScope};
use rune::{El, SurfaceFit, col, el, icon, row, spacer, text};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, Callout, ControlSize, Kit, Loader, TextInput,
    glyphs,
};

use crate::icons;
use crate::state::AppState;
use crate::theme::LyraBooksTheme;
use crate::views::card_surface;

const SUGGESTED_TOPICS: &[&str] = &["Rust", "Python", "Kubernetes", "Distributed Systems"];

pub fn view(s: &AppState, theme: &LyraBooksTheme, kit: &Kit, wide: bool) -> El {
    let mut card = card_surface(theme, kit).key("search-card");
    if wide {
        card = card.grow(1.0).shrink().min_h(0.0);
    }

    // Header row with result count / loading badge
    let mut header = row().w_full().gap(8.0).center_y().child(
        text(s.t("search.title"))
            .font(kit.ty.body_medium)
            .color(theme.text_primary),
    );
    header = header.child(spacer());
    if s.search_loading {
        header = header.child(
            Badge::new(s.t("search.loading"))
                .variant(BadgeVariant::Neutral)
                .leading(Loader::new().size(12.0).build(kit))
                .build(kit),
        );
    } else if !s.search_results.is_empty() {
        let count_text = s
            .translator
            .t_count("search.results_count", s.search_results.len());
        header = header.child(
            Badge::new(count_text)
                .variant(BadgeVariant::Subtle)
                .build(kit),
        );
    }
    card = card.child(header);

    // Search input + Clear button
    let input_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            TextInput::new(&s.search_input)
                .label(s.t("search.title"))
                .placeholder(s.t("search.placeholder"))
                .leading_icon(&glyphs::SEARCH)
                .width(None)
                .on_edit(|s: &mut AppState| &mut s.search_input)
                .on_change(|s: &mut AppState, _| s.update_direct_book_detection())
                .on_submit(|s: &mut AppState, _| s.submit_search())
                .build(kit)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .key("search-input"),
        )
        .child(
            Button::new(s.t("search.clear"))
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .disabled(s.search_input.text.is_empty() && s.search_results.is_empty())
                .on_press(|s: &mut AppState| s.clear_search())
                .build(kit)
                .key("search-clear"),
        );
    card = card.child(input_row);

    // Scope selector pills (proportional buttons so Spanish labels never truncate)
    let scopes = [
        (SearchScope::All, s.t("search.scopes.all"), "scope-all"),
        (
            SearchScope::Title,
            s.t("search.scopes.title"),
            "scope-title",
        ),
        (
            SearchScope::Author,
            s.t("search.scopes.author"),
            "scope-author",
        ),
        (
            SearchScope::Publisher,
            s.t("search.scopes.publisher"),
            "scope-publisher",
        ),
    ];
    let mut scope_row = row()
        .key("search-scope")
        .w_full()
        .gap(6.0)
        .flex_wrap()
        .center_y()
        .label(s.t("search.filter_by"));
    for (scope, label, key) in scopes {
        let active = s.search_scope == scope;
        scope_row = scope_row.child(
            Button::new(label)
                .variant(if active {
                    ButtonVariant::Submit
                } else {
                    ButtonVariant::Outline
                })
                .control_size(ControlSize::Small)
                .pressed(active)
                .on_press(move |s: &mut AppState| s.set_search_scope(scope))
                .build(kit)
                .key(key),
        );
    }
    card = card.child(scope_row);

    // Direct ISBN or O'Reilly URL detection banner
    if let Some(direct) = &s.direct_ref {
        let (badge_label, title, id) = match direct {
            DirectBookRef::OreillyUrl(b) => (
                s.t("search.direct_url_detected"),
                b.title.clone(),
                b.id.clone(),
            ),
            DirectBookRef::Isbn(b) => (s.t("search.isbn_detected"), b.title.clone(), b.id.clone()),
        };
        card = card.child(
            Callout::info()
                .title(badge_label)
                .description(format!("{title} ({id})"))
                .action(
                    Button::new(s.t("search.book.select"))
                        .variant(ButtonVariant::Submit)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut AppState| s.select_direct_book())
                        .build(kit)
                        .key("direct-book-select"),
                )
                .build(kit),
        );
    }

    if let Some((code, msg)) = &s.search_error {
        let translated = s.translate_err(code.as_ref(), msg);
        card = card.child(
            Callout::danger()
                .role("alert")
                .title(s.t("search.error.generic"))
                .description(translated)
                .build(kit),
        );
    }

    // Results list or guided start / no results state
    if s.search_results.is_empty() {
        let mut empty_col = col().w_full().gap(10.0);

        if s.search_has_queried && !s.search_loading {
            let no_res = s.translator.t_vars(
                "search.no_results",
                &[("query", s.search_input.text.trim())],
            );
            empty_col = empty_col.child(
                Callout::neutral()
                    .title(s.t("search.no_results_title"))
                    .description(format!("{no_res} {}", s.t("search.no_results_description")))
                    .build(kit),
            );
        } else {
            empty_col = empty_col.child(
                Callout::neutral()
                    .title(s.t("search.start_search_title"))
                    .description(s.t("search.start_search"))
                    .build(kit),
            );
        }

        // Suggested topics
        let mut topics_row = row().w_full().gap(6.0).flex_wrap();
        for topic in SUGGESTED_TOPICS {
            let t = (*topic).to_string();
            topics_row = topics_row.child(
                Button::new(*topic)
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(move |s: &mut AppState| s.pick_topic(&t))
                    .build(kit),
            );
        }
        empty_col = empty_col.child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text(s.t("search.suggested_topics"))
                        .font(kit.ty.small_medium)
                        .color(theme.text_muted),
                )
                .child(topics_row),
        );

        // Recent searches
        if !s.preferences.recent_searches.is_empty() {
            let mut recent_chips = row().w_full().gap(6.0).flex_wrap();
            for item in &s.preferences.recent_searches {
                let q = item.clone();
                recent_chips = recent_chips.child(
                    Button::new(item.clone())
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(move |s: &mut AppState| s.pick_topic(&q))
                        .build(kit),
                );
            }
            empty_col = empty_col.child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .child(
                                text(s.t("search.recent.title"))
                                    .font(kit.ty.small_medium)
                                    .color(theme.text_muted),
                            )
                            .child(spacer())
                            .child(
                                Button::new(s.t("search.recent.clear"))
                                    .variant(ButtonVariant::GhostFaint)
                                    .control_size(ControlSize::Mini)
                                    .on_press(|s: &mut AppState| s.clear_recent_searches())
                                    .build(kit),
                            ),
                    )
                    .child(recent_chips),
            );
        }

        return card.child(empty_col);
    }

    let mut results_col = col()
        .key("search-results")
        .w_full()
        .gap(8.0)
        .scroll(rune::ScrollSpec::default());
    if wide {
        results_col = results_col.grow(1.0).shrink().min_h(0.0);
    } else {
        results_col = results_col.max_h(320.0);
    }

    for book in &s.search_results {
        results_col = results_col.child(book_result_row(s, theme, kit, book));
    }

    card.child(results_col)
}

fn book_result_row(s: &AppState, theme: &LyraBooksTheme, kit: &Kit, book: &BookSummary) -> El {
    let selected = s.selected_book_id.as_deref() == Some(book.id.as_str());
    let book_id = book.id.clone();
    let book_summary = book.clone();

    let thumb = if let Some(url) = &book.cover_url
        && let Some(img) = s.covers.get(url)
    {
        el().size(44.0, 58.0)
            .radius(kit.radius.sm)
            .clip_rounded(kit.radius.sm)
            .pixels_fit(img.pixels(), SurfaceFit::Fill)
            .a11y_hidden()
    } else {
        el().size(44.0, 58.0)
            .radius(kit.radius.sm)
            .fill(theme.surface_input)
            .border(1.0, theme.border_subtle)
            .center()
            .child(icon(&icons::BOOK, 18.0).color(theme.brand_500))
            .a11y_hidden()
    };

    let authors = if book.authors.is_empty() {
        s.t("search.book.unknown_author").to_string()
    } else {
        book.authors.join(", ")
    };
    let publisher = if book.publishers.is_empty() {
        s.t("search.book.unknown_publisher").to_string()
    } else {
        book.publishers.join(", ")
    };

    let meta_line = if let Some(isbn) = &book.isbn {
        format!("{publisher} · {isbn}")
    } else {
        publisher
    };

    let status_pill = Badge::new(if selected {
        s.t("search.book.selected")
    } else {
        s.t("search.book.select")
    })
    .variant(if selected {
        BadgeVariant::Accent
    } else {
        BadgeVariant::Neutral
    })
    .build(kit);

    let bg = if selected {
        theme.brand_50
    } else {
        theme.surface_elevated
    };
    let border = if selected {
        theme.brand_500
    } else {
        theme.border_subtle
    };

    kit.interactive(
        row()
            .key(format!("book-result-{}", book.id))
            .role("button")
            .label(book.title.clone())
            .w_full()
            .padding(10.0)
            .gap(10.0)
            .center_y()
            .radius(kit.radius.lg)
            .fill(bg)
            .border(1.0, border)
            .focusable(true)
            .on_press(move |s: &mut AppState| {
                s.select_book(&book_id, Some(book_summary.clone()));
            })
            .child(thumb)
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(book.title.clone())
                            .font(kit.ty.ui_medium)
                            .color(theme.text_primary)
                            .truncate()
                            .w_full(),
                    )
                    .child(
                        text(authors)
                            .font(kit.ty.small)
                            .color(theme.text_muted)
                            .truncate()
                            .w_full(),
                    )
                    .child(
                        text(meta_line)
                            .font(kit.ty.small)
                            .color(theme.text_faint)
                            .truncate()
                            .w_full(),
                    ),
            )
            .child(status_pill),
    )
}
