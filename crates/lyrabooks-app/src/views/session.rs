//! Session & O'Reilly Cookies card (`key("session-card")`).

use rune::{El, col, el, row, spacer, text};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, Callout, ControlSize, Kit, Loader, TextArea,
};

use crate::icons;
use crate::state::AppState;
use crate::theme::LyraBooksTheme;
use crate::views::card_surface;

pub fn view(s: &AppState, theme: &LyraBooksTheme, kit: &Kit) -> El {
    let mut card = card_surface(theme, kit).key("session-card");

    // Collapsed healthy banner when authenticated and editor is closed.
    if s.auth_status.valid && !s.cookie_editor_open {
        let count_str = s.translator.t_count("auth.cookies.count", s.cookies_count);
        let summary_row = row()
            .key("session-summary-banner")
            .w_full()
            .gap(10.0)
            .center_y()
            .child(
                el().size(10.0, 10.0)
                    .radius(5.0)
                    .fill(theme.success.icon)
                    .a11y_hidden(),
            )
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .gap(2.0)
                    .child(
                        row()
                            .gap(8.0)
                            .center_y()
                            .child(
                                text(format!(
                                    "{}: {}",
                                    s.t("auth.title"),
                                    s.t("auth.status.valid")
                                ))
                                .font(kit.ty.ui_medium)
                                .color(theme.text_primary),
                            )
                            .child(
                                Badge::new(count_str)
                                    .variant(BadgeVariant::Success)
                                    .build(kit),
                            ),
                    )
                    .child(
                        text(s.t("auth.cookies.stored_encrypted"))
                            .font(kit.ty.small)
                            .color(theme.text_muted),
                    ),
            )
            .child(
                Button::new(s.t("auth.cookies.configure"))
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Regular)
                    .on_press(|s: &mut AppState| s.set_session_editor(true))
                    .build(kit)
                    .key("session-configure"),
            );
        return card.child(summary_row);
    }

    // Header row with status badge and Refresh button.
    let status_badge = if s.auth_loading {
        Badge::new(s.t("auth.status.checking"))
            .variant(BadgeVariant::Warning)
            .leading(Loader::new().size(12.0).build(kit))
            .build(kit)
    } else if s.auth_status.valid {
        Badge::new(s.t("auth.status.valid"))
            .variant(BadgeVariant::Success)
            .build(kit)
    } else if s.cookies_count > 0 {
        let reason_text = match s.auth_status.reason.as_deref() {
            Some("network_error") => s.t("auth.status.reason.network_error"),
            Some("subscription_expired") => s.t("auth.status.reason.subscription_expired"),
            Some("not_authenticated") => s.t("auth.status.reason.not_authenticated"),
            _ => s.t("auth.status.reason.unknown"),
        };
        Badge::new(format!("{} ({reason_text})", s.t("auth.status.invalid")))
            .variant(BadgeVariant::Danger)
            .build(kit)
    } else {
        Badge::new(s.t("auth.status.invalid"))
            .variant(BadgeVariant::Warning)
            .build(kit)
    };

    let mut header_row = row()
        .key("session-editor-header")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(s.t("auth.title"))
                .font(kit.ty.body_medium)
                .color(theme.text_primary),
        )
        .child(status_badge)
        .child(spacer())
        .child(
            Button::new(s.t("auth.refresh"))
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .icon(&icons::REFRESH)
                .disabled(s.auth_loading)
                .on_press(|s: &mut AppState| s.refresh_session())
                .build(kit)
                .key("session-refresh"),
        );

    if s.auth_status.valid {
        header_row = header_row.child(
            Button::new(s.t("auth.cookies.hide_editor"))
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut AppState| s.set_session_editor(false))
                .build(kit)
                .key("cookies-hide"),
        );
    }
    card = card.child(header_row);

    // Empty-state onboarding steps when no cookies are stored yet.
    if s.cookies_count == 0 && !s.auth_status.valid {
        let steps = s.translator.t_list("auth.cookies.empty_steps");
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
        card = card.child(
            Callout::info()
                .title(s.t("auth.cookies.empty_title"))
                .description(s.t("auth.cookies.empty_description"))
                .child(steps_col)
                .build(kit)
                .key("session-empty-callout"),
        );
    }

    // Cookies TextArea input + action buttons.
    let editor_label = text(s.t("auth.cookies.label"))
        .font(kit.ty.small_medium)
        .color(theme.text_muted);

    let cookies_area = TextArea::new(&s.cookies_input)
        .label(s.t("auth.cookies.label"))
        .placeholder(s.t("auth.cookies.placeholder"))
        .rows(3)
        .max_height(104.0)
        .width(None)
        .scroll_bar(true)
        .invalid(s.session_error.is_some())
        .on_edit(|s: &mut AppState| &mut s.cookies_input)
        .build(kit)
        .key("cookies-input");

    card = card.child(
        col()
            .key("session-cookies-field")
            .w_full()
            .gap(4.0)
            .child(editor_label)
            .child(cookies_area),
    );

    // Masked cookie preview (never exposes plaintext secrets).
    if !s.cookie_preview.is_empty() {
        let mut preview_row = row()
            .key("session-preview-row")
            .w_full()
            .gap(6.0)
            .flex_wrap()
            .center_y();
        preview_row = preview_row.child(
            text(format!("{}:", s.t("auth.cookies.preview")))
                .font(kit.ty.small)
                .color(theme.text_muted),
        );
        for item in &s.cookie_preview {
            preview_row = preview_row.child(
                Badge::new(format!("{}={}", item.name, item.masked_value))
                    .variant(BadgeVariant::Neutral)
                    .mono()
                    .build(kit),
            );
        }
        card = card.child(preview_row);
    }

    if let Some((code, msg)) = &s.session_error {
        let translated = s.translate_err(code.as_ref(), msg);
        card = card.child(
            Callout::danger()
                .role("alert")
                .description(translated)
                .build(kit)
                .key("session-error-callout"),
        );
    }

    let save_label = if s.auth_saving {
        s.t("auth.cookies.saving")
    } else {
        s.t("auth.cookies.save")
    };

    let actions = row()
        .key("session-actions")
        .w_full()
        .gap(8.0)
        .flex_wrap()
        .center_y()
        .child(
            Button::new(s.t("auth.cookies.paste"))
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Regular)
                .icon(&icons::CLIPBOARD)
                .on_press_tx(|s: &mut AppState, tx| s.paste_cookies(tx))
                .build(kit)
                .key("cookies-paste"),
        )
        .child(
            Button::new(s.t("auth.cookies.format_json"))
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .on_press(|s: &mut AppState| s.format_cookies_json())
                .build(kit)
                .key("cookies-format"),
        )
        .child(spacer())
        .child(
            Button::new(save_label)
                .variant(ButtonVariant::Submit)
                .control_size(ControlSize::Regular)
                .disabled(s.auth_saving)
                .on_press(|s: &mut AppState| s.save_cookies())
                .build(kit)
                .key("cookies-save"),
        );

    card.child(actions)
}
