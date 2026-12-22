//! The real client against real HTTP/archive operations, without a running engine or models.
use super::*;
use localvox_light_client::{AskRequest, Client, Scope};
use localvox_light_core::{
    jobs, readable,
    versions::{VersionEntry, VersionStore},
};

#[test]
fn capture_sources_use_real_http_and_never_trust_a_dead_engine_snapshot() {
    use localvox_light_core::audio::status::CaptureMonitor;
    let root = tempfile::tempdir().unwrap();
    let lease = localvox_light_core::session::try_instance_lock(root.path())
        .unwrap()
        .unwrap();
    let monitor = CaptureMonitor::new(root.path(), true).unwrap();
    monitor.open_device(0, Some("Test microphone".into()));
    monitor.signal(0);
    monitor.error(1, "system capture refused");
    monitor.publish().unwrap();
    let server = journal_http_fixture(root.path(), None);
    let client = Client::new(&server.address, String::new()).unwrap();
    let record = client.record().unwrap();
    assert!(record.engine);
    assert!(record.live_levels);
    assert_eq!(client.capture_levels().unwrap(), [None; 2]);
    assert_eq!(
        record.capture_sources[0].device.as_deref(),
        Some("Test microphone")
    );
    assert_eq!(record.capture_sources[0].state, "signal");
    assert_eq!(record.capture_sources[1].state, "error");
    assert!(record.capture_sources[1]
        .detail
        .contains("system capture refused"));
    monitor.opened(1);
    monitor.publish().unwrap();
    assert_eq!(client.record().unwrap().capture_sources[1].state, "waiting");
    drop(lease);
    let dead = client.record().unwrap();
    assert!(!dead.engine);
    assert!(!dead.live_levels);
    assert_eq!(client.capture_levels().unwrap(), [None; 2]);
    assert!(dead.capture_sources.is_empty());
    let old: localvox_light_client::RecordState =
        serde_json::from_value(json!({"engine":true,"recording":false})).unwrap();
    assert!(old.capture_sources.is_empty());
    assert!(!old.live_levels);
}

#[test]
fn producer_cursor_pages_preserve_stage_clocks_in_the_terminal_client() {
    use localvox_light_core::{
        journal,
        progress::{self, Stage, StageState},
    };
    use localvox_light_terminal::journal::Journal;
    let root = tempfile::tempdir().unwrap();
    session(root.path(), "timed");
    let dir = root.path().join("sessions/timed");
    for artifact in [
        localvox_light_core::processing::TRANSCRIPT,
        localvox_light_core::processing::SUMMARY,
    ] {
        localvox_light_core::processing::record(
            &dir,
            artifact,
            "synthetic producer",
            localvox_light_core::processing::Outcome::Ok,
            None,
            Some(2),
        )
        .unwrap();
    }
    progress::new_run(&dir);
    progress::mark(&dir, Stage::Transcribe, StageState::Running, None);
    let server = journal_http_fixture(root.path(), None);
    let client = Client::new(&server.address, String::new()).unwrap();
    let first = client.journal("timed", None, None).unwrap();
    let run = first.events[0].run.clone();
    assert!(!run.is_empty());
    let mut cache = Journal::new();
    cache.merge(first, false);
    for stage in [Stage::Transcribe, Stage::Summary] {
        if stage == Stage::Summary {
            progress::mark(&dir, stage, StageState::Running, None);
        }
        let operation = journal::Operation::start(
            &dir,
            &format!("{stage:?}").to_lowercase(),
            "actual worker operation",
            None,
        );
        progress::progress(&dir, stage, 1, 2);
        drop(operation);
        progress::mark(&dir, stage, StageState::Done, None);
        let mut reads = 0;
        loop {
            // Force real HTTP boundaries between start, heartbeat, operation end,
            // and completion; do not construct already-normalized JournalEntry fixtures.
            let page: localvox_light_client::JournalPage = client
                .request(
                    "GET",
                    &["api", "sessions", "timed", "journal"],
                    &[("after", &cache.after), ("limit", "1")],
                    None,
                    std::time::Duration::from_secs(3),
                )
                .unwrap();
            assert_eq!(page.events.len(), 1);
            assert_eq!(page.events[0].run, run);
            let more = page.has_more;
            cache.merge(page, false);
            reads += 1;
            assert!(reads < 10);
            if !more {
                break;
            }
        }
        let progress = client.progress("timed").unwrap();
        let name = format!("{stage:?}").to_lowercase();
        let groups = cache.groups();
        let stage_groups = groups
            .iter()
            .filter(|g| g.stage == name && g.operation.is_none())
            .collect::<Vec<_>>();
        assert_eq!(
            stage_groups.len(),
            1,
            "a stage must not split into current and historical groups"
        );
        let clock = stage_groups[0]
            .stage_timing(Some(&run), &progress.stages)
            .expect("actual stage boundaries must survive HTTP polling");
        let start =
            chrono::DateTime::parse_from_rfc3339(clock.started_at.as_deref().unwrap()).unwrap();
        let end = chrono::DateTime::parse_from_rfc3339(clock.ended_at.as_deref().unwrap()).unwrap();
        assert!(end >= start);
    }
    assert!(cache.entries.iter().all(|e| e.run == run));
}

#[test]
fn empty_token_from_portable_presets_uses_local_auth_and_keeps_host_origin_checks() {
    let root = tempfile::tempdir().unwrap();
    for token in [None, Some("")] {
        let server = journal_http_fixture(root.path(), token);
        let client = Client::new(&server.address, String::new()).unwrap();
        assert!(client.health().unwrap().compatible());
        assert!(client.sessions().unwrap().is_empty());
        let url = format!("{}/api/health", server.address);
        for (header, value) in [("Host", "evil.example"), ("Origin", "https://evil.example")] {
            assert!(matches!(
                ureq::get(&url).set(header, value).call(),
                Err(ureq::Error::Status(403, _))
            ));
        }
        assert_eq!(
            respond(
                &Archive::new(root.path().into()),
                &cfg(token),
                &Method::Get,
                "/api/health",
                Some("Bearer "),
                false,
                ""
            )
            .0,
            401
        );
    }
    let server = journal_http_fixture(root.path(), Some("synthetic-token"));
    assert!(Client::new(&server.address, String::new())
        .unwrap()
        .health()
        .is_err());
    assert!(Client::new(&server.address, "synthetic-token".into())
        .unwrap()
        .health()
        .unwrap()
        .compatible());
}

#[test]
fn empty_api_token_never_authorizes_a_network_bind() {
    for token in [None, Some("")] {
        for bind in [
            "127.0.0.1:3017",
            "127.0.0.2:3017",
            "[::1]:3017",
            "localhost:3017",
        ] {
            let config = HttpConfig {
                bind: bind.into(),
                token: token.map(str::to_owned),
            };
            assert!(config.validate_bind().is_ok(), "{bind}");
        }
        for bind in [
            "0.0.0.0:3017",
            "[::]:3017",
            "192.0.2.1:3017",
            "localhost.evil:3017",
            "127.0.0.1.evil:3017",
        ] {
            let config = HttpConfig {
                bind: bind.into(),
                token: token.map(str::to_owned),
            };
            assert!(config.validate_bind().is_err(), "{bind}");
        }
    }
    assert!(HttpConfig {
        bind: "0.0.0.0:3017".into(),
        token: Some("synthetic-token".into())
    }
    .validate_bind()
    .is_ok());
}

#[test]
fn missing_summary_is_an_empty_document_but_missing_sessions_and_read_failures_still_fail() {
    let root = tempfile::tempdir().unwrap();
    session(root.path(), "no-summary");
    let file = root.path().join("sessions/no-summary/summary.md");
    fs::remove_file(&file).unwrap();
    let server = journal_http_fixture(root.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let summary = client.summary("no-summary").unwrap();
    assert_eq!(summary.available, Some(false));
    assert!(summary.blocks.is_empty());
    assert!(client.summary("missing-session").is_err());
    fs::create_dir(&file).unwrap();
    assert!(client.summary("no-summary").is_err());
    fs::remove_dir(&file).unwrap();
    fs::write(file, "## Сводка\nГотовый результат").unwrap();
    let summary = client.summary("no-summary").unwrap();
    assert_eq!(summary.available, Some(true));
    assert!(!summary.blocks.is_empty());
}

#[test]
fn skipped_summary_keeps_the_short_transcript_and_explains_why_there_is_no_file() {
    use localvox_light_core::processing::{self, Outcome};
    let root = tempfile::tempdir().unwrap();
    let transcripts = session(root.path(), "short");
    let dir = root.path().join("sessions/short");
    fs::remove_file(dir.join("summary.md")).unwrap();
    let original = fs::read(&transcripts[1]).unwrap();
    let legacy = "the answer says nothing about this recording — there was nothing to analyse";
    processing::record(
        &dir,
        "summary",
        "fixture",
        Outcome::Nothing,
        Some(legacy.into()),
        Some(2),
    )
    .unwrap();
    let server = journal_http_fixture(root.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    for _ in 0..3 {
        let document = client.summary("short").unwrap();
        assert_eq!(document.available, Some(false));
        assert_eq!(document.status.as_deref(), Some("skipped"));
        assert_eq!(
            document.reason.as_deref(),
            Some(processing::SUMMARY_NO_CONTENT)
        );
        assert!(document.blocks.is_empty());
        assert_eq!(fs::read(&transcripts[1]).unwrap(), original);
        assert!(!dir.join("summary.md").exists());
    }
    assert!(
        jobs::JobQueue::load(root.path()).jobs().is_empty(),
        "reading must not schedule a recook"
    );
    processing::record(
        &dir,
        "summary",
        "fixture",
        Outcome::Nothing,
        Some(processing::SUMMARY_NO_SPEECH.into()),
        Some(2),
    )
    .unwrap();
    assert_eq!(
        client.summary("short").unwrap().reason.as_deref(),
        Some(processing::SUMMARY_NO_SPEECH)
    );
}

#[test]
fn a_stopped_job_survives_client_restart_and_full_recook_keeps_its_audio() {
    use localvox_light_core::chunks::{ChunkParams, ChunkRecorder, SessionMeta};
    use std::sync::{Arc, Mutex};
    let root = tempfile::tempdir().unwrap();
    let transcripts = session(root.path(), "stopped");
    let dir = root.path().join("sessions/stopped");
    let audio = dir.join("audio");
    fs::create_dir_all(&audio).unwrap();
    let meta: SessionMeta =
        serde_json::from_slice(&fs::read(dir.join("meta.json")).unwrap()).unwrap();
    let mut recorder = ChunkRecorder::new(
        0,
        Arc::new(ChunkParams {
            audio_dir: audio.clone(),
            meta_path: dir.join("meta.json"),
            chunk_sec: 30.0,
            flac: false,
            ffmpeg: "unused".into(),
        }),
        Arc::new(Mutex::new(meta)),
    );
    recorder.feed(&vec![100; 16_000]);
    recorder.finalize_current();
    drop(recorder);
    let wav = fs::read_dir(&audio)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let original_audio = fs::read(&wav).unwrap();
    jobs::JobQueue::mutate(root.path(), |queue| {
        queue.requeue_derivatives("stopped", true, false, false);
        for _ in 0..jobs::MAX_PHASE_ATTEMPTS {
            let job = queue.start_phase(0, &[jobs::JobPhase::Summary]).unwrap();
            queue.mark_failed(job.id, "provider unavailable", jobs::MAX_PHASE_ATTEMPTS);
        }
    });
    let original_queue = fs::read(root.path().join("jobs.json")).unwrap();
    let server = journal_http_fixture(root.path(), Some("synthetic-token"));
    for _ in 0..3 {
        let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
        assert_eq!(client.queue().unwrap()[0].state, "failed");
        assert_eq!(
            fs::read(root.path().join("jobs.json")).unwrap(),
            original_queue
        );
    }
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    client.recook("stopped", Scope::All).unwrap();
    let queue = jobs::JobQueue::load(root.path());
    assert_eq!(queue.jobs().len(), 1);
    let job = &queue.jobs()[0];
    assert_eq!(
        (job.state, job.phase, job.attempts),
        (jobs::JobState::Pending, jobs::JobPhase::Prepare, 0)
    );
    assert!(job.force);
    assert_eq!(fs::read(&wav).unwrap(), original_audio);
    assert!(transcripts.iter().all(|path| path.is_file()));
}

pub(super) fn session(root: &Path, name: &str) -> Vec<std::path::PathBuf> {
    let dir = root.join("sessions").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("meta.json"),json!({"started_at":"2026-10-31T07:00:00Z","sample_rate":16000,"title":"Тестовая встреча","chunks":[]}).to_string()).unwrap();
    let store = VersionStore::open(&dir).unwrap();
    fs::write(dir.join("speakers.json"),json!({"members":[{"id":0,"label":"Участник 1","embedding":[1.0,0.0],"speech_sec":1.5,"owner":false,"manually_named":false}]}).to_string()).unwrap();
    let mut files = Vec::new();
    for _ in 0..2 {
        let (id, path) = store.next_version("synthetic").unwrap();
        fs::write(&path,json!({"source_id":0,"start_sec":0.5,"end_sec":2.0,"text":"Согласовали архитектуру клиента","speaker":"Участник 1"}).to_string()+"\n").unwrap();
        store
            .commit(VersionEntry {
                id,
                label: "synthetic".into(),
                file: path.file_name().unwrap().to_str().unwrap().into(),
                model: "fixture".into(),
                params: json!({}),
                created_at: "2026-10-31T07:00:00Z".into(),
                parents: vec![],
            })
            .unwrap();
        files.push(path);
    }
    readable::save(
        &dir,
        &readable::Readable {
            version_id: 2,
            edits: [(0, "Согласовали архитектуру клиента.".into())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    )
    .unwrap();
    fs::write(
        dir.join("summary.md"),
        "## Решение\nАрхитектура клиента согласована. [[0]]",
    )
    .unwrap();
    files
}

#[test]
fn parallel_short_imports_complete_once_and_release_their_connections() {
    let directory = tempfile::tempdir().unwrap();
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    std::thread::scope(|scope| {
        let mut workers = vec![];
        for lane in 0..4 {
            let address = server.address.clone();
            workers.push(scope.spawn(move || {
                let client = Client::new(&address, "synthetic-token".into()).unwrap();
                (0..16)
                    .map(|index| {
                        client
                            .ingest(&format!("https://example.test/short-{lane}-{index}"))
                            .unwrap()
                            .session
                            .unwrap()
                    })
                    .collect::<Vec<_>>()
            }));
        }
        let names = workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(names.len(), 64);
    });
    let queue = jobs::JobQueue::load(directory.path());
    assert_eq!(
        queue.jobs().len(),
        64,
        "mutating requests must not be replayed"
    );
    assert_eq!(
        fs::read_dir(directory.path().join("sessions"))
            .unwrap()
            .count(),
        64
    );
}

#[test]
fn queue_reads_reject_unreadable_storage_and_recover_without_mutation() {
    let directory = tempfile::tempdir().unwrap();
    let queue_path = directory.path().join("jobs.json");
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    assert!(client.queue().unwrap().is_empty());
    assert_eq!(client.jobs().unwrap().pending, 0);
    assert!(!queue_path.exists(), "reads must not create the queue");
    for bytes in [b"{broken".as_slice(), b"{\"jobs\":false}".as_slice()] {
        fs::write(&queue_path, bytes).unwrap();
        for endpoint in ["queue", "jobs"] {
            let error = ureq::get(&format!("{}/api/{endpoint}", server.address))
                .set("Authorization", "Bearer synthetic-token")
                .call()
                .unwrap_err();
            match error {
                ureq::Error::Status(status, response) => {
                    assert_eq!(status, 503, "{endpoint} must not report an empty queue");
                    let body: Value = response.into_json().unwrap();
                    assert!(body["error"]
                        .as_str()
                        .unwrap()
                        .contains("Очередь недоступна"));
                    assert!(body.get("queue").is_none());
                    assert!(body.get("pending").is_none());
                }
                error => panic!("unexpected error: {error}"),
            }
        }
        assert!(client.queue().is_err());
        assert!(client.jobs().is_err());
        assert_eq!(fs::read(&queue_path).unwrap(), bytes);
    }
    fs::remove_file(&queue_path).unwrap();
    fs::create_dir(&queue_path).unwrap();
    assert!(client.queue().is_err());
    assert!(client.jobs().is_err());
    assert!(
        queue_path.is_dir(),
        "I/O failure must not replace the directory"
    );
    fs::remove_dir(&queue_path).unwrap();
    jobs::JobQueue::mutate(directory.path(), |q| {
        q.enqueue_cook("pending", false, false, false);
        q.enqueue_cook("running", false, false, false);
        q.enqueue_cook("failed", false, false, false);
        q.start(1).unwrap();
        q.start(2).unwrap();
        q.mark_failed(2, "synthetic model error", 1);
    });
    let saved = fs::read(&queue_path).unwrap();
    let queue = client.queue().unwrap();
    assert_eq!(
        queue.iter().map(|j| j.state.as_str()).collect::<Vec<_>>(),
        ["pending", "running", "failed"]
    );
    let status = client.jobs().unwrap();
    assert_eq!((status.pending, status.running, status.failed), (1, 1, 1));
    assert_eq!(status.current.as_deref(), Some("running"));
    assert_eq!(fs::read(&queue_path).unwrap(), saved);
    fs::write(&queue_path, "{\"next_id\":0,\"jobs\":[]}").unwrap();
    assert!(client.queue().unwrap().is_empty());
    let status = client.jobs().unwrap();
    assert_eq!((status.pending, status.running, status.failed), (0, 0, 0));
}

#[test]
fn queue_read_errors_are_redacted_for_remote_clients() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("jobs.json")).unwrap();
    let archive = Archive::new(directory.path().into());
    for endpoint in ["queue", "jobs"] {
        let (status, body) = respond(
            &archive,
            &cfg(Some("synthetic-token")),
            &Method::Get,
            &format!("/api/{endpoint}"),
            Some("Bearer synthetic-token"),
            false,
            "",
        );
        assert_eq!(status, 503);
        assert_eq!(
            body,
            json!({"error":"сервис временно недоступен, повторите позже"})
        );
    }
}

#[test]
fn retry_resumes_failed_summary_and_ingest_without_invalidating_saved_work() {
    use localvox_light_core::{processing, progress};
    let directory = tempfile::tempdir().unwrap();
    let transcripts = session(directory.path(), "summary");
    let dir = directory.path().join("sessions/summary");
    for artifact in [
        processing::TRANSCRIPT,
        processing::PROCESSED,
        processing::SUMMARY,
    ] {
        processing::record(
            &dir,
            artifact,
            "fixture",
            processing::Outcome::Ok,
            None,
            Some(2),
        )
        .unwrap();
    }
    let mut files = transcripts;
    files.extend(
        [
            "versions.json",
            "meta.json",
            "processed.json",
            "summary.md",
            "processing.json",
        ]
        .map(|file| dir.join(file)),
    );
    let originals: Vec<_> = files.iter().map(|file| fs::read(file).unwrap()).collect();
    progress::new_run(&dir);
    progress::mark(
        &dir,
        progress::Stage::Summary,
        progress::StageState::Failed,
        Some("previous failed attempt"),
    );
    let history = fs::read(dir.join("progress.jsonl")).unwrap();
    jobs::JobQueue::mutate(directory.path(), |queue| {
        assert!(queue.requeue_derivatives("summary", true, false, false));
        let job = queue.start_phase(0, &[jobs::JobPhase::Summary]).unwrap();
        queue.mark_failed(job.id, "synthetic model failure", 1);
    });
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    assert!(client
        .retry("summary")
        .unwrap()
        .msg
        .unwrap()
        .contains("summary"));
    let queue = jobs::JobQueue::load(directory.path());
    assert_eq!(queue.jobs().len(), 1);
    let job = &queue.jobs()[0];
    assert_eq!(
        (job.phase, job.state, job.force),
        (jobs::JobPhase::Summary, jobs::JobState::Pending, false)
    );
    assert_eq!((job.attempts, job.revivals), (0, 0));
    assert!(!job.follow_settings && job.summary);
    let view = client.progress("summary").unwrap();
    assert_eq!(view.execution.unwrap().state, "queued");
    let new_history = fs::read(dir.join("progress.jsonl")).unwrap();
    assert!(new_history.starts_with(&history) && new_history.len() > history.len());
    let queue_bytes = fs::read(directory.path().join("jobs.json")).unwrap();
    assert!(
        client.retry("summary").is_err(),
        "a duplicate POST must not requeue Pending"
    );
    assert_eq!(
        fs::read(directory.path().join("jobs.json")).unwrap(),
        queue_bytes
    );
    assert_eq!(fs::read(dir.join("progress.jsonl")).unwrap(), new_history);
    for (file, before) in files.iter().zip(&originals) {
        assert_eq!(
            &fs::read(file).unwrap(),
            before,
            "{} changed",
            file.display()
        );
    }
    let imported = client
        .ingest("https://example.test/not-downloaded")
        .unwrap()
        .session
        .unwrap();
    jobs::JobQueue::mutate(directory.path(), |queue| {
        let id = queue
            .jobs()
            .iter()
            .find(|job| job.session == imported)
            .unwrap()
            .id;
        queue.start_phase(id, &[jobs::JobPhase::Prepare]).unwrap();
        queue.mark_failed(id, "download unavailable", 1);
    });
    let imported_dir = directory.path().join("sessions").join(&imported);
    let source = fs::read(imported_dir.join("meta.json")).unwrap();
    localvox_light_terminal::io::perform(
        &client,
        localvox_light_terminal::io::Task::Retry(imported.clone()),
    )
    .unwrap();
    let queue = jobs::JobQueue::load(directory.path());
    let job = queue
        .jobs()
        .iter()
        .find(|job| job.session == imported)
        .unwrap();
    assert_eq!(
        (job.kind, job.phase, job.state),
        (
            jobs::JobKind::Ingest,
            jobs::JobPhase::Prepare,
            jobs::JobState::Pending
        )
    );
    assert_eq!(fs::read(imported_dir.join("meta.json")).unwrap(), source);
}

#[test]
fn retry_rejects_busy_recording_invalid_queue_and_other_states_before_changing_progress() {
    let directory = tempfile::tempdir().unwrap();
    session(directory.path(), "failed");
    let dir = directory.path().join("sessions/failed");
    jobs::JobQueue::mutate(directory.path(), |queue| {
        queue.requeue_derivatives("failed", true, false, false);
        let job = queue.start_phase(0, &[jobs::JobPhase::Summary]).unwrap();
        queue.mark_failed(job.id, "failed", 1);
    });
    let queue_file = directory.path().join("jobs.json");
    let saved = fs::read(&queue_file).unwrap();
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let lease = jobs::try_execution_lock(&dir).unwrap().unwrap();
    assert!(client.retry("failed").is_err());
    drop(lease);
    fs::write(directory.path().join(".recording_session"), "failed").unwrap();
    assert!(client.retry("failed").is_err());
    fs::remove_file(directory.path().join(".recording_session")).unwrap();
    assert_eq!(fs::read(&queue_file).unwrap(), saved);
    for state in ["pending", "running", "done"] {
        let mut queue: Value = serde_json::from_slice(&saved).unwrap();
        queue["jobs"][0]["state"] = json!(state);
        let bytes = serde_json::to_vec(&queue).unwrap();
        fs::write(&queue_file, &bytes).unwrap();
        assert!(client.retry("failed").is_err());
        assert_eq!(fs::read(&queue_file).unwrap(), bytes);
    }
    fs::write(&queue_file, "{broken").unwrap();
    assert!(client.retry("failed").is_err());
    assert_eq!(fs::read(&queue_file).unwrap(), b"{broken");
    fs::write(&queue_file, &saved).unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _deny_replace = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&queue_file)
            .unwrap();
        assert!(
            client.retry("failed").is_err(),
            "queue write failure must not acknowledge retry"
        );
        assert_eq!(fs::read(&queue_file).unwrap(), saved);
    }
    assert!(!dir.join("progress.jsonl").exists());
    assert!(dir.join("summary.md").is_file() && dir.join("processed.json").is_file());
}

#[test]
fn queue_and_progress_keep_failed_jobs_manual_across_legacy_metadata_and_reloads() {
    let root = tempfile::tempdir().unwrap();
    session(root.path(), "waiting");
    jobs::JobQueue::mutate(root.path(), |queue| {
        queue.requeue_derivatives("waiting", true, false, false);
        let job = queue.start_phase(0, &[jobs::JobPhase::Summary]).unwrap();
        queue.mark_failed(job.id, "synthetic model offline", 1);
    });
    let path = root.path().join("jobs.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let server = journal_http_fixture(root.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    for round in [0, 1, 3, u32::MAX] {
        saved["jobs"][0]["revivals"] = json!(round);
        let bytes = serde_json::to_vec(&saved).unwrap();
        fs::write(&path, &bytes).unwrap();
        let queue = client.queue().unwrap();
        assert_eq!(queue[0].phase.as_deref(), Some("summary"));
        assert_eq!(queue[0].attempts, 1);
        let plan = queue[0].retry.as_ref().unwrap();
        let execution = client.progress("waiting").unwrap().execution.unwrap();
        assert_eq!(
            (&execution.state, &execution.retry_at),
            (&plan.state, &plan.retry_at)
        );
        assert!(execution.message.starts_with(&plan.message));
        assert_eq!(plan.state, "failed");
        assert!(plan.retry_at.is_none() && queue[0].stuck);
        assert!(plan.message.contains("вручную"));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(jobs::JobQueue::load(root.path()).jobs()[0].revivals, round);
    }
    saved["jobs"][0]["revivals"] = json!(0);
    saved["jobs"][0]
        .as_object_mut()
        .unwrap()
        .remove("failed_at");
    let bytes = serde_json::to_vec(&saved).unwrap();
    fs::write(&path, &bytes).unwrap();
    let queue = client.queue().unwrap();
    let plan = queue[0].retry.as_ref().unwrap();
    assert_eq!(plan.state, "failed");
    assert!(plan.retry_at.is_none() && queue[0].stuck);
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn raw_transcript_is_readable_without_cleanup_through_the_real_api() {
    let directory = tempfile::tempdir().unwrap();
    session(directory.path(), "raw-only");
    let dir = directory.path().join("sessions/raw-only");
    fs::remove_file(dir.join("processed.json")).unwrap();
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let transcript = client.transcript("raw-only").unwrap();
    let readable = client.readable("raw-only").unwrap();
    assert_eq!(transcript.len(), readable.lines.len());
    assert!(readable.from_transcript && readable.provenance.is_none());
    for (raw, text) in transcript.iter().zip(&readable.lines) {
        assert_eq!(raw.text, text.text);
        assert_eq!(
            (raw.start_sec, raw.end_sec, &raw.who),
            (text.start_sec, text.end_sec, &text.who)
        );
        assert!(text.original.is_none());
    }
    assert!(!dir.join("processed.json").exists());
    fs::write(dir.join("processed.json"), "{broken").unwrap();
    assert!(client.readable("raw-only").is_err());
}

#[test]
fn progress_explains_missing_job_and_corrupt_queue_after_stt() {
    let directory = tempfile::tempdir().unwrap();
    session(directory.path(), "raw-only");
    let dir = directory.path().join("sessions/raw-only");
    fs::remove_file(dir.join("summary.md")).unwrap();
    fs::remove_file(dir.join("processed.json")).unwrap();
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let state = client.progress("raw-only").unwrap();
    assert_eq!(state.execution.unwrap().state, "untracked");
    fs::write(directory.path().join("jobs.json"), "{broken").unwrap();
    let state = client.progress("raw-only").unwrap();
    assert!(state.queue_error.is_some());
    assert_eq!(state.execution.unwrap().state, "unavailable");
}

#[test]
fn forced_link_recook_keeps_audio_proof_and_only_future_steps_through_http() {
    use localvox_light_core::{processing, progress};
    let root = tempfile::tempdir().unwrap();
    session(root.path(), "recook-plan");
    let dir = root.path().join("sessions/recook-plan");
    fs::create_dir(dir.join("audio")).unwrap();
    let wav = dir.join("audio/source.wav");
    let mut writer = hound::WavWriter::create(
        &wav,
        hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for _ in 0..1600 {
        writer.write_sample(1i16).unwrap();
    }
    writer.finalize().unwrap();
    fs::write(
        dir.join("meta.json"),
        json!({
            "started_at":"2026-11-11T00:00:00Z", "sample_rate":16000,
            "source":{"url":"https://example.org/fixture"},
            "chunks":[{"file":"source","source_id":0,"start_offset_sec":0,"duration_sec":0.1}]
        })
        .to_string(),
    )
    .unwrap();
    processing::record(
        &dir,
        processing::TRANSCRIPT,
        "fixture",
        processing::Outcome::Ok,
        None,
        Some(2),
    )
    .unwrap();
    progress::new_run(&dir);
    localvox_light_core::journal::set_scope(&dir, "import");
    let job = jobs::JobQueue::mutate(root.path(), |queue| {
        assert!(queue.enqueue_recook("recook-plan", true, false, false));
        let job = queue.start_phase(0, &[jobs::JobPhase::Prepare]).unwrap();
        queue.finish_phase(job.id, job.phase).unwrap();
        queue.start_phase(0, &[jobs::JobPhase::Transcribe]).unwrap()
    });
    assert!(job.force);
    progress::mark(
        &dir,
        progress::Stage::Transcribe,
        progress::StageState::Running,
        None,
    );
    let queue_before = fs::read(root.path().join("jobs.json")).unwrap();
    let audio_before = fs::read(&wav).unwrap();
    let server = journal_http_fixture(root.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let view = client.progress("recook-plan").unwrap();
    for stage in ["download", "extract"] {
        let row = view.stages.iter().find(|s| s.stage == stage).unwrap();
        assert_eq!(row.state, "done");
        assert_eq!(row.files, ["audio/source.wav"]);
        assert_eq!(row.disposition.as_deref(), Some("reused"));
        assert!(row.started_at.is_none());
    }
    let execution = view.execution.unwrap();
    assert_eq!(execution.current.as_deref(), Some("transcribe"));
    assert_eq!(execution.scope.as_deref(), Some("import"));
    assert_eq!(
        (execution.attempts, execution.max_attempts),
        (Some(1), Some(3))
    );
    assert_eq!(execution.next, ["summary"]);
    assert_eq!(
        fs::read(root.path().join("jobs.json")).unwrap(),
        queue_before
    );
    assert_eq!(fs::read(&wav).unwrap(), audio_before);
    fs::write(&wav, b"damaged").unwrap();
    let view = client.progress("recook-plan").unwrap();
    assert!(view
        .stages
        .iter()
        .filter(|s| matches!(s.stage.as_str(), "download" | "extract"))
        .all(|s| s.state != "done"));
    assert_eq!(view.execution.unwrap().next, ["summary"]);
}

#[test]
fn mixed_worker_and_journal_records_keep_stage_boundaries_through_real_http() {
    use localvox_light_core::{journal, processing, progress};
    let directory = tempfile::tempdir().unwrap();
    session(directory.path(), "mixed");
    let dir = directory.path().join("sessions/mixed");
    processing::record(
        &dir,
        processing::TRANSCRIPT,
        "fixture",
        processing::Outcome::Ok,
        None,
        Some(2),
    )
    .unwrap();
    progress::new_run(&dir);
    let now = chrono::Utc::now();
    let run = (now - chrono::Duration::seconds(11)).to_rfc3339();
    let start = (now - chrono::Duration::seconds(10)).to_rfc3339();
    let end = (now - chrono::Duration::seconds(1)).to_rfc3339();
    let lines = [
        json!({"run":run}),
        json!({"stage":"transcribe","state":"running","at":start}),
        json!({"stage":"transcribe","state":"done","at":end}),
    ];
    fs::write(
        dir.join("progress.jsonl"),
        lines
            .iter()
            .map(|line| format!("{line}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let old = journal::Operation::start(&dir, "transcribe", "finished worker", None);
    old.log("worker output");
    drop(old);
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let assert_stt = |view: &localvox_light_client::Progress| {
        let stt = view
            .stages
            .iter()
            .find(|row| row.stage == "transcribe")
            .unwrap();
        assert_eq!(stt.state, "done");
        assert_eq!(stt.started_at.as_deref(), Some(start.as_str()));
        assert_eq!(stt.ended_at.as_deref(), Some(end.as_str()));
    };
    assert_stt(&client.progress("mixed").unwrap());
    let job = jobs::JobQueue::mutate(directory.path(), |queue| {
        assert!(queue.requeue_derivatives("mixed", true, false, false));
        queue.start_phase(0, &[jobs::JobPhase::Summary]).unwrap()
    });
    progress::mark(
        &dir,
        progress::Stage::Summary,
        progress::StageState::Running,
        None,
    );
    let worker = journal::Operation::start(&dir, "summary", "summary worker", None);
    worker
        .bind_execution(job.execution_id.as_deref().unwrap())
        .unwrap();
    worker.log("model loading");
    let view = client.progress("mixed").unwrap();
    assert_stt(&view);
    let execution = view.execution.unwrap();
    assert_eq!(execution.state, "running");
    assert_eq!(execution.current.as_deref(), Some("summary"));
    assert!(execution.operation.is_some());
    processing::record(
        &dir,
        processing::SUMMARY,
        "fixture",
        processing::Outcome::Ok,
        None,
        Some(2),
    )
    .unwrap();
    progress::mark(
        &dir,
        progress::Stage::Summary,
        progress::StageState::Done,
        None,
    );
    jobs::JobQueue::mutate(directory.path(), |queue| {
        queue.finish_phase(job.id, job.phase)
    })
    .unwrap();
    drop(worker);
    let finished = client.progress("mixed").unwrap();
    assert_stt(&finished);
    assert_eq!(finished.execution.unwrap().state, "done");
    assert!(client
        .journal("mixed", None, None)
        .unwrap()
        .events
        .iter()
        .any(|entry| entry.kind == "operation_end"));
}

#[test]
fn document_actions_preserve_transcripts_and_enforce_worker_ownership_through_http() {
    let directory = tempfile::tempdir().unwrap();
    let files = session(directory.path(), "demo");
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    assert!(client.health().unwrap().compatible());
    assert_eq!(client.sessions().unwrap()[0].name, "demo");
    assert_eq!(client.jobs().unwrap().running, 0);
    assert!(client.langs().is_ok());
    assert_eq!(client.versions("demo").unwrap().len(), 2);
    assert_eq!(
        client.transcript("demo").unwrap()[0].text,
        "Согласовали архитектуру клиента."
    );
    assert!(!client.summary("demo").unwrap().blocks.is_empty());
    assert!(!client.readable("demo").unwrap().lines.is_empty());
    let original = files
        .iter()
        .map(|p| fs::read(p).unwrap())
        .collect::<Vec<_>>();
    client.set_best("demo", 1).unwrap();
    assert!(client
        .versions("demo")
        .unwrap()
        .iter()
        .any(|v| v.best && v.id == 1));
    assert!(
        !directory.path().join("jobs.json").exists(),
        "best is not an LLM request"
    );
    for (path, bytes) in files.iter().zip(&original) {
        assert_eq!(fs::read(path).unwrap(), *bytes);
    }
    client.set_best("demo", 2).unwrap();
    let doc = directory.path().join("sessions/demo/processed.json");
    let readable_before = fs::read(&doc).unwrap();
    client.name_source("demo", 0, "Лектор").unwrap();
    assert_eq!(client.sources("demo").unwrap()[0].name, "Лектор");
    client.name_source("demo", 0, "").unwrap();
    assert!(!client.sources("demo").unwrap()[0].custom);
    assert_eq!(fs::read(&doc).unwrap(), readable_before);
    client.name_speaker("demo", "Участник 1", "Анна").unwrap();
    assert!(client
        .speakers("demo")
        .unwrap()
        .iter()
        .any(|p| p.name == "Анна"));
    for (path, before) in files.iter().zip(&original) {
        let mut before: Value = serde_json::from_slice(before).unwrap();
        let mut after: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        before.as_object_mut().unwrap().remove("speaker");
        after.as_object_mut().unwrap().remove("speaker");
        assert_eq!(before, after, "renaming must preserve speech and timecodes");
    }
    let dir = directory.path().join("sessions/demo");
    let lease = jobs::try_execution_lock(&dir).unwrap().unwrap();
    assert!(client.set_best("demo", 1).is_err());
    assert!(client.name_source("demo", 0, "Занято").is_err());
    assert!(client.set_lang("demo", "en").is_err());
    assert!(client.recook("demo", Scope::Summary).is_err());
    drop(lease);
    let meta_before = fs::read(dir.join("meta.json")).unwrap();
    assert!(
        client.set_lang("demo", "en").is_err(),
        "missing audio/model must fail before invalidation"
    );
    assert_eq!(fs::read(dir.join("meta.json")).unwrap(), meta_before);
    assert_eq!(fs::read(&doc).unwrap(), readable_before);
    assert!(
        client.recook("demo", Scope::All).is_err(),
        "no source audio"
    );
    client.recook("demo", Scope::Summary).unwrap();
    assert_eq!(
        jobs::JobQueue::load(directory.path()).jobs()[0].phase,
        jobs::JobPhase::Summary
    );
    assert!(doc.exists(), "summary-only keeps readable text");
    client.recook("demo", Scope::Text).unwrap();
    assert_eq!(
        jobs::JobQueue::load(directory.path()).jobs()[0].phase,
        jobs::JobPhase::Text
    );
    assert!(files.iter().all(|p| p.exists()));
    let queue = client.queue().unwrap();
    assert_eq!(queue[0].session, "demo");
    let imported = client
        .ingest("https://example.org/synthetic-video")
        .unwrap()
        .session
        .unwrap();
    assert!(!imported.is_empty());
    let queue = client.queue().unwrap();
    assert_eq!(queue[0].session, "demo");
    assert!(queue.iter().any(|q| q.session == imported));
    assert!(!client.record().unwrap().engine);
}

#[test]
fn notes_and_asks_roundtrip_with_explicit_targets_and_provider() {
    let _env = crate::SLOTS_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    struct Env(Option<std::ffi::OsString>);
    impl Drop for Env {
        fn drop(&mut self) {
            if let Some(value) = &self.0 {
                std::env::set_var("LOCALVOX_SLOTS_CONFIG", value);
            } else {
                std::env::remove_var("LOCALVOX_SLOTS_CONFIG");
            }
        }
    }
    let _restore = Env(std::env::var_os("LOCALVOX_SLOTS_CONFIG"));
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("slots.toml");
    let note_path = directory.path().join("ideas.md");
    fs::write(
        &config,
        format!(
            "[slots.\"идеи\"]\npath = \"{}\"\ntemplate = \"- {{{{text}}}}\"\ndefault = true\n",
            note_path.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    std::env::set_var("LOCALVOX_SLOTS_CONFIG", &config);
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    assert_eq!(client.slots().unwrap(), vec!["идеи"]);
    client.note("Проверить диапазоны 🦀", "").unwrap();
    let slots = client.slot_notes().unwrap();
    assert!(slots[0].readable);
    let note = &slots[0].notes[0];
    assert_eq!(note.text, "Проверить диапазоны 🦀");
    client.note("Соседнюю заметку сохранить", "идеи").unwrap();
    client.delete_note("идеи", note).unwrap();
    let remaining = client.slot_notes().unwrap();
    assert_eq!(remaining[0].notes.len(), 1);
    assert_eq!(remaining[0].notes[0].text, "Соседнюю заметку сохранить");
    assert!(fs::read_to_string(&note_path)
        .unwrap()
        .contains("Соседнюю заметку сохранить"));
    assert!(!fs::read_to_string(&note_path)
        .unwrap()
        .contains("Проверить диапазоны 🦀"));
    // An actual destination failure must remain an HTTP error; unreadable is
    // different from a readable slot containing no notes. Only a temp path.
    let blocked = directory.path().join("blocked");
    fs::write(&blocked, "a file cannot be a destination directory").unwrap();
    fs::write(
        &config,
        format!(
            "[slots.\"идеи\"]\npath = \"{}\"\ntemplate = \"- {{{{text}}}}\"\ndefault = true\n",
            blocked
                .join("ideas.md")
                .to_string_lossy()
                .replace('\\', "/")
        ),
    )
    .unwrap();
    assert!(client.note("Сохранить мой черновик", "идеи").is_err());
    fs::write(
        &config,
        format!(
            "[slots.\"идеи\"]\npath = \"{}\"\ntemplate = \"- {{{{text}}}}\"\ndefault = true\n",
            note_path.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    fs::write(&note_path, [0xff, 0xfe]).unwrap();
    let unavailable = client.slot_notes().unwrap();
    assert!(unavailable[0].error.is_some());
    assert!(unavailable[0].notes.is_empty());
    let created = client
        .create_ask(&AskRequest {
            text: "Синтетический материал 🦀".into(),
            provider: "ollama".into(),
            prompt: "Выдели решение".into(),
            input_name: Some("встреча.txt".into()),
        })
        .unwrap();
    assert_eq!(created.status, "pending");
    assert_eq!(created.provider, "ollama");
    let record = client.get_ask(&created.id).unwrap();
    assert_eq!(record.input.as_deref(), Some("Синтетический материал 🦀"));
    assert_eq!(record.input_name.as_deref(), Some("встреча.txt"));
    assert_eq!(client.asks().unwrap()[0].id, created.id);
    client.delete_ask(&created.id).unwrap();
    assert!(client.asks().unwrap().is_empty());
}

#[test]
fn terminal_ask_file_validates_before_post_and_reads_saved_status_transitions() {
    use localvox_light_core::asks::{self, AskStatus};
    use localvox_light_terminal::io::{perform, Data, Task};
    let directory = tempfile::tempdir().unwrap();
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let file = directory.path().join("встреча.txt");
    let task = || Task::CreateAskFile {
        path: file.to_string_lossy().into(),
        provider: "ollama".into(),
        prompt: "Выдели решение".into(),
        input_name: String::new(),
    };
    assert!(perform(&client, task()).is_err());
    for bytes in [
        vec![0xff, 0xfe],
        vec![],
        vec![b'a'; 1024 * 1024 + 1],
        vec![b'a'; 400_001],
    ] {
        fs::write(&file, bytes).unwrap();
        assert!(perform(&client, task()).is_err());
        assert!(client.asks().unwrap().is_empty());
    }
    fs::write(&file, "\u{feff}Русский текст 🦀\nВторая строка").unwrap();
    let Data::Ask(created) = perform(&client, task()).unwrap() else {
        panic!("expected a saved ask")
    };
    assert_eq!(created.input_name.as_deref(), Some("встреча.txt"));
    assert_eq!(created.provider, "ollama");
    assert_eq!(created.status, "pending");
    let saved = client.get_ask(&created.id).unwrap();
    assert_eq!(
        saved.input.as_deref(),
        Some("Русский текст 🦀\nВторая строка")
    );
    let root = directory.path().join(asks::DIR);
    let mut ask = asks::load(&root, &created.id).unwrap();
    for (state, label) in [
        (AskStatus::Running, "running"),
        (AskStatus::Done, "done"),
        (AskStatus::Failed, "failed"),
    ] {
        ask.status = state;
        ask.answer = if state == AskStatus::Done {
            Some("Синтетический ответ".into())
        } else {
            None
        };
        ask.error = if state == AskStatus::Failed {
            Some("synthetic provider failure".into())
        } else {
            None
        };
        asks::update(&root, &ask).unwrap();
        let current = client.get_ask(&created.id).unwrap();
        assert_eq!(current.status, label);
        assert_eq!(current.answer, ask.answer);
        assert_eq!(current.error, ask.error);
        assert_eq!(
            client.asks().unwrap().len(),
            1,
            "status reads never repeat POST"
        );
    }
}

#[test]
fn confirmation_http_propagates_integrity_failures_instead_of_claiming_no_doubt() {
    use localvox_light_core::processing::{self, Outcome};
    let directory = tempfile::tempdir().unwrap();
    session(directory.path(), "demo");
    let dir = directory.path().join("sessions/demo");
    let summary = fs::read(dir.join("summary.md")).unwrap();
    processing::record(
        &dir,
        processing::SUMMARY,
        "synthetic",
        Outcome::Unverified,
        Some("Проверьте формулировку".into()),
        Some(2),
    )
    .unwrap();
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let lease = jobs::try_execution_lock(&dir).unwrap().unwrap();
    assert!(client.confirm("demo", "summary").is_err());
    drop(lease);
    fs::write(dir.join("summary.md"), "changed after validation").unwrap();
    assert!(client.confirm("demo", "summary").is_err());
    assert!(processing::doubts(&dir, processing::SUMMARY).is_some());
    fs::write(dir.join("summary.md"), summary).unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(dir.join("processing.json"))
            .unwrap();
        assert!(client.confirm("demo", "summary").is_err());
        assert!(processing::doubts(&dir, processing::SUMMARY).is_some());
        drop(handle);
    }
    client.confirm("demo", "summary").unwrap();
    assert!(processing::doubts(&dir, processing::SUMMARY).is_none());
    assert!(client
        .confirm("demo", "summary")
        .unwrap()
        .msg
        .unwrap()
        .contains("и так не было"));
}

#[test]
fn session_deletion_requires_its_named_confirmation_and_a_free_worker() {
    let directory = tempfile::tempdir().unwrap();
    session(directory.path(), "demo");
    session(directory.path(), "other");
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    assert!(client
        .request::<Value>(
            "DELETE",
            &["api", "sessions", "demo"],
            &[],
            Some(json!({"confirm":"other"})),
            std::time::Duration::from_secs(3)
        )
        .is_err());
    let dir = directory.path().join("sessions/demo");
    assert!(dir.exists());
    let lease = jobs::try_execution_lock(&dir).unwrap().unwrap();
    assert!(client.delete_session("demo").is_err());
    assert!(dir.exists());
    drop(lease);
    assert_eq!(
        client.delete_session("demo").unwrap().deleted.as_deref(),
        Some("demo")
    );
    assert!(!dir.exists());
    assert_eq!(client.sessions().unwrap()[0].name, "other");
}

#[test]
fn search_modes_and_chat_do_not_turn_two_channel_failures_into_no_results() {
    let directory = tempfile::tempdir().unwrap();
    // Both indexes fail before any embedding call, independent of machine settings.
    fs::write(directory.path().join("index"), "not a directory").unwrap();
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    for mode in ["lexical", "semantic", "hybrid"] {
        assert!(client.search(" ", mode).unwrap().is_empty());
        assert!(client.search("архитектура", mode).is_err());
    }
    assert!(
        client.ask("архитектура").is_err(),
        "an unavailable search must not become a no-information answer"
    );
}

#[test]
fn hybrid_returns_lexical_hits_when_the_semantic_index_is_unavailable() {
    let directory = tempfile::tempdir().unwrap();
    session(directory.path(), "demo");
    fs::create_dir_all(directory.path().join("index/semantic.lock")).unwrap();
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let hits = client.search("архитектура", "hybrid").unwrap();
    assert!(!hits.is_empty());
    assert!(hits.iter().all(|h| h.session == "demo"));
    assert!(hits
        .iter()
        .any(|h| h.start_sec.is_some() && !h.matched.is_empty()));
    assert!(client.search("архитектура", "semantic").is_err());
}

#[test]
fn grounded_chat_and_route_keep_sources_and_destinations_explicit_with_a_mock_model() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    let _env = crate::SLOTS_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    struct Env(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for Env {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                if let Some(value) = value {
                    std::env::set_var(key, value);
                } else {
                    std::env::remove_var(key);
                }
            }
        }
    }
    let _restore = Env([
        "LOCALVOX_LLM_BASE_URL",
        "LOCALVOX_EMBED_BASE_URL",
        "LOCALVOX_SLOTS_CONFIG",
    ]
    .into_iter()
    .map(|key| (key, std::env::var_os(key)))
    .collect());
    let directory = tempfile::tempdir().unwrap();
    session(directory.path(), "demo");
    fs::create_dir_all(directory.path().join("index/semantic.lock")).unwrap();
    let note = directory.path().join("ideas.md");
    let config = directory.path().join("slots.toml");
    fs::write(
        &config,
        format!(
            "[slots.\"идеи\"]\npath = \"{}\"\ntemplate = \"- {{{{text}}}}\"\ndefault = true\n",
            note.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    std::env::set_var("LOCALVOX_SLOTS_CONFIG", config);
    let model = Server::http("127.0.0.1:0").unwrap();
    std::env::set_var(
        "LOCALVOX_LLM_BASE_URL",
        format!("http://{}/v1", model.server_addr()),
    );
    std::env::set_var(
        "LOCALVOX_EMBED_BASE_URL",
        format!("http://{}", model.server_addr()),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let called = calls.clone();
    let fail = Arc::new(AtomicBool::new(false));
    let failing = fail.clone();
    let thread = std::thread::spawn(move || {
        while !stopping.load(Ordering::Relaxed) {
            if let Some(mut request) = model.recv_timeout(Duration::from_millis(50)).unwrap() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                called.fetch_add(1, Ordering::Relaxed);
                if failing.load(Ordering::Relaxed) {
                    request
                        .respond(
                            Response::from_string("synthetic unavailable model")
                                .with_status_code(503),
                        )
                        .unwrap();
                    continue;
                }
                if request.url() == "/api/embed" {
                    let input: Value = serde_json::from_str(&body).unwrap();
                    let vectors =
                        vec![vec![1.0, 0.0, 0.0]; input["input"].as_array().unwrap().len()];
                    request
                        .respond(
                            Response::from_string(json!({"embeddings":vectors}).to_string())
                                .with_header(
                                    Header::from_bytes("Content-Type", "application/json").unwrap(),
                                ),
                        )
                        .unwrap();
                    continue;
                }
                assert_eq!(request.url(), "/v1/chat/completions");
                let answer = if body.contains("Есть разделы для заметок") {
                    "идеи | Подходит теме\nвыдуманный слот | недопустимо"
                } else {
                    "Согласовали архитектуру клиента [1] [999]."
                };
                request
                    .respond(
                        Response::from_string(
                            json!({"choices":[{"message":{"role":"assistant","content":answer}}]})
                                .to_string(),
                        )
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                    )
                    .unwrap();
            }
        }
    });
    struct Model {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Drop for Model {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
        }
    }
    let _model = Model {
        stop,
        thread: Some(thread),
    };
    let server = journal_http_fixture(directory.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let answer = client.ask("архитектура").unwrap();
    assert!(!answer.sources.is_empty());
    assert!(answer
        .sources
        .iter()
        .all(|s| s.session == "demo" && s.n != 999));
    let before = calls.load(Ordering::Relaxed);
    let empty = client.ask("неизвестноеслово987xyz").unwrap();
    assert!(empty.sources.is_empty());
    assert_eq!(
        calls.load(Ordering::Relaxed),
        before,
        "no fragments means no model call"
    );
    let hints = client.route("Идея для архитектуры").unwrap();
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].slot, "идеи");
    assert_eq!(hints[0].reason.as_deref(), Some("Подходит теме"));
    assert!(!note.exists(), "route never writes a note");
    fs::remove_dir(directory.path().join("index/semantic.lock")).unwrap();
    let semantic = client.search("концепция", "semantic").unwrap();
    assert!(!semantic.is_empty());
    assert!(semantic.iter().all(|h| h.score.is_some()));
    let hybrid = client.search("архитектура", "hybrid").unwrap();
    assert!(hybrid
        .iter()
        .any(|h| h.why.as_deref() == Some("слова + смысл")));
    fail.store(true, Ordering::Relaxed);
    assert!(client.search("концепция", "semantic").is_err());
    assert!(client.ask("архитектура").is_err());
    assert!(client.route("архитектура").is_err());
}

#[test]
fn cancellation_http_exposes_stopping_then_cancelled_and_manual_resume_without_erasing_transcript()
{
    use localvox_light_core::{jobs::control::ManagedExecution, processing};
    use std::time::{Duration, Instant};
    let root = tempfile::tempdir().unwrap();
    let files = session(root.path(), "cancel");
    let dir = root.path().join("sessions/cancel");
    fs::remove_file(dir.join("summary.md")).unwrap();
    processing::record(
        &dir,
        processing::TRANSCRIPT,
        "fixture",
        processing::Outcome::Ok,
        None,
        Some(2),
    )
    .unwrap();
    let originals: Vec<_> = files.iter().map(|file| fs::read(file).unwrap()).collect();
    let owner = jobs::JobQueue::mutate(root.path(), |queue| {
        assert!(queue.requeue_derivatives("cancel", true, false, false));
        let job = queue.start_phase(0, &[jobs::JobPhase::Summary]).unwrap();
        ManagedExecution::register(&dir, &job, jobs::try_execution_lock(&dir).unwrap().unwrap())
    });
    let server = journal_http_fixture(root.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !owner.cancelled() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(owner.cancelled());
            let _ = wait.recv_timeout(Duration::from_secs(5));
            drop(owner);
        });
        let cancellation = scope.spawn(|| client.cancel("cancel"));
        let deadline = Instant::now() + Duration::from_secs(3);
        while client.jobs().unwrap().cancelling == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(client.queue().unwrap()[0].state, "cancelling");
        assert_eq!(
            client.progress("cancel").unwrap().execution.unwrap().state,
            "cancelling"
        );
        assert!(client.retry("cancel").is_err());
        assert!(jobs::try_execution_lock(&dir).unwrap().is_none());
        release.send(()).unwrap();
        worker.join().unwrap();
        assert!(cancellation.join().unwrap().is_ok());
    });
    assert_eq!(client.jobs().unwrap().cancelled, 1);
    assert_eq!(client.queue().unwrap()[0].state, "cancelled");
    let view = client.progress("cancel").unwrap();
    assert_eq!(view.execution.unwrap().state, "cancelled");
    assert_eq!(
        view.stages
            .iter()
            .find(|stage| stage.stage == "summary")
            .unwrap()
            .state,
        "cancelled"
    );
    assert_eq!(
        view.stages
            .iter()
            .find(|stage| stage.stage == "transcribe")
            .unwrap()
            .state,
        "done"
    );
    for (file, before) in files.iter().zip(originals) {
        assert_eq!(fs::read(file).unwrap(), before);
    }
    client.retry("cancel").unwrap();
    let queue = client.queue().unwrap();
    assert_eq!(queue[0].state, "pending");
    assert_eq!(queue[0].phase.as_deref(), Some("summary"));
}

#[test]
fn cancellation_http_conflicts_do_not_stop_recording_or_change_busy_cli_files() {
    let root = tempfile::tempdir().unwrap();
    session(root.path(), "busy");
    let dir = root.path().join("sessions/busy");
    jobs::JobQueue::mutate(root.path(), |queue| {
        queue.enqueue_cook("busy", true, false, false)
    });
    let before = fs::read(root.path().join("jobs.json")).unwrap();
    let server = journal_http_fixture(root.path(), Some("synthetic-token"));
    let client = Client::new(&server.address, "synthetic-token".into()).unwrap();
    let cli = jobs::try_execution_lock(&dir).unwrap().unwrap();
    assert!(client
        .cancel("busy")
        .unwrap_err()
        .to_string()
        .contains("CLI"));
    drop(cli);
    fs::write(root.path().join(jobs::RECORDING_MARKER), "busy").unwrap();
    assert!(client.cancel("busy").is_err());
    assert!(!root.path().join(jobs::RECORD_STOP_MARKER).exists());
    assert_eq!(fs::read(root.path().join("jobs.json")).unwrap(), before);
    fs::write(root.path().join("jobs.json"), "{broken").unwrap();
    fs::remove_file(root.path().join(jobs::RECORDING_MARKER)).unwrap();
    let result = ureq::post(&format!("{}/api/sessions/busy/cancel", server.address))
        .set("Authorization", "Bearer synthetic-token")
        .send_json(json!({}))
        .unwrap_err();
    assert!(matches!(result, ureq::Error::Status(503, _)));
    assert_eq!(
        fs::read_to_string(root.path().join("jobs.json")).unwrap(),
        "{broken"
    );
}
