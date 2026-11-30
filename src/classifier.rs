use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use anyhow::{Context, Result};
use tokio::sync::{mpsc, Mutex};

use crate::clc;
use crate::db::Db;
use crate::models::{ClassifyCandidate, ClassifyProgress, ClassifyRun, ClassifyStats};
use crate::opac::{OpacClient, OpacHit, OpacSource};

const SOURCE_ERROR_LIMIT: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassifyScope {
    Missing,
    All,
}

impl ClassifyScope {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "missing" | "unclassified" => Some(Self::Missing),
            "all" | "refine" => Some(Self::All),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::All => "all",
        }
    }
}

#[derive(Debug, Clone)]
pub enum ClassifyCommand {
    Run(ClassifyScope),
}

#[derive(Clone)]
pub struct Classifier {
    db: Db,
    sources: Arc<Vec<OpacSource>>,
    client: Arc<OpacClient>,
    progress: Arc<RwLock<Option<ClassifyProgress>>>,
    job_lock: Arc<Mutex<()>>,
    cancel: Arc<AtomicBool>,
}

impl Classifier {
    pub fn new(db: Db, sources: Vec<OpacSource>) -> Result<Self> {
        let client = OpacClient::new(&sources)?;
        Ok(Self {
            db,
            sources: Arc::new(sources),
            client: Arc::new(client),
            progress: Arc::new(RwLock::new(None)),
            job_lock: Arc::new(Mutex::new(())),
            cancel: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn sources(&self) -> Vec<OpacSource> {
        self.sources.as_ref().clone()
    }

    pub fn progress(&self) -> Option<ClassifyProgress> {
        self.progress.read().ok().and_then(|value| value.clone())
    }

    pub async fn run(&self, scope: ClassifyScope) -> Result<ClassifyRun> {
        let _guard = self.job_lock.lock().await;
        self.cancel.store(false, Ordering::SeqCst);
        let started = Instant::now();
        let candidates = self
            .db
            .classify_candidates(scope.as_str(), 100_000)
            .context("读取待分类作品失败")?;
        let run_id = self.db.start_classify_run(scope.as_str())?;
        let mut stats = ClassifyStats {
            total: candidates.len(),
            ..Default::default()
        };

        if self.sources.is_empty() {
            stats.errors = 1;
            stats.duration_ms = started.elapsed().as_millis();
            let message = "没有可用的 OPAC 源，请检查 OPAC_SOURCES_FILE 或内置源配置";
            self.db
                .finish_classify_run(run_id, "failed", &stats, Some(message))?;
            self.set_progress(None);
            return self
                .db
                .get_classify_run(run_id)?
                .context("分类任务记录丢失");
        }

        self.set_progress(Some(ClassifyProgress {
            run_id,
            scope: scope.as_str().to_string(),
            phase: "starting".to_string(),
            processed: 0,
            total: candidates.len(),
            updated: 0,
            missed: 0,
            errors: 0,
            source: String::new(),
            sources: Default::default(),
        }));

        if candidates.is_empty() {
            stats.duration_ms = started.elapsed().as_millis();
            self.db
                .finish_classify_run(run_id, "completed", &stats, None)?;
            self.set_progress(None);
            return self
                .db
                .get_classify_run(run_id)?
                .context("分类任务记录丢失");
        }

        let shard_count = self.sources.len();
        let mut shards: Vec<Vec<ClassifyCandidate>> =
            (0..shard_count).map(|_| Vec::new()).collect();
        for (index, candidate) in candidates.into_iter().enumerate() {
            shards[index % shard_count].push(candidate);
        }

        let stats_shared = Arc::new(Mutex::new(stats.clone()));
        let health = Arc::new(Mutex::new(HashMap::new()));
        let mut set = tokio::task::JoinSet::new();
        for (index, shard) in shards.into_iter().enumerate() {
            if shard.is_empty() {
                continue;
            }
            let job = ShardJob {
                db: self.db.clone(),
                client: self.client.clone(),
                sources: self.sources.clone(),
                assigned: index,
                health: health.clone(),
                cancel: self.cancel.clone(),
                run_id,
                scope,
                progress: self.progress.clone(),
                stats: stats_shared.clone(),
            };
            set.spawn(async move { process_shard(job, shard).await });
        }

        let mut errors = Vec::new();
        while let Some(result) = set.join_next().await {
            match result {
                Ok(mut shard_errors) => errors.append(&mut shard_errors),
                Err(error) => {
                    stats_shared.lock().await.errors += 1;
                    errors.push(format!("分类子任务失败: {error}"));
                }
            }
        }

        let mut stats = stats_shared.lock().await.clone();
        stats.duration_ms = started.elapsed().as_millis();
        let cancelled = self.cancel.load(Ordering::SeqCst);
        let status = if cancelled {
            "cancelled"
        } else if stats.errors > 0 {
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
            .finish_classify_run(run_id, status, &stats, error_summary.as_deref())?;
        self.set_progress(None);
        self.db
            .get_classify_run(run_id)?
            .context("分类任务记录丢失")
    }

    fn set_progress(&self, progress: Option<ClassifyProgress>) {
        if let Ok(mut guard) = self.progress.write() {
            *guard = progress;
        }
    }
}

enum LookupOutcome {
    Updated { refined: bool, cached: bool },
    Unchanged { cached: bool },
    Missed,
}

#[derive(Default)]
struct SourceHealth {
    consecutive_errors: usize,
    blocked: bool,
}

struct ShardJob {
    db: Db,
    client: Arc<OpacClient>,
    sources: Arc<Vec<OpacSource>>,
    assigned: usize,
    health: Arc<Mutex<HashMap<String, SourceHealth>>>,
    cancel: Arc<AtomicBool>,
    run_id: i64,
    scope: ClassifyScope,
    progress: Arc<RwLock<Option<ClassifyProgress>>>,
    stats: Arc<Mutex<ClassifyStats>>,
}

async fn process_shard(job: ShardJob, shard: Vec<ClassifyCandidate>) -> Vec<String> {
    let ShardJob {
        db,
        client,
        sources,
        assigned,
        health,
        cancel,
        run_id,
        scope,
        progress,
        stats,
    } = job;
    let mut errors = Vec::new();
    for candidate in shard {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let start = assigned % sources.len();
        let mut outcome: Option<Result<LookupOutcome>> = None;
        let mut last_source = String::new();
        for offset in 0..sources.len() {
            let index = (start + offset) % sources.len();
            let source = &sources[index];
            if is_blocked(&health, &source.id).await {
                let mut guard = stats.lock().await;
                guard.sources.entry(source.id.clone()).or_default().skipped += 1;
                continue;
            }
            last_source = source.name.clone();
            let result = lookup_one(&db, &client, source, &candidate).await;
            record_source_result(&stats, &source.id, &result).await;
            match result {
                Ok(value) => {
                    reset_health(&health, &source.id).await;
                    outcome = Some(Ok(value));
                    break;
                }
                Err(error) => {
                    if record_health_error(&health, &source.id).await {
                        tracing::warn!(source = %source.id, "OPAC 源连续失败，已在本轮停用");
                    }
                    if errors.len() < 20 {
                        errors.push(format!("{} {}: {error}", source.id, candidate.isbn));
                    }
                }
            }
        }

        let mut guard = stats.lock().await;
        guard.processed += 1;
        match outcome {
            Some(Ok(LookupOutcome::Updated { refined, cached })) => {
                guard.updated += 1;
                if refined {
                    guard.refined += 1;
                }
                if cached {
                    guard.cached += 1;
                }
            }
            Some(Ok(LookupOutcome::Unchanged { cached })) => {
                guard.unchanged += 1;
                if cached {
                    guard.cached += 1;
                }
            }
            Some(Ok(LookupOutcome::Missed)) => guard.missed += 1,
            Some(Err(_)) | None => {
                guard.errors += 1;
                if errors.len() < 20 {
                    if last_source.is_empty() {
                        errors.push(format!("{}: 没有可用的 OPAC 源", candidate.isbn));
                    } else {
                        errors.push(format!("{}: 所有可用 OPAC 源均失败", candidate.isbn));
                    }
                }
            }
        }
        let snapshot = guard.clone();
        drop(guard);
        if let Ok(mut value) = progress.write() {
            *value = Some(ClassifyProgress {
                run_id,
                scope: scope.as_str().to_string(),
                phase: "querying".to_string(),
                processed: snapshot.processed,
                total: snapshot.total,
                updated: snapshot.updated,
                missed: snapshot.missed,
                errors: snapshot.errors,
                source: if last_source.is_empty() {
                    "无可用 OPAC 源".to_string()
                } else {
                    last_source
                },
                sources: snapshot.sources.clone(),
            });
        }
    }
    errors
}

async fn record_source_result(
    stats: &Arc<Mutex<ClassifyStats>>,
    source_id: &str,
    result: &Result<LookupOutcome>,
) {
    let mut guard = stats.lock().await;
    let stat = guard.sources.entry(source_id.to_string()).or_default();
    stat.requested += 1;
    match result {
        Ok(LookupOutcome::Updated { cached, .. }) => {
            stat.hits += 1;
            if *cached {
                stat.cached += 1;
            }
        }
        Ok(LookupOutcome::Unchanged { cached }) => {
            stat.hits += 1;
            if *cached {
                stat.cached += 1;
            }
        }
        Ok(LookupOutcome::Missed) => stat.misses += 1,
        Err(_) => stat.errors += 1,
    }
}

async fn is_blocked(health: &Arc<Mutex<HashMap<String, SourceHealth>>>, source_id: &str) -> bool {
    health
        .lock()
        .await
        .get(source_id)
        .map(|health| health.blocked)
        .unwrap_or(false)
}

async fn reset_health(health: &Arc<Mutex<HashMap<String, SourceHealth>>>, source_id: &str) {
    if let Some(entry) = health.lock().await.get_mut(source_id) {
        entry.consecutive_errors = 0;
        entry.blocked = false;
    }
}

async fn record_health_error(
    health: &Arc<Mutex<HashMap<String, SourceHealth>>>,
    source_id: &str,
) -> bool {
    let mut guard = health.lock().await;
    let entry = guard.entry(source_id.to_string()).or_default();
    entry.consecutive_errors += 1;
    if entry.consecutive_errors >= SOURCE_ERROR_LIMIT {
        entry.blocked = true;
    }
    entry.blocked
}

async fn lookup_one(
    db: &Db,
    client: &OpacClient,
    source: &OpacSource,
    candidate: &ClassifyCandidate,
) -> Result<LookupOutcome> {
    let (hit, cached) = match db.get_opac_hit(&candidate.isbn, &source.id)? {
        Some((code, label)) => (OpacHit { code, label }, true),
        None => match client.lookup(source, &candidate.isbn).await? {
            Some(hit) => {
                db.save_opac_hit(&candidate.isbn, &source.id, &hit.code, &hit.label)?;
                (hit, false)
            }
            None => return Ok(LookupOutcome::Missed),
        },
    };
    let Some(code) = clc::normalize_code(&hit.code) else {
        return Ok(LookupOutcome::Missed);
    };
    let label = if hit.label.trim().is_empty() {
        clc::label_for_code(&code)
    } else {
        hit.label.trim().to_string()
    };
    if !clc::should_replace_code(&candidate.clc_code, &code) {
        return Ok(LookupOutcome::Unchanged { cached });
    }
    let refined = !candidate.clc_code.trim().is_empty()
        && candidate.clc_code.trim() != clc::UNCLASSIFIED_CODE;
    let changed = db.set_work_clc_auto(candidate.id, &code, &label)?;
    if changed {
        Ok(LookupOutcome::Updated { refined, cached })
    } else {
        Ok(LookupOutcome::Unchanged { cached })
    }
}

#[derive(Clone)]
pub struct ClassifierHandle {
    sender: mpsc::Sender<ClassifyCommand>,
    classifier: Classifier,
}

impl ClassifierHandle {
    pub fn spawn(classifier: Classifier) -> Self {
        let (sender, mut receiver) = mpsc::channel(16);
        let worker = classifier.clone();
        tokio::spawn(async move {
            while let Some(command) = receiver.recv().await {
                match command {
                    ClassifyCommand::Run(scope) => {
                        if let Err(error) = worker.run(scope).await {
                            tracing::warn!(%error, "OPAC 分类任务失败");
                        }
                    }
                }
            }
        });
        Self { sender, classifier }
    }

    pub async fn enqueue(&self, scope: ClassifyScope) -> Result<()> {
        self.sender
            .send(ClassifyCommand::Run(scope))
            .await
            .map_err(|_| anyhow::anyhow!("分类队列已关闭"))
    }

    pub fn progress(&self) -> Option<ClassifyProgress> {
        self.classifier.progress()
    }

    pub fn sources(&self) -> Vec<OpacSource> {
        self.classifier.sources()
    }

    pub fn cancel(&self) {
        self.classifier.cancel();
    }

    pub async fn run_now(&self, scope: ClassifyScope) -> Result<ClassifyRun> {
        self.classifier.run(scope).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::BookMetadata;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn source(id: &str, url: String) -> OpacSource {
        OpacSource {
            id: id.to_string(),
            name: id.to_string(),
            url,
            delay_ms: 0,
            enabled: true,
            kind: crate::opac::OpacKind::Html,
        }
    }

    fn insert_work(db: &Db, isbn: &str, code: &str) -> i64 {
        let id = db
            .insert_work(
                &format!("key-{isbn}"),
                &BookMetadata {
                    title: "测试书".to_string(),
                    authors: "作者".to_string(),
                    publisher: "出版社".to_string(),
                    isbn: isbn.to_string(),
                    description: String::new(),
                    language: "zh".to_string(),
                    pub_date: String::new(),
                },
                None,
            )
            .unwrap();
        if !code.is_empty() {
            db.set_work_clc(id, code, "").unwrap();
        }
        id
    }

    #[tokio::test]
    async fn classifies_isbn_across_sources_and_caches_hits() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("db.sqlite")).unwrap();
        let first = insert_work(&db, "9787559838179", "I2");
        let second = insert_work(&db, "9787101000000", "");

        let server = MockServer::start().await;
        let html = "<td>中图法分类号</td><td>I247.5</td>";
        Mock::given(method("GET"))
            .and(path("/a"))
            .respond_with(ResponseTemplate::new(200).set_body_string(html))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/b"))
            .respond_with(ResponseTemplate::new(200).set_body_string(html))
            .mount(&server)
            .await;

        let classifier = Classifier::new(
            db.clone(),
            vec![
                source("a", format!("{}/a?isbn={{isbn}}", server.uri())),
                source("b", format!("{}/b?isbn={{isbn}}", server.uri())),
            ],
        )
        .unwrap();
        let run = classifier.run(ClassifyScope::All).await.unwrap();
        assert_eq!(run.status, "completed");
        assert_eq!(run.stats.updated, 2);
        assert_eq!(db.get_work(first).unwrap().unwrap().work.clc_code, "I247.5");
        assert_eq!(
            db.get_work(second).unwrap().unwrap().work.clc_code,
            "I247.5"
        );

        let cached = db.get_opac_hit("9787559838179", "a").unwrap();
        assert!(cached.is_some());
    }

    #[tokio::test]
    async fn falls_back_to_another_source_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("db.sqlite")).unwrap();
        insert_work(&db, "9787559838179", "");
        insert_work(&db, "9787101000000", "");

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/a"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/b"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("<td>中图法分类号</td><td>I247.5</td>"),
            )
            .mount(&server)
            .await;

        let classifier = Classifier::new(
            db.clone(),
            vec![
                source("a", format!("{}/a?isbn={{isbn}}", server.uri())),
                source("b", format!("{}/b?isbn={{isbn}}", server.uri())),
            ],
        )
        .unwrap();
        let run = classifier.run(ClassifyScope::All).await.unwrap();
        assert_eq!(run.status, "completed");
        assert_eq!(run.stats.updated, 2);
        assert!(run.stats.sources.get("a").unwrap().errors >= 1);
        assert!(run.stats.sources.get("b").unwrap().hits >= 1);
    }

    #[test]
    fn scopes_parse() {
        assert_eq!(
            ClassifyScope::parse("missing"),
            Some(ClassifyScope::Missing)
        );
        assert_eq!(ClassifyScope::parse("all"), Some(ClassifyScope::All));
        assert_eq!(ClassifyScope::parse("other"), None);
    }
}
