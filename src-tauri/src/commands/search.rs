use html5ever::{local_name, namespace_url, ns, QualName};
use kuchikiki::{iter::NodeEdge, traits::TendrilSink};
use serde::Serialize;
use std::sync::{Arc, Mutex, OnceLock};

use crate::models::book::{Book, ChapterContent};

const RESULT_LIMIT: usize = 30;

#[derive(Serialize)]
pub struct SearchResult {
    pub chapter_index: usize,
    pub chapter_title: Option<String>,
    pub snippet: String,
    // The browser's DOM ranges count UTF-16 code units, not UTF-8 bytes.
    pub offset: usize,
    pub end_offset: usize,
}

struct IndexedBook {
    request_id: u32,
    chapters: Arc<[IndexedChapter]>,
}

/// A parsed book can finish while the frontend is still saving its current one.
/// Keep that visible index and the newest candidate separate. Only the frontend
/// knows whether a candidate reached the screen, so each query names its book.
#[derive(Default)]
pub struct BookIndex {
    latest_request: u32,
    visible: Option<IndexedBook>,
    candidate: Option<IndexedBook>,
}

impl BookIndex {
    pub fn begin_open(&mut self, request_id: u32, visible_request_id: Option<u32>) -> bool {
        if request_id <= self.latest_request {
            return false;
        }
        self.latest_request = request_id;

        if let Some(request_id) = visible_request_id {
            self.confirm_visible(request_id);
        }
        self.candidate = None;
        true
    }

    /// Release the previous visible book only when the frontend confirms this
    /// exact staged generation. Late confirmations cannot consume newer work.
    fn confirm_visible(&mut self, request_id: u32) {
        if self.candidate.as_ref().map(|entry| entry.request_id) == Some(request_id) {
            self.visible = self.candidate.take();
        }
    }

    pub fn stage(&mut self, request_id: u32, book: &Book) -> bool {
        if request_id != self.latest_request {
            return false;
        }
        self.candidate = Some(IndexedBook {
            request_id,
            chapters: book
                .chapters
                .iter()
                .enumerate()
                .map(|(index, chapter)| IndexedChapter {
                    index,
                    title: chapter.title.clone(),
                    content: chapter.content.clone(),
                    html_text: OnceLock::new(),
                })
                .collect(),
        });
        true
    }

    fn chapters(&self, request_id: u32) -> Option<Arc<[IndexedChapter]>> {
        [self.candidate.as_ref(), self.visible.as_ref()]
            .into_iter()
            .flatten()
            .find(|entry| entry.request_id == request_id)
            .map(|entry| Arc::clone(&entry.chapters))
    }
}

struct IndexedChapter {
    index: usize,
    title: Option<String>,
    content: ChapterContent,
    // Extract only the HTML chapters a search actually visits, once. Source
    // markup (including images) is shared with the book, not copied per query.
    html_text: OnceLock<(String, Vec<usize>)>,
}

impl IndexedChapter {
    fn text(&self) -> (&str, &[usize]) {
        match &self.content {
            ChapterContent::Html(html) => {
                let (text, boundaries) = self.html_text.get_or_init(|| extract_search_text(html));
                (text, boundaries)
            }
            ChapterContent::PlainText(text) => (text, &[]),
        }
    }
}

fn extract_search_text(html: &str) -> (String, Vec<usize>) {
    // Match the reader's HTML fragment context so decoding and element
    // construction (such as table text and entities) follow browser rules.
    let root =
        kuchikiki::parse_fragment(QualName::new(None, ns!(html), local_name!("div")), vec![])
            .one(html);
    let mut text = String::new();
    let mut boundaries = Vec::new();
    for edge in root.document_node.traverse() {
        let (node, entering) = match edge {
            NodeEdge::Start(node) => (node, true),
            NodeEdge::End(node) => (node, false),
        };
        if entering {
            if let Some(part) = node.as_text() {
                text.push_str(&part.borrow());
            }
        }
        if node.as_element().is_some_and(|el| {
            matches!(
                el.name.local.as_ref(),
                "article"
                    | "aside"
                    | "blockquote"
                    | "br"
                    | "dd"
                    | "details"
                    | "div"
                    | "dl"
                    | "dt"
                    | "figcaption"
                    | "figure"
                    | "footer"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "header"
                    | "hr"
                    | "li"
                    | "main"
                    | "nav"
                    | "ol"
                    | "p"
                    | "pre"
                    | "section"
                    | "summary"
                    | "table"
                    | "td"
                    | "th"
                    | "tr"
                    | "ul"
            )
        }) && !text.is_empty()
            && boundaries.last() != Some(&text.len())
        {
            // Do not join distinct words just because textContent omits block
            // separators. Keep offsets in the actual, unsplit DOM text.
            boundaries.push(text.len());
        }
    }
    (text, boundaries)
}

#[tauri::command]
pub async fn confirm_visible_book(
    book_index: tauri::State<'_, Mutex<BookIndex>>,
    request_id: u32,
) -> Result<(), String> {
    crate::state::recover_lock(book_index.inner()).confirm_visible(request_id);
    Ok(())
}

#[tauri::command]
pub async fn search_book(
    book_index: tauri::State<'_, Mutex<BookIndex>>,
    request_id: u32,
    query: String,
) -> Result<Vec<SearchResult>, String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(vec![]);
    }
    let chapters = crate::state::recover_lock(book_index.inner()).chapters(request_id);
    let Some(chapters) = chapters else {
        return Ok(vec![]);
    };
    let query = query.to_string();
    tauri::async_runtime::spawn_blocking(move || search_chapters(&chapters, &query))
        .await
        .map_err(|err| format!("failed to search book: {err}"))
}

#[derive(Clone, Copy, Default)]
struct Position {
    byte: usize,
    utf16: usize,
    starts_char: bool,
}

struct Query {
    pattern: Vec<char>,
    prefix: Vec<usize>,
    starts: Vec<Position>,
}

impl Query {
    fn new(query: &str) -> Self {
        let pattern: Vec<_> = query.chars().flat_map(char::to_lowercase).collect();
        let mut prefix = vec![0; pattern.len()];
        for i in 1..pattern.len() {
            let mut len = prefix[i - 1];
            while len > 0 && pattern[len] != pattern[i] {
                len = prefix[len - 1];
            }
            prefix[i] = len + usize::from(pattern[len] == pattern[i]);
        }
        Self {
            starts: vec![Position::default(); pattern.len()],
            pattern,
            prefix,
        }
    }

    /// Stream each lowercased scalar through a prefix matcher. The ring holds
    /// just enough source offsets to map the last query-length scalars back to
    /// bytes for snippets and UTF-16 for rendering. No chapter copy or per-start
    /// allocations. Return as soon as the caller has enough matches.
    fn scan(
        &mut self,
        text: &str,
        boundaries: &[usize],
        mut on_match: impl FnMut(Position, Position) -> bool,
    ) {
        let n = self.pattern.len();
        let mut matched = 0;
        let mut cursor = 0;
        let mut utf16 = 0;
        let mut boundaries = boundaries.iter().copied().peekable();
        for (byte, ch) in text.char_indices() {
            if boundaries.peek() == Some(&byte) {
                boundaries.next();
                matched = 0;
            }
            let mut lowercase = ch.to_lowercase().peekable();
            let mut starts_char = true;
            while let Some(folded) = lowercase.next() {
                self.starts[cursor] = Position {
                    byte,
                    utf16,
                    starts_char,
                };
                starts_char = false;
                cursor += 1;
                if cursor == n {
                    cursor = 0;
                }
                while matched > 0 && self.pattern[matched] != folded {
                    matched = self.prefix[matched - 1];
                }
                matched += usize::from(self.pattern[matched] == folded);
                if matched == n {
                    let start = self.starts[cursor];
                    if start.starts_char && lowercase.peek().is_none() {
                        let end = Position {
                            byte: byte + ch.len_utf8(),
                            utf16: utf16 + ch.len_utf16(),
                            starts_char: false,
                        };
                        if !on_match(start, end) {
                            return;
                        }
                        // Report non-overlapping matches, consistent with prior behavior.
                        matched = 0;
                    } else {
                        matched = self.prefix[matched - 1];
                    }
                }
            }
            utf16 += ch.len_utf16();
        }
    }
}

fn search_chapters(chapters: &[IndexedChapter], query: &str) -> Vec<SearchResult> {
    let mut matcher = Query::new(query);
    if matcher.pattern.is_empty() {
        return vec![];
    }
    let mut results = Vec::new();
    for chapter in chapters {
        let (text, boundaries) = chapter.text();
        matcher.scan(text, boundaries, |start, end| {
            let mut from = start.byte.saturating_sub(60);
            while !text.is_char_boundary(from) {
                from -= 1;
            }
            let mut to = end.byte.saturating_add(60).min(text.len());
            while !text.is_char_boundary(to) {
                to += 1;
            }
            results.push(SearchResult {
                chapter_index: chapter.index,
                chapter_title: chapter.title.clone(),
                snippet: text[from..to].to_string(),
                offset: start.utf16,
                end_offset: end.utf16,
            });
            results.len() < RESULT_LIMIT
        });
        if results.len() == RESULT_LIMIT {
            break;
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::book::{BookFormat, BookMetadata, Chapter};

    fn chapter(content: ChapterContent) -> IndexedChapter {
        IndexedChapter {
            index: 0,
            title: None,
            content,
            html_text: OnceLock::new(),
        }
    }

    fn plain(text: &str) -> IndexedChapter {
        chapter(ChapterContent::PlainText(text.into()))
    }

    fn test_book(text: &str) -> Book {
        Book {
            metadata: BookMetadata {
                title: text.into(),
                author: "".into(),
                cover_image: None,
            },
            chapters: vec![Chapter {
                index: 0,
                title: None,
                content: ChapterContent::PlainText(text.into()),
            }],
            format: BookFormat::Txt,
            file_path: "".into(),
        }
    }

    #[test]
    fn keeps_non_overlapping_ascii_matches_and_exact_occurrences() {
        let chapters = [plain("Banana banana BANANA")];
        let r = search_chapters(&chapters, "ana");
        assert_eq!(
            r.iter()
                .map(|r| (r.offset, r.end_offset))
                .collect::<Vec<_>>(),
            vec![(1, 4), (8, 11), (15, 18)]
        );
    }

    #[test]
    fn returns_rendered_utf16_ranges_for_entities_inline_markup_and_unicode() {
        let chapters = [chapter(ChapterContent::Html(
            "<p>&#x1f600; &#x130;stanbul <em>Tar</em>get &amp; extra.</p><p>Target</p>".into(),
        ))];
        let hits = search_chapters(&chapters, "target");
        let expected = "😀 İstanbul Target & extra.Target";
        let utf16 = expected.encode_utf16().collect::<Vec<_>>();
        assert_eq!(hits.len(), 2);
        let from = "😀 İstanbul ".encode_utf16().count();
        assert_eq!(hits[0].offset, from);
        assert_eq!(
            hits[1].offset,
            "😀 İstanbul Target & extra.".encode_utf16().count()
        );
        for hit in hits {
            assert_eq!(
                String::from_utf16(&utf16[hit.offset..hit.end_offset]).unwrap(),
                "Target"
            );
        }
        assert_eq!(search_chapters(&chapters, "i\u{307}stanbul").len(), 1);
        assert!(search_chapters(&chapters, "i").is_empty());
        assert!(search_chapters(&chapters, "extra.target").is_empty());
        assert_eq!(search_chapters(&chapters, "&").len(), 1);
    }

    #[test]
    fn hits_cap_without_indexing_later_chapters() {
        let chapters = [
            plain(&"a".repeat(100_000)),
            chapter(ChapterContent::Html("<p>a</p>".into())),
        ];
        let r = search_chapters(&chapters, "a");
        assert_eq!(r.len(), RESULT_LIMIT);
        assert_eq!(r.last().unwrap().offset, RESULT_LIMIT - 1);
        assert!(chapters[1].html_text.get().is_none());
    }

    #[test]
    fn candidate_order_and_failure_preserve_the_book_still_on_screen() {
        let mut index = BookIndex::default();
        assert!(index.begin_open(1, None));
        assert!(index.stage(1, &test_book("Visible book")));
        assert!(index.begin_open(3, Some(1)));
        assert!(!index.begin_open(2, Some(1)));
        assert!(!index.stage(2, &test_book("Late result")));
        assert!(index.chapters(2).is_none());

        // Parse 3 has failed: it never staged, but book 1 remains searchable.
        let visible = index.chapters(1).unwrap();
        assert!(Arc::ptr_eq(&visible, &index.chapters(1).unwrap()));
        assert_eq!(search_chapters(&visible, "Visible").len(), 1);

        // Parse 4 succeeds, but switching can still fail (e.g. a progress write).
        assert!(index.begin_open(4, Some(1)));
        assert!(index.stage(4, &test_book("Candidate")));
        assert!(index.chapters(1).is_some());
        assert!(index.chapters(4).is_some());
        assert!(index.begin_open(5, Some(1)));
        assert!(index.chapters(1).is_some());
        assert!(index.chapters(4).is_none());
    }

    #[test]
    fn exact_display_confirmation_releases_old_index_not_newer_candidate() {
        let mut index = BookIndex::default();
        assert!(index.begin_open(1, None));
        assert!(index.stage(1, &test_book("A")));
        index.confirm_visible(1);
        let old = Arc::downgrade(&index.chapters(1).unwrap());

        assert!(index.begin_open(2, Some(1)));
        assert!(index.stage(2, &test_book("B")));
        index.confirm_visible(1);
        assert!(index.chapters(1).is_some());
        assert!(index.chapters(2).is_some());

        index.confirm_visible(2);
        assert!(index.chapters(1).is_none());
        assert!(old.upgrade().is_none());
        assert!(index.chapters(2).is_some());

        assert!(index.begin_open(3, Some(2)));
        assert!(index.stage(3, &test_book("C")));
        index.confirm_visible(2);
        assert!(index.chapters(3).is_some());
        assert!(index.chapters(2).is_some());
        index.confirm_visible(3);
        assert!(index.chapters(2).is_none());
        assert!(index.chapters(3).is_some());
    }

    #[test]
    fn opening_again_before_display_confirmation_keeps_book_on_screen() {
        let mut index = BookIndex::default();
        assert!(index.begin_open(1, None));
        assert!(index.stage(1, &test_book("A")));
        index.confirm_visible(1);

        assert!(index.begin_open(2, Some(1)));
        assert!(index.stage(2, &test_book("B")));
        // C starts before the acknowledgement for the already displayed B arrives.
        assert!(index.begin_open(3, Some(2)));
        index.confirm_visible(2);
        assert!(index.chapters(1).is_none());
        assert!(index.chapters(2).is_some());
        // C fails and never stages. Its late/invalid acknowledgement cannot
        // replace B, whose index is also available to a following open.
        index.confirm_visible(3);
        assert!(index.chapters(2).is_some());
        assert!(index.begin_open(4, Some(2)));
        assert!(index.chapters(2).is_some());
    }
}
