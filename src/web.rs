use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use askama::Template;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use chrono::Utc;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;
use tower_http::services::ServeDir;
use url::Url;

use crate::auth::{self, Auth, SESSION_COOKIE};
use crate::classifier::{ClassifierHandle, ClassifyScope};
use crate::config::Config;
use crate::covers::CoverStore;
use crate::crypto::SecretBox;
use crate::db::Db;
use crate::isbn_update::IsbnUpdaterHandle;
use crate::models::{
    ClassifyProgress, ClassifyRun, FileRecord, IsbnUpdateProgress, IsbnUpdateRun, ScanProgress,
    ScanRun, ShelfAddResult, ShelfDetail, ShelfSummary, SourceConfig, SourceKind, SourceOption,
    WebDavCredentials, WorkFilter, WorkSummary,
};
use crate::opac::OpacSource;
use crate::scanner::ScannerHandle;
use crate::sources::SourceBackend;

const PER_PAGE: i64 = 40;
const PER_CATEGORY: i64 = 60;
const COVER_CACHE: &str = "private, max-age=86400";

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: Db,
    pub auth: Arc<Auth>,
    pub scanner: ScannerHandle,
    pub classifier: ClassifierHandle,
    pub isbn_updater: IsbnUpdaterHandle,
    pub covers: CoverStore,
    pub static_dir: PathBuf,
}

#[derive(Template)]
#[template(path = "index.html")]
struct IndexTemplate {
    query: String,
    publisher: String,
    format: String,
    publishers: Vec<String>,
    formats: Vec<String>,
    source_options: Vec<SourceOption>,
    source_id: i64,
    works: Vec<WorkSummary>,
    tree: Vec<ClcTopGroup>,
    searching: bool,
    compact: bool,
    flat: bool,
    view_mode: String,
    total: i64,
    page: i64,
    total_pages: i64,
    prev_page: i64,
    next_page: i64,
    scanning: bool,
    scan_source: String,
    scan_phase: String,
    scan_processed: usize,
    scan_total: usize,
    lucky_works: Vec<WorkSummary>,
}

#[derive(Template)]
#[template(path = "category.html")]
struct CategoryTemplate {
    works: Vec<WorkSummary>,
    code: String,
    total: i64,
    page: i64,
    total_pages: i64,
    publisher: String,
    format: String,
    source_id: i64,
    view_mode: String,
}

#[derive(Template)]
#[template(path = "detail.html")]
struct DetailTemplate {
    work: WorkSummary,
    files: Vec<FileRecord>,
    cover_url: String,
    clc_groups: Vec<ClcGroup>,
    clc_unclassified_selected: bool,
    isbn_status: String,
    shelf_status: String,
    shelves: Vec<ShelfSummary>,
}

#[derive(Template)]
#[template(path = "lucky_grid.html")]
struct LuckyTemplate {
    lucky_works: Vec<WorkSummary>,
}

#[derive(Template)]
#[template(path = "shelves.html")]
struct ShelvesTemplate {
    groups: Vec<ShelfGroupView>,
    notice: String,
    error: String,
}

#[derive(Debug, Clone)]
struct ShelfGroupView {
    name: String,
    shelves: Vec<ShelfSummary>,
}

#[derive(Template)]
#[template(path = "shelf.html")]
struct ShelfTemplate {
    shelf: ShelfDetail,
    notice: String,
    error: String,
}

#[derive(Template)]
#[template(path = "reader.html")]
struct ReaderTemplate {
    title: String,
    work_id: i64,
    file_id: i64,
    file_url: String,
    download_url: String,
    back_url: String,
    is_epub: bool,
    is_pdf: bool,
    is_txt: bool,
    is_kindle: bool,
    text_url: String,
    has_toc: bool,
    supported: bool,
    page_count: i64,
    file_size: i64,
    message: String,
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginTemplate {
    error: String,
    next: String,
}

#[derive(Template)]
#[template(path = "scans.html")]
struct ScansTemplate {
    scanning: bool,
    progress: Option<ScanProgress>,
    runs: Vec<ScanRun>,
}

impl ScansTemplate {
    fn progress_source(&self) -> &str {
        self.progress
            .as_ref()
            .map(|progress| progress.source_name.as_str())
            .unwrap_or("")
    }

    fn progress_phase(&self) -> &str {
        self.progress
            .as_ref()
            .map(|progress| progress.phase.as_str())
            .unwrap_or("")
    }

    fn progress_processed(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.processed)
            .unwrap_or(0)
    }

    fn progress_total(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.total)
            .unwrap_or(0)
    }
}

#[derive(Template)]
#[template(path = "classify.html")]
struct ClassifyTemplate {
    running: bool,
    progress: Option<ClassifyProgress>,
    runs: Vec<ClassifyRun>,
    sources: Vec<OpacSource>,
    latest_sources: Vec<SourceStatView>,
}

#[derive(Debug, Clone)]
struct SourceStatView {
    id: String,
    name: String,
    requested: usize,
    hits: usize,
    misses: usize,
    errors: usize,
    cached: usize,
    skipped: usize,
}

impl ClassifyTemplate {
    fn progress_source(&self) -> &str {
        self.progress
            .as_ref()
            .map(|progress| progress.source.as_str())
            .filter(|value| !value.is_empty())
            .unwrap_or("等待 OPAC 响应")
    }

    fn progress_processed(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.processed)
            .unwrap_or(0)
    }

    fn progress_total(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.total)
            .unwrap_or(0)
    }

    fn progress_updated(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.updated)
            .unwrap_or(0)
    }

    fn progress_missed(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.missed)
            .unwrap_or(0)
    }

    fn progress_errors(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.errors)
            .unwrap_or(0)
    }

    fn progress_scope(&self) -> &str {
        self.progress
            .as_ref()
            .map(|progress| progress.scope.as_str())
            .unwrap_or("")
    }

    fn progress_sources(&self) -> Vec<SourceStatView> {
        let Some(progress) = &self.progress else {
            return Vec::new();
        };
        progress
            .sources
            .iter()
            .map(|(id, stat)| SourceStatView {
                id: id.clone(),
                name: self
                    .sources
                    .iter()
                    .find(|source| &source.id == id)
                    .map(|source| source.name.clone())
                    .unwrap_or_else(|| id.clone()),
                requested: stat.requested,
                hits: stat.hits,
                misses: stat.misses,
                errors: stat.errors,
                cached: stat.cached,
                skipped: stat.skipped,
            })
            .collect()
    }
}

#[derive(Template)]
#[template(path = "isbn.html")]
struct IsbnTemplate {
    running: bool,
    progress: Option<IsbnUpdateProgress>,
    runs: Vec<IsbnUpdateRun>,
}

impl IsbnTemplate {
    fn progress_processed(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.processed)
            .unwrap_or(0)
    }

    fn progress_total(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.total)
            .unwrap_or(0)
    }

    fn progress_updated(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.updated)
            .unwrap_or(0)
    }

    fn progress_failed(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.failed)
            .unwrap_or(0)
    }

    fn progress_unable(&self) -> usize {
        self.progress
            .as_ref()
            .map(|progress| progress.unable)
            .unwrap_or(0)
    }

    fn progress_current(&self) -> &str {
        self.progress
            .as_ref()
            .map(|progress| progress.current.as_str())
            .unwrap_or("")
    }
}

#[derive(Debug, Clone)]
struct ClcOption {
    code: String,
    label: String,
    selected: bool,
}

#[derive(Debug, Clone)]
struct ClcGroup {
    label: String,
    options: Vec<ClcOption>,
}

#[derive(Debug, Clone)]
struct ClcWorkGroup {
    code: String,
    label: String,
    count: usize,
    children: Vec<ClcWorkGroup>,
}

#[derive(Debug, Clone)]
struct ClcTopGroup {
    code: String,
    label: String,
    count: usize,
    children: Vec<ClcWorkGroup>,
}

#[derive(Debug, Clone)]
struct SourceView {
    id: i64,
    name: String,
    kind: String,
    location: String,
    enabled: bool,
    scan_on_add: bool,
    schedule: String,
    last_status: String,
    last_time: String,
    last_error: String,
}

#[derive(Template)]
#[template(path = "sources.html")]
struct SourcesTemplate {
    sources: Vec<SourceView>,
    notice: String,
    error: String,
    has_secret: bool,
}

#[derive(Debug, Deserialize)]
struct SourceForm {
    name: String,
    kind: String,
    location: String,
    username: Option<String>,
    password: Option<String>,
    scan_on_add: Option<String>,
    schedule: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SourcesQuery {
    added: Option<String>,
    reclassified: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IndexQuery {
    q: Option<String>,
    publisher: Option<String>,
    format: Option<String>,
    source: Option<String>,
    page: Option<String>,
    view: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CategoryQuery {
    publisher: Option<String>,
    format: Option<String>,
    source: Option<String>,
    page: Option<String>,
    view: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FileQuery {
    download: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LoginQuery {
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LoginForm {
    username: String,
    password: String,
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ClassifyForm {
    clc_code: String,
    clc_custom: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IsbnForm {
    isbn: String,
}

#[derive(Debug, Deserialize)]
struct ClassifyRequest {
    scope: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct DetailQuery {
    isbn: Option<String>,
    shelf: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreateShelfForm {
    group_name: Option<String>,
    name: String,
}

#[derive(Debug, Deserialize)]
struct AddToShelfForm {
    shelf_id: i64,
}

#[derive(Debug, Deserialize)]
struct ShelfWorkForm {
    work_id: i64,
}

#[derive(Debug, Default, Deserialize)]
struct ShelvesQuery {
    created: Option<i64>,
    exists: Option<i64>,
    removed: Option<i64>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ProgressUpdate {
    file_id: i64,
    format: String,
    locator: String,
    percent: f64,
}

#[derive(Debug, Deserialize)]
struct BookmarkInput {
    name: Option<String>,
    file_id: i64,
    format: String,
    locator: String,
    percent: f64,
}

pub fn router(state: AppState) -> Router {
    let static_dir = state.static_dir.clone();
    Router::new()
        .route("/", get(index))
        .route("/category/{code}", get(category_works))
        .route("/works/{id}", get(detail))
        .route("/works/{id}/classify", post(classify_work))
        .route("/works/{id}/isbn", post(update_isbn))
        .route("/works/{id}/shelf", post(add_work_to_shelf))
        .route("/read/{id}", get(read_file))
        .route("/files/{id}", get(file))
        .route("/files/{id}/book.epub", get(file))
        .route("/files/{id}/book.pdf", get(file))
        .route("/text/{id}", get(text_file))
        .route("/covers/{file}", get(cover))
        .route("/opds", get(opds_root))
        .route("/opds/all", get(opds_all))
        .route("/opds/latest", get(opds_latest))
        .route("/opds/publisher/{name}", get(opds_publisher))
        .route("/login", get(login_get).post(login_post))
        .route("/logout", post(logout))
        .route("/scans", get(scans_page))
        .route("/scan", post(scan_now))
        .route("/rebuild", post(rebuild_all))
        .route("/classify", get(classify_page).post(classify_now))
        .route("/classify/cancel", post(classify_cancel))
        .route("/isbn", get(isbn_page).post(isbn_now))
        .route("/lucky", get(lucky))
        .route("/shelves", get(shelves_page).post(create_shelf))
        .route("/shelves/{id}", get(shelf_page))
        .route("/shelves/{id}/remove", post(remove_shelf_work))
        .route("/shelves/{id}/delete", post(delete_shelf))
        .route("/sources", get(sources_page).post(add_source))
        .route("/sources/{id}/delete", post(delete_source))
        .route("/sources/{id}/scan", post(scan_source))
        .route("/sources/{id}/rebuild", post(rebuild_source))
        .route("/reclassify", post(reclassify))
        .route("/api/scans", get(api_scans))
        .route("/api/scans/current", get(api_scan_current))
        .route("/api/scans/{id}", get(api_scan))
        .route("/api/classify/current", get(api_classify_current))
        .route("/api/classify/runs", get(api_classify_runs))
        .route("/api/isbn/current", get(api_isbn_current))
        .route("/api/isbn/runs", get(api_isbn_runs))
        .route(
            "/api/progress/{work_id}",
            get(get_progress).post(save_progress),
        )
        .route(
            "/api/bookmarks/{id}",
            get(list_bookmarks)
                .post(add_bookmark)
                .delete(remove_bookmark),
        )
        .route("/api/bookmarks/{id}/record", post(record_bookmark))
        .route("/health", get(health))
        .nest_service("/static", ServeDir::new(static_dir))
        .with_state(state)
}

async fn index(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<IndexQuery>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let page = query
        .page
        .as_deref()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let source_id = query
        .source
        .as_deref()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0);
    let compact = query.view.as_deref() == Some("compact");
    let view_mode = if compact {
        "compact".to_string()
    } else {
        "detail".to_string()
    };
    let filter = WorkFilter {
        query: clean(query.q),
        publisher: clean(query.publisher),
        format: clean(query.format),
        source_id,
        clc_code: None,
    };
    let flat = filter.query.is_some();
    let db = state.db.clone();
    let filter_db = filter.clone();
    let result = blocking(move || {
        let publishers = db.publishers()?;
        let sources = db.list_sources()?;
        if flat {
            let works = db.list_works(&filter_db, PER_PAGE, (page - 1) * PER_PAGE)?;
            let total = db.count_works(&filter_db)?;
            Ok((true, works, Vec::new(), total, publishers, sources))
        } else {
            let works = db.list_works_tree(&filter_db)?;
            let total = works.len() as i64;
            let tree = build_clc_tree(works);
            Ok((false, Vec::new(), tree, total, publishers, sources))
        }
    })
    .await;
    let (flat, works, tree, total, publishers, sources) = match result {
        Ok(value) => value,
        Err(error) => return internal(error),
    };
    let lucky_works = if flat || compact {
        Vec::new()
    } else {
        let lucky_db = state.db.clone();
        match blocking(move || lucky_db.random_works(10)).await {
            Ok(works) => works,
            Err(error) => return internal(error),
        }
    };
    let source_options = sources
        .into_iter()
        .map(|source| SourceOption {
            id: source.id,
            name: source.name,
            selected: source_id == Some(source.id),
        })
        .collect();
    let searching = filter.query.is_some();
    let total_pages = if flat {
        ((total + PER_PAGE - 1) / PER_PAGE).max(1)
    } else {
        1
    };
    let progress = state.scanner.progress();
    let template = IndexTemplate {
        query: filter.query.clone().unwrap_or_default(),
        publisher: filter.publisher.clone().unwrap_or_default(),
        format: filter.format.clone().unwrap_or_default(),
        publishers,
        formats: ["epub", "azw3", "pdf", "mobi", "azw", "txt"]
            .into_iter()
            .map(str::to_string)
            .collect(),
        source_options,
        source_id: source_id.unwrap_or(0),
        works,
        tree,
        searching,
        compact,
        flat,
        view_mode,
        total,
        page,
        total_pages,
        prev_page: if searching && page > 1 { page - 1 } else { 0 },
        next_page: if searching && page < total_pages {
            page + 1
        } else {
            0
        },
        scanning: progress.is_some(),
        scan_source: progress
            .as_ref()
            .map(|progress| progress.source_name.clone())
            .unwrap_or_default(),
        scan_phase: progress
            .as_ref()
            .map(|progress| progress.phase.clone())
            .unwrap_or_default(),
        scan_processed: progress
            .as_ref()
            .map(|progress| progress.processed)
            .unwrap_or(0),
        scan_total: progress
            .as_ref()
            .map(|progress| progress.total)
            .unwrap_or(0),
        lucky_works,
    };
    render(template)
}

async fn lucky(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    match blocking(move || db.random_works(10)).await {
        Ok(lucky_works) => render(LuckyTemplate { lucky_works }),
        Err(error) => internal(error),
    }
}

async fn category_works(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(code): Path<String>,
    Query(query): Query<CategoryQuery>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let page = query
        .page
        .as_deref()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let source_id = query
        .source
        .as_deref()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0);
    let view_mode = if query.view.as_deref() == Some("compact") {
        "compact".to_string()
    } else {
        "detail".to_string()
    };
    let filter = WorkFilter {
        query: None,
        publisher: clean(query.publisher),
        format: clean(query.format),
        source_id,
        clc_code: Some(code.clone()),
    };
    let publisher = filter.publisher.clone().unwrap_or_default();
    let format = filter.format.clone().unwrap_or_default();
    let db = state.db.clone();
    let result = blocking(move || {
        let total = db.count_works(&filter)?;
        let works = db.list_works(&filter, PER_CATEGORY, (page - 1) * PER_CATEGORY)?;
        Ok((works, total))
    })
    .await;
    let (works, total) = match result {
        Ok(value) => value,
        Err(error) => return internal(error),
    };
    let total_pages = ((total + PER_CATEGORY - 1) / PER_CATEGORY).max(1);
    render(CategoryTemplate {
        works,
        code,
        total,
        page,
        total_pages,
        publisher,
        format,
        source_id: source_id.unwrap_or(0),
        view_mode,
    })
}

async fn detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<DetailQuery>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let result = blocking(move || {
        let detail = db.get_work(id)?;
        let shelves = db.list_shelves()?;
        Ok((detail, shelves))
    })
    .await;
    match result {
        Ok((Some(detail), shelves)) => {
            let cover_url = detail.work.cover_url().to_string();
            let clc_unclassified_selected = detail.work.clc_is_unclassified();
            let clc_groups = build_clc_options(&detail.work.clc_code);
            let isbn_status = query.isbn.unwrap_or_default();
            let shelf_status = query.shelf.unwrap_or_default();
            render(DetailTemplate {
                work: detail.work,
                files: detail.files,
                cover_url,
                clc_groups,
                clc_unclassified_selected,
                isbn_status,
                shelf_status,
                shelves,
            })
        }
        Ok((None, _)) => not_found(),
        Err(error) => internal(error),
    }
}

async fn update_isbn(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Form(form): Form<IsbnForm>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let Some(isbn) = normalize_isbn_input(&form.isbn) else {
        return Redirect::to(&format!("/works/{id}?isbn=invalid")).into_response();
    };
    let db = state.db.clone();
    match blocking(move || db.update_work_isbn(id, &isbn)).await {
        Ok(true) => Redirect::to(&format!("/works/{id}?isbn=saved")).into_response(),
        Ok(false) => not_found(),
        Err(error) => internal(error),
    }
}

fn normalize_isbn_input(value: &str) -> Option<String> {
    let normalized: String = value
        .chars()
        .filter(|character| character.is_ascii_digit() || matches!(character, 'x' | 'X'))
        .map(|character| character.to_ascii_uppercase())
        .collect();
    match normalized.len() {
        10 if normalized[..9]
            .chars()
            .all(|character| character.is_ascii_digit()) =>
        {
            Some(normalized)
        }
        13 if normalized
            .chars()
            .all(|character| character.is_ascii_digit()) =>
        {
            Some(normalized)
        }
        _ => None,
    }
}

async fn add_work_to_shelf(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(work_id): Path<i64>,
    Form(form): Form<AddToShelfForm>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let shelf_id = form.shelf_id;
    match blocking(move || db.add_to_shelf(shelf_id, work_id)).await {
        Ok(ShelfAddResult::Added) => {
            Redirect::to(&format!("/works/{work_id}?shelf=added")).into_response()
        }
        Ok(ShelfAddResult::Exists) => {
            Redirect::to(&format!("/works/{work_id}?shelf=exists")).into_response()
        }
        Ok(ShelfAddResult::Full) => {
            Redirect::to(&format!("/works/{work_id}?shelf=full")).into_response()
        }
        Ok(ShelfAddResult::ShelfNotFound) => {
            Redirect::to(&format!("/works/{work_id}?shelf=missing")).into_response()
        }
        Ok(ShelfAddResult::WorkNotFound) => not_found(),
        Err(error) => internal(error),
    }
}

async fn shelves_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ShelvesQuery>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let shelves = match blocking(move || db.list_shelves()).await {
        Ok(shelves) => shelves,
        Err(error) => return internal(error),
    };
    let (notice, error) = if query.created.is_some() {
        ("书架已创建".to_string(), String::new())
    } else if query.exists.is_some() {
        (String::new(), "同名书架已存在，请换一个名称".to_string())
    } else if query.error.as_deref() == Some("invalid") {
        (
            String::new(),
            "书架名称不能为空，且一级/二级名称最多 40 字".to_string(),
        )
    } else if query.removed.is_some() {
        ("书架已删除".to_string(), String::new())
    } else {
        (String::new(), String::new())
    };
    render(ShelvesTemplate {
        groups: group_shelves(shelves),
        notice,
        error,
    })
}

async fn create_shelf(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CreateShelfForm>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let group_name = form
        .group_name
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let name = form.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 40 || group_name.chars().count() > 40 {
        return Redirect::to("/shelves?error=invalid").into_response();
    }
    let db = state.db.clone();
    match blocking(move || db.create_shelf(&group_name, &name)).await {
        Ok(Some(_)) => Redirect::to("/shelves?created=1").into_response(),
        Ok(None) => Redirect::to("/shelves?exists=1").into_response(),
        Err(error) => internal(error),
    }
}

async fn shelf_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<ShelvesQuery>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let shelf = match blocking(move || db.get_shelf(id)).await {
        Ok(Some(shelf)) => shelf,
        Ok(None) => return not_found(),
        Err(error) => return internal(error),
    };
    let notice = if query.removed.is_some() {
        "已从书架移出".to_string()
    } else {
        String::new()
    };
    render(ShelfTemplate {
        shelf,
        notice,
        error: String::new(),
    })
}

async fn remove_shelf_work(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Form(form): Form<ShelfWorkForm>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let work_id = form.work_id;
    match blocking(move || db.remove_from_shelf(id, work_id)).await {
        Ok(_) => Redirect::to(&format!("/shelves/{id}?removed=1")).into_response(),
        Err(error) => internal(error),
    }
}

async fn delete_shelf(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    match blocking(move || db.delete_shelf(id)).await {
        Ok(_) => Redirect::to("/shelves?removed=1").into_response(),
        Err(error) => internal(error),
    }
}

fn group_shelves(shelves: Vec<ShelfSummary>) -> Vec<ShelfGroupView> {
    let mut map: std::collections::BTreeMap<String, Vec<ShelfSummary>> =
        std::collections::BTreeMap::new();
    for shelf in shelves {
        map.entry(shelf.group_name.clone()).or_default().push(shelf);
    }
    map.into_iter()
        .map(|(name, shelves)| ShelfGroupView { name, shelves })
        .collect()
}

async fn classify_work(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Form(form): Form<ClassifyForm>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let custom = form
        .clc_custom
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let (code, label) = if let Some(custom) = custom {
        match crate::clc::normalize_code(custom) {
            Some(code) => {
                let label = crate::clc::label_for_code(&code);
                (code, label)
            }
            None => return (StatusCode::BAD_REQUEST, "分类号格式不正确").into_response(),
        }
    } else {
        let code = form.clc_code.trim().to_string();
        if code.is_empty() || code == crate::clc::UNCLASSIFIED_CODE {
            (
                crate::clc::UNCLASSIFIED_CODE.to_string(),
                "未分类".to_string(),
            )
        } else {
            match crate::clc::level2_label(&code) {
                Some(label) => (code, label.to_string()),
                None => return (StatusCode::BAD_REQUEST, "未知分类号").into_response(),
            }
        }
    };
    let db = state.db.clone();
    match blocking(move || db.set_work_clc_manual(id, &code, &label)).await {
        Ok(_) => Redirect::to(&format!("/works/{id}#classification")).into_response(),
        Err(error) => internal(error),
    }
}

fn build_clc_options(current: &str) -> Vec<ClcGroup> {
    let mut groups = Vec::new();
    for level in crate::clc::LEVEL1 {
        let options: Vec<ClcOption> = crate::clc::CATEGORIES
            .iter()
            .filter(|category| category.code.starts_with(level.code))
            .map(|category| ClcOption {
                code: category.code.to_string(),
                label: category.label.to_string(),
                selected: category.code == current,
            })
            .collect();
        if !options.is_empty() {
            groups.push(ClcGroup {
                label: format!("{} {}", level.code, level.label),
                options,
            });
        }
    }
    groups
}

async fn text_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let record = match blocking(move || db.get_file(id)).await {
        Ok(Some(record)) => record,
        Ok(None) => return not_found(),
        Err(error) => return internal(error),
    };
    if !record.format.eq_ignore_ascii_case("txt") {
        return not_found();
    }
    let db = state.db.clone();
    let source_id = record.source_id;
    let secret = state.config.secret.clone();
    let config = match blocking(move || load_source_config(&db, secret.as_deref(), source_id)).await
    {
        Ok(config) => config,
        Err(error) => return internal(error),
    };
    let backend = match SourceBackend::build(&config) {
        Ok(backend) => backend,
        Err(error) => return internal(error),
    };
    let bytes = match backend.read(&record.rel_path).await {
        Ok(bytes) => bytes,
        Err(error) => return internal(error),
    };
    let (decoded, _, had_errors) = encoding_rs::UTF_8.decode(&bytes);
    let text = if had_errors {
        encoding_rs::GB18030.decode(&bytes).0.into_owned()
    } else {
        decoded.into_owned()
    };
    let text = text.trim_start_matches('\u{feff}').to_string();
    let mut response = Response::new(Body::from(text));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    response
}

async fn read_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let record = match blocking(move || db.get_file(id)).await {
        Ok(Some(record)) => record,
        Ok(None) => return not_found(),
        Err(error) => return internal(error),
    };
    if record.missing {
        return not_found();
    }
    let format = record.format.to_ascii_lowercase();
    let download_url = format!("/files/{}?download=1", record.id);
    let file_url = format!("/files/{}", record.id);
    let back_url = format!("/works/{}", record.work_id);

    if format == "txt" {
        let db = state.db.clone();
        let work_id = record.work_id;
        let title = match blocking(move || db.get_work(work_id)).await {
            Ok(Some(detail)) => detail.work.title,
            _ => record.basename.clone(),
        };
        return render(ReaderTemplate {
            title,
            work_id,
            file_id: record.id,
            file_url: file_url.clone(),
            download_url,
            back_url,
            is_epub: false,
            is_pdf: false,
            is_txt: true,
            is_kindle: false,
            text_url: format!("/text/{}", record.id),
            has_toc: false,
            supported: true,
            page_count: 0,
            file_size: record.size,
            message: String::new(),
        });
    }

    if matches!(format.as_str(), "azw3" | "azw" | "mobi") {
        return render(ReaderTemplate {
            title: record.basename.clone(),
            work_id: record.work_id,
            file_id: record.id,
            file_url: file_url.clone(),
            download_url,
            back_url,
            is_epub: false,
            is_pdf: false,
            is_txt: false,
            is_kindle: true,
            text_url: String::new(),
            has_toc: true,
            supported: true,
            page_count: 0,
            file_size: record.size,
            message: String::new(),
        });
    }

    if !matches!(format.as_str(), "epub" | "pdf") {
        return not_found();
    }

    if format == "epub" {
        let db = state.db.clone();
        let work_id = record.work_id;
        let files = match blocking(move || db.list_files(work_id)).await {
            Ok(files) => files,
            Err(error) => return internal(error),
        };
        if let Some(kindle) = preferred_kindle(&files) {
            return Redirect::to(&format!("/read/{}", kindle.id)).into_response();
        }
    }

    let db = state.db.clone();
    let work_id = record.work_id;
    let title = match blocking(move || db.get_work(work_id)).await {
        Ok(Some(detail)) => detail.work.title,
        _ => record.basename.clone(),
    };
    let file_url = if format == "epub" {
        format!("/files/{}/book.epub", record.id)
    } else {
        format!("/files/{}/book.pdf", record.id)
    };
    render(ReaderTemplate {
        title,
        work_id,
        file_id: record.id,
        file_url,
        download_url,
        back_url,
        is_epub: format == "epub",
        is_pdf: format == "pdf",
        is_txt: false,
        is_kindle: false,
        text_url: String::new(),
        has_toc: format == "epub" || format == "pdf",
        supported: true,
        page_count: record.page_count.max(1),
        file_size: record.size,
        message: String::new(),
    })
}

async fn cover(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let Some(work_id) = file
        .strip_suffix(".jpg")
        .and_then(|value| value.parse::<i64>().ok())
    else {
        return not_found();
    };
    if !state.covers.is_ready(work_id) {
        if let Err(error) = maybe_pdf_cover(&state, work_id).await {
            tracing::warn!(work_id, %error, "按需生成 PDF 封面失败");
        }
    }
    let path = state.covers.path_for(work_id);
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mut response = Response::new(Body::from(bytes));
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static(COVER_CACHE));
            response
        }
        Err(_) => not_found(),
    }
}

async fn file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<FileQuery>,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let record = match blocking(move || db.get_file(id)).await {
        Ok(Some(record)) => record,
        Ok(None) => return not_found(),
        Err(error) => return internal(error),
    };
    if record.missing {
        return not_found();
    }
    let db = state.db.clone();
    let source_id = record.source_id;
    let secret = state.config.secret.clone();
    let config = match blocking(move || load_source_config(&db, secret.as_deref(), source_id)).await
    {
        Ok(config) => config,
        Err(error) => return internal(error),
    };
    let backend = match SourceBackend::build(&config) {
        Ok(backend) => backend,
        Err(error) => return internal(error),
    };
    let total = record.size.max(0) as u64;
    let range = match parse_range(
        headers
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok()),
        total,
    ) {
        Ok(range) => range,
        Err(()) => return range_not_satisfiable(total),
    };
    let (start, end) = range.unwrap_or((0, total.saturating_sub(1)));
    let length = if range.is_some() {
        end.saturating_sub(start) + 1
    } else {
        total
    };
    let status = if range.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };

    let body = match &backend {
        SourceBackend::Local(local) => {
            let mut handle = match local.open(&record.rel_path).await {
                Ok(handle) => handle,
                Err(error) => return internal(error),
            };
            if range.is_some() {
                if let Err(error) = handle.seek(std::io::SeekFrom::Start(start)).await {
                    return internal(error);
                }
                Body::from_stream(ReaderStream::new(handle.take(length)))
            } else {
                Body::from_stream(ReaderStream::new(handle))
            }
        }
        SourceBackend::WebDav(webdav) => match webdav.get(&record.rel_path, range).await {
            Ok(response) => {
                if range.is_some() && response.status() == StatusCode::OK {
                    match response.bytes().await {
                        Ok(bytes) => {
                            let start_index = start as usize;
                            let end_index = (end as usize).min(bytes.len().saturating_sub(1));
                            if start_index >= bytes.len() {
                                return range_not_satisfiable(total);
                            }
                            Body::from(bytes[start_index..=end_index].to_vec())
                        }
                        Err(error) => return internal(error),
                    }
                } else {
                    Body::from_stream(response.bytes_stream())
                }
            }
            Err(error) => return internal(error),
        },
    };

    let etag = if record.hash.is_empty() {
        format!("\"{}-{}-{}\"", record.id, record.size, record.mtime)
    } else {
        format!("\"{}\"", record.hash)
    };
    let filename = record
        .rel_path
        .rsplit('/')
        .next()
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}.{}", record.basename, record.format));
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let response_headers = response.headers_mut();
    let content_type = if query.download.is_some() {
        "application/octet-stream"
    } else {
        record.mime_type()
    };
    response_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response_headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&length.to_string()).unwrap_or(HeaderValue::from_static("0")),
    );
    response_headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).unwrap_or(HeaderValue::from_static("\"unknown\"")),
    );
    response_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    let disposition_type = if query.download.is_some() {
        "attachment"
    } else {
        "inline"
    };
    let ascii_filename: String = filename
        .chars()
        .map(|character| {
            if character.is_ascii_graphic() && character != '"' && character != '\\' {
                character
            } else {
                '_'
            }
        })
        .collect();
    let ascii_filename = if ascii_filename.is_empty() {
        format!("download.{}", record.format)
    } else {
        ascii_filename
    };
    let disposition = format!(
        "{disposition_type}; filename=\"{ascii_filename}\"; filename*=UTF-8''{}",
        utf8_percent_encode(&filename, NON_ALPHANUMERIC)
    );
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        response_headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if let Some((range_start, range_end)) = range {
        if let Ok(value) =
            HeaderValue::from_str(&format!("bytes {range_start}-{range_end}/{total}"))
        {
            response_headers.insert(header::CONTENT_RANGE, value);
        }
    }
    response
}

async fn opds_root(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let publishers = match blocking(move || db.publishers()).await {
        Ok(publishers) => publishers,
        Err(error) => return internal(error),
    };
    let now = Utc::now().to_rfc3339();
    let mut xml = String::new();
    let _ = writeln!(xml, r#"<?xml version="1.0" encoding="utf-8"?>"#);
    let _ = writeln!(
        xml,
        r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:opds="http://opds-spec.org/2010/catalog">"#
    );
    let _ = write!(
        xml,
        "<id>urn:llibrary:root</id><title>LLibrary</title><updated>{now}</updated>"
    );
    let _ = writeln!(
        xml,
        r#"<link rel="self" href="/opds" type="application/atom+xml;profile=opds-catalog;kind=navigation"/>"#
    );
    for (title, href) in [("全部作品", "/opds/all"), ("最新入库", "/opds/latest")] {
        let _ = write!(
            xml,
            "<entry><title>{}</title><id>urn:llibrary:{}</id><updated>{now}</updated><link rel=\"subsection\" href=\"{}\" type=\"application/atom+xml;profile=opds-catalog;kind=acquisition\"/></entry>",
            xml_escape(title),
            xml_escape(href),
            href
        );
    }
    for publisher in publishers {
        let href = format!(
            "/opds/publisher/{}",
            utf8_percent_encode(&publisher, NON_ALPHANUMERIC)
        );
        let _ = write!(
            xml,
            "<entry><title>{}</title><id>urn:llibrary:publisher:{}</id><updated>{now}</updated><link rel=\"subsection\" href=\"{}\" type=\"application/atom+xml;profile=opds-catalog;kind=acquisition\"/></entry>",
            xml_escape(&publisher),
            xml_escape(&publisher),
            href
        );
    }
    let _ = writeln!(xml, "</feed>");
    opds_response(xml, "navigation")
}

async fn opds_all(State(state): State<AppState>, headers: HeaderMap) -> Response {
    opds_feed(state, headers, None, false).await
}

async fn opds_latest(State(state): State<AppState>, headers: HeaderMap) -> Response {
    opds_feed(state, headers, None, true).await
}

async fn opds_publisher(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    opds_feed(state, headers, Some(name), false).await
}

async fn opds_feed(
    state: AppState,
    headers: HeaderMap,
    publisher: Option<String>,
    latest: bool,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let publisher_db = publisher.clone();
    let works =
        match blocking(move || db.list_works_opds(publisher_db.as_deref(), 100, latest)).await {
            Ok(works) => works,
            Err(error) => return internal(error),
        };
    let now = Utc::now().to_rfc3339();
    let self_href = match &publisher {
        Some(name) => format!(
            "/opds/publisher/{}",
            utf8_percent_encode(name, NON_ALPHANUMERIC)
        ),
        None if latest => "/opds/latest".to_string(),
        None => "/opds/all".to_string(),
    };
    let title = publisher
        .as_deref()
        .map(|name| format!("{name} - LLibrary"))
        .unwrap_or_else(|| {
            if latest {
                "最新入库 - LLibrary".to_string()
            } else {
                "全部作品 - LLibrary".to_string()
            }
        });
    let mut xml = String::new();
    let _ = writeln!(xml, r#"<?xml version="1.0" encoding="utf-8"?>"#);
    let _ = writeln!(
        xml,
        r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:opds="http://opds-spec.org/2010/catalog">"#
    );
    let _ = write!(
        xml,
        "<id>urn:llibrary:feed:{}</id><title>{}</title><updated>{now}</updated>",
        xml_escape(&self_href),
        xml_escape(&title)
    );
    let _ = writeln!(
        xml,
        r#"<link rel="self" href="{}" type="application/atom+xml;profile=opds-catalog;kind=acquisition"/>"#,
        self_href
    );
    for work in works {
        let db = state.db.clone();
        let work_id = work.id;
        let files = match blocking(move || db.list_files(work_id)).await {
            Ok(files) => files,
            Err(error) => return internal(error),
        };
        let _ = write!(
            xml,
            "<entry><id>urn:llibrary:work:{}</id><title>{}</title><updated>{now}</updated>",
            work.id,
            xml_escape(&work.title)
        );
        if !work.authors.is_empty() {
            let _ = write!(
                xml,
                "<author><name>{}</name></author>",
                xml_escape(&work.authors)
            );
        }
        if !work.description.is_empty() {
            let _ = write!(xml, "<summary>{}</summary>", xml_escape(&work.description));
        }
        let cover = work.cover_url();
        let _ = write!(
            xml,
            r#"<link rel="http://opds-spec.org/image" href="{}" type="image/jpeg"/>"#,
            xml_escape(cover)
        );
        for file in files.into_iter().filter(|file| !file.missing) {
            let _ = write!(
                xml,
                r#"<link rel="http://opds-spec.org/acquisition" href="/files/{}" type="{}"/>"#,
                file.id,
                file.mime_type()
            );
        }
        let _ = write!(xml, "</entry>");
    }
    let _ = writeln!(xml, "</feed>");
    opds_response(xml, "acquisition")
}

async fn login_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<LoginQuery>,
) -> Response {
    let next = safe_next(query.next);
    if state.auth.authenticate(&headers) {
        return Redirect::to(&next).into_response();
    }
    render(LoginTemplate {
        error: String::new(),
        next,
    })
}

async fn login_post(State(state): State<AppState>, Form(form): Form<LoginForm>) -> Response {
    let next = safe_next(form.next);
    let Some(token) = state.auth.login(&form.username, &form.password) else {
        let html = LoginTemplate {
            error: "用户名或密码错误".to_string(),
            next,
        }
        .render()
        .unwrap_or_else(|_| "登录失败".to_string());
        return (StatusCode::UNAUTHORIZED, Html(html)).into_response();
    };
    let cookie =
        format!("{SESSION_COOKIE}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age=604800");
    let mut response = Redirect::to(&next).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = auth::session_token(&headers) {
        state.auth.logout(&token);
    }
    let cookie = format!("{SESSION_COOKIE}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0");
    let mut response = Redirect::to("/login").into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

async fn scans_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let runs = match blocking(move || db.latest_scan_runs(20)).await {
        Ok(runs) => runs,
        Err(error) => return internal(error),
    };
    let progress = state.scanner.progress();
    render(ScansTemplate {
        scanning: progress.is_some(),
        progress,
        runs,
    })
}

async fn scan_now(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    match state.scanner.enqueue_all().await {
        Ok(()) => Redirect::to("/scans").into_response(),
        Err(error) => internal(error),
    }
}

async fn rebuild_all(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    match state.scanner.enqueue_rebuild_all().await {
        Ok(()) => Redirect::to("/scans").into_response(),
        Err(error) => internal(error),
    }
}

async fn classify_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let runs = match blocking(move || db.latest_classify_runs(20)).await {
        Ok(runs) => runs,
        Err(error) => return internal(error),
    };
    let progress = state.classifier.progress();
    let sources = state.classifier.sources();
    let names: std::collections::HashMap<String, String> = sources
        .iter()
        .map(|source| (source.id.clone(), source.name.clone()))
        .collect();
    let latest_sources = runs
        .first()
        .map(|run| {
            run.stats
                .sources
                .iter()
                .map(|(id, stat)| SourceStatView {
                    id: id.clone(),
                    name: names.get(id).cloned().unwrap_or_else(|| id.clone()),
                    requested: stat.requested,
                    hits: stat.hits,
                    misses: stat.misses,
                    errors: stat.errors,
                    cached: stat.cached,
                    skipped: stat.skipped,
                })
                .collect()
        })
        .unwrap_or_default();
    render(ClassifyTemplate {
        running: progress.is_some(),
        progress,
        runs,
        sources,
        latest_sources,
    })
}

async fn classify_cancel(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    state.classifier.cancel();
    Redirect::to("/classify").into_response()
}

async fn classify_now(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<ClassifyRequest>,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let scope = form
        .scope
        .as_deref()
        .and_then(ClassifyScope::parse)
        .unwrap_or(ClassifyScope::Missing);
    match state.classifier.enqueue(scope).await {
        Ok(()) => Redirect::to("/classify").into_response(),
        Err(error) => internal(error),
    }
}

async fn isbn_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    let runs = match blocking(move || db.latest_isbn_runs(20)).await {
        Ok(runs) => runs,
        Err(error) => return internal(error),
    };
    let progress = state.isbn_updater.progress();
    render(IsbnTemplate {
        running: progress.is_some(),
        progress,
        runs,
    })
}

async fn isbn_now(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    match state.isbn_updater.enqueue().await {
        Ok(()) => Redirect::to("/isbn").into_response(),
        Err(error) => internal(error),
    }
}

async fn sources_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SourcesQuery>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let sources = match load_source_views(&state).await {
        Ok(sources) => sources,
        Err(error) => return internal(error),
    };
    let notice = if query.added.is_some() {
        "来源已添加".to_string()
    } else if let Some(count) = query.reclassified {
        format!("已重新分类 {count} 个作品（手工分类已保留）")
    } else {
        String::new()
    };
    render(SourcesTemplate {
        sources,
        notice,
        error: String::new(),
        has_secret: state.config.secret.is_some(),
    })
}

async fn add_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<SourceForm>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    match save_source(&state, form).await {
        Ok(()) => Redirect::to("/sources?added=1").into_response(),
        Err(error) => {
            let sources = load_source_views(&state).await.unwrap_or_default();
            render(SourcesTemplate {
                sources,
                notice: String::new(),
                error: error.to_string(),
                has_secret: state.config.secret.is_some(),
            })
        }
    }
}

async fn save_source(state: &AppState, form: SourceForm) -> Result<()> {
    let name = form.name.trim().to_string();
    if name.is_empty() {
        anyhow::bail!("名称不能为空");
    }
    let location = form.location.trim().to_string();
    if location.is_empty() {
        anyhow::bail!("位置不能为空");
    }
    let kind =
        SourceKind::parse(form.kind.trim()).ok_or_else(|| anyhow::anyhow!("未知来源类型"))?;
    let schedule = form
        .schedule
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(schedule) = &schedule {
        if crate::scanner::parse_schedule(schedule).is_none() {
            anyhow::bail!("cron 表达式无效，例如 0 3 * * *");
        }
    }
    let scan_on_add = form.scan_on_add.is_some();
    let encrypted = match kind {
        SourceKind::Local => {
            if !FsPath::new(&location).is_dir() {
                anyhow::bail!("容器内路径不存在或不是目录: {location}");
            }
            None
        }
        SourceKind::WebDav => {
            let username = form
                .username
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            let password = form
                .password
                .as_deref()
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            let (Some(username), Some(password)) = (username, password) else {
                anyhow::bail!("WebDAV 来源需要用户名和密码");
            };
            let url = Url::parse(&location)
                .map_err(|error| anyhow::anyhow!("WebDAV URL 无效: {error}"))?;
            if !matches!(url.scheme(), "http" | "https") {
                anyhow::bail!("WebDAV URL 必须是 http 或 https");
            }
            let secret =
                state.config.secret.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("未配置 LLIBRARY_SECRET，无法保存 WebDAV 凭据")
                })?;
            let credentials = WebDavCredentials { username, password };
            Some(SecretBox::new(secret).encode_credentials(&credentials)?)
        }
    };
    let hash_policy = match kind {
        SourceKind::Local => "hash",
        SourceKind::WebDav => "none",
    };
    let db = state.db.clone();
    let id = blocking(move || {
        db.insert_source(
            &name,
            kind,
            &location,
            encrypted.as_deref(),
            true,
            scan_on_add,
            schedule.as_deref(),
            hash_policy,
        )
    })
    .await?;
    if scan_on_add {
        state.scanner.enqueue_source(id).await?;
    }
    Ok(())
}

async fn delete_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    match blocking(move || db.delete_source(id)).await {
        Ok(_) => Redirect::to("/sources").into_response(),
        Err(error) => internal(error),
    }
}

async fn scan_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    match state.scanner.enqueue_source(id).await {
        Ok(()) => Redirect::to("/sources").into_response(),
        Err(error) => internal(error),
    }
}

async fn rebuild_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    match state.scanner.enqueue_rebuild_source(id).await {
        Ok(()) => Redirect::to("/sources").into_response(),
        Err(error) => internal(error),
    }
}

async fn reclassify(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_web(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    match blocking(move || {
        db.reset_clc()?;
        crate::clc::classify_unclassified(&db)
    })
    .await
    {
        Ok(count) => Redirect::to(&format!("/sources?reclassified={count}")).into_response(),
        Err(error) => internal(error),
    }
}

async fn load_source_views(state: &AppState) -> Result<Vec<SourceView>> {
    let db = state.db.clone();
    blocking(move || {
        let sources = db.list_sources()?;
        let mut views = Vec::new();
        for source in sources {
            let run = db.latest_scan_for_source(source.id)?;
            let (last_status, last_time, last_error) = match run {
                Some(run) => (
                    run.status.clone(),
                    run.finished_at
                        .clone()
                        .unwrap_or_else(|| run.started_at.clone()),
                    run.error.clone().unwrap_or_default(),
                ),
                None => ("从未扫描".to_string(), String::new(), String::new()),
            };
            views.push(SourceView {
                id: source.id,
                name: source.name,
                kind: source.kind.as_str().to_string(),
                location: source.location,
                enabled: source.enabled,
                scan_on_add: source.scan_on_add,
                schedule: source.schedule.unwrap_or_default(),
                last_status,
                last_time,
                last_error,
            });
        }
        Ok(views)
    })
    .await
}

async fn api_scans(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    match blocking(move || db.latest_scan_runs(50)).await {
        Ok(runs) => Json(runs).into_response(),
        Err(error) => internal(error),
    }
}

async fn api_scan_current(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    Json(state.scanner.progress()).into_response()
}

async fn api_scan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    match blocking(move || db.get_scan_run(id)).await {
        Ok(Some(run)) => Json(run).into_response(),
        Ok(None) => not_found(),
        Err(error) => internal(error),
    }
}

async fn api_classify_current(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    Json(state.classifier.progress()).into_response()
}

async fn api_classify_runs(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    match blocking(move || db.latest_classify_runs(50)).await {
        Ok(runs) => Json(runs).into_response(),
        Err(error) => internal(error),
    }
}

async fn api_isbn_current(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    Json(state.isbn_updater.progress()).into_response()
}

async fn api_isbn_runs(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    match blocking(move || db.latest_isbn_runs(50)).await {
        Ok(runs) => Json(runs).into_response(),
        Err(error) => internal(error),
    }
}

async fn get_progress(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(work_id): Path<i64>,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    match blocking(move || db.get_reading_progress(work_id)).await {
        Ok(Some(progress)) => Json(progress).into_response(),
        Ok(None) => (StatusCode::NO_CONTENT).into_response(),
        Err(error) => internal(error),
    }
}

async fn save_progress(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(work_id): Path<i64>,
    Json(update): Json<ProgressUpdate>,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    if update.locator.len() > 2048 {
        return (StatusCode::BAD_REQUEST, "阅读定位信息过长").into_response();
    }
    let db = state.db.clone();
    let format = update.format.clone();
    let locator = update.locator.clone();
    let percent = update.percent;
    match blocking(move || {
        db.save_reading_progress(work_id, update.file_id, &format, &locator, percent)
    })
    .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => internal(error),
    }
}

async fn list_bookmarks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(work_id): Path<i64>,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    match blocking(move || db.list_bookmarks(work_id)).await {
        Ok(bookmarks) => Json(bookmarks).into_response(),
        Err(error) => internal(error),
    }
}

async fn add_bookmark(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(work_id): Path<i64>,
    Json(input): Json<BookmarkInput>,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    if input.locator.len() > 2048 {
        return (StatusCode::BAD_REQUEST, "阅读定位信息过长").into_response();
    }
    let name = input
        .name
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "default".to_string());
    if name.chars().count() > 40 {
        return (StatusCode::BAD_REQUEST, "书签名称过长").into_response();
    }
    let db = state.db.clone();
    let format = input.format;
    let locator = input.locator;
    let percent = input.percent;
    let file_id = input.file_id;
    match blocking(move || db.insert_bookmark(work_id, &name, file_id, &format, &locator, percent))
        .await
    {
        Ok(Some(bookmark)) => (StatusCode::CREATED, Json(bookmark)).into_response(),
        Ok(None) => (StatusCode::CONFLICT, "每本书最多 10 张书签").into_response(),
        Err(error) => internal(error),
    }
}

async fn record_bookmark(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<BookmarkInput>,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    if input.locator.len() > 2048 {
        return (StatusCode::BAD_REQUEST, "阅读定位信息过长").into_response();
    }
    let db = state.db.clone();
    let format = input.format;
    let locator = input.locator;
    let percent = input.percent;
    let file_id = input.file_id;
    match blocking(move || db.update_bookmark_location(id, file_id, &format, &locator, percent))
        .await
    {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(),
        Err(error) => internal(error),
    }
}

async fn remove_bookmark(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Some(response) = require_api(&state, &headers) {
        return response;
    }
    let db = state.db.clone();
    match blocking(move || db.delete_bookmark(id)).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(),
        Err(error) => internal(error),
    }
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

fn preferred_kindle(files: &[FileRecord]) -> Option<&FileRecord> {
    ["azw3", "azw", "mobi"].iter().find_map(|format| {
        files
            .iter()
            .find(|file| !file.missing && file.format.eq_ignore_ascii_case(format))
    })
}

fn require_web(_state: &AppState, _headers: &HeaderMap) -> Option<Response> {
    None
}

fn require_api(_state: &AppState, _headers: &HeaderMap) -> Option<Response> {
    None
}

fn render<T: Template>(template: T) -> Response {
    match template.render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => internal(error),
    }
}

fn internal(error: impl std::fmt::Display) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("内部错误: {error}"),
    )
        .into_response()
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "未找到").into_response()
}

fn clean(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn safe_next(value: Option<String>) -> String {
    value
        .filter(|value| value.starts_with('/') && !value.starts_with("//"))
        .unwrap_or_else(|| "/".to_string())
}

fn load_source_config(db: &Db, secret: Option<&str>, source_id: i64) -> Result<SourceConfig> {
    let record = db
        .get_source(source_id)?
        .with_context(|| format!("来源不存在: {source_id}"))?;
    let credentials = match db.get_source_credentials(source_id)? {
        Some(encrypted) => {
            if record.kind == SourceKind::WebDav {
                let secret = secret.ok_or_else(|| {
                    anyhow::anyhow!("未配置 LLIBRARY_SECRET，无法解密 WebDAV 凭据")
                })?;
                Some(SecretBox::new(secret).decode_credentials(&encrypted)?)
            } else {
                None
            }
        }
        None => None,
    };
    Ok(SourceConfig {
        record,
        credentials,
    })
}

async fn maybe_pdf_cover(state: &AppState, work_id: i64) -> Result<()> {
    if state.covers.is_ready(work_id) {
        return Ok(());
    }
    let db = state.db.clone();
    let files = blocking(move || db.list_files(work_id)).await?;
    let Some(pdf) = files
        .into_iter()
        .find(|file| file.format == "pdf" && !file.missing)
    else {
        state.covers.mark_ready(work_id)?;
        return Ok(());
    };
    let db = state.db.clone();
    let secret = state.config.secret.clone();
    let source_id = pdf.source_id;
    let config = blocking(move || load_source_config(&db, secret.as_deref(), source_id)).await?;
    let backend = SourceBackend::build(&config)?;
    let covers = state.covers.clone();
    if let Some(local) = backend.local() {
        let input = local.resolve(&pdf.rel_path);
        let path = tokio::task::spawn_blocking(move || covers.save_pdf_cover_path(work_id, &input))
            .await??;
        tracing::debug!(work_id, %path, "按需生成 PDF 封面完成");
    } else {
        let bytes = backend.read(&pdf.rel_path).await?;
        let path =
            tokio::task::spawn_blocking(move || covers.save_pdf_cover(work_id, &bytes)).await??;
        tracing::debug!(work_id, %path, "按需生成 PDF 封面完成");
    }
    Ok(())
}

fn parse_range(header_value: Option<&str>, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(value) = header_value else {
        return Ok(None);
    };
    let value = value.strip_prefix("bytes=").ok_or(())?;
    if value.contains(',') || size == 0 {
        return Err(());
    }
    let (start_raw, end_raw) = value.split_once('-').ok_or(())?;
    if start_raw.is_empty() {
        let suffix: u64 = end_raw.parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        let start = size.saturating_sub(suffix);
        return Ok(Some((start, size - 1)));
    }
    let start: u64 = start_raw.parse().map_err(|_| ())?;
    let end: u64 = if end_raw.is_empty() {
        size - 1
    } else {
        end_raw.parse().map_err(|_| ())?
    };
    if start >= size || start > end {
        return Err(());
    }
    Ok(Some((start, end.min(size - 1))))
}

fn range_not_satisfiable(size: u64) -> Response {
    let mut response = (StatusCode::RANGE_NOT_SATISFIABLE, "范围不可满足").into_response();
    if let Ok(value) = HeaderValue::from_str(&format!("bytes */{size}")) {
        response.headers_mut().insert(header::CONTENT_RANGE, value);
    }
    response
}

fn opds_response(xml: String, kind: &str) -> Response {
    let mut response = Response::new(Body::from(xml));
    if let Ok(value) = HeaderValue::from_str(&format!(
        "application/atom+xml;profile=opds-catalog;kind={kind}; charset=utf-8"
    )) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response
}

fn build_clc_tree(works: Vec<WorkSummary>) -> Vec<ClcTopGroup> {
    type FullCode = BTreeMap<String, (String, usize)>;
    let mut map: BTreeMap<String, BTreeMap<String, FullCode>> = BTreeMap::new();
    for work in works {
        let raw = work.clc_code.trim().to_ascii_uppercase();
        let label = work.clc_label.trim().to_string();
        if raw.is_empty() || raw == crate::clc::UNCLASSIFIED_CODE {
            let entry = map
                .entry("~".to_string())
                .or_default()
                .entry("~".to_string())
                .or_default()
                .entry("~".to_string())
                .or_insert_with(|| ("未分类".to_string(), 0));
            entry.1 += 1;
            continue;
        }
        let top = raw.chars().next().unwrap_or('~').to_string();
        let level2 = crate::clc::level2_code(&raw);
        let entry = map
            .entry(top)
            .or_default()
            .entry(level2)
            .or_default()
            .entry(raw)
            .or_insert_with(|| (String::new(), 0));
        if entry.0.is_empty() && !label.is_empty() {
            entry.0 = label;
        }
        entry.1 += 1;
    }

    let mut groups = Vec::new();
    for (top_key, level2_map) in map {
        let label = if top_key == "~" {
            "未分类".to_string()
        } else {
            crate::clc::level1_label(&top_key).to_string()
        };
        let mut children = Vec::new();
        for (level2_key, full_map) in level2_map {
            if level2_key == "~" {
                let count = full_map.values().map(|(_, count)| *count).sum();
                children.push(ClcWorkGroup {
                    code: crate::clc::UNCLASSIFIED_CODE.to_string(),
                    label: "未分类".to_string(),
                    count,
                    children: Vec::new(),
                });
                continue;
            }
            let mut level3 = Vec::new();
            let mut count = 0;
            for (full_code, (full_label, full_count)) in full_map {
                count += full_count;
                level3.push(ClcWorkGroup {
                    code: full_code.clone(),
                    label: if full_label.is_empty() {
                        full_code
                    } else {
                        full_label
                    },
                    count: full_count,
                    children: Vec::new(),
                });
            }
            let level2_label = crate::clc::level2_label(&level2_key)
                .unwrap_or(level2_key.as_str())
                .to_string();
            let level3 = if level3.len() == 1 && level3[0].code == level2_key {
                Vec::new()
            } else {
                level3
            };
            children.push(ClcWorkGroup {
                code: level2_key,
                label: level2_label,
                count,
                children: level3,
            });
        }
        let count = children.iter().map(|group| group.count).sum();
        groups.push(ClcTopGroup {
            code: if top_key == "~" {
                String::new()
            } else {
                top_key
            },
            label,
            count,
            children,
        });
    }
    groups
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

async fn blocking<T, F>(task: F) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(task)
        .await
        .context("阻塞任务失败")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classifier::Classifier;
    use crate::db::NewFile;
    use crate::isbn_update::IsbnUpdater;
    use crate::models::BookMetadata;
    use crate::scanner::Scanner;
    use axum::http::{Request, StatusCode};
    use base64::Engine;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn basic() -> String {
        let encoded = base64::engine::general_purpose::STANDARD.encode("reader:secret");
        format!("Basic {encoded}")
    }

    fn request(uri: &str, authenticated: bool) -> Request<Body> {
        let mut builder = Request::builder().uri(uri);
        if authenticated {
            builder = builder.header(header::AUTHORIZATION, basic());
        }
        builder.body(Body::empty()).unwrap()
    }

    fn post_form(uri: &str, body: &str, authenticated: bool) -> Request<Body> {
        let mut builder = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if authenticated {
            builder = builder.header(header::AUTHORIZATION, basic());
        }
        builder.body(Body::from(body.to_string())).unwrap()
    }

    fn test_state() -> (tempfile::TempDir, AppState, i64, i64) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("library");
        let rel_path = "中华书局/论语译注.epub";
        let full_path = root.join(rel_path);
        std::fs::create_dir_all(full_path.parent().unwrap()).unwrap();
        std::fs::write(&full_path, b"0123456789").unwrap();

        let db = Db::open(dir.path().join("db.sqlite")).unwrap();
        let _source = db
            .insert_source(
                "test",
                SourceKind::Local,
                root.to_str().unwrap(),
                None,
                true,
                true,
                None,
                "hash",
            )
            .unwrap();
        let work = db
            .insert_work(
                "test-key",
                &BookMetadata {
                    title: "论语译注".to_string(),
                    authors: "杨伯峻".to_string(),
                    publisher: "中华书局".to_string(),
                    isbn: "9787101000000".to_string(),
                    description: "简介".to_string(),
                    language: "zh".to_string(),
                    pub_date: "2024".to_string(),
                },
                None,
            )
            .unwrap();
        let file = db
            .upsert_file(&NewFile {
                work_id: work,
                source_id: _source,
                rel_path: rel_path.to_string(),
                basename: "论语译注".to_string(),
                format: "epub".to_string(),
                size: 10,
                mtime: 0,
                hash: "abc".to_string(),
                page_count: 0,
                error: None,
            })
            .unwrap();
        let covers = CoverStore::new(dir.path().join("covers")).unwrap();
        let cover = covers.ensure_placeholder(work).unwrap();
        db.set_work_cover(work, &cover).unwrap();

        let password_hash = auth::hash_password("secret").unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            db_path: dir.path().join("db.sqlite"),
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            auth_user: "reader".to_string(),
            auth_password_hash: password_hash.clone(),
            secret: None,
            scan_cron: None,
        };
        let auth = Arc::new(Auth::new("reader", password_hash));
        let scanner = ScannerHandle::spawn(Scanner::new(db.clone(), covers.clone(), None));
        let classifier =
            ClassifierHandle::spawn(Classifier::new(db.clone(), Vec::new()).expect("classifier"));
        let isbn_updater = IsbnUpdaterHandle::spawn(IsbnUpdater::new(db.clone(), None));
        let state = AppState {
            config: Arc::new(config),
            db,
            auth,
            scanner,
            classifier,
            isbn_updater,
            covers,
            static_dir: PathBuf::from("static"),
        };
        (dir, state, work, file)
    }

    async fn body_text(response: Response) -> String {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8_lossy(&bytes).to_string()
    }

    #[tokio::test]
    async fn pages_search_and_detail() {
        let (_dir, state, work, _file) = test_state();
        let app = router(state);

        let response = app.clone().oneshot(request("/", true)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("category-works"));
        assert!(body.contains("中华书局"));
        assert!(body.contains("llibrarySwitchView('compact')"));

        let response = app
            .clone()
            .oneshot(request("/category/-", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("论语译注"));

        let response = app
            .clone()
            .oneshot(request("/?q=%E8%AE%BA%E8%AF%AD", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("论语译注"));

        let response = app
            .clone()
            .oneshot(request("/?q=not-found", true))
            .await
            .unwrap();
        assert!(body_text(response).await.contains("没有找到作品"));

        let response = app
            .clone()
            .oneshot(request("/?source=1", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("category-works"));

        let response = app
            .clone()
            .oneshot(request("/category/-?source=1", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("论语译注"));

        let response = app
            .clone()
            .oneshot(request("/?q=&publisher=&format=&source=&page=", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("category-works"));

        let response = app
            .clone()
            .oneshot(request("/?source=999", true))
            .await
            .unwrap();
        assert!(body_text(response).await.contains("没有找到作品"));

        let response = app
            .clone()
            .oneshot(request("/works/1", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("杨伯峻"));
        assert!(body.contains("中华书局/论语译注.epub"));

        let response = app
            .clone()
            .oneshot(request(&format!("/works/{}", work + 1000), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn pages_are_open_without_login() {
        let (_dir, state, _work, _file) = test_state();
        let app = router(state);

        let response = app.clone().oneshot(request("/", false)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app.clone().oneshot(request("/opds", false)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(request("/files/1", false))
            .await
            .unwrap();
        assert_ne!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(request("/health", false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn reading_progress_api_roundtrip() {
        let (_dir, state, work, file) = test_state();
        let app = router(state);

        let response = app
            .clone()
            .oneshot(request(&format!("/api/progress/{work}"), false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let body = format!(
            r#"{{"file_id":{file},"format":"epub","locator":"epubcfi(/6/4!/4/2/2)","percent":0.35}}"#
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/progress/{work}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let response = app
            .clone()
            .oneshot(request(&format!("/api/progress/{work}"), false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("epubcfi(/6/4!/4/2/2)"));
        assert!(body.contains("\"format\":\"epub\""));
    }

    #[tokio::test]
    async fn bookmark_api_roundtrip() {
        let (_dir, state, work, file) = test_state();
        let app = router(state);

        let response = app
            .clone()
            .oneshot(request(&format!("/api/bookmarks/{work}"), false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_text(response).await, "[]");

        let body = format!(
            r#"{{"file_id":{file},"format":"epub","locator":"epubcfi(/6/4!/4/2/2)","percent":0.2}}"#
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/bookmarks/{work}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        assert!(body_text(response).await.contains("\"name\":\"default\""));

        let body = format!(
            r#"{{"file_id":{file},"format":"epub","locator":"epubcfi(/6/10!/4/2/8)","percent":0.8}}"#
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/bookmarks/1/record")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let response = app
            .clone()
            .oneshot(request(&format!("/api/bookmarks/{work}"), false))
            .await
            .unwrap();
        let body = body_text(response).await;
        assert!(body.contains("epubcfi(/6/10!/4/2/8)"));
        assert!(!body.contains("epubcfi(/6/4!/4/2/2)"));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/bookmarks/1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let response = app
            .clone()
            .oneshot(request(&format!("/api/bookmarks/{work}"), false))
            .await
            .unwrap();
        assert_eq!(body_text(response).await, "[]");
    }

    #[tokio::test]
    async fn files_support_range_and_mime() {
        let (_dir, state, work, file) = test_state();
        let app = router(state);

        let response = app
            .clone()
            .oneshot(request(&format!("/files/{file}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/epub+zip"
        );
        assert_eq!(
            response.headers().get(header::ACCEPT_RANGES).unwrap(),
            "bytes"
        );
        assert_eq!(body_text(response).await, "0123456789");

        let response = app
            .clone()
            .oneshot(request(&format!("/files/{file}?download=1"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert!(response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("attachment;"));
        assert!(response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("filename="));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/files/{file}"))
                    .header(header::AUTHORIZATION, basic())
                    .header(header::RANGE, "bytes=2-5")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            response.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes 2-5/10"
        );
        assert_eq!(body_text(response).await, "2345");

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/files/{file}"))
                    .header(header::AUTHORIZATION, basic())
                    .header(header::RANGE, "bytes=99-100")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            response.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes */10"
        );

        let response = app
            .clone()
            .oneshot(request(&format!("/covers/{work}.jpg"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/jpeg"
        );

        let response = app
            .clone()
            .oneshot(request(&format!("/files/{}", file + 1000), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn opds_feeds_are_valid() {
        let (_dir, state, work, file) = test_state();
        let app = router(state);

        let response = app.clone().oneshot(request("/opds", true)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("kind=navigation"));
        let body = body_text(response).await;
        assert!(body.contains("/opds/all"));
        assert!(body.contains("中华书局"));

        let response = app
            .clone()
            .oneshot(request("/opds/all", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("http://opds-spec.org/acquisition"));
        assert!(body.contains(&format!("/files/{file}")));
        assert!(body.contains("application/epub+zip"));
        assert!(body.contains(&format!("urn:llibrary:work:{work}")));

        let response = app
            .clone()
            .oneshot(request(
                "/opds/publisher/%E4%B8%AD%E5%8D%8E%E4%B9%A6%E5%B1%80",
                true,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("论语译注"));
    }

    #[tokio::test]
    async fn pagination_boundary_and_static_assets() {
        let (_dir, state, _work, _file) = test_state();
        let db = state.db.clone();
        for index in 0..41 {
            let metadata = BookMetadata {
                title: format!("A{index:02}"),
                authors: "作者".to_string(),
                ..Default::default()
            };
            db.insert_work(&format!("page-{index}"), &metadata, None)
                .unwrap();
        }
        let app = router(state);

        let response = app
            .clone()
            .oneshot(request("/?q=A&page=1", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let first = body_text(response).await;
        assert!(first.contains("A00"));
        assert!(!first.contains("论语译注"));

        let response = app
            .clone()
            .oneshot(request("/?q=A&page=2", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("A40"));

        let response = app
            .clone()
            .oneshot(request("/?q=A&page=99", true))
            .await
            .unwrap();
        assert!(body_text(response).await.contains("没有找到作品"));

        let response = app
            .clone()
            .oneshot(request("/static/manifest.webmanifest", false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("LLibrary"));

        let response = app
            .clone()
            .oneshot(request("/static/sw.js", false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("addEventListener"));

        let response = app
            .clone()
            .oneshot(request("/static/icon-192.png", false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
    }

    #[tokio::test]
    async fn homepage_uses_clc_tree() {
        let (_dir, state, work, _file) = test_state();
        let db = state.db.clone();
        db.set_work_clc(work, "I2", "中国文学").unwrap();
        let other = db
            .insert_work(
                "clc-k2",
                &BookMetadata {
                    title: "中国通史".to_string(),
                    authors: "作者".to_string(),
                    publisher: "中华书局".to_string(),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        db.set_work_clc(other, "K2", "中国史").unwrap();
        let deep = db
            .insert_work(
                "clc-i247",
                &BookMetadata {
                    title: "深层分类小说".to_string(),
                    authors: "作者".to_string(),
                    publisher: "人民文学出版社".to_string(),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        db.set_work_clc(deep, "I247.5", "长篇小说").unwrap();
        let app = router(state);

        let response = app.clone().oneshot(request("/", true)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("clc-level1"));
        assert!(body.contains("clc-level3"));
        assert!(body.contains("中国文学"));
        assert!(body.contains("中国史"));
        assert!(body.contains("I247.5"));
        assert!(body.contains("category/I2"));
        assert!(body.contains("category/K2"));

        let response = app
            .clone()
            .oneshot(request("/category/I2", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("论语译注"));
        assert!(body.contains("深层分类小说"));

        let response = app
            .clone()
            .oneshot(request("/category/I247.5", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("深层分类小说"));
        assert!(!body.contains("论语译注"));

        let response = app
            .clone()
            .oneshot(request("/category/K2", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("中国通史"));

        let response = app
            .clone()
            .oneshot(request("/?q=论语", true))
            .await
            .unwrap();
        let body = body_text(response).await;
        assert!(body.contains("论语译注"));
        assert!(body.contains("共 1 个作品"));

        let response = app
            .clone()
            .oneshot(request("/?view=compact", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("compact-view"));
        assert!(body.contains("共 3 个作品"));
        assert!(!body.contains("论语译注"));
        assert!(body.contains("clc-level1"));
        assert!(!body.contains("clc-level2\" open"));
    }

    #[tokio::test]
    async fn detail_shows_missing_and_duplicate_status() {
        use std::collections::HashSet;

        let (_dir, state, work, _file) = test_state();
        let db = state.db.clone();
        let source_id = db.list_sources().unwrap()[0].id;
        db.upsert_file(&NewFile {
            work_id: work,
            source_id,
            rel_path: "中华书局/副本.epub".to_string(),
            basename: "论语译注".to_string(),
            format: "epub".to_string(),
            size: 10,
            mtime: 0,
            hash: "abc".to_string(),
            page_count: 0,
            error: None,
        })
        .unwrap();
        db.upsert_file(&NewFile {
            work_id: work,
            source_id,
            rel_path: "中华书局/缺失.epub".to_string(),
            basename: "论语译注".to_string(),
            format: "epub".to_string(),
            size: 10,
            mtime: 0,
            hash: "def".to_string(),
            page_count: 0,
            error: None,
        })
        .unwrap();
        let seen = HashSet::from([
            "中华书局/论语译注.epub".to_string(),
            "中华书局/副本.epub".to_string(),
        ]);
        db.mark_missing(source_id, &seen).unwrap();

        let app = router(state);
        let response = app
            .clone()
            .oneshot(request(&format!("/works/{work}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("缺失"));
        assert!(body.contains("重复"));
    }

    #[tokio::test]
    async fn reader_page_and_buttons() {
        let (dir, state, work, file) = test_state();
        let app = router(state.clone());

        let response = app
            .clone()
            .oneshot(request(&format!("/read/{file}"), false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(request(&format!("/read/{file}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("epub.min.js"));
        assert!(body.contains(&format!("data-url=\"/files/{file}/book.epub\"")));
        assert!(body.contains("reader-toc-toggle"));
        assert!(body.contains("id=\"reader-page\""));
        assert!(body.contains("id=\"reader-pages\""));
        assert!(body.contains("reader-zoom-in"));
        assert!(body.contains("reader-jump"));
        assert!(body.contains("reader-maximize"));
        assert!(body.contains("reader-restore"));
        assert!(body.contains("reader-eye-protection"));
        assert!(body.contains("reader-panels.js"));
        assert!(body.contains("reader-maximize.js"));

        let response = app
            .clone()
            .oneshot(request("/static/epubjs/epub.min.js", false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        for asset in [
            "/static/pdfjs/pdf.min.js",
            "/static/pdfjs/pdf.worker.min.js",
            "/static/reader-kindle.js",
            "/static/reader-panels.js",
            "/static/reader-maximize.js",
            "/static/foliate/view.js",
            "/static/foliate/mobi.js",
            "/static/foliate/paginator.js",
            "/static/foliate/overlayer.js",
            "/static/foliate/epubcfi.js",
            "/static/foliate/progress.js",
            "/static/foliate/text-walker.js",
            "/static/foliate/fixed-layout.js",
            "/static/foliate/vendor/fflate.js",
        ] {
            let response = app.clone().oneshot(request(asset, false)).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
        }

        let response = app
            .clone()
            .oneshot(request(&format!("/works/{work}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains(&format!("data-reader-url=\"/read/{file}\"")));
        assert!(body.contains("target=\"_blank\""));

        let db = state.db.clone();
        let source_id = db.list_sources().unwrap()[0].id;
        let pdf_id = db
            .upsert_file(&NewFile {
                work_id: work,
                source_id,
                rel_path: "中华书局/论语译注.pdf".to_string(),
                basename: "论语译注".to_string(),
                format: "pdf".to_string(),
                size: 10,
                mtime: 0,
                hash: "pdf-reader".to_string(),
                page_count: 1,
                error: None,
            })
            .unwrap();
        let response = app
            .clone()
            .oneshot(request(&format!("/read/{pdf_id}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("pdf-reader"));
        assert!(body.contains("reader-pdf.js"));
        assert!(body.contains(&format!("data-url=\"/files/{pdf_id}/book.pdf\"")));
        assert!(body.contains("pdf-page"));
        assert!(body.contains("pdf-jump"));

        let azw_work = db
            .insert_work(
                "azw-only",
                &BookMetadata {
                    title: "仅AZW3".to_string(),
                    authors: "作者".to_string(),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let azw_id = db
            .upsert_file(&NewFile {
                work_id: azw_work,
                source_id,
                rel_path: "中华书局/仅AZW3.azw3".to_string(),
                basename: "仅AZW3".to_string(),
                format: "azw3".to_string(),
                size: 10,
                mtime: 0,
                hash: "azw-only".to_string(),
                page_count: 0,
                error: None,
            })
            .unwrap();
        let response = app
            .clone()
            .oneshot(request(&format!("/read/{azw_id}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("kindle-view"));
        assert!(body.contains("reader-kindle.js"));
        assert!(body.contains(&format!("data-url=\"/files/{azw_id}\"")));
        assert!(!body.contains("暂不支持在线阅读"));

        let response = app
            .clone()
            .oneshot(request(&format!("/works/{azw_work}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains(&format!("data-reader-url=\"/read/{azw_id}\"")));
        assert!(body.contains(&format!("href=\"/read/{azw_id}\"")));

        let paired_azw = db
            .upsert_file(&NewFile {
                work_id: work,
                source_id,
                rel_path: "中华书局/论语译注.azw3".to_string(),
                basename: "论语译注".to_string(),
                format: "azw3".to_string(),
                size: 10,
                mtime: 0,
                hash: "azw-pair".to_string(),
                page_count: 0,
                error: None,
            })
            .unwrap();
        let response = app
            .clone()
            .oneshot(request(&format!("/read/{paired_azw}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("kindle-view"));

        let response = app
            .clone()
            .oneshot(request(&format!("/read/{file}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response
                .headers()
                .get(header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap(),
            format!("/read/{paired_azw}")
        );

        let txt_content = "这是一个测试文本。\n第二行。";
        std::fs::write(
            dir.path().join("library/中华书局/说明.txt"),
            txt_content.as_bytes(),
        )
        .unwrap();
        let txt_id = db
            .upsert_file(&NewFile {
                work_id: work,
                source_id,
                rel_path: "中华书局/说明.txt".to_string(),
                basename: "说明".to_string(),
                format: "txt".to_string(),
                size: txt_content.len() as i64,
                mtime: 0,
                hash: "txt-reader".to_string(),
                page_count: 0,
                error: None,
            })
            .unwrap();
        let response = app
            .clone()
            .oneshot(request(&format!("/read/{txt_id}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("txt-reader"));
        assert!(body.contains("reader-txt.js"));
        assert!(body.contains(&format!("data-url=\"/text/{txt_id}\"")));

        let response = app
            .clone()
            .oneshot(request(&format!("/text/{txt_id}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("这是一个测试文本"));

        let response = app
            .clone()
            .oneshot(request(&format!("/works/{work}"), true))
            .await
            .unwrap();
        assert!(body_text(response)
            .await
            .contains(&format!("data-reader-url=\"/read/{txt_id}\"")));

        let (gbk, _, _) = encoding_rs::GBK.encode("中文编码测试");
        std::fs::write(dir.path().join("library/中华书局/GBK.txt"), gbk.as_ref()).unwrap();
        let gbk_id = db
            .upsert_file(&NewFile {
                work_id: work,
                source_id,
                rel_path: "中华书局/GBK.txt".to_string(),
                basename: "GBK".to_string(),
                format: "txt".to_string(),
                size: gbk.len() as i64,
                mtime: 0,
                hash: "txt-gbk".to_string(),
                page_count: 0,
                error: None,
            })
            .unwrap();
        let response = app
            .clone()
            .oneshot(request(&format!("/text/{gbk_id}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("中文编码测试"));
    }

    #[tokio::test]
    async fn manual_classification_is_preserved() {
        let (_dir, state, work, _file) = test_state();
        let app = router(state.clone());

        let response = app
            .clone()
            .oneshot(request(&format!("/works/{work}"), true))
            .await
            .unwrap();
        let body = body_text(response).await;
        assert!(body.contains(&format!("/works/{work}/classify")));
        assert!(body.contains("name=\"clc_code\""));

        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("clc_code", "K2")
            .finish();
        let response = app
            .clone()
            .oneshot(post_form(&format!("/works/{work}/classify"), &form, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let response = app
            .clone()
            .oneshot(request(&format!("/works/{work}"), true))
            .await
            .unwrap();
        let body = body_text(response).await;
        assert!(body.contains("中国史"));
        assert!(body.contains("手工"));

        let response = app
            .clone()
            .oneshot(post_form("/reclassify", "", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let response = app
            .clone()
            .oneshot(request(&format!("/works/{work}"), true))
            .await
            .unwrap();
        let body = body_text(response).await;
        assert!(body.contains("中国史"));
        assert!(body.contains("手工"));
    }

    #[tokio::test]
    async fn manual_isbn_update_is_shown_on_detail() {
        let (_dir, state, work, _file) = test_state();
        let app = router(state);

        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("isbn", "978-7-5598-3817-9")
            .finish();
        let response = app
            .clone()
            .oneshot(post_form(&format!("/works/{work}/isbn"), &form, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let response = app
            .clone()
            .oneshot(request(&format!("/works/{work}"), true))
            .await
            .unwrap();
        let body = body_text(response).await;
        assert!(body.contains("9787559838179"));

        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("isbn", "123")
            .finish();
        let response = app
            .clone()
            .oneshot(post_form(&format!("/works/{work}/isbn"), &form, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let response = app
            .clone()
            .oneshot(request(&format!("/works/{work}?isbn=invalid"), true))
            .await
            .unwrap();
        let body = body_text(response).await;
        assert!(body.contains("10 或 13 位"));
    }

    #[tokio::test]
    async fn sources_page_and_management() {
        let (dir, state, work, _file) = test_state();
        let app = router(state.clone());

        let response = app
            .clone()
            .oneshot(request("/sources", false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(request("/sources", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("添加来源"));
        assert!(body.contains("增量扫描"));
        assert!(body.contains("索引重构"));

        state.db.set_work_clc(work, "A7", "马克思主义理论").unwrap();
        let response = app
            .clone()
            .oneshot(post_form("/reclassify", "", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            state.db.get_work(work).unwrap().unwrap().work.clc_code,
            "B2"
        );

        let path = dir.path().to_string_lossy().to_string();
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("name", "新来源")
            .append_pair("kind", "local")
            .append_pair("location", &path)
            .finish();
        let response = app
            .clone()
            .oneshot(post_form("/sources", &form, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let sources = state.db.list_sources().unwrap();
        assert_eq!(sources.len(), 2);
        let new_id = sources
            .iter()
            .find(|source| source.name == "新来源")
            .unwrap()
            .id;

        let response = app
            .clone()
            .oneshot(post_form(&format!("/sources/{new_id}/scan"), "", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let response = app
            .clone()
            .oneshot(post_form(&format!("/sources/{new_id}/rebuild"), "", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let response = app
            .clone()
            .oneshot(post_form(&format!("/sources/{new_id}/delete"), "", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(state.db.list_sources().unwrap().len(), 1);

        let invalid = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("name", "坏路径")
            .append_pair("kind", "local")
            .append_pair("location", "/definitely/not/a/directory")
            .finish();
        let response = app
            .clone()
            .oneshot(post_form("/sources", &invalid, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("不存在"));

        let webdav = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("name", "远程")
            .append_pair("kind", "webdav")
            .append_pair("location", "http://example.com/books/")
            .append_pair("username", "reader")
            .append_pair("password", "secret")
            .finish();
        let response = app
            .clone()
            .oneshot(post_form("/sources", &webdav, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("LLIBRARY_SECRET"));
    }

    #[tokio::test]
    async fn scan_api_and_page() {
        let (_dir, state, _work, _file) = test_state();
        let app = router(state);

        let response = app
            .clone()
            .oneshot(request("/api/scans/current", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body == "null" || body.contains("source_id"));

        let response = app.clone().oneshot(request("/scans", true)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("索引重构全部来源"));

        for uri in ["/scan", "/rebuild"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .header(header::AUTHORIZATION, basic())
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
        }
    }

    #[tokio::test]
    async fn classify_page_and_api() {
        let (_dir, state, _work, _file) = test_state();
        let app = router(state);

        let response = app
            .clone()
            .oneshot(request("/classify", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("按 ISBN 补全分类"));
        assert!(body.contains("OPAC 源"));
        assert!(body.contains("没有启用的 OPAC 源"));

        let response = app
            .clone()
            .oneshot(request("/api/classify/current", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_text(response).await, "null");

        let response = app
            .clone()
            .oneshot(request("/api/classify/runs", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_text(response).await, "[]");

        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("scope", "missing")
            .finish();
        let response = app
            .clone()
            .oneshot(post_form("/classify", &form, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn isbn_page_and_api() {
        let (_dir, state, _work, _file) = test_state();
        let app = router(state);

        let response = app.clone().oneshot(request("/isbn", true)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("补全缺失 ISBN"));
        assert!(body.contains("最近任务"));

        let response = app
            .clone()
            .oneshot(request("/api/isbn/current", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_text(response).await, "null");

        let response = app
            .clone()
            .oneshot(request("/api/isbn/runs", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_text(response).await, "[]");

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/isbn")
                    .header(header::AUTHORIZATION, basic())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn lucky_shows_ten_random_works() {
        let (_dir, state, _work, _file) = test_state();
        let db = state.db.clone();
        let source_id = db.list_sources().unwrap()[0].id;
        for index in 0..12 {
            let work = db
                .insert_work(
                    &format!("lucky-{index}"),
                    &BookMetadata {
                        title: format!("随机书 {index}"),
                        authors: "作者".to_string(),
                        ..Default::default()
                    },
                    None,
                )
                .unwrap();
            db.upsert_file(&NewFile {
                work_id: work,
                source_id,
                rel_path: format!("lucky-{index}.epub"),
                basename: format!("lucky-{index}"),
                format: "epub".to_string(),
                size: 1,
                mtime: 0,
                hash: String::new(),
                page_count: 0,
                error: None,
            })
            .unwrap();
        }
        let app = router(state);

        let response = app.clone().oneshot(request("/", true)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("好手气"));
        assert!(body.contains("换一批"));

        let response = app.clone().oneshot(request("/lucky", true)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert_eq!(body.matches("class=\"card\"").count(), 10);
    }

    #[tokio::test]
    async fn shelves_create_add_and_remove() {
        let (_dir, state, work, _file) = test_state();
        let db = state.db.clone();
        let app = router(state);

        let response = app
            .clone()
            .oneshot(request("/shelves", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_text(response).await.contains("创建书架"));

        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("group_name", "Jean")
            .append_pair("name", "待读")
            .finish();
        let response = app
            .clone()
            .oneshot(post_form("/shelves", &form, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let shelf = db.list_shelves().unwrap()[0].id;
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("shelf_id", &shelf.to_string())
            .finish();
        let response = app
            .clone()
            .oneshot(post_form(&format!("/works/{work}/shelf"), &form, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .contains("shelf=added"));

        let response = app
            .clone()
            .oneshot(request(&format!("/shelves/{shelf}"), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(body.contains("Jean / 待读"));
        assert!(body.contains("论语译注"));
        assert!(body.contains("移出书架"));

        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("work_id", &work.to_string())
            .finish();
        let response = app
            .clone()
            .oneshot(post_form(&format!("/shelves/{shelf}/remove"), &form, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let response = app
            .clone()
            .oneshot(request(&format!("/shelves/{shelf}"), true))
            .await
            .unwrap();
        assert!(body_text(response).await.contains("书架还是空的"));
    }
}
