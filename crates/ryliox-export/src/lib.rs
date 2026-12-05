//! HTML sanitization/rewriting, EPUB 3 packaging, and pure-Rust Typst PDF export.

pub mod epub;
pub mod html_processor;
pub mod paths;
pub mod pdf;

pub use epub::EpubGenerator;
pub use html_processor::{
    DEFAULT_LANGUAGE, HtmlProcessor, ProcessedHtml, VOID_TAGS, asset_filename_from_url,
    book_language, default_css_hrefs, image_filename_from_url, rewrite_href_string,
    rewrite_image_value, rewrite_srcset_value,
};
pub use paths::{
    resolve_contained_path, resolve_existing_contained_file, validate_single_filename,
};
pub use pdf::{
    PdfGenerator, PdfOutput, TypstWorld, escape_typst_string, escape_typst_text, pdf_page_count,
};
