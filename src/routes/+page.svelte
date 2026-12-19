<script>
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { onMount, onDestroy, tick } from "svelte";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { confirm } from "@tauri-apps/plugin-dialog";
  import { createBookLoadGate, createCheckpointWriter, createWriteQueue, prepareBookSwitch } from "$lib/persistence.js";
  import {
    calculateOverallProgress as calculateProgressPercent,
    calculatePageCount,
    calculatePageOffset,
    calculatePageStep,
    clampIndex,
    clampNonNegativeInteger,
    clampPage,
    nextReadingPosition,
    positionFromPercent,
    previousReadingPosition,
  } from "$lib/pagination.js";
  import {
    findTextRange,
    getTextOffset,
    isValidTextRange,
    unwrapMark,
    unwrapMarks,
    wrapTextRange,
  } from "$lib/textRanges.js";
  import "$lib/reader.css";
  import BookmarksPanel from "$lib/components/BookmarksPanel.svelte";
  import DragOverlay from "$lib/components/DragOverlay.svelte";
  import HighlightContextMenu from "$lib/components/HighlightContextMenu.svelte";
  import HighlightSelectionPopup from "$lib/components/HighlightSelectionPopup.svelte";
  import HistoryModal from "$lib/components/HistoryModal.svelte";
  import HotkeysModal from "$lib/components/HotkeysModal.svelte";
  import QuotesPanel from "$lib/components/QuotesPanel.svelte";
  import ReaderView from "$lib/components/ReaderView.svelte";
  import SearchPanel from "$lib/components/SearchPanel.svelte";
  import SettingsPanel from "$lib/components/SettingsPanel.svelte";
  import TocPanel from "$lib/components/TocPanel.svelte";
  import WelcomeView from "$lib/components/WelcomeView.svelte";

  /**
   * @typedef {{ title: string, author: string, cover_image?: string | null }} BookMetadata
   * @typedef {{ Html?: string, PlainText?: string }} ChapterContent
   * @typedef {{ title?: string | null, content: ChapterContent }} Chapter
   * @typedef {{ metadata: BookMetadata, chapters: Chapter[] }} Book
   * @typedef {{ chapter_index: number, page_index: number, label?: string | null }} Bookmark
   * @typedef {{ chapter_index: number, start_offset: number, end_offset: number, color: string, note?: string | null }} Highlight
   * @typedef {{ id: string, chapter_index: number, text: string, note?: string | null }} Quote
   * @typedef {{ last_chapter: number, last_page: number, last_scroll_top?: number | null, title: string, author: string, bookmarks?: Bookmark[], highlights?: Highlight[], quotes?: Quote[] }} BookRecord
   * @typedef {{ font_size?: number | null, theme?: Theme | null, font_family?: FontFamily | null, line_height?: number | null, text_align?: TextAlign | null, reader_mode?: ReaderMode | null } & Record<string, string | number | null | undefined>} Preferences
   * @typedef {{ preferences?: Preferences, last_opened?: string | null, books?: Record<string, BookRecord>, state_recovered?: boolean, state_writes_blocked?: boolean }} AppState
   * @typedef {{ filePath: string, chapterIndex: number, pageIndex: number, scrollTop: number | null, readerMode: ReaderMode, title: string, author: string }} ProgressSnapshot
   * @typedef {{ chapter_index: number, chapter_title?: string | null, snippet: string, offset: number, end_offset: number }} SearchResult
   * @typedef {{ file_path: string, title: string, author: string, last_chapter: number, has_bookmarks?: boolean, has_quotes?: boolean }} HistoryEntry
   * @typedef {{ x: number, y: number, start: number, end: number, text: string }} SelectionPopup
   * @typedef {{ x: number, y: number, text: string }} HighlightContextMenu
   * @typedef {{ text: string, kind: "quote" } | { start: number, end: number, kind: "search" }} PendingTextCue
   * @typedef {"toc" | "bookmarks" | "settings" | "search" | "quotes" | "hotkeys" | "history"} Panel
   * @typedef {"book" | "bookmarks" | "quotes"} SearchMode
   * @typedef {"serif" | "sans" | "mono"} FontFamily
   * @typedef {"left" | "justify"} TextAlign
   * @typedef {"light" | "dark" | "sepia"} Theme
   * @typedef {"paginated" | "scroll"} ReaderMode
   * @typedef {() => void} Unlisten
   */

  const isMac = typeof navigator !== "undefined" && navigator.userAgent.includes("Mac");
  const bookLoadGate = createBookLoadGate();
  /** @type {number | null} */
  let activeBookRequestId = null;

  // ── Core reading state ──
  /** @type {Book | null} */
  let book = $state(null);
  /** @type {string | null} */
  let currentBookPath = $state(null);
  let currentChapterIndex = $state(0);
  let currentPage = $state(0);
  let totalPages = $state(1);

  // ── Typography preferences ──
  let fontSize = $state(18);
  let lineHeight = $state(1.6);
  /** @type {FontFamily} */
  let fontFamily = $state("serif"); // "serif" | "sans" | "mono"
  /** @type {TextAlign} */
  let textAlign = $state("left");   // "left" | "justify"
  /** @type {Theme} */
  let theme = $state("light");      // "light" | "dark" | "sepia"

  // ── UI panel state ──
  /** @type {Panel | null} */
  let activePanel = $state(null); // "toc" | "bookmarks" | "settings" | "search" | "quotes" | "hotkeys" | "history"
  let scrollMode = $state(false);
  let isDragOver = $state(false);
  let isDragBad = $state(false);
  let isFullscreen = $state(false);
  let controlsVisible = $state(true);
  /** @type {number | null} */
  let controlsHideTimer = null;
  /** @type {number | null} */
  let saveProgressTimer = null;
  /** @type {number | null} */
  let scrollSessionSaveTimer = null;
  /** @type {number | null} */
  let layoutSettlingTimer = null;
  /** @type {number | null} */
  let contentResizeTimer = null;
  let layoutSettlingVersion = 0;
  let paginationRequestVersion = 0;
  let pendingProgressSave = false;
  /** @type {number | null} */
  let pendingLastPageChapterIndex = null;
  /** @type {number | null} */
  let pendingScrollTopRestore = null;
  let pendingScrollProjection = false;
  /** @type {Record<string, string | number | null | undefined>} */
  let savedPreferences = {};
  /** @type {Map<string, string>} */
  const pendingPreferences = new Map();
  const touchedPreferences = new Set();
  const writeQueue = createWriteQueue();
  const writeCheckpoint = createCheckpointWriter(
    writeQueue,
    /** @param {ProgressSnapshot} checkpoint */
    (checkpoint) => invoke("save_session_state", checkpoint),
  );
  let stateWritesBlocked = false;
  let layoutSettling = false;
  let scrubbing = $state(false);
  let wheelDeltaAccumulator = 0;
  let wheelCooldownUntil = 0;
  /** @type {HTMLDivElement | null} */
  let progressTrackEl = $state(null);

  // ── Bookmarks & app state ──
  /** @type {Bookmark[]} */
  let bookmarks = $state([]);
  let error = $state("");
  /** @type {number | null} */
  let errorToastTimer = null;

  // ── Search ──
  let searchQuery = $state("");
  /** @type {SearchResult[]} */
  let searchResults = $state([]);
  /** @type {HTMLInputElement | null} */
  let searchInputEl = $state(null);
  /** @type {PendingTextCue | null} */
  let pendingTextCue = $state(null);
  let searchTrigger = $state(0);        // incremented on each result click to force effect re-run
  let currentMatchIndex = $state(-1);   // which result we're currently on
  let showResults = $state(false);      // show dropdown only while actively typing
  /** @type {number | null} */
  let searchTimer = null;
  let searchRequestId = 0;
  let searchNavigateRequestId = -1;

  // ── Highlights ──
  /** @type {Highlight[]} */
  let highlights = $state([]);
  /** @type {SelectionPopup | null} */
  let selectionPopup = $state(null);

  // ── Quotes ──
  /** @type {Quote[]} */
  let quotes = $state([]);
  /** @type {HistoryEntry[]} */
  let historyEntries = $state([]);
  /** @type {HighlightContextMenu | null} */
  let highlightCtxMenu = $state(null); // { x, y, text } for right-click on highlight

  // ── Search mode ──
  /** @type {SearchMode} */
  let searchMode = $state("book"); // "book" | "bookmarks" | "quotes"

  // ── DOM refs ──
  /** @type {HTMLDivElement | null} */
  let readerEl = $state(null);
  /** @type {HTMLElement | null} */
  let readingArea = $state(null);
  let containerHeight = $state(0);
  let contentHeight = $state(0);
  let lineHeightPx = $state(1);

  // ── Derived ──
  let pageStep = $derived(calculatePageStep(containerHeight, fontSize, lineHeightPx));
  let pageOffset = $derived(calculatePageOffset(contentHeight, containerHeight, pageStep, currentPage));
  let isCurrentPageBookmarked = $derived(
    bookmarks.some(b => b.chapter_index === currentChapterIndex && b.page_index === currentPage)
  );
  let currentChapter = $derived(getCurrentChapter(book, currentChapterIndex));
  let chapterHtml = $derived(getChapterHtml(currentChapter));

  let overallProgress = $derived(
    calculateProgressPercent(chapterCount(), currentChapterIndex, currentPage, totalPages)
  );

  let filteredBookmarks = $derived.by(() => {
    if (searchMode !== "bookmarks") return [];
    const q = searchQuery.toLowerCase();
    return bookmarks.filter(b => !q || (b.label ?? "").toLowerCase().includes(q));
  });

  let filteredQuotes = $derived.by(() => {
    if (searchMode !== "quotes") return [];
    const q = searchQuery.toLowerCase();
    return quotes.filter(qt => !q || qt.text.toLowerCase().includes(q));
  });

  /** @type {Unlisten[]} */
  let unlistens = [];
  let isClosing = $state(false);
  let switchingSeq = $state(0);

  onMount(async () => {
    const supported = new Set(['.epub', '.txt', '.md']);
    const ul1 = await listen("tauri://drag-drop", async (event) => {
      isDragOver = false;
      isDragBad = false;
      const paths = event.payload?.paths;
      if (paths?.length > 0) await loadBook(paths[0]);
    });
    const ul2 = await listen("tauri://drag-enter", (event) => {
      const paths = event.payload?.paths;
      if (paths?.length > 0) {
        const ext = paths[0].toLowerCase().match(/\.[^.]+$/)?.[0] ?? '';
        isDragBad = !supported.has(ext);
      } else {
        isDragBad = false;
      }
      isDragOver = true;
    });
    const ul3 = await listen("tauri://drag-leave", () => { isDragOver = false; isDragBad = false; });
    const appWindow = getCurrentWindow();
    const closeUnlisten = await appWindow.onCloseRequested(async (event) => {
      event.preventDefault();
      if (isClosing) return;
      isClosing = true;
      bookLoadGate.begin();
      try {
        try {
          await persistSessionState();
          await flushPreferenceWrites();
        } catch (err) {
          await writeQueue.drain();
          showErrorToast(errorMessage(err, "Could not save reading progress or preferences."));
          const discard = await confirm(
            "Easy Read couldn't save your latest reading progress or preferences. Keep the window open to retry, or close without those changes.",
            { kind: "warning", okLabel: "Close anyway", cancelLabel: "Keep open" },
          );
          if (!discard) return;
        }
        await appWindow.destroy();
      } catch (err) {
        showErrorToast(errorMessage(err, "Could not close Easy Read."));
      } finally {
        isClosing = false;
      }
    });
    unlistens = [ul1, ul2, ul3, closeUnlisten];
    document.addEventListener("keydown", handleKeydown);

    try {
      const state = /** @type {AppState} */ (await invoke("get_state"));
      stateWritesBlocked = state.state_writes_blocked === true;
      if (stateWritesBlocked) {
        showErrorToast("Easy Read could not read or back up state.json. The original file was left alone, and saving is disabled until you fix access and restart.");
      } else if (state.state_recovered) {
        showErrorToast("Your saved reading state was corrupt, so Easy Read started fresh and kept a backup beside state.json.");
      }
      const prefs = state.preferences ?? {};
      if (prefs.font_size && !touchedPreferences.has("font_size")) fontSize = prefs.font_size;
      if (prefs.theme && !touchedPreferences.has("theme")) theme = prefs.theme;
      if (prefs.font_family && !touchedPreferences.has("font_family")) fontFamily = prefs.font_family;
      if (prefs.line_height && !touchedPreferences.has("line_height")) lineHeight = prefs.line_height;
      if (prefs.text_align && !touchedPreferences.has("text_align")) textAlign = prefs.text_align;
      if (!touchedPreferences.has("reader_mode")) scrollMode = prefs.reader_mode === "scroll";
      for (const key of ["font_size", "theme", "font_family", "line_height", "text_align", "reader_mode"]) {
        if (!touchedPreferences.has(key)) savedPreferences[key] = prefs[key] ?? null;
      }

      if (state.last_opened && bookLoadGate.canAutoResume() && !isClosing) {
        await loadBook(state.last_opened, true);
      }
    } catch (err) {
      showErrorToast(errorMessage(err, "Could not load saved reading state."));
    }
  });

  onDestroy(() => {
    unlistens.forEach(u => u());
    document.removeEventListener("keydown", handleKeydown);
    clearPendingSearch();
    if (saveProgressTimer !== null) clearTimeout(saveProgressTimer);
    if (scrollSessionSaveTimer !== null) clearTimeout(scrollSessionSaveTimer);
    if (layoutSettlingTimer !== null) clearTimeout(layoutSettlingTimer);
    if (contentResizeTimer !== null) clearTimeout(contentResizeTimer);
    if (errorToastTimer !== null) clearTimeout(errorToastTimer);
  });

  // Apply theme attribute to <html>
  $effect(() => {
    document.documentElement.setAttribute("data-theme", theme);
  });

  // Sync typography CSS variables to :root
  $effect(() => {
    const root = document.documentElement;
    root.style.setProperty("--font-size-reading", `${fontSize}px`);
    root.style.setProperty("--line-height-reading", String(lineHeight));
    root.style.setProperty("--font-current", fontFamilyStack(fontFamily));
    root.style.setProperty("--text-align-reading", textAlign);
  });

  /**
   * @param {Book | null} bookValue
   * @param {number} chapterIndex
   * @returns {Chapter | null}
   */
  function getCurrentChapter(bookValue, chapterIndex) {
    return bookValue?.chapters?.[chapterIndex] ?? null;
  }

  /** @param {FontFamily} f */
  function fontFamilyStack(f) {
    if (f === "sans") return '"Easy Read UI", system-ui, sans-serif';
    if (f === "mono") return '"Easy Read Mono", Consolas, monospace';
    return '"Easy Read Serif", serif';
  }

  /**
   * @param {Chapter | null} chapter
   * @returns {string | null}
   */
  function getChapterHtml(chapter) {
    if (!chapter) return null;
    const c = chapter.content;
    if (c.Html !== undefined) {
      return c.Html;
    }
    if (c.PlainText !== undefined) {
      return `<pre class="plain-text-chapter">${escapeHtml(c.PlainText)}</pre>`;
    }
    return null;
  }

  /** @param {string} s */
  function escapeHtml(s) {
    return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  }

  /**
   * @param {unknown} err
   * @param {string} fallback
   */
  function errorMessage(err, fallback) {
    if (typeof err === "string" && err.trim()) return err;
    if (err instanceof Error && err.message) return err.message;
    return fallback;
  }

  /** @param {string} message */
  function showErrorToast(message) {
    error = message;
    if (errorToastTimer !== null) clearTimeout(errorToastTimer);
    errorToastTimer = setTimeout(() => {
      errorToastTimer = null;
      if (error === message) error = "";
    }, 4000);
  }

  function clearErrorToast() {
    if (errorToastTimer !== null) clearTimeout(errorToastTimer);
    errorToastTimer = null;
    error = "";
  }

  // Track reading area height
  $effect(() => {
    const area = readingArea;
    if (!area) return;
    const update = () => { containerHeight = area.clientHeight; };
    const ro = new ResizeObserver(update);
    ro.observe(area);
    update();
    return () => ro.disconnect();
  });

  // Track rendered content growth after fonts/images settle.
  $effect(() => {
    const content = readerEl;
    if (!content) return;
    const ro = new ResizeObserver(() => scheduleContentRecalc());
    ro.observe(content);
    return () => {
      ro.disconnect();
      if (contentResizeTimer !== null) {
        clearTimeout(contentResizeTimer);
        contentResizeTimer = null;
      }
    };
  });

  // Wheel-to-page in paginated mode (must be non-passive to call preventDefault)
  $effect(() => {
    const area = readingArea;
    if (!area) return;
    area.addEventListener('wheel', handleReaderWheel, { passive: false });
    return () => area.removeEventListener('wheel', handleReaderWheel);
  });

  // Repaginate on content/font/height change
  $effect(() => {
    void chapterHtml;
    void fontSize;
    void lineHeight;
    void fontFamily;
    void containerHeight;
    void scrollMode;
    const version = ++paginationRequestVersion;
    tick()
      .then(waitForFonts)
      .then(() => {
        if (version === paginationRequestVersion) recalcPages();
      });
  });

  // Scroll mode: track scroll position → currentPage
  $effect(() => {
    const area = readingArea;
    if (!scrollMode || !area) return;
    const onScroll = () => {
      if (containerHeight === 0) return;
      const maxOffset = Math.max(0, contentHeight - containerHeight);
      const rawPage = maxOffset > 0 && area.scrollTop >= maxOffset - 1
        ? totalPages - 1
        : Math.floor(area.scrollTop / pageStep);
      const page = clampPage(rawPage, totalPages);
      if (page !== currentPage) {
        setReadingPosition(
          { chapterIndex: currentChapterIndex, pageIndex: page },
          { save: false, restore: false }
        );
      }
      scheduleScrollSessionStateSave();
    };
    area.addEventListener('scroll', onScroll, { passive: true });
    return () => area.removeEventListener('scroll', onScroll);
  });

  // Scroll mode: restore scroll position on chapter load or mode toggle
  $effect(() => {
    void chapterHtml;
    void scrollMode;
    if (!scrollMode) return;
    tick().then(scrollToCurrentPage);
  });

  async function waitForFonts() {
    const fonts = document.fonts;
    if (!fonts?.ready) return;
    try {
      await fonts.ready;
    } catch (_) {}
  }

  function measureLineHeightPx() {
    if (!readerEl) return Math.max(1, fontSize * lineHeight);
    const computed = getComputedStyle(readerEl);
    const parsed = Number.parseFloat(computed.lineHeight);
    return Number.isFinite(parsed) && parsed > 0
      ? parsed
      : Math.max(1, fontSize * lineHeight);
  }

  function scheduleContentRecalc() {
    if (scrollMode || !readerEl || containerHeight === 0) return;
    if (contentResizeTimer !== null) clearTimeout(contentResizeTimer);
    contentResizeTimer = setTimeout(() => {
      contentResizeTimer = null;
      recalcPages();
    }, 100);
  }

  /**
   * @param {number} [releaseDelay]
   * @returns {number}
   */
  function beginLayoutSettling(releaseDelay = 250) {
    const version = ++layoutSettlingVersion;
    layoutSettling = true;
    if (saveProgressTimer !== null) {
      clearTimeout(saveProgressTimer);
      saveProgressTimer = null;
      pendingProgressSave = true;
    }
    if (layoutSettlingTimer !== null) clearTimeout(layoutSettlingTimer);
    layoutSettlingTimer = setTimeout(() => finishLayoutSettling(version), releaseDelay);
    return version;
  }

  /** @param {number} [version] */
  function finishLayoutSettling(version = layoutSettlingVersion) {
    if (version !== layoutSettlingVersion) return;
    if (layoutSettlingTimer !== null) clearTimeout(layoutSettlingTimer);
    layoutSettlingTimer = null;
    layoutSettling = false;
    if (pendingProgressSave) {
      pendingProgressSave = false;
      scheduleSaveProgress(250);
    }
  }

  /** @returns {number} */
  function chapterCount() {
    return book?.chapters.length ?? 0;
  }

  /**
   * @param {number} targetChapterIndex
   * @param {number} requestedPageIndex
   */
  function pageCountForTarget(targetChapterIndex, requestedPageIndex) {
    if (targetChapterIndex === currentChapterIndex) return totalPages;
    return Math.max(1, clampNonNegativeInteger(requestedPageIndex) + 1);
  }

  /**
   * @param {{ chapterIndex: number, pageIndex: number }} position
   * @param {{ save?: boolean, restore?: boolean, pendingLayout?: boolean, preservePendingLastPage?: boolean }} [options]
   */
  function setReadingPosition(position, options = {}) {
    const chapters = chapterCount();
    if (chapters <= 0) return false;
    const chapterIndex = clampIndex(position.chapterIndex, chapters);
    if (!options.preservePendingLastPage && pendingLastPageChapterIndex !== null) {
      pendingLastPageChapterIndex = null;
    }
    const targetPageCount = options.pendingLayout
      ? Math.max(1, clampNonNegativeInteger(position.pageIndex) + 1)
      : pageCountForTarget(chapterIndex, position.pageIndex);
    const pageIndex = clampPage(position.pageIndex, targetPageCount);
    const changed = chapterIndex !== currentChapterIndex || pageIndex !== currentPage;
    currentChapterIndex = chapterIndex;
    currentPage = pageIndex;
    if (!scrollMode || (options.restore ?? true)) {
      if (scrollMode && changed && pendingScrollTopRestore === null) pendingScrollProjection = true;
      tick().then(scrollToCurrentPage);
    }
    if (options.save) requestProgressSave(true);
    return changed;
  }

  /** @param {boolean} [immediate] */
  function requestProgressSave(immediate = false) {
    if (layoutSettling) {
      pendingProgressSave = true;
      return;
    }
    if (immediate) saveProgress();
    else scheduleSaveProgress();
  }

  function recalcPages() {
    if (!readerEl || containerHeight === 0) return;
    const settlingVersion = beginLayoutSettling();
    const measuredLineHeight = measureLineHeightPx();
    lineHeightPx = measuredLineHeight;
    const effectivePageStep = calculatePageStep(containerHeight, fontSize, measuredLineHeight);
    contentHeight = readerEl.scrollHeight;
    const pages = calculatePageCount(contentHeight, effectivePageStep, containerHeight);
    totalPages = pages;
    const shouldLandOnLastPage = pendingLastPageChapterIndex === currentChapterIndex;
    if (shouldLandOnLastPage) pendingLastPageChapterIndex = null;
    const changed = setReadingPosition(
      {
        chapterIndex: currentChapterIndex,
        pageIndex: shouldLandOnLastPage ? pages - 1 : currentPage,
      },
      // Resizing/reflow must not snap an already restored scroll position
      // back to the nearest virtual page.
      { save: false, restore: !scrollMode || shouldLandOnLastPage || pendingScrollTopRestore !== null }
    );
    if (changed || shouldLandOnLastPage) pendingProgressSave = true;
    tick().then(() => {
      setTimeout(() => finishLayoutSettling(settlingVersion), 80);
    });
  }

  /**
   * @param {string} path
   * @param {boolean} [silent]
   */
  async function loadBook(path, silent = false) {
    if (isClosing) return;
    const seq = bookLoadGate.begin();
    if (!silent) clearErrorToast();
    try {
      // Capture the old reading position before potentially slow book parsing.
      const firstSave = await settleOutgoingBook(seq);
      if (firstSave === "cancel" || !bookLoadGate.isCurrent(seq)) return;
      const loadedBook = /** @type {Book} */ (await invoke("open_book", {
        path, requestId: seq, visibleRequestId: activeBookRequestId,
      }));
      if (!bookLoadGate.isCurrent(seq)) return;
      // Reading stays interactive during parsing. Freeze only across the
      // final checkpoint and publication so no old-book input is lost.
      switchingSeq = seq;
      const finalSave = await settleOutgoingBook(seq, firstSave === "discard");
      if (finalSave === "cancel" || !bookLoadGate.isCurrent(seq)) return;
      const record = /** @type {BookRecord | null} */ (await invoke("get_book_record", { filePath: path }));
      if (!bookLoadGate.isCurrent(seq)) return;

      activeBookRequestId = seq;
      pendingScrollProjection = false;
      resetBookChangeSearchState();
      pendingLastPageChapterIndex = null;
      const chapterIndex = clampIndex(record?.last_chapter ?? 0, loadedBook.chapters.length);
      const pageIndex = clampNonNegativeInteger(record?.last_page ?? 0);
      book = loadedBook;
      currentBookPath = path;
      pendingScrollTopRestore = scrollMode
        ? Math.max(0, Number(record?.last_scroll_top) || 0)
        : null;
      setReadingPosition({ chapterIndex, pageIndex }, { save: false, restore: false, pendingLayout: true });
      bookmarks = record?.bookmarks ?? [];
      highlights = record?.highlights ?? [];
      quotes = record?.quotes ?? [];
      // Release the previous search index only after this book is visible.
      void invoke("confirm_visible_book", { requestId: seq }).catch(() => {
        // The next open also acknowledges the currently visible request.
      });

      // A book can still be read if storage fails. Keep its state eligible for
      // retry rather than treating a failed first save as a book-open failure.
      switchingSeq = 0;
      if (!stateWritesBlocked) await persistSessionState().catch(reportCheckpointError);
    } catch (err) {
      if (!bookLoadGate.isCurrent(seq)) return;
      // A removable book can be temporarily missing. Keep its resume location
      // and leave an already open book on screen.
      showErrorToast(silent
        ? "Could not reopen the last book. Its saved position was kept."
        : errorMessage(err, "Could not open the book."));
    } finally {
      if (switchingSeq === seq) switchingSeq = 0;
    }
  }

  /** @param {number} seq @param {boolean} [alreadyApproved] */
  async function settleOutgoingBook(seq, alreadyApproved = false) {
    if (!book || stateWritesBlocked) return "saved";
    return prepareBookSwitch(
      persistSessionState,
      async (error) => {
        reportCheckpointError(error);
        return confirm(
          "Easy Read couldn't save your position in the current book. Keep reading to retry later, or switch books without saving that position.",
          { kind: "warning", okLabel: "Switch anyway", cancelLabel: "Keep reading" },
        );
      },
      () => !isClosing && bookLoadGate.isCurrent(seq),
      alreadyApproved,
    );
  }

  async function openFilePicker() {
    try {
      const path = await invoke("pick_file");
      if (path) await loadBook(path);
    } catch (err) {
      showErrorToast(errorMessage(err, "Could not open the file picker."));
    }
  }

  /** @returns {ProgressSnapshot | null} */
  function captureCheckpoint() {
    if (!book || !currentBookPath) return null;
    return {
      filePath: currentBookPath,
      chapterIndex: currentChapterIndex,
      pageIndex: currentPage,
      // During restoration, the DOM can still contain the previous book's
      // scroll offset. The pending target belongs to the snapshot's book.
      scrollTop: scrollMode
        ? pendingScrollTopRestore ?? (pendingScrollProjection ? pageOffset : readingArea?.scrollTop ?? null)
        : null,
      readerMode: scrollMode ? "scroll" : "paginated",
      title: book.metadata.title,
      author: book.metadata.author,
    };
  }

  /** @param {unknown} err */
  function reportCheckpointError(err) {
    showErrorToast(errorMessage(err, "Could not save reading progress."));
  }

  function saveProgress() {
    saveProgressTimer = null;
    if (layoutSettling) {
      pendingProgressSave = true;
      return;
    }
    if (scrollMode) scheduleScrollSessionStateSave();
    else void persistSessionState().catch(reportCheckpointError);
  }

  /** @param {number} [delay] */
  function scheduleSaveProgress(delay = 500) {
    if (saveProgressTimer !== null) clearTimeout(saveProgressTimer);
    saveProgressTimer = setTimeout(saveProgress, delay);
  }

  function flushScheduledProgress() {
    if (saveProgressTimer !== null) clearTimeout(saveProgressTimer);
    saveProgressTimer = null;
    if (layoutSettling) {
      pendingProgressSave = true;
      return;
    }
    if (scrubbing) scheduleSaveProgress(250);
    else saveProgress();
  }

  async function persistSessionState() {
    if (saveProgressTimer !== null) clearTimeout(saveProgressTimer);
    saveProgressTimer = null;
    if (scrollSessionSaveTimer !== null) clearTimeout(scrollSessionSaveTimer);
    scrollSessionSaveTimer = null;
    pendingProgressSave = false;
    if (pendingLastPageChapterIndex !== null) {
      await tick();
      if (pendingLastPageChapterIndex !== null) recalcPages();
    }
    const checkpoint = captureCheckpoint();
    if (checkpoint) await writeCheckpoint(checkpoint);
    await writeQueue.drain();
  }

  /** @param {number} [delay] */
  function scheduleScrollSessionStateSave(delay = 1500) {
    if (!scrollMode || !book || !currentBookPath || isClosing) return;
    if (scrollSessionSaveTimer !== null) clearTimeout(scrollSessionSaveTimer);
    scrollSessionSaveTimer = setTimeout(() => {
      scrollSessionSaveTimer = null;
      void persistSessionState().catch(reportCheckpointError);
    }, delay);
  }

  /** @param {number} pct */
  function seekToPercent(pct) {
    if (!book || !book.chapters.length) return;
    const position = positionFromPercent(pct, book.chapters.length, currentChapterIndex, totalPages);
    setReadingPosition(position, { save: false });
    requestProgressSave(!scrubbing);
  }

  /** @param {PointerEvent} e */
  function handleProgressDown(e) {
    if (!book || !progressTrackEl) return;
    e.preventDefault();
    scrubbing = true;
    const track = progressTrackEl;
    track.setPointerCapture(e.pointerId);

    /** @param {PointerEvent} pe */
    const updateFromPointer = (pe) => {
      const r = track.getBoundingClientRect();
      seekToPercent((pe.clientX - r.left) / r.width * 100);
    };

    /** @param {PointerEvent} pe */
    const endScrub = (pe) => {
      if (pe.type === "pointerup") updateFromPointer(pe);
      scrubbing = false;
      track.removeEventListener("pointermove", updateFromPointer);
      track.removeEventListener("pointerup", endScrub);
      track.removeEventListener("pointercancel", endScrub);
      track.removeEventListener("lostpointercapture", endScrub);
      flushScheduledProgress();
    };

    updateFromPointer(e);
    track.addEventListener("pointermove", updateFromPointer);
    track.addEventListener("pointerup", endScrub);
    track.addEventListener("pointercancel", endScrub);
    track.addEventListener("lostpointercapture", endScrub);
  }

  /**
   * @param {string} key
   * @param {string | number} value
   */
  function savePref(key, value) {
    const normalized = String(value);
    if (pendingPreferences.get(key) === normalized) return;
    pendingPreferences.set(key, normalized);
    void writePreference(key, normalized).catch(err => {
      showErrorToast(errorMessage(err, "Could not save reading preferences."));
    });
  }

  /** @param {string} key @param {string} value */
  function writePreference(key, value) {
    return writeQueue.enqueue(async () => {
      if (pendingPreferences.get(key) !== value) return;
      if (savedPreferences[key] == null || String(savedPreferences[key]) !== value) {
        await invoke("save_preference", { key, value });
        savedPreferences[key] = value;
      }
      if (pendingPreferences.get(key) === value) pendingPreferences.delete(key);
    });
  }

  async function flushPreferenceWrites() {
    await Promise.all(
      Array.from(pendingPreferences, ([key, value]) => writePreference(key, value)),
    );
  }

  function resetSearchPanel() {
    clearPendingSearch();
    searchQuery = "";
    searchResults = [];
    currentMatchIndex = -1;
    showResults = false;
    searchMode = "book";
  }

  function resetBookChangeSearchState() {
    resetSearchPanel();
    pendingTextCue = null;
    if (activePanel === "search") activePanel = null;
  }

  function closePanel() {
    if (activePanel === "search") resetSearchPanel();
    activePanel = null;
  }

  /** @param {Panel} panel */
  async function openPanel(panel) {
    if (activePanel === "search" && panel !== "search") resetSearchPanel();
    activePanel = panel;
    if (panel === "history") {
      try {
        historyEntries = /** @type {HistoryEntry[]} */ (await invoke("get_book_history"));
      } catch (err) {
        showErrorToast(errorMessage(err, "Could not load reading history."));
      }
    }
  }

  /** @param {Panel} panel */
  async function togglePanel(panel) {
    if (activePanel === panel) {
      closePanel();
    } else {
      await openPanel(panel);
    }
  }

  async function toggleFullscreen() {
    const appWindow = getCurrentWindow();
    try {
      const nextFullscreen = !(await appWindow.isFullscreen());
      await appWindow.setFullscreen(nextFullscreen);
      isFullscreen = nextFullscreen;
    } catch (err) {
      console.error("Failed to toggle fullscreen", err);
    }
  }

  /** @param {KeyboardEvent} e */
  async function handleKeydown(e) {
    if (isClosing || switchingSeq !== 0) {
      e.preventDefault();
      return;
    }
    const key = e.key.toLowerCase();
    const mod = isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey;
    const hasShortcutModifier = mod || e.ctrlKey || e.metaKey || e.altKey;

    if (mod && key === "o") { e.preventDefault(); openFilePicker(); return; }
    if (mod && (e.key === "+" || e.key === "=")) { e.preventDefault(); adjustFontSize(1); return; }
    if (mod && e.key === "-") { e.preventDefault(); adjustFontSize(-1); return; }
    if (mod && key === "f") {
      e.preventDefault();
      await togglePanel("search");
      return;
    }
    if (mod && key === "b") {
      e.preventDefault();
      await togglePanel("bookmarks");
      return;
    }
    if ((isMac ? mod && e.shiftKey && key === "q" : mod && key === "q")) {
      e.preventDefault();
      await togglePanel("quotes");
      return;
    }
    if ((isMac ? mod && key === "y" : mod && key === "h")) {
      e.preventDefault();
      await togglePanel("history");
      return;
    }
    if (e.key === "Escape") {
      if (highlightCtxMenu) { highlightCtxMenu = null; return; }
      if (activePanel) { closePanel(); return; }
      selectionPopup = null;
      return;
    }
    if (e.key === "F11") {
      e.preventDefault();
      await toggleFullscreen();
      return;
    }
    if (!book) return;
    const target = e.target;
    const inInput = target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement;
    if (!inInput && !hasShortcutModifier) {
      if (e.key === ";" || e.key === "?") {
        e.preventDefault();
        await togglePanel("hotkeys");
        return;
      }
      if (e.shiftKey) return;
      if (e.code === "KeyB") { e.preventDefault(); toggleBookmark(); return; }
      if (e.code === "KeyQ") {
        if (!selectionPopup) handleTextSelection();
        if (selectionPopup) { e.preventDefault(); saveAsQuote(); return; }
      }
      if (e.code === "KeyJ") { e.preventDefault(); nextPage(); return; }
      if (e.code === "KeyK") { e.preventDefault(); prevPage(); return; }
    }
    if (e.shiftKey && e.key === "Tab" && activePanel === "search") {
      e.preventDefault();
      /** @type {SearchMode[]} */
      const modes = ["book", "bookmarks", "quotes"];
      setSearchMode(modes[(modes.indexOf(searchMode) + 1) % modes.length]);
      return;
    }
    if (activePanel === "search") return; // don't turn pages while searching
    if (scrollMode) {
      if (e.key === "ArrowDown") { e.preventDefault(); readingArea?.scrollBy({ top: 40 }); }
      else if (e.key === "ArrowUp") { e.preventDefault(); readingArea?.scrollBy({ top: -40 }); }
      else if (e.key === "ArrowRight") { e.preventDefault(); goToAdjacentScrollChapter(1); }
      else if (e.key === "ArrowLeft") { e.preventDefault(); goToAdjacentScrollChapter(-1); }
    } else {
      if (e.key === "ArrowRight" || e.key === "ArrowDown") nextPage();
      else if (e.key === "ArrowLeft" || e.key === "ArrowUp") prevPage();
    }
  }

  /** @param {MouseEvent} e */
  function handleReaderClick(e) {
    const target = e.target instanceof Element ? e.target : null;
    if (highlightCtxMenu && !target?.closest('.highlight-ctx-menu')) {
      highlightCtxMenu = null;
    }
    // Dismiss highlight popup if click is outside it
    if (selectionPopup && !target?.closest('.highlight-popup')) {
      selectionPopup = null;
    }
    if (activePanel) return;
    // Don't turn page if user has text selected
    if (window.getSelection()?.toString().trim()) return;
    const currentTarget = /** @type {HTMLElement} */ (e.currentTarget);
    const rect = currentTarget.getBoundingClientRect();
    const x = e.clientX - rect.left;
    const w = rect.width;
    if (x < w / 3) prevPage();
    else if (x > (w * 2) / 3) nextPage();
  }

  /** @param {WheelEvent} e */
  function handleReaderWheel(e) {
    if (scrollMode) return;
    e.preventDefault();
    const normalizedDelta = e.deltaMode === 1 ? e.deltaY * 16 : e.deltaY;
    if (normalizedDelta === 0) return;

    const now = performance.now();
    if (now < wheelCooldownUntil) return;

    if (wheelDeltaAccumulator !== 0 && Math.sign(normalizedDelta) !== Math.sign(wheelDeltaAccumulator)) {
      wheelDeltaAccumulator = 0;
    }
    wheelDeltaAccumulator += normalizedDelta;

    if (wheelDeltaAccumulator >= 100) {
      wheelDeltaAccumulator = 0;
      wheelCooldownUntil = now + 180;
      nextPage();
    } else if (wheelDeltaAccumulator <= -100) {
      wheelDeltaAccumulator = 0;
      wheelCooldownUntil = now + 180;
      prevPage();
    }
  }

  function scrollToCurrentPage() {
    if (!readingArea) return;
    if (!scrollMode) {
      readingArea.scrollTop = 0;
      return;
    }
    if (containerHeight === 0) return;
    const targetScrollTop = pendingScrollTopRestore ?? pageOffset;
    readingArea.scrollTop = targetScrollTop;
    pendingScrollProjection = false;
    if (pendingScrollTopRestore !== null) {
      const path = currentBookPath;
      const chapter = currentChapterIndex;
      requestAnimationFrame(() => {
        if (!scrollMode || currentBookPath !== path || currentChapterIndex !== chapter ||
            pendingScrollTopRestore !== targetScrollTop) return;
        if (readingArea) readingArea.scrollTop = targetScrollTop;
        pendingScrollTopRestore = null;
      });
    }
  }

  /** @param {number} direction */
  function goToAdjacentScrollChapter(direction) {
    const targetChapter = currentChapterIndex + direction;
    if (!book || targetChapter < 0 || targetChapter >= book.chapters.length) return;
    setReadingPosition({ chapterIndex: targetChapter, pageIndex: 0 }, { save: true });
  }

  function nextPage() {
    if (!book) return;
    const position = nextReadingPosition(
      { chapterIndex: currentChapterIndex, pageIndex: currentPage },
      book.chapters.length,
      totalPages
    );
    setReadingPosition(position, { save: true });
  }

  function prevPage() {
    if (!book) return;
    if (currentPage === 0 && currentChapterIndex > 0) {
      const previousChapterIndex = currentChapterIndex - 1;
      pendingLastPageChapterIndex = previousChapterIndex;
      setReadingPosition(
        { chapterIndex: previousChapterIndex, pageIndex: 0 },
        { save: false, restore: false, pendingLayout: true, preservePendingLastPage: true }
      );
      return;
    }
    const position = previousReadingPosition(
      { chapterIndex: currentChapterIndex, pageIndex: currentPage },
      book.chapters.length,
      totalPages
    );
    setReadingPosition(position, { save: true });
  }

  /** @param {number} index */
  function goToChapter(index) {
    closePanel();
    setReadingPosition({ chapterIndex: index, pageIndex: 0 }, { save: true });
  }

  async function toggleBookmark() {
    if (!currentBookPath) return;
    const filePath = currentBookPath;
    const chapterIndex = currentChapterIndex;
    const pageIndex = currentPage;
    try {
      const added = /** @type {boolean} */ (await writeQueue.enqueue(() => invoke("toggle_bookmark", {
        filePath,
        chapterIndex,
        pageIndex,
      })));
      if (currentBookPath !== filePath) return;
      const others = bookmarks.filter(b => !(b.chapter_index === chapterIndex && b.page_index === pageIndex));
      bookmarks = added
        ? [...others, { chapter_index: chapterIndex, page_index: pageIndex, label: null }]
        : others;
    } catch (err) {
      showErrorToast(errorMessage(err, "Could not update the bookmark."));
    }
  }

  /** @param {Bookmark} bm */
  function goToBookmark(bm) {
    closePanel();
    setReadingPosition(
      { chapterIndex: bm.chapter_index, pageIndex: bm.page_index },
      { save: true, pendingLayout: bm.chapter_index !== currentChapterIndex }
    );
  }

  /** @param {Theme} t */
  function setTheme(t) {
    if (theme === t) return;
    theme = t;
    savePref("theme", t);
  }
  /** @param {FontFamily} f */
  function setFontFamily(f) {
    beginLayoutSettling(400);
    fontFamily = f;
    savePref("font_family", f);
  }
  /** @param {TextAlign} a */
  function setTextAlign(a) {
    beginLayoutSettling(400);
    textAlign = a;
    savePref("text_align", a);
  }

  function toggleScrollMode() {
    beginLayoutSettling(400);
    pendingScrollTopRestore = null;
    scrollMode = !scrollMode;
    pendingScrollProjection = scrollMode;
    if (!book) savePref("reader_mode", scrollMode ? "scroll" : "paginated");
    else void persistSessionState().catch(reportCheckpointError);
  }

  /** @param {number} d */
  function adjustFontSize(d) {
    beginLayoutSettling(400);
    fontSize = Math.min(28, Math.max(14, fontSize + d));
    savePref("font_size", fontSize);
  }

  /** @param {number} d */
  function adjustLineHeight(d) {
    beginLayoutSettling(400);
    lineHeight = Math.round(Math.min(2.0, Math.max(1.3, lineHeight + d)) * 10) / 10;
    savePref("line_height", lineHeight);
  }

  // ── Search ──
  function clearPendingSearch() {
    if (searchTimer !== null) clearTimeout(searchTimer);
    searchTimer = null;
    searchRequestId++;
    searchNavigateRequestId = -1;
  }

  function doSearch() {
    clearPendingSearch();
    currentMatchIndex = -1;
    if (searchMode !== "book") {
      // bookmarks/quotes mode: filtering is purely reactive, nothing to do
      showResults = false;
      return;
    }
    searchResults = [];
    showResults = false;
    if (!searchQuery.trim()) return;
    const query = searchQuery.trim();
    const requestId = searchRequestId;
    searchTimer = setTimeout(() => {
      searchTimer = null;
      runBookSearch(query, requestId);
    }, 200);
  }

  /**
   * @param {string} query
   * @param {number} requestId
   */
  async function runBookSearch(query, requestId) {
    const visibleId = activeBookRequestId;
    if (visibleId === null || !query) return;
    const results = /** @type {SearchResult[]} */ (
      await invoke("search_book", { query, requestId: visibleId }).catch(() => [])
    );
    if (
      visibleId !== activeBookRequestId || requestId !== searchRequestId ||
      searchMode !== "book" || searchQuery.trim() !== query
    ) return;
    searchResults = results;
    showResults = true;
    if (searchNavigateRequestId === requestId) {
      searchNavigateRequestId = -1;
      if (results.length > 0) navigateToMatch(0);
    }
  }

  /** @param {KeyboardEvent} e */
  function handleSearchKeydown(e) {
    if (e.key !== "Enter" || searchMode !== "book") return;
    e.preventDefault();
    if (searchTimer !== null) {
      clearTimeout(searchTimer);
      searchTimer = null;
      searchNavigateRequestId = searchRequestId;
      runBookSearch(searchQuery.trim(), searchRequestId);
      return;
    }
    if (!searchResults.length) {
      searchNavigateRequestId = searchRequestId;
      return;
    }
    navigateToMatch(currentMatchIndex >= 0 ? currentMatchIndex : 0);
  }

  /** @param {SearchMode} mode */
  function setSearchMode(mode) {
    clearPendingSearch();
    searchMode = mode;
    searchResults = [];
    currentMatchIndex = -1;
    showResults = false;
  }

  function closeSearch() {
    closePanel();
  }

  /** @param {Bookmark} bm */
  function goToBookmarkFromSearch(bm) {
    closePanel();
    setReadingPosition(
      { chapterIndex: bm.chapter_index, pageIndex: bm.page_index },
      { save: true, pendingLayout: bm.chapter_index !== currentChapterIndex }
    );
  }

  /** @param {Quote} qt */
  function goToQuoteFromSearch(qt) {
    queueTextCue({ text: qt.text, kind: "quote" });
    closePanel();
    setReadingPosition({ chapterIndex: qt.chapter_index, pageIndex: 0 }, { save: true });
  }

  /** @param {number} index */
  function navigateToMatch(index) {
    if (!searchResults.length) return;
    const i = ((index % searchResults.length) + searchResults.length) % searchResults.length;
    currentMatchIndex = i;
    const result = searchResults[i];
    queueTextCue({ start: result.offset, end: result.end_offset, kind: "search" });
    showResults = false;
    if (result.chapter_index !== currentChapterIndex) {
      setReadingPosition({ chapterIndex: result.chapter_index, pageIndex: 0 }, { save: false });
    }
  }

  function navigateToPreviousMatch() {
    navigateToMatch(currentMatchIndex >= 0 ? currentMatchIndex - 1 : searchResults.length - 1);
  }

  function navigateToNextMatch() {
    navigateToMatch(currentMatchIndex >= 0 ? currentMatchIndex + 1 : 0);
  }

  // ── Highlights ──

  /** @param {PendingTextCue} cue */
  function queueTextCue(cue) {
    pendingTextCue = cue;
    searchTrigger++;
  }

  /**
   * @param {Highlight[]} chapterHighlights
   * @returns {Highlight[]}
   */
  function validatedChapterHighlights(chapterHighlights) {
    if (!readerEl) return [];
    const sorted = [...chapterHighlights].sort((a, b) =>
      a.start_offset - b.start_offset || a.end_offset - b.end_offset
    );
    /** @type {Highlight[]} */
    const valid = [];
    let lastEnd = -1;

    for (const highlight of sorted) {
      const start = highlight.start_offset;
      const end = highlight.end_offset;
      if (!isValidTextRange(readerEl, start, end)) continue;
      if (start < lastEnd) continue;
      valid.push(highlight);
      lastEnd = end;
    }

    return valid;
  }

  /**
   * @param {number} x
   * @param {number} y
   * @returns {{ x: number, y: number }}
   */
  function clampSelectionPopupPosition(x, y) {
    const margin = 8;
    const halfWidth = 100;
    const height = 44;
    return {
      x: Math.min(window.innerWidth - margin - halfWidth, Math.max(margin + halfWidth, x)),
      y: Math.min(window.innerHeight - margin, Math.max(margin + height, y)),
    };
  }

  // Apply / re-apply all highlights for the current chapter to the DOM.
  function applyHighlightsToDOM() {
    if (!readerEl) return;
    unwrapMarks(readerEl, "mark[data-search], mark[data-quote], mark[data-hl]");
    const chHls = validatedChapterHighlights(highlights.filter(h => h.chapter_index === currentChapterIndex));
    for (const hl of chHls) {
      wrapTextRange(readerEl, hl.start_offset, hl.end_offset, () => {
        const mark = document.createElement("mark");
        mark.setAttribute("data-hl", "1");
        mark.dataset.hlStart = String(hl.start_offset);
        mark.dataset.hlEnd = String(hl.end_offset);
        mark.style.setProperty("background", hl.color, "important");
        mark.style.setProperty("background-color", hl.color, "important");
        mark.style.borderRadius = "2px";
        mark.style.cursor = "pointer";
        if (hl.note) mark.title = hl.note;
        return mark;
      });
    }
  }

  // Re-apply highlights (and handle pending text cues) whenever chapter or highlights change
  $effect(() => {
    void chapterHtml;
    void highlights;
    const chapterAtStart = currentChapterIndex;
    const cueVersion = searchTrigger;
    tick().then(async () => {
      // Read/consume the pending cue only in the latest effect for this chapter.
      if (chapterAtStart !== currentChapterIndex || cueVersion !== searchTrigger) return;
      applyHighlightsToDOM();
      const cue = pendingTextCue;
      if (cue) {
        pendingTextCue = null;
        const bookAtStart = activeBookRequestId;
        await waitForReaderSettled();
        if (
          bookAtStart !== activeBookRequestId || chapterAtStart !== currentChapterIndex ||
          cueVersion !== searchTrigger
        ) return;
        applyHighlightsToDOM();
        flashTextCue(cue);
      }
    });
  });

  function waitForAnimationFrame() {
    return new Promise(resolve => requestAnimationFrame(resolve));
  }

  async function waitForReaderSettled() {
    await tick();
    await waitForAnimationFrame();
    if (layoutSettling) {
      await new Promise(resolve => setTimeout(resolve, 120));
      await tick();
      await waitForAnimationFrame();
    }
  }

  /**
   * @param {"search" | "quote"} kind
   * @returns {HTMLElement}
   */
  function createTemporaryCueMark(kind) {
    const mark = document.createElement("mark");
    mark.setAttribute(kind === "quote" ? "data-quote" : "data-search", "1");
    return mark;
  }

  /**
   * @param {HTMLElement[]} marks
   * @param {number} [visibleDelay]
   */
  function fadeAndRemoveTemporaryMarks(marks, visibleDelay = 900) {
    setTimeout(() => {
      for (const mark of marks) {
        mark.style.transition = "opacity 0.25s";
        mark.style.opacity = "0";
      }
      setTimeout(() => {
        for (const mark of marks) {
          if (mark.parentNode) unwrapMark(mark);
        }
      }, 250);
    }, visibleDelay);
  }

  /** @param {number} ms */
  function delay(ms) {
    return new Promise(resolve => setTimeout(resolve, ms));
  }

  /**
   * @param {Element} element
   * @param {number} [idleDelay]
   * @param {number} [maxDelay]
   */
  function waitForScrollIdle(element, idleDelay = 140, maxDelay = 1200) {
    return new Promise(resolve => {
      let done = false;
      /** @type {number | null} */
      let idleTimer = null;

      const finish = () => {
        if (done) return;
        done = true;
        if (idleTimer !== null) clearTimeout(idleTimer);
        element.removeEventListener("scroll", onScroll);
        element.removeEventListener("scrollend", finish);
        resolve(undefined);
      };

      const onScroll = () => {
        if (idleTimer !== null) clearTimeout(idleTimer);
        idleTimer = setTimeout(finish, idleDelay);
      };

      element.addEventListener("scroll", onScroll, { passive: true });
      element.addEventListener("scrollend", finish, { once: true });
      idleTimer = setTimeout(finish, idleDelay);
      setTimeout(finish, maxDelay);
    });
  }

  /**
   * Find text, navigate to its page, and show a temporary cue.
   * @param {PendingTextCue} cue
   */
  async function flashTextCue(cue) {
    if (!readerEl) return;
    unwrapMarks(readerEl, "mark[data-quote], mark[data-search]");

    const range = cue.kind === "search" ? cue : findTextRange(readerEl, cue.text);
    if (!range) return;

    const marks = wrapTextRange(readerEl, range.start, range.end, () => createTemporaryCueMark(cue.kind));
    const firstMark = marks[0];
    if (!firstMark) return;

    // Remove the current translation when locating a match on another page
    // of the same chapter. The existing page can stay visible until this jump.
    if (!scrollMode && readingArea && pageStep > 0) {
      const relTop = firstMark.getBoundingClientRect().top - readingArea.getBoundingClientRect().top + pageOffset;
      const targetPage = clampPage(Math.floor(relTop / pageStep), totalPages);
      setReadingPosition(
        { chapterIndex: currentChapterIndex, pageIndex: targetPage },
        { save: true, restore: false }
      );
    } else if (scrollMode) {
      const bookAtStart = activeBookRequestId;
      const chapterAtStart = currentChapterIndex;
      const scrollFinished = readingArea ? waitForScrollIdle(readingArea) : Promise.resolve();
      firstMark.scrollIntoView({ behavior: 'smooth', block: 'center' });
      await scrollFinished;
      if (bookAtStart === activeBookRequestId && chapterAtStart === currentChapterIndex) {
        scheduleScrollSessionStateSave();
      }
    }

    await tick();
    await waitForAnimationFrame();
    await delay(scrollMode ? 120 : 80);
    fadeAndRemoveTemporaryMarks(marks);
  }

  // Register mouseup on reading area for text selection detection
  $effect(() => {
    const area = readingArea;
    if (!area) return;
    area.addEventListener("mouseup", handleTextSelection, false);
    return () => area.removeEventListener("mouseup", handleTextSelection);
  });

  // Right-click on highlighted text → context menu
  $effect(() => {
    const area = readingArea;
    if (!area) return;
    area.addEventListener("contextmenu", handleHighlightContextMenu, false);
    return () => area.removeEventListener("contextmenu", handleHighlightContextMenu);
  });

  /** @param {MouseEvent} e */
  function handleHighlightContextMenu(e) {
    const target = e.target instanceof Element ? e.target : null;
    const mark = target?.closest("mark[data-hl]");
    if (!mark) return;
    e.preventDefault();
    const start = mark.getAttribute("data-hl-start");
    const end = mark.getAttribute("data-hl-end");
    const matchingMarks = readerEl && start && end
      ? Array.from(readerEl.querySelectorAll("mark[data-hl]")).filter(candidate =>
          candidate.getAttribute("data-hl-start") === start &&
          candidate.getAttribute("data-hl-end") === end
        )
      : [mark];
    const text = matchingMarks.map(candidate => candidate.textContent ?? "").join("");
    highlightCtxMenu = { x: e.clientX, y: e.clientY, text };
  }

  /** @param {string} text */
  async function saveHighlightAsQuote(text) {
    if (!currentBookPath || !text) return;
    const filePath = currentBookPath;
    const chapterIndex = currentChapterIndex;
    const id = crypto.randomUUID();
    highlightCtxMenu = null;
    try {
      await writeQueue.enqueue(() => invoke("add_quote", {
        filePath,
        chapterIndex,
        text,
        note: null,
        id,
      }));
      if (currentBookPath === filePath) {
        quotes = [...quotes, { id, chapter_index: chapterIndex, text, note: null }];
      }
    } catch (err) {
      showErrorToast(errorMessage(err, "Could not save the quote."));
    }
  }

  function handleTextSelection() {
    const sel = window.getSelection();
    if (!sel || sel.isCollapsed || !sel.toString().trim() || !readerEl) {
      selectionPopup = null;
      return;
    }
    const range = sel.getRangeAt(0);
    if (!readerEl.contains(range.commonAncestorContainer)) {
      selectionPopup = null;
      return;
    }
    const start = getTextOffset(readerEl, range.startContainer, range.startOffset);
    const end   = getTextOffset(readerEl, range.endContainer,   range.endOffset);
    const rect  = range.getBoundingClientRect();
    selectionPopup = {
      ...clampSelectionPopupPosition(rect.left + rect.width / 2, rect.top - 8),
      start,
      end,
      text: sel.toString(),
    };
  }

  /** @param {string} color */
  async function addHighlight(color) {
    if (!selectionPopup || !currentBookPath) return;
    const filePath = currentBookPath;
    const chapterIndex = currentChapterIndex;
    const { start, end } = selectionPopup;
    const highlight = {
      chapter_index: chapterIndex,
      start_offset: start,
      end_offset: end,
      color,
      note: null,
    };
    selectionPopup = null;
    window.getSelection()?.removeAllRanges();

    try {
      await writeQueue.enqueue(() => invoke("add_highlight", {
        filePath,
        chapterIndex,
        startOffset: start,
        endOffset: end,
        color,
        note: null,
      }));
      if (currentBookPath === filePath) highlights = [...highlights, highlight];
    } catch (err) {
      showErrorToast(errorMessage(err, "Could not save the highlight."));
    }
  }

  /** @param {Highlight} hl */
  function unwrapHighlightMarks(hl) {
    if (!readerEl) return;
    for (const mark of Array.from(readerEl.querySelectorAll("mark[data-hl]"))) {
      if (
        mark instanceof HTMLElement &&
        mark.dataset.hlStart === String(hl.start_offset) &&
        mark.dataset.hlEnd === String(hl.end_offset)
      ) {
        unwrapMark(mark);
      }
    }
  }

  /** @param {Highlight} hl */
  async function removeHighlightAt(hl) {
    if (!currentBookPath) return;
    const filePath = currentBookPath;

    try {
      await writeQueue.enqueue(() => invoke("remove_highlight", {
        filePath,
        chapterIndex: hl.chapter_index,
        startOffset: hl.start_offset,
        endOffset: hl.end_offset,
      }));
      if (currentBookPath === filePath) {
        unwrapHighlightMarks(hl);
        highlights = highlights.filter(h => !(h.chapter_index === hl.chapter_index &&
          h.start_offset === hl.start_offset && h.end_offset === hl.end_offset));
      }
    } catch (err) {
      showErrorToast(errorMessage(err, "Could not remove the highlight."));
    }
  }

  // ── Quotes ──

  async function saveAsQuote() {
    if (!selectionPopup || !currentBookPath) return;
    const filePath = currentBookPath;
    const chapterIndex = currentChapterIndex;
    const { text } = selectionPopup;
    const id = crypto.randomUUID();
    selectionPopup = null;
    window.getSelection()?.removeAllRanges();
    try {
      await writeQueue.enqueue(() => invoke("add_quote", {
        filePath,
        chapterIndex,
        text,
        note: null,
        id,
      }));
      if (currentBookPath === filePath) {
        quotes = [...quotes, { id, chapter_index: chapterIndex, text, note: null }];
      }
    } catch (err) {
      showErrorToast(errorMessage(err, "Could not save the quote."));
    }
  }

  /** @param {Quote} q */
  function goToQuote(q) {
    queueTextCue({ text: q.text, kind: "quote" });
    closePanel();
    setReadingPosition({ chapterIndex: q.chapter_index, pageIndex: 0 }, { save: true });
  }

  /** @param {string} id */
  async function deleteQuote(id) {
    if (!currentBookPath) return;
    const filePath = currentBookPath;
    try {
      await writeQueue.enqueue(() => invoke("remove_quote", { filePath, quoteId: id }));
      if (currentBookPath === filePath) quotes = quotes.filter(q => q.id !== id);
    } catch (err) {
      showErrorToast(errorMessage(err, "Could not remove the quote."));
    }
  }

  /** @param {HistoryEntry} entry */
  async function deleteHistoryEntry(entry) {
    try {
      await writeQueue.enqueue(() => invoke("delete_book_history", { filePath: entry.file_path }));
      historyEntries = historyEntries.filter(e => e.file_path !== entry.file_path);
    } catch (err) {
      showErrorToast(errorMessage(err, "Could not delete the history entry."));
    }
  }

  // Focus search input when panel opens
  $effect(() => {
    if (activePanel === "search" && searchInputEl) {
      tick().then(() => searchInputEl?.focus());
    }
  });

  // ── Fullscreen ──
  function showControlsTemporarily() {
    if (!isFullscreen) return;
    controlsVisible = true;
    if (controlsHideTimer !== null) clearTimeout(controlsHideTimer);
    controlsHideTimer = setTimeout(() => { controlsVisible = false; }, 2000);
  }

  // Manage fullscreen: body class, mouse tracking, hide timer
  $effect(() => {
    document.body.classList.toggle('fullscreen', isFullscreen);
    if (!isFullscreen) {
      if (controlsHideTimer !== null) clearTimeout(controlsHideTimer);
      controlsVisible = true;
      return;
    }
    showControlsTemporarily();
    document.addEventListener('mousemove', showControlsTemporarily, { passive: true });
    return () => {
      document.removeEventListener('mousemove', showControlsTemporarily);
      if (controlsHideTimer !== null) clearTimeout(controlsHideTimer);
    };
  });

</script>

<div style="display: contents" inert={isClosing || switchingSeq !== 0}>

<DragOverlay {isDragOver} {isDragBad} />

{#if activePanel === "toc"}
  <TocPanel {book} {currentChapterIndex} onClose={closePanel} onSelectChapter={goToChapter} />
{/if}

{#if activePanel === "bookmarks"}
  <BookmarksPanel
    {book}
    {bookmarks}
    {currentChapterIndex}
    {currentPage}
    onClose={closePanel}
    onSelectBookmark={goToBookmark}
  />
{/if}

{#if activePanel === "settings"}
  <SettingsPanel
    {theme}
    {fontFamily}
    {fontSize}
    {lineHeight}
    {textAlign}
    {scrollMode}
    {currentChapterIndex}
    {highlights}
    onClose={closePanel}
    onSetTheme={setTheme}
    onSetFontFamily={setFontFamily}
    onAdjustFontSize={adjustFontSize}
    onAdjustLineHeight={adjustLineHeight}
    onSetTextAlign={setTextAlign}
    onToggleScrollMode={toggleScrollMode}
    onRemoveHighlight={removeHighlightAt}
  />
{/if}

{#if activePanel === "search"}
  <SearchPanel
    {book}
    bind:searchInputEl
    bind:searchQuery
    {searchMode}
    {searchResults}
    {currentMatchIndex}
    {showResults}
    {filteredBookmarks}
    {filteredQuotes}
    onInput={doSearch}
    onKeydown={handleSearchKeydown}
    onClose={closeSearch}
    onSetMode={setSearchMode}
    onPreviousMatch={navigateToPreviousMatch}
    onNextMatch={navigateToNextMatch}
    onNavigateToMatch={navigateToMatch}
    onSelectBookmark={goToBookmarkFromSearch}
    onSelectQuote={goToQuoteFromSearch}
  />
{/if}

<HighlightSelectionPopup
  {selectionPopup}
  onAddHighlight={addHighlight}
  onSaveQuote={saveAsQuote}
  onDismiss={() => { selectionPopup = null; }}
/>

<HighlightContextMenu
  menu={highlightCtxMenu}
  onSaveQuote={saveHighlightAsQuote}
  onDismiss={() => { highlightCtxMenu = null; }}
/>

{#if activePanel === "hotkeys"}
  <HotkeysModal {isMac} onClose={closePanel} />
{/if}

{#if activePanel === "history"}
  <HistoryModal {historyEntries} onClose={closePanel} onDeleteEntry={deleteHistoryEntry} />
{/if}

{#if activePanel === "quotes"}
  <QuotesPanel {book} {quotes} onClose={closePanel} onSelectQuote={goToQuote} onDeleteQuote={deleteQuote} />
{/if}

{#if book}
  <ReaderView
    {book}
    {activePanel}
    {currentChapter}
    {currentChapterIndex}
    {chapterHtml}
    {scrollMode}
    {pageOffset}
    {isFullscreen}
    {controlsVisible}
    {isCurrentPageBookmarked}
    {overallProgress}
    {scrubbing}
    {error}
    bind:readerEl
    bind:readingArea
    bind:progressTrackEl
    onTogglePanel={togglePanel}
    onToggleBookmark={toggleBookmark}
    onReaderClick={handleReaderClick}
    onProgressDown={handleProgressDown}
  />
{:else}
  <WelcomeView {isDragOver} {error} {isMac} />
{/if}

</div>
