//! Custom SVG vector icons for LyraBooks desktop controls.

use rune::Icon;

pub static BOOK: Icon = Icon {
    name: "lyrabooks-book",
    view: 16.0,
    body: r#"<path d="M2.5 3.25A1.75 1.75 0 0 1 4.25 1.5H13.5V13.5H4.25A1.75 1.75 0 0 0 2.5 14.5V3.25Z" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round"/><path d="M2.5 13A1.5 1.5 0 0 1 4 11.5H13.5" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round"/>"#,
};

pub static DOWNLOAD: Icon = Icon {
    name: "lyrabooks-download",
    view: 16.0,
    body: r#"<path d="M8 2.5V10.5M4.75 7.5L8 10.75L11.25 7.5" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/><path d="M2.5 12.25V13.5H13.5V12.25" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static SETTINGS: Icon = Icon {
    name: "lyrabooks-settings",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="2.25" stroke="currentColor" stroke-width="1.25"/><path d="M8 1.75V3.1M8 12.9V14.25M1.75 8H3.1M12.9 8H14.25M3.58 3.58L4.54 4.54M11.46 11.46L12.42 12.42M12.42 3.58L11.46 4.54M4.54 11.46L3.58 12.42" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub static GLOBE: Icon = Icon {
    name: "lyrabooks-globe",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="1.25"/><ellipse cx="8" cy="8" rx="2.6" ry="6" stroke="currentColor" stroke-width="1.15"/><path d="M2.2 8H13.8M3.2 5H12.8M3.2 11H12.8" stroke="currentColor" stroke-width="1.15"/>"#,
};

pub static SUN: Icon = Icon {
    name: "lyrabooks-sun",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="3" stroke="currentColor" stroke-width="1.25"/><path d="M8 1.5V3M8 13V14.5M1.5 8H3M13 8H14.5M3.4 3.4L4.45 4.45M11.55 11.55L12.6 12.6M12.6 3.4L11.55 4.45M4.45 11.55L3.4 12.6" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub static MOON: Icon = Icon {
    name: "lyrabooks-moon",
    view: 16.0,
    body: r#"<path d="M12.8 9.9A5.5 5.5 0 0 1 6.1 3.2A5.5 5.5 0 1 0 12.8 9.9Z" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round"/>"#,
};

pub static REFRESH: Icon = Icon {
    name: "lyrabooks-refresh",
    view: 16.0,
    body: r#"<path d="M13.2 7.5A5.2 5.2 0 1 1 11.7 4.2" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/><path d="M13.5 2.5V5.3H10.7" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static HELP: Icon = Icon {
    name: "lyrabooks-help",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="1.25"/><path d="M6.4 6.2A1.75 1.75 0 0 1 9.6 6.6C9.6 7.7 8 8 8 9.2" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/><circle cx="8" cy="11.4" r="0.7" fill="currentColor"/>"#,
};

pub static CLIPBOARD: Icon = Icon {
    name: "lyrabooks-clipboard",
    view: 16.0,
    body: r#"<rect x="3.25" y="3.25" width="9.5" height="11" rx="1.25" stroke="currentColor" stroke-width="1.25"/><path d="M6 2.5H10V4.25H6V2.5Z" stroke="currentColor" stroke-width="1.15" stroke-linejoin="round"/>"#,
};
