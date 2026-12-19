use std::sync::Mutex;

use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub async fn pick_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let file = app
        .dialog()
        .file()
        .add_filter("Books", &["epub", "txt", "md"])
        .blocking_pick_file();

    Ok(file.map(|p| p.to_string()))
}

#[tauri::command]
pub async fn open_book(
    book_index: tauri::State<'_, Mutex<super::search::BookIndex>>,
    path: String,
    request_id: u32,
    visible_request_id: Option<u32>,
) -> Result<crate::models::book::Book, String> {
    use crate::adapters::epub::EpubAdapter;
    use crate::models::book::BookAdapter;

    if !crate::state::recover_lock(book_index.inner()).begin_open(request_id, visible_request_id) {
        return Err("A newer book was requested.".into());
    }

    let book = tauri::async_runtime::spawn_blocking(move || {
        let path_obj = std::path::PathBuf::from(path);
        let ext = path_obj
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase());
        match ext.as_deref() {
            Some("epub") => EpubAdapter::parse(&path_obj).map_err(|e| e.to_string()),
            Some("txt") | Some("md") => {
                crate::adapters::txt::TxtAdapter::parse(&path_obj).map_err(|e| e.to_string())
            }
            Some("pdf") => {
                Err("PDF files are not supported. Supported formats: .epub, .txt, .md".into())
            }
            _ => Err("Unsupported format. Supported: .epub, .txt, .md".into()),
        }
    })
    .await
    .map_err(|err| format!("failed to parse book: {err}"))??;

    let mut idx = crate::state::recover_lock(book_index.inner());
    if !idx.stage(request_id, &book) {
        return Err("A newer book was requested.".into());
    }

    Ok(book)
}
