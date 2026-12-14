//! Comprehensive unit and end-to-end fixture tests for `lyrabooks-export`
//! (`HtmlProcessor`, `EpubGenerator`, `PdfGenerator`, and `TypstWorld` sandboxing).

use image::{ImageFormat, Rgba, RgbaImage};
use lopdf::Document as LopdfDocument;
use lyrabooks_core::{BookMetadata, ChapterInfo, DownloadFormat, ErrorCode, TocNode};
use lyrabooks_export::{
    EpubGenerator, HtmlProcessor, PdfGenerator, TypstWorld, book_language, default_css_hrefs,
    pdf_page_count,
};
use std::fs::{self, File};
use std::io::{Cursor, Read};
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::process::Command;
use tempfile::TempDir;
use typst::World;
use typst::diag::FileError;
use typst::syntax::{RootedPath, VirtualPath, VirtualRoot};
use zip::{CompressionMethod, ZipArchive};

fn valid_png_bytes(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_pixel(width, height, Rgba(color));
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .expect("encode PNG");
    out.into_inner()
}

fn sample_book() -> BookMetadata {
    BookMetadata {
        id: "9781098150624".to_owned(),
        ourn: "urn:orm:book:9781098150624".to_owned(),
        title: "Rust Systems: Safe & Fast".to_owned(),
        authors: vec!["Ada Example".to_owned(), "Alan Fixture".to_owned()],
        publishers: vec!["Sample Technical Press".to_owned()],
        description: Some(
            "<p>A practical guide to <strong>memory-safe</strong> systems programming with \
             concrete examples and clean abstractions.</p>"
                .to_owned(),
        ),
        cover_url: Some("https://learning.oreilly.com/library/cover/9781098150624/".to_owned()),
        isbn: Some("9781098150624".to_owned()),
        language: "en_US".to_owned(),
        publication_date: Some("2025-01-15".to_owned()),
        virtual_pages: Some(120),
        chapters_url: None,
        table_of_contents_url: None,
        spine: Vec::new(),
        files: Vec::new(),
    }
}

#[test]
fn html_processor_transforms_svg_void_tags_entities_links_styles_and_ibooks() {
    let proc = HtmlProcessor::new();
    let raw = r#"
    <html>
      <head><title>Ignored</title></head>
      <body>
        <div id="sbo-rt-content" epub:type="ibooks:reader-start-page chapter">
          <h1 epub:type="ibooks:title">AT&T & Rust</h1>
          <p>Entity check: &amp; &#160; &#x1F600; and bare &amp; plus raw & in text.</p>
          <p>Already closed <br /> and unclosed <br> and <hr> and <input type="text" value="a/b">.</p>
          <svg width="320" height="200" viewBox="0 0 320 200">
            <image xlink:href="https://cdn.oreilly.com/assets/diagram 1.png?w=800" />
          </svg>
          <img src="https://cdn.oreilly.com/assets/photo.jpg" />
          <img src="https://cdn.oreilly.com/assets/labeled.png" alt="Labeled" />
          <a href="mailto:help@example.org">Email</a>
          <a href="https://external.example.org/docs/page.html?x=1">External</a>
          <a href="https://learning.oreilly.com/library/view/book/9781098150624/ch02.html?a=1&b=2#sec2">Internal</a>
          <a href="ch03.html#top">Relative</a>
          <style data-template="body > p & .x { color: #333; }"></style>
        </div>
      </body>
    </html>
    "#;

    let processed = proc.process(raw, "9781098150624", false, "");
    assert!(processed.content.starts_with("<div "));
    assert!(processed.content.contains("id=\"sbo-rt-content\""));
    assert!(!processed.content.contains("<body"));
    assert!(!processed.content.contains("Ignored"));
    assert!(!processed.content.contains("ibooks:"));
    assert!(processed.content.contains("epub:type=\"chapter\""));

    // SVG converted to <img> with width/height/viewbox and alt=""
    assert!(!processed.content.contains("<svg"));
    assert!(processed.content.contains("width=\"320\""));
    assert!(processed.content.contains("height=\"200\""));
    assert!(processed.content.contains("viewbox=\"0 0 320 200\""));
    assert!(processed.content.contains("src=\"Images/diagram_1.png\""));
    assert!(processed.content.contains("src=\"Images/photo.jpg\""));
    assert!(processed.content.contains("alt=\"\""));
    assert!(processed.content.contains("alt=\"Labeled\""));
    assert_eq!(processed.images.len(), 3);

    // Void tags cleanly self-closed without `/ />`
    assert!(!processed.content.contains("/ />"));
    assert!(processed.content.contains("<br />"));
    assert!(processed.content.contains("<hr />"));
    assert!(processed.content.contains("<input "));

    // Bare `&` escaped while valid entities and CDATA preserved
    assert!(processed.content.contains("AT&amp;T &amp; Rust"));
    assert!(processed.content.contains("&#160; 😀"));
    assert!(processed.content.contains("raw &amp; in text"));
    assert_eq!(
        HtmlProcessor::escape_bare_ampersands("A & B &amp; &#160; &#x1F600;"),
        "A &amp; B &amp; &#160; &#x1F600;"
    );
    assert_eq!(
        HtmlProcessor::self_close_void_tags(r#"<img src="a/b" /><br><hr/>"#),
        r#"<img src="a/b" /><br /><hr />"#
    );
    assert_eq!(
        HtmlProcessor::rewrite_href(
            "https://learning.oreilly.com/library/view/x/9781098150624/ch01.html?a=1&b=2#s1",
            "9781098150624"
        ),
        "ch01.xhtml?a=1&amp;b=2#s1"
    );
    assert!(
        processed
            .content
            .contains("<style><![CDATA[body > p & .x { color: #333; }]]></style>")
    );
    assert!(!processed.content.contains("data-template"));

    // Link rewriting
    assert!(
        processed
            .content
            .contains("href=\"mailto:help@example.org\"")
    );
    assert!(
        processed
            .content
            .contains("href=\"https://external.example.org/docs/page.html?x=1\"")
    );
    assert!(
        processed
            .content
            .contains("href=\"ch02.xhtml?a=1&amp;b=2#sec2\"")
    );
    assert!(processed.content.contains("href=\"ch03.xhtml#top\""));

    // skip_images = true removes all images (including converted SVG images)
    let skipped = proc.process(raw, "9781098150624", true, "");
    assert!(skipped.images.is_empty());
    assert!(!skipped.content.contains("<img"));

    // wrap_xhtml emits valid EPUB 3 XHTML header
    let wrapped = proc.wrap_xhtml(
        &processed.content,
        &default_css_hrefs(1),
        "Chapter 1 & Intro",
        &book_language(Some("en_US")),
    );
    assert!(wrapped.starts_with("<?xml version=\"1.0\" encoding=\"utf-8\"?>"));
    assert!(wrapped.contains("<!DOCTYPE html>"));
    assert!(wrapped.contains("lang=\"en-US\" xml:lang=\"en-US\""));
    assert!(wrapped.contains("<title>Chapter 1 &amp; Intro</title>"));
    assert!(wrapped.contains("href=\"Styles/Style00.css\""));
    assert!(wrapped.contains("background-color:transparent!important;"));
}

#[test]
fn html_processor_falls_back_to_body_and_root() {
    let proc = HtmlProcessor::new();
    let body_only = "<html><body><p>Hello &amp; world</p></body></html>";
    let res = proc.process(body_only, "123", false, "../");
    assert!(res.content.starts_with("<body>"));
    assert!(res.content.contains("Hello &amp; world"));

    let bare = "<p>Bare fragment &amp; text</p>";
    let res2 = proc.process(bare, "123", false, "");
    assert!(res2.content.contains("Bare fragment &amp; text"));
}

#[test]
fn css_content_url_inlining_and_traversal_rejection() {
    let proc = HtmlProcessor::new();
    let tmp = TempDir::new().unwrap();
    let oebps = tmp.path().join("OEBPS");
    let styles = oebps.join("Styles");
    let css_assets = styles.join("css_assets");
    fs::create_dir_all(&css_assets).unwrap();

    fs::write(
        css_assets.join("tip-icon.png"),
        valid_png_bytes(16, 16, [0, 180, 0, 255]),
    )
    .unwrap();
    fs::write(
        styles.join("Style00.css"),
        ".tip-box::before { content: url(\"css_assets/tip-icon.png\"); display: block; }\n",
    )
    .unwrap();

    let chapter_xhtml = proc.wrap_xhtml(
        "<div id=\"sbo-rt-content\"><div class=\"tip-box\"><p>Helpful note</p></div></div>",
        &["Styles/Style00.css".to_owned()],
        "Chapter",
        "en",
    );
    fs::write(oebps.join("ch01.xhtml"), chapter_xhtml).unwrap();

    proc.inline_css_content_images(&oebps).unwrap();

    assert!(oebps.join("Images/tip-icon.png").is_file());
    let updated_css = fs::read_to_string(styles.join("Style00.css")).unwrap();
    assert!(updated_css.contains("content:\"\""));
    assert!(!updated_css.contains("url("));

    let updated_xhtml = fs::read_to_string(oebps.join("ch01.xhtml")).unwrap();
    assert!(updated_xhtml.starts_with("<?xml version=\"1.0\" encoding=\"utf-8\"?>"));
    assert!(updated_xhtml.contains("src=\"Images/tip-icon.png\""));
    assert!(!updated_xhtml.contains("/ />"));

    // Now test traversal rejection in CSS url(...)
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("secret.png"),
        valid_png_bytes(8, 8, [255, 0, 0, 255]),
    )
    .unwrap();

    fs::write(
        styles.join("Style00.css"),
        ".bad::before { content: url(\"../../outside/secret.png\"); }\n",
    )
    .unwrap();
    let err = proc.inline_css_content_images(&oebps).unwrap_err();
    assert_eq!(err.code, ErrorCode::PathOutsideOutputDir);

    #[cfg(unix)]
    {
        // And symlink escape inside Styles/
        symlink(&outside, styles.join("escape")).unwrap();
        fs::write(
            styles.join("Style00.css"),
            ".sym::before { content: url(\"escape/secret.png\"); }\n",
        )
        .unwrap();
        let sym_err = proc.inline_css_content_images(&oebps).unwrap_err();
        assert_eq!(sym_err.code, ErrorCode::PathOutsideOutputDir);
    }
}

#[test]
fn end_to_end_epub3_and_pdf_export_fixture() {
    let tmp = TempDir::new().unwrap();
    let book_dir = tmp.path().join("rust-systems-safe-fast");
    let oebps = book_dir.join("OEBPS");
    let images_dir = oebps.join("Images");
    let styles_dir = oebps.join("Styles");
    let css_assets_dir = styles_dir.join("css_assets");
    fs::create_dir_all(&images_dir).unwrap();
    fs::create_dir_all(&css_assets_dir).unwrap();

    // Write valid cover + chapter diagram + CSS asset + corrupt image + stray .pdf inside OEBPS
    fs::write(
        images_dir.join("cover.png"),
        valid_png_bytes(120, 160, [220, 80, 60, 255]),
    )
    .unwrap();
    fs::write(
        images_dir.join("diagram.png"),
        valid_png_bytes(80, 50, [40, 120, 200, 255]),
    )
    .unwrap();
    fs::write(images_dir.join("corrupt.jpg"), b"not actually a jpeg").unwrap();
    fs::write(
        css_assets_dir.join("note.png"),
        valid_png_bytes(16, 16, [30, 140, 240, 255]),
    )
    .unwrap();
    fs::write(oebps.join("stray.pdf"), b"%PDF-1.4 stray").unwrap();

    fs::write(
        styles_dir.join("Style00.css"),
        "body { font-family: serif; }\n.note::before { content: url(\"css_assets/note.png\"); }\n",
    )
    .unwrap();

    let proc = HtmlProcessor::new();
    let book = sample_book();
    let css_files = default_css_hrefs(1);

    let ch1_raw = r##"
    <div id="sbo-rt-content">
      <h1>Chapter 1: Ownership &amp; Typst Specials</h1>
      <p>Special chars: #include &lt;stdio.h&gt;, $PATH, [0..1], @decorator, foo_bar, a * b, C++.</p>
      <p>Cross-chapter link: <a href="ch01.html#sec-ownership">jump</a> and bare <a href="#sec-ownership">bare</a> and <a href="ch02.html#does-not-exist">dangling</a>.</p>
      <div class="note"><p>Important note about memory safety.</p></div>
      <blockquote><p>Zero-cost abstractions require discipline.</p></blockquote>
      <pre><code class="language-rust">fn main() {
    println!("Hello #world $PATH ```backticks```");
}</code></pre>
      <p>Inline code: <code>let x = vec![1, 2];</code> and <strong>bold</strong>, <em>italic</em>, <u>underline</u>, <s>strike</s>.</p>
      <ul><li>First item</li><li>Second item</li></ul>
      <ol><li>Step one</li><li>Step two</li></ol>
      <table>
        <thead><tr><th>Crate</th><th>Role</th></tr></thead>
        <tbody><tr><td>lyrabooks-core</td><td>Vault &amp; Queue</td></tr><tr><td>lyrabooks-export</td><td>EPUB &amp; PDF</td></tr></tbody>
      </table>
      <figure>
        <img src="https://cdn.oreilly.com/img/diagram.png" alt="Architecture Diagram" />
        <p>Scale in meters</p>
        <figcaption>Figure 1: Pipeline overview</figcaption>
      </figure>
      <img src="https://cdn.oreilly.com/img/missing.png" alt="Missing Diagram" />
      <img src="https://cdn.oreilly.com/img/corrupt.jpg" alt="Corrupt Photo" />
      <hr />
    </div>
    "##;

    let ch2_raw = r#"
    <div id="sbo-rt-content">
      <h1>Chapter 2: Lifetimes</h1>
      <h2 id="sec-ownership">Ownership Deep Dive</h2>
      <p>Referenced across chapters via fragment resolution.</p>
      <div class="warning"><p>Watch out for dangling references.</p></div>
      <div class="tip"><p>Use explicit scopes.</p></div>
      <div class="important"><p>Enforce path containment.</p></div>
      <div class="caution"><p>Never bypass verification.</p></div>
    </div>
    "#;

    let p1 = proc.process(ch1_raw, &book.id, false, "");
    let p2 = proc.process(ch2_raw, &book.id, false, "");

    fs::write(
        oebps.join("ch01.xhtml"),
        proc.wrap_xhtml(&p1.content, &css_files, "Chapter 1", &book.language),
    )
    .unwrap();
    fs::write(
        oebps.join("ch02.xhtml"),
        proc.wrap_xhtml(&p2.content, &css_files, "Chapter 2", &book.language),
    )
    .unwrap();

    // Inline CSS content:url() images before EPUB manifest generation
    proc.inline_css_content_images(&oebps).unwrap();
    assert!(images_dir.join("note.png").is_file());

    let chapters = vec![
        ChapterInfo {
            ourn: "urn:orm:epub-chapter:1".to_owned(),
            title: "Chapter 1: Ownership & Typst Specials".to_owned(),
            filename: "ch01.html".to_owned(),
            content_url: "https://learning.oreilly.com/api/v2/ch01.html".to_owned(),
            images: p1.images,
            stylesheets: vec!["https://learning.oreilly.com/Style00.css".to_owned()],
            virtual_pages: Some(12),
            minutes_required: Some(10.0),
        },
        ChapterInfo {
            ourn: "urn:orm:epub-chapter:2".to_owned(),
            title: "Chapter 2: Lifetimes".to_owned(),
            filename: "ch02.html".to_owned(),
            content_url: "https://learning.oreilly.com/api/v2/ch02.html".to_owned(),
            images: p2.images,
            stylesheets: vec!["https://learning.oreilly.com/Style00.css".to_owned()],
            virtual_pages: Some(8),
            minutes_required: Some(7.0),
        },
    ];

    let toc = vec![
        TocNode {
            reference_id: Some("urn:orm:book:9781098150624/-/ch01.html".to_owned()),
            title: "Chapter 1: Ownership & Typst Specials".to_owned(),
            href: None,
            children: vec![],
        },
        TocNode {
            reference_id: Some("urn:orm:book:9781098150624/-/ch02.html#sec-ownership".to_owned()),
            title: "Chapter 2: Lifetimes".to_owned(),
            href: None,
            children: vec![TocNode {
                reference_id: Some(
                    "urn:orm:book:9781098150624/-/ch01.html#sec-ownership".to_owned(),
                ),
                title: "Ownership Deep Dive".to_owned(),
                href: None,
                children: vec![],
            }],
        },
    ];

    // 1. Generate EPUB 3
    let epub_gen = EpubGenerator::new();
    let epub_path = epub_gen
        .generate(
            &book,
            &chapters,
            &toc,
            &book_dir,
            &css_files,
            Some("cover.png"),
        )
        .expect("generate EPUB 3");
    assert!(epub_path.is_file());
    assert!(fs::metadata(&epub_path).unwrap().len() > 0);

    // Intermediate OEBPS must still exist for PDF generation
    assert!(oebps.is_dir());

    // Inspect ZIP archive invariants
    let mut archive = ZipArchive::new(File::open(&epub_path).unwrap()).unwrap();
    {
        let mut first = archive.by_index(0).unwrap();
        assert_eq!(first.name().unwrap(), "mimetype");
        assert_eq!(first.compression(), CompressionMethod::Stored);
        let mut mime_bytes = Vec::new();
        first.read_to_end(&mut mime_bytes).unwrap();
        assert_eq!(mime_bytes, b"application/epub+zip");
        assert_eq!(mime_bytes.len(), 20);
    }

    let mut names = Vec::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i).unwrap();
        let entry_name = entry.name().unwrap().into_owned();
        assert!(
            !entry_name.to_ascii_lowercase().ends_with(".pdf"),
            "EPUB must not include .pdf files: {entry_name}"
        );
        names.push(entry_name);
    }
    assert!(names.contains(&"META-INF/container.xml".to_owned()));
    assert!(names.contains(&"OEBPS/content.opf".to_owned()));
    assert!(names.contains(&"OEBPS/toc.ncx".to_owned()));
    assert!(names.contains(&"OEBPS/nav.xhtml".to_owned()));
    assert!(names.contains(&"OEBPS/ch01.xhtml".to_owned()));
    assert!(names.contains(&"OEBPS/ch02.xhtml".to_owned()));
    assert!(names.contains(&"OEBPS/Styles/Style00.css".to_owned()));
    assert!(names.contains(&"OEBPS/Images/cover.png".to_owned()));
    assert!(names.contains(&"OEBPS/Images/diagram.png".to_owned()));
    assert!(names.contains(&"OEBPS/Images/note.png".to_owned()));

    let opf = read_zip_string(&mut archive, "OEBPS/content.opf");
    assert!(opf.contains("version=\"3.0\""));
    assert!(opf.contains("<dc:title>Rust Systems: Safe &amp; Fast</dc:title>"));
    assert!(opf.contains("<dc:creator>Ada Example</dc:creator>"));
    assert!(opf.contains("<dc:publisher>Sample Technical Press</dc:publisher>"));
    assert!(opf.contains("<dc:description>A practical guide to memory-safe"));
    assert!(opf.contains("<dc:language>en-US</dc:language>"));
    assert!(opf.contains("<dc:identifier id=\"bookid\">9781098150624</dc:identifier>"));
    assert!(opf.contains("<dc:date>2025-01-15</dc:date>"));
    assert!(opf.contains("<meta property=\"dcterms:modified\">"));
    assert!(opf.contains("properties=\"nav\""));
    assert!(opf.contains("properties=\"cover-image\""));
    assert!(opf.contains("<spine toc=\"ncx\">"));

    let nav = read_zip_string(&mut archive, "OEBPS/nav.xhtml");
    assert!(nav.contains("<nav epub:type=\"toc\" id=\"toc\">"));
    // Sub-item pointing to wrong file ch01.html#sec-ownership was resolved to ch02.xhtml#sec-ownership!
    assert!(nav.contains("href=\"ch02.xhtml#sec-ownership\""));

    let ch1_in_zip = read_zip_string(&mut archive, "OEBPS/ch01.xhtml");
    assert!(ch1_in_zip.contains("href=\"ch02.xhtml#sec-ownership\""));
    assert!(!ch1_in_zip.contains("#does-not-exist"));
    assert!(!ch1_in_zip.contains("href=\"ch02.html\""));
    assert!(ch1_in_zip.contains("href=\"ch02.xhtml\""));

    // Run epubcheck if available on PATH
    if let Ok(status) = Command::new("epubcheck").arg(&epub_path).status() {
        assert!(status.success(), "epubcheck failed on generated EPUB");
    } else {
        eprintln!("note: epubcheck not found on PATH; structural & XML checks passed");
    }

    // 2. Generate combined PDF + per-chapter PDFs against OEBPS BEFORE cleanup
    let pdf_gen = PdfGenerator::new();
    let pdf_out = pdf_gen
        .generate_for_formats(
            &[DownloadFormat::Pdf, DownloadFormat::PdfChapters],
            &book,
            &chapters,
            &toc,
            &book_dir,
            &css_files,
            Some("cover.png"),
        )
        .expect("generate PDFs");

    let single_pdf = pdf_out.single_pdf.expect("single PDF generated");
    assert!(single_pdf.is_file());
    let single_bytes = fs::read(&single_pdf).unwrap();
    assert!(single_bytes.starts_with(b"%PDF-"));
    let pages = pdf_page_count(&single_bytes).unwrap();
    assert!(
        pages >= 3,
        "expected cover + TOC + chapters (>= 3 pages), got {pages}"
    );

    let lopdf_doc = LopdfDocument::load(&single_pdf).unwrap();
    let page_numbers: Vec<u32> = lopdf_doc.get_pages().keys().copied().collect();
    let extracted = lopdf_doc.extract_text(&page_numbers).unwrap_or_default();
    assert!(
        !extracted.trim().is_empty(),
        "expected non-empty extracted text from PDF"
    );
    assert!(extracted.contains("Ownership") || extracted.contains("Rust"));
    assert!(extracted.contains("Scale in meters"));

    assert_eq!(pdf_out.chapter_pdfs.len(), 2);
    for (idx, ch_pdf) in pdf_out.chapter_pdfs.iter().enumerate() {
        assert!(ch_pdf.is_file());
        let fname = ch_pdf.file_name().unwrap().to_string_lossy();
        assert!(fname.starts_with(&format!("{:03}_", idx + 1)));
        let ch_bytes = fs::read(ch_pdf).unwrap();
        assert!(ch_bytes.starts_with(b"%PDF-"));
        assert!(pdf_page_count(&ch_bytes).unwrap() >= 1);
    }

    // 3. Verify cleanup_intermediate removes OEBPS/META-INF/mimetype while preserving .epub and .pdf
    epub_gen.cleanup_intermediate(&book_dir).unwrap();
    assert!(!oebps.exists());
    assert!(!book_dir.join("META-INF").exists());
    assert!(!book_dir.join("mimetype").exists());
    assert!(epub_path.is_file());
    assert!(single_pdf.is_file());
    assert!(book_dir.join("PDF").is_dir());
}

#[test]
fn epub_rejects_missing_chapter_and_traversal_filename() {
    let tmp = TempDir::new().unwrap();
    let book_dir = tmp.path().join("book");
    fs::create_dir_all(book_dir.join("OEBPS")).unwrap();

    let book = sample_book();
    let epub_gen = EpubGenerator::new();

    // Missing chapter file fails
    let missing_ch = vec![ChapterInfo {
        ourn: "urn:1".to_owned(),
        title: "Missing".to_owned(),
        filename: "missing.html".to_owned(),
        content_url: "https://learning.oreilly.com/missing.html".to_owned(),
        images: vec![],
        stylesheets: vec![],
        virtual_pages: None,
        minutes_required: None,
    }];
    let err = epub_gen
        .generate(&book, &missing_ch, &[], &book_dir, &[], None)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::DownloadFailed);

    // Traversal chapter filename fails closed
    let evil_ch = vec![ChapterInfo {
        ourn: "urn:2".to_owned(),
        title: "Evil".to_owned(),
        filename: "../../etc/passwd".to_owned(),
        content_url: "https://learning.oreilly.com/evil.html".to_owned(),
        images: vec![],
        stylesheets: vec![],
        virtual_pages: None,
        minutes_required: None,
    }];
    let trav_err = epub_gen
        .generate(&book, &evil_ch, &[], &book_dir, &[], None)
        .unwrap_err();
    assert_eq!(trav_err.code, ErrorCode::PathOutsideOutputDir);
}

#[test]
fn typst_world_blocks_traversal_and_symlink_escapes() {
    let tmp = TempDir::new().unwrap();
    let oebps = tmp.path().join("OEBPS");
    fs::create_dir_all(oebps.join("Images")).unwrap();
    fs::write(oebps.join("Images/allowed.txt"), b"ok").unwrap();

    #[cfg(unix)]
    {
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"top-secret").unwrap();
        symlink(&outside, oebps.join("escape")).unwrap();
    }

    let world = TypstWorld::new(&oebps, "= Hello").unwrap();

    // Allowed file inside OEBPS succeeds
    let ok_id = RootedPath::new(
        VirtualRoot::Project,
        VirtualPath::new("Images/allowed.txt").unwrap(),
    )
    .intern();
    assert_eq!(world.file(ok_id).unwrap().as_slice(), b"ok");

    // Symlink escape inside OEBPS fails closed with AccessDenied
    #[cfg(unix)]
    {
        let sym_id = RootedPath::new(
            VirtualRoot::Project,
            VirtualPath::new("escape/secret.txt").unwrap(),
        )
        .intern();
        assert!(matches!(world.file(sym_id), Err(FileError::AccessDenied)));
    }

    // Missing file returns NotFound (not panic)
    let missing_id = RootedPath::new(
        VirtualRoot::Project,
        VirtualPath::new("Images/nope.png").unwrap(),
    )
    .intern();
    assert!(matches!(
        world.file(missing_id),
        Err(FileError::NotFound(_))
    ));
}

#[test]
fn pdf_handles_subfolder_chapter_images_and_blocks_escape() {
    let tmp = TempDir::new().unwrap();
    let book_dir = tmp.path().join("book");
    let oebps = book_dir.join("OEBPS");
    let text_dir = oebps.join("Text");
    let images_dir = oebps.join("Images");
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&text_dir).unwrap();
    fs::create_dir_all(&images_dir).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    fs::write(
        images_dir.join("fig.png"),
        valid_png_bytes(60, 40, [10, 90, 180, 255]),
    )
    .unwrap();
    fs::write(
        outside_dir.join("secret.png"),
        valid_png_bytes(20, 20, [255, 0, 0, 255]),
    )
    .unwrap();

    let proc = HtmlProcessor::new();
    let raw = r#"
    <div id="sbo-rt-content">
      <h1>Subfolder Chapter</h1>
      <p>Valid rebased image:</p>
      <img src="https://cdn.oreilly.com/fig.png" alt="Valid Fig" />
      <p>Escaping image falls back safely:</p>
    </div>
    "#;
    let processed = proc.process(raw, "123", false, "../");
    let malicious_html = processed.content.replace(
        "Escaping image falls back safely:</p>",
        "Escaping image falls back safely:</p><img src=\"../../outside/secret.png\" alt=\"Blocked Escape\" />",
    );
    fs::write(
        text_dir.join("ch01.xhtml"),
        proc.wrap_xhtml(&malicious_html, &[], "Subfolder", "en"),
    )
    .unwrap();

    let book = sample_book();
    let chapters = vec![ChapterInfo {
        ourn: "urn:1".to_owned(),
        title: "Subfolder Chapter".to_owned(),
        filename: "Text/ch01.html".to_owned(),
        content_url: "https://learning.oreilly.com/Text/ch01.html".to_owned(),
        images: vec![],
        stylesheets: vec![],
        virtual_pages: None,
        minutes_required: None,
    }];

    let pdf_path = PdfGenerator::new()
        .generate(&book, &chapters, &[], &book_dir, &[], None)
        .expect("PDF compiles with subfolder image & blocked escape fallback");
    let bytes = fs::read(&pdf_path).unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
    assert!(pdf_page_count(&bytes).unwrap() >= 2);
}

fn read_zip_string(archive: &mut ZipArchive<File>, name: &str) -> String {
    let mut entry = archive.by_name(name).expect("entry exists in zip");
    let mut s = String::new();
    entry
        .read_to_string(&mut s)
        .expect("valid utf-8 in zip entry");
    s
}

#[test]
fn void_tags_preserve_utf8_and_wrapped_body_is_not_nested() {
    let processor = HtmlProcessor::new();
    let processed = processor.process(
        "<body><p>hello<br>日本語のテキスト</p></body>",
        "123",
        false,
        "",
    );
    let rendered = processor.wrap_xhtml(&processed.content, &[], "Intro", "ja");
    assert!(rendered.contains("<br />日本語のテキスト"));
    assert_eq!(rendered.matches("<body").count(), 1);
    assert_eq!(rendered.matches("</body>").count(), 1);
}

#[test]
fn local_fragment_targets_are_not_overwritten_by_another_chapter() {
    let tmp = TempDir::new().unwrap();
    let a = tmp.path().join("a.xhtml");
    let b = tmp.path().join("b.xhtml");
    fs::write(&a, r##"<p id="top"><a href="#top">up</a><a href="a.xhtml#top">explicit</a><a href="b.xhtml#top">next</a></p><br / />"##).unwrap();
    fs::write(
        &b,
        r##"<p id="top"><a href="a.xhtml?x=1#top">back</a></p>"##,
    )
    .unwrap();
    EpubGenerator::new()
        .resolve_internal_links(tmp.path())
        .unwrap();
    let text = fs::read_to_string(a).unwrap();
    assert!(text.contains(r##"href="#top""##) || text.contains(r##"href="a.xhtml#top">up"##));
    assert!(text.contains(r##"href="a.xhtml#top">explicit"##));
    assert!(text.contains(r##"href="b.xhtml#top">next"##));
    assert!(text.contains("<br />"));
    assert!(
        fs::read_to_string(b)
            .unwrap()
            .contains(r##"href="a.xhtml?x=1#top""##)
    );
}

#[test]
fn chapter_files_are_required_for_both_pdf_modes() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir(tmp.path().join("OEBPS")).unwrap();
    let chapter = ChapterInfo {
        ourn: "urn:local:missing".into(),
        title: "Missing".into(),
        filename: "missing.html".into(),
        content_url: String::new(),
        images: vec![],
        stylesheets: vec![],
        virtual_pages: None,
        minutes_required: None,
    };
    for format in [DownloadFormat::Pdf, DownloadFormat::PdfChapters] {
        let result = PdfGenerator::new().generate_for_formats(
            &[format],
            &sample_book(),
            std::slice::from_ref(&chapter),
            &[],
            tmp.path(),
            &[],
            None,
        );
        assert_eq!(result.unwrap_err().code, ErrorCode::PathNotFound);
    }
}

#[test]
fn nested_chapters_reference_css_images_relative_to_their_folder() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("Styles")).unwrap();
    fs::create_dir_all(root.join("Text/part")).unwrap();
    fs::write(
        root.join("Styles/tip.png"),
        valid_png_bytes(3, 3, [0, 0, 0, 255]),
    )
    .unwrap();
    fs::write(
        root.join("Styles/Style00.css"),
        ".tip::before { content: url(tip.png); }",
    )
    .unwrap();
    let chapter = root.join("Text/part/one.xhtml");
    let processor = HtmlProcessor::new();
    fs::write(
        &chapter,
        processor.wrap_xhtml(
            r#"<p class="tip">Hello</p>"#,
            &["../../Styles/Style00.css".into()],
            "A",
            "en",
        ),
    )
    .unwrap();
    processor.inline_css_content_images(root).unwrap();
    assert!(
        fs::read_to_string(chapter)
            .unwrap()
            .contains(r#"src="../../Images/tip.png""#)
    );
}

#[test]
fn chapter_name_collisions_do_not_overwrite_content() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("OEBPS");
    fs::create_dir_all(dir.join("Text")).unwrap();
    for name in ["ch.xhtml", "nav.xhtml", "Text/nav.xhtml"] {
        fs::write(dir.join(name), "<p>Retain this chapter</p>").unwrap();
    }
    let chapter = |name: &str| ChapterInfo {
        ourn: name.into(),
        title: name.into(),
        filename: name.into(),
        content_url: String::new(),
        images: vec![],
        stylesheets: vec![],
        virtual_pages: None,
        minutes_required: None,
    };
    let generate = |chapters: &[ChapterInfo]| {
        EpubGenerator::new().generate(&sample_book(), chapters, &[], tmp.path(), &[], None)
    };
    assert!(generate(&[chapter("ch.html"), chapter("ch.xhtml")]).is_err());
    assert!(generate(&[chapter("nav.html")]).is_err());
    assert_eq!(
        fs::read_to_string(dir.join("nav.xhtml")).unwrap(),
        "<p>Retain this chapter</p>"
    );
    assert!(generate(&[chapter("Text/nav.html")]).is_ok());
}
