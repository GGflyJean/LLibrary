use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use tokio::sync::{mpsc, Mutex};

use crate::crypto::SecretBox;
use crate::db::Db;
use crate::metadata;
use crate::models::{
    IsbnCandidate, IsbnUpdateProgress, IsbnUpdateRun, IsbnUpdateStats, SourceConfig, SourceKind,
};
use crate::sources::SourceBackend;

const ISBN_WORKERS: usize = 4;

#[derive(Clone)]
pub struct IsbnUpdater {
    db: Db,
    secret: Option<String>,
    progress: Arc<RwLock<Option<IsbnUpdateProgress>>>,
    job_lock: Arc<Mutex<()>>,
    backends: Arc<Mutex<HashMap<i64, Arc<SourceBackend>>>>,
}

impl IsbnUpdater {
    pub fn new(db: Db, secret: Option<String>) -> Self {
        Self {
            db,
            secret,
            progress: Arc::new(RwLock::new(None)),
            job_lock: Arc::new(Mutex::new(())),
            backends: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn progress(&self) -> Option<IsbnUpdateProgress> {
        self.progress.read().ok().and_then(|value| value.clone())
    }

    pub async fn run(&self) -> Result<IsbnUpdateRun> {
        let _guard = self.job_lock.lock().await;
        let started = Instant::now();
        let works = self
            .db
            .works_missing_isbn(100_000)
            .context("读取缺少 ISBN 的作品失败")?;
        let run_id = self.db.start_isbn_run()?;
        let stats = Arc::new(Mutex::new(IsbnUpdateStats {
            total: works.len(),
            ..Default::default()
        }));
        self.set_progress(Some(IsbnUpdateProgress {
            run_id,
            processed: 0,
            total: works.len(),
            updated: 0,
            failed: 0,
            unable: 0,
            current: String::new(),
        }));

        if works.is_empty() {
            let mut stats = stats.lock().await.clone();
            stats.duration_ms = started.elapsed().as_millis();
            self.db.finish_isbn_run(run_id, "completed", &stats, None)?;
            self.set_progress(None);
            return self.db.get_isbn_run(run_id)?.context("ISBN 任务记录丢失");
        }

        self.backends.lock().await.clear();
        let context = Arc::new(IsbnContext {
            db: self.db.clone(),
            secret: self.secret.clone(),
            progress: self.progress.clone(),
            stats: stats.clone(),
            backends: self.backends.clone(),
            run_id,
        });
        let mut stream = futures_util::stream::iter(works.into_iter().map(|work| {
            let context = context.clone();
            async move { process_work(context, work).await }
        }))
        .buffer_unordered(ISBN_WORKERS);

        let mut errors = Vec::new();
        while let Some(error) = stream.next().await {
            if let Some(error) = error {
                if errors.len() < 20 {
                    errors.push(error);
                }
            }
        }

        let mut stats = stats.lock().await.clone();
        stats.duration_ms = started.elapsed().as_millis();
        let status = if stats.failed > 0 {
            "completed_with_errors"
        } else {
            "completed"
        };
        let error_summary = if errors.is_empty() {
            None
        } else {
            Some(errors.join("\n"))
        };
        self.db
            .finish_isbn_run(run_id, status, &stats, error_summary.as_deref())?;
        self.set_progress(None);
        self.db.get_isbn_run(run_id)?.context("ISBN 任务记录丢失")
    }

    fn set_progress(&self, progress: Option<IsbnUpdateProgress>) {
        if let Ok(mut guard) = self.progress.write() {
            *guard = progress;
        }
    }
}

struct IsbnContext {
    db: Db,
    secret: Option<String>,
    progress: Arc<RwLock<Option<IsbnUpdateProgress>>>,
    stats: Arc<Mutex<IsbnUpdateStats>>,
    backends: Arc<Mutex<HashMap<i64, Arc<SourceBackend>>>>,
    run_id: i64,
}

enum WorkOutcome {
    Updated,
    Unable,
    Skipped,
}

async fn process_work(context: Arc<IsbnContext>, work: IsbnCandidate) -> Option<String> {
    let result = extract_work_isbn(&context, &work).await;
    let mut stats = context.stats.lock().await;
    stats.processed += 1;
    let error = match result {
        Ok(WorkOutcome::Updated) => {
            stats.updated += 1;
            None
        }
        Ok(WorkOutcome::Unable) => {
            stats.unable += 1;
            None
        }
        Ok(WorkOutcome::Skipped) => {
            stats.skipped += 1;
            None
        }
        Err(error) => {
            stats.failed += 1;
            stats.errors += 1;
            Some(format!("{}: {error}", work.title))
        }
    };
    let snapshot = stats.clone();
    drop(stats);
    if let Ok(mut progress) = context.progress.write() {
        *progress = Some(IsbnUpdateProgress {
            run_id: context.run_id,
            processed: snapshot.processed,
            total: snapshot.total,
            updated: snapshot.updated,
            failed: snapshot.failed,
            unable: snapshot.unable,
            current: work.title,
        });
    }
    error
}

async fn extract_work_isbn(context: &IsbnContext, work: &IsbnCandidate) -> Result<WorkOutcome> {
    let files: Vec<_> = context
        .db
        .list_files(work.id)?
        .into_iter()
        .filter(|file| !file.missing && metadata::is_supported(&file.rel_path))
        .collect();
    if files.is_empty() {
        return Ok(WorkOutcome::Skipped);
    }

    let mut parsed_any = false;
    let mut errors = Vec::new();
    for file in files {
        match extract_file_isbn(context, &file).await {
            Ok(Some(isbn)) => {
                if context.db.set_work_isbn_if_empty(work.id, &isbn)? {
                    return Ok(WorkOutcome::Updated);
                }
                return Ok(WorkOutcome::Skipped);
            }
            Ok(None) => parsed_any = true,
            Err(error) => errors.push(format!("{}: {error}", file.rel_path)),
        }
    }
    if parsed_any {
        Ok(WorkOutcome::Unable)
    } else {
        Err(anyhow::anyhow!(errors.join("; ")))
    }
}

async fn extract_file_isbn(
    context: &IsbnContext,
    file: &crate::models::FileRecord,
) -> Result<Option<String>> {
    let source = context
        .db
        .get_source(file.source_id)?
        .with_context(|| format!("文件来源不存在: {}", file.source_id))?;
    let backend = backend_for(context, source.id).await?;
    let materialized = backend
        .materialize(&file.rel_path)
        .await
        .with_context(|| format!("读取文件失败: {}", file.rel_path))?;
    let path = materialized.path.clone();
    let format = file.format.clone();
    let rel_path = file.rel_path.clone();
    let extracted =
        tokio::task::spawn_blocking(move || metadata::extract_from_path(&format, &path, &rel_path))
            .await
            .context("提取 ISBN 任务失败")??;
    drop(materialized);
    let isbn = extracted.metadata.isbn.trim().to_string();
    Ok((!isbn.is_empty()).then_some(isbn))
}

async fn backend_for(context: &IsbnContext, source_id: i64) -> Result<Arc<SourceBackend>> {
    if let Some(backend) = context.backends.lock().await.get(&source_id).cloned() {
        return Ok(backend);
    }
    let config = load_source_config(&context.db, context.secret.as_deref(), source_id)?;
    let backend = Arc::new(SourceBackend::build(&config)?);
    context
        .backends
        .lock()
        .await
        .insert(source_id, backend.clone());
    Ok(backend)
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
                let credentials = SecretBox::new(secret).decode_credentials(&encrypted)?;
                Some(credentials)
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

#[derive(Clone)]
pub struct IsbnUpdaterHandle {
    sender: mpsc::Sender<IsbnUpdateCommand>,
    updater: IsbnUpdater,
}

#[derive(Debug, Clone)]
pub enum IsbnUpdateCommand {
    Run,
}

impl IsbnUpdaterHandle {
    pub fn spawn(updater: IsbnUpdater) -> Self {
        let (sender, mut receiver) = mpsc::channel(16);
        let worker = updater.clone();
        tokio::spawn(async move {
            while let Some(command) = receiver.recv().await {
                match command {
                    IsbnUpdateCommand::Run => {
                        if let Err(error) = worker.run().await {
                            tracing::warn!(%error, "ISBN 补全任务失败");
                        }
                    }
                }
            }
        });
        Self { sender, updater }
    }

    pub async fn enqueue(&self) -> Result<()> {
        self.sender
            .send(IsbnUpdateCommand::Run)
            .await
            .map_err(|_| anyhow::anyhow!("ISBN 队列已关闭"))
    }

    pub fn progress(&self) -> Option<IsbnUpdateProgress> {
        self.updater.progress()
    }

    pub async fn run_now(&self) -> Result<IsbnUpdateRun> {
        self.updater.run().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewFile;
    use crate::models::{BookMetadata, SourceKind};
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    fn epub_bytes(isbn: Option<&str>) -> Vec<u8> {
        let cursor = Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(cursor);
        let options = SimpleFileOptions::default();
        zip.start_file("META-INF/container.xml", options).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?>
<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/content.opf", options).unwrap();
        let identifier = isbn
            .map(|isbn| format!("<dc:identifier>urn:isbn:{isbn}</dc:identifier>"))
            .unwrap_or_default();
        let opf = format!(
            r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>测试书</dc:title>
    <dc:creator>作者</dc:creator>
    {identifier}
  </metadata>
  <manifest>
    <item id="text" href="text.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="text"/></spine>
</package>"#
        );
        zip.write_all(opf.as_bytes()).unwrap();
        zip.start_file("OEBPS/text.xhtml", options).unwrap();
        zip.write_all("<html><body><p>正文</p></body></html>".as_bytes())
            .unwrap();
        zip.finish().unwrap().into_inner()
    }

    fn add_work(
        db: &Db,
        source_id: i64,
        key: &str,
        title: &str,
        rel_path: &str,
        bytes: &[u8],
    ) -> i64 {
        let work = db
            .insert_work(
                key,
                &BookMetadata {
                    title: title.to_string(),
                    authors: "作者".to_string(),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        db.upsert_file(&NewFile {
            work_id: work,
            source_id,
            rel_path: rel_path.to_string(),
            basename: title.to_string(),
            format: "epub".to_string(),
            size: bytes.len() as i64,
            mtime: 0,
            hash: String::new(),
            page_count: 0,
            error: None,
        })
        .unwrap();
        work
    }

    #[tokio::test]
    async fn fills_missing_isbn_and_reports_unable_works() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("books");
        std::fs::create_dir_all(&root).unwrap();
        let with_isbn = epub_bytes(Some("9787559838179"));
        let without_isbn = epub_bytes(None);
        std::fs::write(root.join("with.epub"), &with_isbn).unwrap();
        std::fs::write(root.join("without.epub"), &without_isbn).unwrap();

        let db = Db::open(dir.path().join("db.sqlite")).unwrap();
        let source = db
            .insert_source(
                "test",
                SourceKind::Local,
                root.to_str().unwrap(),
                None,
                true,
                false,
                None,
                "hash",
            )
            .unwrap();
        let with_work = add_work(&db, source, "with", "有 ISBN", "with.epub", &with_isbn);
        let _without_work = add_work(
            &db,
            source,
            "without",
            "无 ISBN",
            "without.epub",
            &without_isbn,
        );

        let updater = IsbnUpdater::new(db.clone(), None);
        let run = updater.run().await.unwrap();
        assert_eq!(run.status, "completed");
        assert_eq!(run.stats.total, 2);
        assert_eq!(run.stats.updated, 1);
        assert_eq!(run.stats.unable, 1);
        assert_eq!(run.stats.failed, 0);
        assert_eq!(
            db.get_work(with_work).unwrap().unwrap().work.isbn,
            "9787559838179"
        );
    }
}
