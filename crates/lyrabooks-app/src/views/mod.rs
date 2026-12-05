//! Modular Rune views for the LyraBooks desktop interface (`SPEC.md` §6).

pub mod book_detail;
pub mod header;
pub mod overlays;
pub mod queue;
pub mod search;
pub mod session;
pub mod settings;

use rune::{Cx, El, col, el, row, spacer, text};
use rune_kit::{Kit, root};

use crate::state::AppState;
use crate::theme::LyraBooksTheme;

/// Shared card surface builder matching LyraBooks's warm-paper / dark-slate cards.
pub(crate) fn card_surface(theme: &LyraBooksTheme, kit: &Kit) -> El {
    kit.elevate(
        col()
            .w_full()
            .padding(14.0)
            .gap(10.0)
            .radius(kit.radius.xl)
            .fill(theme.surface_card)
            .border(1.0, theme.border_subtle),
        &kit.elevation.raised,
    )
}

/// Top-level Rune view builder.
pub fn view(s: &AppState, cx: &mut Cx<AppState>) -> El {
    let (theme, kit) = LyraBooksTheme::resolve(s.theme_mode, cx.system_dark());
    let (win_w, _) = cx.window_size();
    let wide = win_w >= 880.0;

    let left_col = col()
        .key("left-column")
        .min_w(if wide { 340.0 } else { 0.0 })
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .gap(12.0)
        .child(session::view(s, &theme, &kit))
        .child(search::view(s, &theme, &kit, wide));

    let right_col = col()
        .key("right-column")
        .w_full()
        .grow(if wide { 1.35 } else { 1.0 })
        .shrink()
        .min_h(0.0)
        .gap(12.0)
        .child(book_detail::view(s, &theme, &kit))
        .child(queue::view(s, &theme, &kit));

    let workspace = if wide {
        row()
            .key("workspace")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .gap(14.0)
            .items_stretch()
            .child(left_col)
            .child(right_col)
    } else {
        col()
            .key("workspace")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .gap(12.0)
            .scroll(rune::ScrollSpec::default())
            .child(left_col)
            .child(right_col)
    };

    let footer = row()
        .key("app-footer")
        .w_full()
        .px(16.0)
        .py(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
        .fill(theme.surface_elevated)
        .child(
            text(s.t("app.footer"))
                .font(kit.ty.small)
                .color(theme.text_muted),
        )
        .child(spacer())
        .child(
            text(s.t("keyboard_shortcuts.show_help"))
                .font(kit.ty.small)
                .color(theme.text_faint),
        );

    let body = col()
        .key("app-shell")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(theme.surface_base)
        .child(header::view(s, &theme, &kit))
        .child(
            el().key("main-body")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .padding(14.0)
                .child(workspace),
        )
        .child(footer);

    let overlays = overlays::build_overlays(s, &theme, &kit);
    root(body, overlays)
}
