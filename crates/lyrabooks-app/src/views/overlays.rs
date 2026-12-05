//! Overlays: Settings dialog, Keyboard Shortcuts modal, and ToastRegion notifications.

use rune::{El, LiveRegion, col, row, spacer, text};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, ControlSize, Dialog, Kit, Toast, ToastRegion,
};

use crate::state::{AppState, ToastTone};
use crate::theme::LyraBooksTheme;
use crate::views::settings;

pub fn build_overlays(s: &AppState, theme: &LyraBooksTheme, kit: &Kit) -> Vec<El> {
    let mut overlays = Vec::new();

    settings::push_dialog(s, theme, kit, &mut overlays);
    push_shortcuts_dialog(s, theme, kit, &mut overlays);

    if !s.toasts.is_empty() {
        let mut region = ToastRegion::new();
        for item in &s.toasts {
            let id = item.id;
            let role = match item.tone {
                ToastTone::Error => "alert",
                _ => "status",
            };
            let live = match item.tone {
                ToastTone::Error => LiveRegion::Assertive,
                _ => LiveRegion::Polite,
            };
            let dot_color = match item.tone {
                ToastTone::Success => theme.success.icon,
                ToastTone::Warning => theme.warning.icon,
                ToastTone::Error => theme.danger.icon,
                ToastTone::Info => theme.info.icon,
            };
            let mut toast = Toast::new(format!("toast-{id}"), item.title.clone())
                .role(role)
                .live_region(live)
                .lead(rune::el().size(8.0, 8.0).radius(4.0).fill(dot_color))
                .on_close(move |s: &mut AppState| s.dismiss_toast(id));
            if let Some(desc) = &item.description {
                toast = toast.description(desc.clone());
            }
            region = region.toast(toast.build(kit));
        }
        overlays.push(region.build(kit));
    }

    overlays
}

fn push_shortcuts_dialog(s: &AppState, theme: &LyraBooksTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.shortcuts_open {
        return;
    }

    let shortcuts = [
        ("Ctrl+K", s.t("keyboard_shortcuts.shortcuts.focus_search")),
        ("?", s.t("keyboard_shortcuts.shortcuts.toggle_help")),
        ("Ctrl+/", s.t("keyboard_shortcuts.shortcuts.toggle_help")),
        ("Escape", s.t("keyboard_shortcuts.shortcuts.close_modals")),
    ];

    let mut list = col().w_full().px(16.0).pb(16.0).gap(8.0);
    for (combo, label) in shortcuts {
        list = list.child(
            row()
                .w_full()
                .padding(8.0)
                .radius(kit.radius.md)
                .fill(theme.surface_elevated)
                .border(1.0, theme.border_subtle)
                .center_y()
                .child(text(label).font(kit.ty.ui).color(theme.text_primary))
                .child(spacer())
                .child(
                    Badge::new(combo)
                        .variant(BadgeVariant::Neutral)
                        .mono()
                        .build(kit),
                ),
        );
    }

    let footer = row().w_full().child(spacer()).child(
        Button::new(s.t("common.close"))
            .variant(ButtonVariant::Submit)
            .control_size(ControlSize::Regular)
            .on_press(|s: &mut AppState| s.close_shortcuts())
            .build(kit)
            .key("shortcuts-close"),
    );

    Dialog::new("shortcuts", s.t("keyboard_shortcuts.title"))
        .open(s.shortcuts_open)
        .description(s.t("keyboard_shortcuts.modal.description"))
        .width(420.0)
        .fit()
        .close_label(s.t("common.close"))
        .on_close(|s: &mut AppState| s.close_shortcuts())
        .child(list)
        .footer(footer)
        .build(kit, overlays);
}
