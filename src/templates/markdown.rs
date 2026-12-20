//! Standalone reader for generic downloads with an original Markdown name.
//! This never runs on post bodies or feeds the post formatter.

use super::static_asset_url;
use crate::{
    models::{MediaType, Post},
    utils::sanitize::escape_html,
};
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd, html};
use std::fmt;

/// The post, its board and its original file must agree on both surfaces.
#[expect(
    clippy::redundant_pub_crate,
    reason = "the board handler and post template share this internal attachment check"
)]
pub(crate) struct MarkdownAttachment<'a> {
    /// Board from the post's owning route.
    board: &'a str,
    /// Global post number, used for both directions of navigation.
    id: i64,
    /// Sanitized original name, independent of the storage extension.
    name: &'a str,
    /// Board-relative storage key used by the ordinary download.
    path: &'a str,
}

impl<'a> MarkdownAttachment<'a> {
    /// The download may be much larger. Never parse more than 128 KiB.
    pub(crate) const MAX_BYTES: u64 = 128 * 1024;

    /// Generic downloads are saved under an opaque name. Check the original
    /// extension and reject cross-board or malformed restored storage keys.
    pub(crate) fn from_post(post: &'a Post, board: &'a str) -> Option<Self> {
        let name = post.file_name.as_deref()?;
        let path = post.file_path.as_deref()?;
        let (owner, key) = path.split_once('/')?;
        if post.media_type != Some(MediaType::Other)
            || post.effective_media_type() != MediaType::Other
            || post.media_processing_state.as_deref() == Some(crate::db::MEDIA_ORIGINAL_PRUNED)
            || !std::path::Path::new(name)
                .extension()?
                .eq_ignore_ascii_case("md")
            || owner != board
            || key.is_empty()
            || path.contains("..")
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return None;
        }
        Some(Self {
            board,
            id: post.id,
            name,
            path,
        })
    }

    /// Return the relative key for the same safe path resolution as a download.
    pub(crate) const fn path(&self) -> &str {
        self.path
    }

    /// The original remains a direct download, including when rendering fails.
    fn download(&self) -> String {
        format!(
            r#"<a href="/boards/{}" download="{}">Download original</a>"#,
            escape_html(self.path),
            escape_html(self.name)
        )
    }

    /// Distinct actions on a post, with a shortened display name for long filenames.
    pub(crate) fn actions(&self, display: &str) -> String {
        format!(
            r#"<span title="{}">{}</span> · <a class="markdown-read" href="/{}/post/{}/read">Read</a> · {}"#,
            escape_html(self.name),
            escape_html(display),
            escape_html(self.board),
            self.id,
            self.download()
        )
    }

    /// Decode and render only in the isolated reader, with no scripts or embeds.
    pub(crate) fn page(&self, bytes: &[u8]) -> String {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return self.unavailable("This file is not valid UTF-8 text.");
        };
        let text = text.trim_start_matches('\u{feff}');
        if text.contains('\0') || text.trim().is_empty() {
            return self.unavailable("This file is empty or contains binary data.");
        }
        render(text).map_or_else(
            || self.unavailable("This document is too complex to display in the reader."),
            |content| self.layout(&content),
        )
    }

    /// Keep the same navigation and download controls for an unrenderable file.
    pub(crate) fn unavailable(&self, reason: &str) -> String {
        self.layout(&format!("<h1>Preview unavailable</h1><p>{}</p><p>Use Download original to open the file on your device.</p>", escape_html(reason)))
    }

    /// The only HTML inserted here comes from the filtered renderer or fixed fallback.
    fn layout(&self, content: &str) -> String {
        format!(
            r#"<!doctype html>
<html lang="en"><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{name} — Markdown reader</title>
<link rel="stylesheet" href="{css}">
</head><body>
<header>
<nav><a href="/{board}/post/{id}">← /{board}/ post #{id}</a>{download}</nav>
<div class="filename">{name}</div>
</header>
<main><article>{content}</article></main>
</body></html>"#,
            name = escape_html(self.name),
            board = escape_html(self.board),
            id = self.id,
            css = static_asset_url("/static/markdown.css"),
            download = self.download(),
        )
    }
}

/// Cap expansion while writing. A short reference can repeat a long URL many times.
#[derive(Default)]
struct BoundedHtml(String);

impl fmt::Write for BoundedHtml {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        if self.0.len().saturating_add(value.len()) > 512 * 1024 {
            return Err(fmt::Error);
        }
        self.0.push_str(value);
        Ok(())
    }
}

/// Allow only ordinary Markdown plus tables. Render HTML as text and keep
/// labels and alt text without ever passing an image or unsafe URL to HTML.
fn render(text: &str) -> Option<String> {
    // The parser fills ragged tables before yielding any events. Bound the
    // possible cell count first, including files with several wide tables.
    let mut rows = 0_usize;
    let mut columns = 0_usize;
    for line in text.split(['\r', '\n']).filter(|line| !line.is_empty()) {
        rows = rows.saturating_add(1);
        columns = columns.max(line.matches('|').count().saturating_add(1));
        if rows.saturating_mul(columns) > 128 * 1024 {
            return None;
        }
    }

    let mut output = BoundedHtml::default();
    let mut depth = 0_usize;
    let mut links = Vec::new();
    let events = Parser::new_ext(text, Options::ENABLE_TABLES)
        .take_while(|event| {
            if matches!(event, Event::Start(_)) {
                depth = depth.saturating_add(1);
            } else if matches!(event, Event::End(_)) {
                depth = depth.saturating_sub(1);
            }
            depth <= 64
        })
        .filter_map(|event| match event {
            Event::Html(raw) | Event::InlineHtml(raw) => Some(Event::Text(raw)),
            // The strict reader CSP disallows inline alignment styles.
            Event::Start(Tag::Table(mut alignments)) => {
                alignments.fill(pulldown_cmark::Alignment::None);
                Some(Event::Start(Tag::Table(alignments)))
            }
            Event::Start(Tag::Image {
                link_type: _,
                dest_url: _,
                title: _,
                id: _,
            }) => Some(Event::Text("[image omitted] ".into())),
            Event::End(TagEnd::Image) => None,
            Event::Start(Tag::Link {
                link_type: _,
                dest_url,
                title: _,
                id: _,
            }) => {
                let url = if dest_url.len() <= 2048 {
                    crate::banner::normalize_external_url(&dest_url)
                } else {
                    None
                };
                links.push(url.is_some());
                url.map(|url| {
                    Event::Start(Tag::Link {
                        link_type: LinkType::Inline,
                        dest_url: url.into(),
                        title: "".into(),
                        id: "".into(),
                    })
                })
            }
            Event::End(TagEnd::Link) => links.pop()?.then_some(event),
            Event::Start(_)
            | Event::End(_)
            | Event::Text(_)
            | Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::FootnoteReference(_)
            | Event::SoftBreak
            | Event::HardBreak
            | Event::Rule
            | Event::TaskListMarker(_) => Some(event),
        });
    html::write_html_fmt(&mut output, events).ok()?;
    (depth == 0 && !output.0.trim().is_empty()).then_some(output.0)
}
