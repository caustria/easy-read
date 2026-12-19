use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex, MutexGuard, PoisonError,
};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn recover_lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct AppState {
    pub last_opened: Option<String>,
    pub books: HashMap<String, BookRecord>,
    pub preferences: UserPreferences,
}

pub struct StateStore {
    state: Mutex<Arc<AppState>>,
    writer: Mutex<()>,
    data_dir: PathBuf,
    pub state_recovered: bool,
    pub writes_blocked: bool,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct BookRecord {
    pub title: String,
    pub author: String,
    pub last_chapter: usize,
    pub last_page: usize,
    #[serde(default)]
    pub last_scroll_top: f64,
    pub bookmarks: Vec<Bookmark>,
    pub highlights: Vec<Highlight>,
    #[serde(default)]
    pub quotes: Vec<Quote>,
}

pub fn default_book_record(title: String, author: String) -> BookRecord {
    BookRecord {
        title,
        author,
        last_chapter: 0,
        last_page: 0,
        last_scroll_top: 0.0,
        bookmarks: vec![],
        highlights: vec![],
        quotes: vec![],
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Bookmark {
    pub chapter_index: usize,
    pub page_index: usize,
    pub label: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Highlight {
    pub chapter_index: usize,
    pub start_offset: usize,
    pub end_offset: usize,
    pub color: String,
    pub note: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Quote {
    pub id: String,
    pub chapter_index: usize,
    pub text: String,
    pub note: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct BookHistoryEntry {
    pub file_path: String,
    pub title: String,
    pub author: String,
    pub last_chapter: usize,
    pub last_page: usize,
    pub has_bookmarks: bool,
    pub has_quotes: bool,
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct UserPreferences {
    pub font_size: Option<f32>,
    pub theme: Option<String>,
    pub font_family: Option<String>,
    pub line_height: Option<f32>,
    pub text_align: Option<String>,
    pub reader_mode: Option<String>,
}

impl StateStore {
    pub fn load(data_dir: PathBuf) -> Self {
        let path = data_dir.join("state.json");
        let (state, state_recovered, writes_blocked) = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(state) => (state, false, false),
                Err(err) => match write_unique(&data_dir, "state.json.corrupt", &bytes) {
                    Ok(backup) => {
                        eprintln!("Backed up corrupt state to {}: {err}", backup.display());
                        (AppState::default(), true, false)
                    }
                    Err(backup_err) => {
                        eprintln!(
                            "Cannot back up corrupt state {}; writes disabled: {backup_err}",
                            path.display()
                        );
                        (AppState::default(), false, true)
                    }
                },
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // A broken symlink is not a first run; preserve the existing entry.
                match fs::symlink_metadata(&path) {
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        (AppState::default(), false, false)
                    }
                    _ => (AppState::default(), false, true),
                }
            }
            Err(err) => {
                eprintln!(
                    "Cannot read state {}; writes disabled: {err}",
                    path.display()
                );
                (AppState::default(), false, true)
            }
        };
        Self {
            state: Mutex::new(Arc::new(state)),
            writer: Mutex::new(()),
            data_dir,
            state_recovered,
            writes_blocked,
        }
    }

    pub fn read(&self) -> Arc<AppState> {
        Arc::clone(&recover_lock(&self.state))
    }

    /// Publish a mutation to memory only after the on-disk replacement succeeds.
    /// Writers take turns; readers retain the last committed snapshot without
    /// waiting for serialization, fsync, or replacement.
    pub fn update<T>(
        &self,
        change: impl FnOnce(&mut AppState) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        let _writer = recover_lock(&self.writer);
        let mut staged = (*self.read()).clone();
        let (result, changed) = change(&mut staged)?;
        if changed {
            if self.writes_blocked {
                return Err("Saved state could not be opened or backed up. Easy Read is protecting the original file; fix its access and restart to enable saving.".into());
            }
            save_state(&self.data_dir, &staged)?;
            *recover_lock(&self.state) = Arc::new(staged);
        }
        Ok(result)
    }
}

fn open_private_new(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

pub(crate) fn write_unique(dir: &Path, prefix: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    loop {
        let count = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{prefix}-{stamp}-{}-{count}", std::process::id()));
        let mut file = match open_private_new(&path) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            other => other?,
        };
        let result = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        if let Err(err) = result {
            let _ = fs::remove_file(&path);
            return Err(err);
        }
        return Ok(path);
    }
}

#[cfg(windows)]
fn replace_file_windows(temp_path: &Path, path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let temp_wide: Vec<u16> = temp_path.as_os_str().encode_wide().chain(Some(0)).collect();
    let path_wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let flags = MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH;
    let result = unsafe { MoveFileExW(temp_wide.as_ptr(), path_wide.as_ptr(), flags) };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn replace_state_file(temp_path: &Path, path: &Path) -> std::io::Result<()> {
    match replace_file_windows(temp_path, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            std::thread::sleep(std::time::Duration::from_millis(75));
            replace_file_windows(temp_path, path)
        }
    }
}

#[cfg(not(windows))]
fn replace_state_file(temp_path: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::rename(temp_path, path)
}

fn save_state(app_data_dir: &Path, state: &AppState) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(state)
        .map_err(|err| format!("failed to serialize state: {err}"))?;
    fs::create_dir_all(app_data_dir).map_err(|err| {
        format!(
            "failed to create data directory {}: {err}",
            app_data_dir.display()
        )
    })?;

    let path = app_data_dir.join("state.json");
    let temp_path = write_unique(app_data_dir, "state.json.tmp", &json).map_err(|err| {
        format!(
            "failed to write temporary reading state in {}: {err}",
            app_data_dir.display()
        )
    })?;
    if let Err(err) = replace_state_file(&temp_path, &path) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "failed to replace state file {}: {err}",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT_TEST: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "easy-read-state-test-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT_TEST.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            for entry in fs::read_dir(&self.0).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let _ = fs::remove_dir(&path);
                } else {
                    let _ = fs::remove_file(&path);
                }
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    fn toggle(store: &StateStore) -> Result<bool, String> {
        store.update(|state| {
            let record = state
                .books
                .entry("same-book.txt".into())
                .or_insert_with(|| default_book_record("Test title".into(), "Test author".into()));
            let added = if record.bookmarks.is_empty() {
                record.bookmarks.push(Bookmark {
                    chapter_index: 2,
                    page_index: 4,
                    label: None,
                });
                true
            } else {
                record.bookmarks.clear();
                false
            };
            Ok((added, true))
        })
    }

    #[test]
    fn failed_replace_does_not_publish_or_leave_a_temp_and_retry_toggles_once() {
        let dir = TestDir::new();
        let store = StateStore::load(dir.0.clone());
        let path = dir.0.join("state.json");
        fs::create_dir(&path).unwrap();
        assert!(toggle(&store).is_err());
        assert!(store.read().books.is_empty());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);

        fs::remove_dir(&path).unwrap();
        assert!(toggle(&store).unwrap());
        let disk = StateStore::load(dir.0.clone());
        assert_eq!(
            disk.read().books["same-book.txt"].bookmarks[0].page_index,
            4
        );
    }

    #[test]
    fn startup_does_not_replace_an_unreadable_original() {
        let dir = TestDir::new();
        let path = dir.0.join("state.json");
        fs::create_dir(&path).unwrap();
        let store = StateStore::load(dir.0.clone());
        assert!(store.writes_blocked);
        assert!(!store.state_recovered);
        assert!(toggle(&store).is_err());
        assert!(store.read().books.is_empty());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn corrupt_non_utf8_state_is_backed_up_byte_exact_before_replacement() {
        let dir = TestDir::new();
        let path = dir.0.join("state.json");
        let original = b"{\xff\x00incomplete";
        fs::write(&path, original).unwrap();
        let store = StateStore::load(dir.0.clone());
        assert!(store.state_recovered);
        assert!(!store.writes_blocked);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(toggle(&store).unwrap());

        let backup = fs::read_dir(&dir.0)
            .unwrap()
            .flatten()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("state.json.corrupt-")
            })
            .unwrap();
        assert_eq!(fs::read(backup.path()).unwrap(), original);
        assert!(!StateStore::load(dir.0.clone()).state_recovered);
    }

    #[test]
    fn readers_see_the_committed_snapshot_without_waiting_for_a_writer() {
        use std::{sync::mpsc, thread, time::Duration};

        let dir = TestDir::new();
        let store = Arc::new(StateStore::load(dir.0.clone()));
        let (editing, wait_editing) = mpsc::channel();
        let (release, wait_release) = mpsc::channel();
        let writer_store = store.clone();
        let writer = thread::spawn(move || {
            writer_store
                .update(|state| {
                    state.last_opened = Some("new-book.epub".into());
                    editing.send(()).unwrap();
                    wait_release.recv().unwrap();
                    Ok(((), true))
                })
                .unwrap();
        });
        wait_editing.recv_timeout(Duration::from_secs(3)).unwrap();

        let (snapshot, wait_snapshot) = mpsc::channel();
        let reader_store = store.clone();
        let reader = thread::spawn(move || {
            snapshot
                .send(reader_store.read().last_opened.clone())
                .unwrap();
        });
        let observed = wait_snapshot.recv_timeout(Duration::from_secs(2));
        release.send(()).unwrap();
        writer.join().unwrap();
        reader.join().unwrap();

        assert_eq!(observed.unwrap(), None);
        assert_eq!(store.read().last_opened.as_deref(), Some("new-book.epub"));
    }

    #[test]
    fn no_op_does_not_create_state_file() {
        let dir = TestDir::new();
        let store = StateStore::load(dir.0.clone());
        store.update(|_| Ok(((), false))).unwrap();
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn older_file_without_scroll_or_quotes_remains_readable() {
        let dir = TestDir::new();
        fs::write(
            dir.0.join("state.json"),
            r#"{"last_opened":"same-book.txt","books":{"same-book.txt":{"title":"Older","author":"","last_chapter":3,"last_page":2,"bookmarks":[],"highlights":[]}},"preferences":{"theme":"sepia"}}"#,
        ).unwrap();
        let store = StateStore::load(dir.0.clone());
        assert!(!store.state_recovered);
        let state = store.read();
        let old = &state.books["same-book.txt"];
        assert_eq!(old.last_chapter, 3);
        assert_eq!(old.last_scroll_top, 0.0);
        assert!(old.quotes.is_empty());
    }
}
