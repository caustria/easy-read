use crate::state::StateStore;

#[tauri::command]
pub async fn update_progress(
    state: tauri::State<'_, StateStore>,
    file_path: String,
    chapter_index: usize,
    page_index: usize,
    title: String,
    author: String,
) -> Result<(), String> {
    state.update(|s| {
        let last_opened_changed = s.last_opened.as_deref() != Some(file_path.as_str());
        let inserted_record = !s.books.contains_key(&file_path);
        let record = s
            .books
            .entry(file_path.clone())
            .or_insert_with(|| crate::state::default_book_record(title.clone(), author.clone()));
        let progress_changed = record.last_chapter != chapter_index
            || record.last_page != page_index
            || record.title != title
            || record.author != author;
        if !inserted_record && !progress_changed && !last_opened_changed {
            return Ok(((), false));
        }
        record.last_chapter = chapter_index;
        record.last_page = page_index;
        record.title = title;
        record.author = author;
        s.last_opened = Some(file_path);
        Ok(((), true))
    })
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn save_session_state(
    state: tauri::State<'_, StateStore>,
    reader_mode: String,
    file_path: Option<String>,
    chapter_index: Option<usize>,
    page_index: Option<usize>,
    scroll_top: Option<f64>,
    title: Option<String>,
    author: Option<String>,
) -> Result<(), String> {
    state.update(|s| {
        let next_mode = match reader_mode.as_str() {
            "scroll" => String::from("scroll"),
            _ => String::from("paginated"),
        };
        let mut changed = false;
        if s.preferences.reader_mode.as_deref() != Some(next_mode.as_str()) {
            s.preferences.reader_mode = Some(next_mode);
            changed = true;
        }

        if let (Some(file_path), Some(chapter_index), Some(page_index), Some(title), Some(author)) =
            (file_path, chapter_index, page_index, title, author)
        {
            let last_opened_changed = s.last_opened.as_deref() != Some(file_path.as_str());
            let inserted_record = !s.books.contains_key(&file_path);
            let record = s.books.entry(file_path.clone()).or_insert_with(|| {
                crate::state::default_book_record(title.clone(), author.clone())
            });
            let next_scroll_top = scroll_top
                .filter(|value| value.is_finite())
                .map(|value| value.max(0.0));
            let scroll_changed = next_scroll_top
                .map(|value| (record.last_scroll_top - value).abs() > f64::EPSILON)
                .unwrap_or(false);
            let progress_changed = record.last_chapter != chapter_index
                || record.last_page != page_index
                || scroll_changed
                || record.title != title
                || record.author != author;

            if inserted_record || progress_changed || last_opened_changed {
                record.last_chapter = chapter_index;
                record.last_page = page_index;
                if let Some(value) = next_scroll_top {
                    record.last_scroll_top = value;
                }
                record.title = title;
                record.author = author;
                s.last_opened = Some(file_path);
                changed = true;
            }
        }

        if !changed {
            return Ok(((), false));
        }
        Ok(((), true))
    })
}

#[tauri::command]
pub fn get_book_record(
    state: tauri::State<'_, StateStore>,
    file_path: String,
) -> Option<crate::state::BookRecord> {
    state.read().books.get(&file_path).cloned()
}
