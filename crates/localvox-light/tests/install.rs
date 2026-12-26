//! Installation plans and package publication use only private filesystem fixtures.
use localvox_light::setup::{
    bundle::{self, Bundle},
    install,
    plan::{Action, Component},
};
use localvox_setup_ui::{Feature, Selection, SummarySource};
use std::path::Path;

fn put(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn fixture_bundle(root: &Path) {
    for app in [
        "localvox-light",
        "localvox-process",
        "localvox-tui",
        "vox",
        "localvox-install",
    ] {
        put(&root.join(bundle::executable(app)), b"binary fixture");
    }
    for name in [".env.defaults", "scripts/models.json"] {
        put(&root.join(name), b"{}");
    }
    for name in ["fetch-models", "model-paths", "setup-tools", "setup-ollama"] {
        put(
            &root.join(format!(
                "scripts/{name}.{}",
                if cfg!(windows) { "ps1" } else { "sh" }
            )),
            b"# fixture",
        );
    }
    for name in if cfg!(windows) {
        vec![
            "libvosk.dll",
            "libgcc_s_seh-1.dll",
            "libstdc++-6.dll",
            "libwinpthread-1.dll",
        ]
    } else if cfg!(target_os = "macos") {
        vec!["libvosk.dylib"]
    } else {
        vec!["libvosk.so"]
    } {
        put(&root.join(name), b"library fixture");
    }
    manifest(root);
}

#[test]
fn selected_asr_and_optional_punctuation_download_only_missing_selected_models() {
    use localvox_setup_ui::{AsrBackend, ModelKind};
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let destination = temp.path().join("install");
    fixture_bundle(&source);
    put(
        &source.join("scripts/models.json"),
        include_bytes!("../../../scripts/models.json"),
    );
    manifest(&source);
    let private_models = temp.path().join("models");
    let config: std::collections::BTreeMap<_, _> = localvox_light_core::model_paths::components()
        .iter()
        .map(|component| {
            (
                component.env.clone(),
                private_models
                    .join(component.directory.file_name().unwrap())
                    .display()
                    .to_string(),
            )
        })
        .collect();
    let changes = config
        .iter()
        .map(|(key, value)| (key.clone(), Some(value.clone())))
        .collect::<Vec<_>>();
    put(
        &destination.join(".env"),
        localvox_light_core::env_file::apply("# isolated model fixtures\n", &changes).as_bytes(),
    );
    let layout = install::layout(&config, &source, &destination);
    let mut selected = Selection {
        custom: true,
        asr_backend: AsrBackend::Tone,
        features: vec![Feature::Punctuation],
        program_dir: destination.display().to_string(),
        models_dir: temp.path().join("models").display().to_string(),
        model_paths: Default::default(),
        summary: SummarySource::Ollama("unused".into()),
    };
    let planned = install::prepare(&source, &selected, &layout).unwrap();
    let downloads: Vec<_> = planned
        .plan
        .actions
        .iter()
        .filter_map(|action| match action {
            Action::Download { component, .. } => Some(*component),
            _ => None,
        })
        .collect();
    assert_eq!(downloads, [Component::Tone, Component::Sbert]);
    assert!(planned
        .plan
        .changes
        .contains(&("LOCALVOX_ASR_BACKEND".into(), Some("tone".into()))));
    assert!(planned
        .plan
        .changes
        .contains(&("LOCALVOX_ASR_PUNCTUATION".into(), Some("on".into()))));
    assert!(planned.describe().contains("SbertPuncCase: включена"));
    selected.features.push(Feature::ExtraAsr);
    let both = install::prepare(&source, &selected, &layout).unwrap();
    assert!(both.plan.actions.iter().any(|action| matches!(
        action,
        Action::Download {
            component: Component::Gigaam,
            ..
        }
    )));
    selected
        .features
        .retain(|feature| *feature != Feature::ExtraAsr);
    // Existing paths are used directly and never copied, even outside the download folder.
    for (kind, id, files) in [
        (
            ModelKind::Tone,
            "tone",
            ["model.onnx", "config.json", "vocab.json"],
        ),
        (
            ModelKind::Sbert,
            "sbert",
            ["model.safetensors", "config.json", "tokenizer.json"],
        ),
    ] {
        let path = temp.path().join(format!("ready {id}"));
        for file in files {
            put(&path.join(file), b"synthetic model, never loaded");
        }
        selected
            .model_paths
            .insert(kind, path.display().to_string());
    }
    let mut ready = install::prepare(&source, &selected, &layout).unwrap();
    assert!(ready.plan.actions.is_empty());
    ready.register_path = false;
    ready
        .apply(&Bundle::read(&source).unwrap(), &source)
        .unwrap();
    let (config, _, _) = install::configuration(&destination).unwrap();
    let layout = install::layout(&config, &destination, &destination);
    assert!(layout.asr.as_ref().unwrap().punctuation);
    let view = install::view(&config, &layout, &destination, true).unwrap();
    let initial = view.initial.unwrap();
    assert_eq!(initial.asr_backend, AsrBackend::Tone);
    assert!(initial.features.contains(&Feature::Punctuation));
    let reconciled = install::prepare(&destination, &initial, &layout).unwrap();
    assert!(reconciled.plan.actions.is_empty());
    assert!(
        reconciled.plan.changes.is_empty(),
        "{:?}",
        reconciled.plan.changes
    );
    // Sbert is independently selectable with GigaAM; no extra T-one download.
    selected.asr_backend = AsrBackend::Gigaam;
    let gigaam = install::prepare(&source, &selected, &layout).unwrap();
    assert!(gigaam.plan.actions.iter().any(|a| matches!(
        a,
        Action::Download {
            component: Component::Gigaam,
            ..
        }
    )));
    assert!(!gigaam.plan.actions.iter().any(|a| matches!(
        a,
        Action::Download {
            component: Component::Tone | Component::Sbert,
            ..
        }
    )));
}

fn manifest(root: &Path) {
    let mut files = vec![];
    fn scan(root: &Path, dir: &Path, files: &mut Vec<serde_json::Value>) {
        for item in std::fs::read_dir(dir).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                scan(root, &path, files)
            } else if path != root.join("bundle.json") {
                files.push(serde_json::json!({"name":path.strip_prefix(root).unwrap().to_string_lossy().replace('\\',"/"),"sha256":bundle::digest(&path).unwrap(),"bytes":path.metadata().unwrap().len()}));
            }
        }
    }
    scan(root, root, &mut files);
    put(
        &root.join("bundle.json"),
        serde_json::to_string(
            &serde_json::json!({"schema":1,"target":bundle::target(),"files":files}),
        )
        .unwrap()
        .as_bytes(),
    );
}

#[test]
fn bundle_release_check_uses_packaged_tag_and_verifies_files_before_reuse() {
    use bundle::ReleaseState::{Current, Different, InstalledNewer};
    let temp = tempfile::tempdir().unwrap();
    fixture_bundle(temp.path());
    let manifest_path = temp.path().join("bundle.json");
    let mut data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    let check = |offered: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_localvox-install"))
            .arg("--bundle-check")
            .arg("--release-tag")
            .arg(offered)
            .arg("--install-dir")
            .arg(temp.path())
            .output()
            .unwrap()
            .status
            .code()
            .unwrap()
    };
    assert_eq!(check("v0.2.2"), 2, "legacy manifest has unknown identity");
    for (installed, offered, expected, code) in [
        ("v0.2.2", "v0.2.2", Current, 0),
        ("v0.2.1", "v0.2.2", Different, 2),
        ("v0.10.0", "v0.2.2", InstalledNewer, 3),
        ("v0.2.2-rc.1", "v0.2.2", Different, 2),
        ("v0.2.2", "v0.2.2-rc.1", InstalledNewer, 3),
    ] {
        data["release_tag"] = installed.into();
        put(&manifest_path, &serde_json::to_vec(&data).unwrap());
        assert_eq!(
            Bundle::read(temp.path()).unwrap().release_state(offered),
            expected
        );
        assert_eq!(check(offered), code);
    }
    put(&temp.path().join(bundle::executable("vox")), b"damaged");
    assert_eq!(
        check("v0.2.2"),
        2,
        "newer metadata cannot hide damaged files"
    );
}

fn ready_models(root: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let vosk = root.join("Vosk готовая модель");
    let gigaam = root.join("GigaAM other drive");
    put(&vosk.join("am/final.mdl"), b"fixture");
    for name in [
        "v3_e2e_ctc.int8.onnx",
        "v3_e2e_ctc.yaml",
        "v3_e2e_ctc_vocab.txt",
    ] {
        put(&gigaam.join(name), b"fixture");
    }
    (vosk, gigaam)
}

fn ready_config(destination: &Path, vosk: &Path, gigaam: &Path) {
    let values = [
        ("LOCALVOX_LIGHT_MODEL", vosk.display().to_string()),
        ("LOCALVOX_ASR_MODEL_DIR", gigaam.display().to_string()),
        ("LOCALVOX_LLM_BASE_URL", "http://127.0.0.1:1/v1".into()),
        ("LOCALVOX_LIGHT_AUTOCOOK_SUMMARY", "off".into()),
        ("LOCALVOX_DIARIZE", "off".into()),
        ("LOCALVOX_SETUP_FEATURES", "[]".into()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), Some(value)))
    .collect::<Vec<_>>();
    put(
        &destination.join(".env"),
        localvox_light_core::env_file::apply("# private\n", &values).as_bytes(),
    );
}

#[test]
fn runtime_startup_accepts_missing_env_and_reports_parse_errors_without_secret_values() {
    let temp = tempfile::tempdir().unwrap();
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let binary = bin.join(bundle::executable("localvox-light"));
    std::fs::copy(env!("CARGO_BIN_EXE_localvox-light"), &binary).unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let libraries = if cfg!(windows) {
        vec![
            "libvosk.dll",
            "libgcc_s_seh-1.dll",
            "libstdc++-6.dll",
            "libwinpthread-1.dll",
        ]
    } else if cfg!(target_os = "macos") {
        vec!["libvosk.dylib"]
    } else {
        vec!["libvosk.so"]
    };
    for name in libraries {
        std::fs::copy(repo.join("vosk-lib").join(name), bin.join(name)).unwrap();
    }
    std::fs::copy(repo.join(".env.defaults"), bin.join(".env.defaults")).unwrap();
    let cwd = temp.path().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    // Parent .env must not accidentally be loaded when the cwd has none.
    put(
        &temp.path().join(".env"),
        b"PRIVATE_TOKEN='never-print-this\n",
    );
    put(&bin.join(".env"), b"PRIVATE_TOKEN='never-print-this\n");
    let mut command = std::process::Command::new(&binary);
    command
        .arg("--model-paths-json")
        .current_dir(&cwd)
        .env("HOME", temp.path())
        .env("USERPROFILE", temp.path());
    let broken = command.output().unwrap();
    assert!(String::from_utf8_lossy(&broken.stderr).contains("ERROR"));
    assert!(!String::from_utf8_lossy(&broken.stderr).contains("never-print-this"));
    std::fs::remove_file(bin.join(".env")).unwrap();
    let fresh = command.output().unwrap();
    assert!(
        fresh.status.success(),
        "{}",
        String::from_utf8_lossy(&fresh.stderr)
    );
    assert!(!String::from_utf8_lossy(&fresh.stderr).contains("ERROR"));
    serde_json::from_slice::<serde_json::Value>(&fresh.stdout).unwrap();

    // An unavailable microphone is deliberate: reach capture setup without ever
    // opening a real device. Missing Vosk must not prevent that in either mode.
    for mode in ["off", "on"] {
        let archive = temp.path().join(format!("archive-{mode}"));
        put(
            &archive.join("old-live.part"),
            b"keep interrupted live audio",
        );
        let mut cmd = std::process::Command::new(&binary);
        cmd.current_dir(&cwd)
            .args([
                "--no-tui",
                "--no-loopback",
                "--mic",
                "__localvox_nonexistent_test_microphone__",
                "--live-asr",
                mode,
                "--model",
            ])
            .arg(temp.path().join("missing-vosk"))
            .arg("--audio-dir")
            .arg(&archive)
            .env("HOME", temp.path())
            .env("USERPROFILE", temp.path())
            .env("LOCALVOX_LIGHT_CALL_DETECT", "off");
        let result = localvox_light_process::run(
            cmd,
            None,
            localvox_light_process::Limits::new(std::time::Duration::from_secs(10)),
            || false,
            |_, _| {},
        )
        .unwrap();
        assert!(
            matches!(
                result.termination,
                localvox_light_process::Termination::Exited(_)
            ),
            "{:?}",
            result.termination
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("Микрофон"),
            "capture setup was reached: {error}"
        );
        assert!(
            !error.contains("Vosk model:"),
            "optional weights blocked startup: {error}"
        );
        assert_eq!(
            std::fs::read(archive.join("old-live.part")).unwrap(),
            b"keep interrupted live audio"
        );
        assert!(!archive.join("transcript.jsonl").exists());
    }
}

#[test]
fn separate_ready_model_paths_are_validated_and_noop_reconciliation_preserves_files() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let destination = temp.path().join("installed");
    fixture_bundle(&source);
    let (vosk, gigaam) = ready_models(temp.path());
    ready_config(&destination, &vosk, &gigaam);
    let (config, _, _) = install::configuration(&destination).unwrap();
    let discovered = install::layout(&config, &source, &destination);
    let selected = Selection {
        asr_backend: Default::default(),
        custom: true,
        features: vec![Feature::Voice],
        program_dir: destination.display().to_string(),
        models_dir: temp.path().join("future downloads").display().to_string(),
        model_paths: [
            (
                localvox_setup_ui::ModelKind::Vosk,
                vosk.display().to_string(),
            ),
            (
                localvox_setup_ui::ModelKind::Gigaam,
                gigaam.display().to_string(),
            ),
        ]
        .into(),
        summary: SummarySource::Ollama("not-used".into()),
    };
    let mut first = install::prepare(&source, &selected, &discovered).unwrap();
    assert!(first.plan.actions.is_empty());
    first.register_path = false;
    first
        .apply(&Bundle::read(&source).unwrap(), &source)
        .unwrap();
    assert!(!destination.join("cache/installation.pending.json").exists());
    let env = destination.join(".env");
    let before = (
        std::fs::read(&env).unwrap(),
        env.metadata().unwrap().modified().unwrap(),
    );
    let (config, _, existing) = install::configuration(&destination).unwrap();
    let layout = install::layout(&config, &destination, &destination);
    let view = install::view(&config, &layout, &destination, existing).unwrap();
    let selected = view.initial.unwrap();
    assert_eq!(selected.features, vec![Feature::Voice]);
    assert_eq!(selected.models_dir, first.selected.models_dir);
    let mut repeat = install::prepare(&destination, &selected, &layout).unwrap();
    repeat.register_path = false;
    assert!(repeat.plan.actions.is_empty());
    assert!(repeat.plan.changes.is_empty(), "{:?}", repeat.plan.changes);
    // A true no-op must also work while the daemon owns its archive.
    let _daemon = localvox_light_core::session::try_instance_lock(&layout.work_dir)
        .unwrap()
        .unwrap();
    repeat
        .apply(&Bundle::read(&destination).unwrap(), &destination)
        .unwrap();
    assert_eq!(
        (
            std::fs::read(&env).unwrap(),
            env.metadata().unwrap().modified().unwrap()
        ),
        before
    );
    assert_eq!(
        std::fs::read(vosk.join("am/final.mdl")).unwrap(),
        b"fixture"
    );
    let mut bad = selected;
    bad.features.clear();
    bad.model_paths.insert(
        localvox_setup_ui::ModelKind::Vosk,
        temp.path().join("missing").display().to_string(),
    );
    assert!(install::prepare(&destination, &bad, &layout).is_ok());
    bad.features.push(Feature::Voice);
    assert!(install::prepare(&destination, &bad, &layout).is_err());
}

#[test]
fn interrupted_intent_is_recoverable_and_never_becomes_active_settings() {
    use localvox_light::setup::pending;
    let temp = tempfile::tempdir().unwrap();
    let install = temp.path().join("installed");
    let selected = Selection {
        asr_backend: Default::default(),
        custom: true,
        features: vec![],
        program_dir: install.display().to_string(),
        models_dir: temp.path().join("weights").display().to_string(),
        summary: SummarySource::Ollama("tiny:test".into()),
        model_paths: Default::default(),
    };
    assert!(pending::read(&install).unwrap().is_none());
    let first = pending::write(&install, &selected, false).unwrap();
    assert!(!install.join(".env").exists());
    assert_eq!(
        pending::read(&install).unwrap().unwrap().models_dir,
        selected.models_dir
    );
    let mut next = selected;
    next.models_dir = temp.path().join("other weights").display().to_string();
    let second = pending::write(&install, &next, false).unwrap();
    pending::complete(&install, &first).unwrap();
    assert!(pending::read(&install).unwrap().is_some());
    pending::complete(&install, &second).unwrap();
    assert!(pending::read(&install).unwrap().is_none());
    put(&install.join("cache/installation.pending.json"), b"broken");
    assert!(pending::read(&install).is_err());
}

#[test]
fn configuration_mode_needs_no_bundle_and_preserves_the_active_env_location() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("development binaries");
    std::fs::create_dir(&source).unwrap();
    let (vosk, gigaam) = ready_models(temp.path());
    ready_config(&source, &vosk, &gigaam);
    let active = temp.path().join("owner.env");
    std::fs::rename(source.join(".env"), &active).unwrap();
    let (config, _, _) = install::configuration_at(&active).unwrap();
    let layout = install::layout(&config, &source, &source);
    let selected = Selection {
        asr_backend: Default::default(),
        custom: true,
        features: vec![],
        program_dir: source.display().to_string(),
        models_dir: temp.path().join("models").display().to_string(),
        summary: SummarySource::Ollama("unused".into()),
        model_paths: Default::default(),
    };
    let mut configuration =
        install::prepare_configuration(&source, &selected, &layout, &active).unwrap();
    configuration.register_path = false;
    assert!(configuration.plan.actions.is_empty());
    assert!(!configuration.apply_configuration(&source).unwrap());
    assert!(std::fs::read_to_string(&active)
        .unwrap()
        .contains("LOCALVOX_SETUP_FEATURES=[]"));
    assert!(!source.join(".env").exists());
    assert!(!source.join("bundle.json").exists());
    let mut moved = selected;
    moved.program_dir = temp.path().join("other program").display().to_string();
    assert!(install::prepare_configuration(&source, &moved, &layout, &active).is_err());
}

mod terminal {
    use super::*;
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    use std::{
        io::{Read, Write},
        sync::mpsc,
        time::{Duration, Instant},
    };

    struct Console {
        child: Box<dyn portable_pty::Child + Send + Sync>,
        writer: Box<dyn Write + Send>,
        receiver: mpsc::Receiver<Vec<u8>>,
        output: Vec<u8>,
        queries: usize,
        _master: Box<dyn portable_pty::MasterPty + Send>,
    }
    impl Drop for Console {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
    impl Console {
        fn start(source: &Path, destination: &Path, home: &Path) -> Self {
            let pair = native_pty_system()
                .openpty(PtySize {
                    rows: 36,
                    cols: 110,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut command =
                CommandBuilder::new(source.join(bundle::executable("localvox-install")));
            command.arg("--install-dir");
            command.arg(destination);
            command.arg("--no-path-update");
            command.cwd(home);
            for key in ["HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA"] {
                command.env(key, home);
            }
            command.env("TERM", "xterm-256color");
            command.env("WT_SESSION", "localvox-install-fixture");
            command.env("LANG", "C.UTF-8");
            let child = pair.slave.spawn_command(command).unwrap();
            drop(pair.slave);
            let mut reader = pair.master.try_clone_reader().unwrap();
            let writer = pair.master.take_writer().unwrap();
            let (tx, receiver) = mpsc::channel();
            std::thread::spawn(move || {
                let mut buffer = [0; 8192];
                while let Ok(n) = reader.read(&mut buffer) {
                    if n == 0 || tx.send(buffer[..n].to_vec()).is_err() {
                        break;
                    }
                }
            });
            Self {
                child,
                writer,
                receiver,
                output: vec![],
                queries: 0,
                _master: pair.master,
            }
        }
        fn send(&mut self, keys: &[u8]) {
            self.writer.write_all(keys).unwrap();
            self.writer.flush().unwrap();
        }
        fn receive(&mut self) {
            if let Ok(bytes) = self.receiver.recv_timeout(Duration::from_millis(50)) {
                self.output.extend(bytes);
                assert!(self.output.len() < 1024 * 1024, "bounded fixture output");
                let queries = String::from_utf8_lossy(&self.output)
                    .matches("\x1b[6n")
                    .count();
                while self.queries < queries {
                    self.send(b"\x1b[1;1R");
                    self.queries += 1;
                }
            }
        }
        fn wait(&mut self, text: &str) {
            let deadline = Instant::now() + Duration::from_secs(25);
            while !String::from_utf8_lossy(&self.output).contains(text) {
                assert!(
                    Instant::now() < deadline,
                    "waiting for {text}: {}",
                    String::from_utf8_lossy(&self.output)
                );
                self.receive();
            }
        }
        fn finish(&mut self) -> String {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                self.receive();
                if let Some(status) = self.child.try_wait().unwrap() {
                    assert!(
                        status.success(),
                        "{}",
                        String::from_utf8_lossy(&self.output)
                    );
                    return String::from_utf8_lossy(&self.output).into_owned();
                }
                assert!(
                    Instant::now() < deadline,
                    "installer did not exit: {}",
                    String::from_utf8_lossy(&self.output)
                );
            }
        }
    }

    #[test]
    fn native_wizard_cancel_apply_and_repeat_use_a_real_terminal() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("staging");
        let destination = temp.path().join("installed");
        let home = temp.path().join("isolated home");
        std::fs::create_dir(&home).unwrap();
        fixture_bundle(&source);
        std::fs::copy(
            env!("CARGO_BIN_EXE_localvox-install"),
            source.join(bundle::executable("localvox-install")),
        )
        .unwrap();
        let native_dir = std::env::var_os("LOCALVOX_BEHAVIOR_NATIVE_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vosk-lib"));
        #[cfg(windows)]
        for name in [
            "libvosk.dll",
            "libgcc_s_seh-1.dll",
            "libstdc++-6.dll",
            "libwinpthread-1.dll",
        ] {
            std::fs::copy(native_dir.join(name), source.join(name)).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                source.join("localvox-install"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
            let name = if cfg!(target_os = "macos") {
                "libvosk.dylib"
            } else {
                "libvosk.so"
            };
            std::fs::copy(native_dir.join(name), source.join(name)).unwrap();
        }
        manifest(&source);
        let (vosk, gigaam) = ready_models(temp.path());
        ready_config(&destination, &vosk, &gigaam);
        let before = std::fs::read(destination.join(".env")).unwrap();
        let mut cancel = Console::start(&source, &destination, &home);
        cancel.wait("Сохранить текущий набор");
        cancel.send(b"\r");
        cancel.wait("Начать установку?");
        cancel.send(b"\x1b[B\x1b[B\r");
        cancel.finish();
        drop(cancel);
        assert_eq!(std::fs::read(destination.join(".env")).unwrap(), before);
        assert!(!destination.join("cache").exists());
        assert!(!destination.join("vox.exe").exists());
        let invalid = localvox_light_core::env_file::apply(
            std::str::from_utf8(&before).unwrap(),
            &[
                (
                    "LOCALVOX_SETUP_FEATURES".into(),
                    Some("[\"player\"]".into()),
                ),
                (
                    "LOCALVOX_MPV".into(),
                    Some(temp.path().join("missing-player").display().to_string()),
                ),
            ],
        );
        put(&destination.join(".env"), invalid.as_bytes());
        let mut rejected = Console::start(&source, &destination, &home);
        rejected.wait("Сохранить текущий набор");
        rejected.send(b"\r");
        rejected.wait("Заданный путь mpv не готов");
        rejected.wait("Продолжить текущий шаг");
        rejected.send(b"\x1b[B\x1b[B\r");
        rejected.finish();
        drop(rejected);
        assert_eq!(
            std::fs::read(destination.join(".env")).unwrap(),
            invalid.as_bytes()
        );
        assert!(!destination.join("cache").exists());
        put(&destination.join(".env"), &before);
        let mut apply = Console::start(&source, &destination, &home);
        apply.wait("Сохранить текущий набор");
        apply.send(b"\r");
        apply.wait("Начать установку?");
        apply.send(b"\r");
        // Process exit can precede the reader forwarding ConPTY's final output.
        // Wait for the observable receipt, then check the exit and installed files.
        apply.wait("LocalVox готов");
        let installed_output = apply.finish();
        assert!(
            installed_output.contains("LocalVox готов"),
            "{installed_output}"
        );
        drop(apply);
        Bundle::read(&destination).unwrap();
        assert!(!destination.join("cache/installation.pending.json").exists());
        let env = destination.join(".env");
        let before = (
            std::fs::read(&env).unwrap(),
            env.metadata().unwrap().modified().unwrap(),
        );
        let mut repeat = Console::start(&destination, &destination, &home);
        repeat.wait("Сохранить текущий набор");
        repeat.send(b"\r");
        repeat.wait("Начать установку?");
        repeat.send(b"\r");
        repeat.finish();
        drop(repeat);
        assert_eq!(
            (
                std::fs::read(&env).unwrap(),
                env.metadata().unwrap().modified().unwrap()
            ),
            before
        );
        assert!(
            !home.join(".localvox").exists(),
            "portable fixture never registers a real command/location"
        );
    }
}

#[test]
fn corrupt_source_and_unsafe_manifest_fail_before_destination_changes() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("staging");
    let destination = temp.path().join("must not exist");
    fixture_bundle(&source);
    let bundle = Bundle::read(&source).unwrap();
    put(&source.join(bundle::executable("vox")), b"corrupt");
    assert!(bundle.publish(&source, &destination).is_err());
    assert!(!destination.exists());
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(source.join("bundle.json")).unwrap()).unwrap();
    manifest["files"][0]["name"] = "../outside".into();
    put(
        &source.join("bundle.json"),
        serde_json::to_string(&manifest).unwrap().as_bytes(),
    );
    assert!(Bundle::read(&source).is_err());
    assert!(!temp.path().join("outside").exists());
}

#[test]
fn publishing_reuses_unchanged_files_and_preserves_private_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("staging");
    let destination = temp.path().join("LocalVox with spaces");
    fixture_bundle(&source);
    put(&destination.join(".env"), b"# private\nOTHER=keep\n");
    let bundle = Bundle::read(&source).unwrap();
    bundle.publish(&source, &destination).unwrap();
    Bundle::read(&destination).unwrap();
    let binary = destination.join(bundle::executable("localvox-install"));
    let before = binary.metadata().unwrap().modified().unwrap();
    bundle.publish(&source, &destination).unwrap();
    assert_eq!(binary.metadata().unwrap().modified().unwrap(), before);
    assert_eq!(
        std::fs::read(destination.join(".env")).unwrap(),
        b"# private\nOTHER=keep\n"
    );
}

#[test]
fn program_update_preserves_user_bytes_and_retries_with_a_previous_manifest() {
    let temp = tempfile::tempdir().unwrap();
    let staging = temp.path().join("staging");
    let source = staging.join("bundle");
    let home = temp.path().join("private home");
    let destination = temp.path().join("LocalVox с пробелами");
    let worker = bundle::executable("localvox-process");
    let vox = bundle::executable("vox");
    fixture_bundle(&destination);
    fixture_bundle(&source);
    put(&source.join(&worker), b"new worker");
    put(&source.join(&vox), b"new vox");
    manifest(&source);
    let set_tag = |folder: &Path, tag: &str| {
        let path = folder.join("bundle.json");
        let mut data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        data["release_tag"] = tag.into();
        put(&path, &serde_json::to_vec(&data).unwrap());
    };
    set_tag(&source, "v9.8.7");
    set_tag(&destination, "v9.8.6");

    let user_files: [(&str, &[u8]); 6] = [
        (".env", b"# private\r\nCUSTOM=':\\data path'\r\n"),
        ("localvox-light-config.json", b"devices"),
        ("slots.toml", b"slots"),
        ("archive/sessions/recording.wav", b"recording"),
        ("models/user/model.onnx", b"model"),
        ("tools/mpv/portable_config/mpv.conf", b"player"),
    ];
    for (name, data) in user_files {
        put(&destination.join(name), data);
    }
    let env_modified = destination
        .join(".env")
        .metadata()
        .unwrap()
        .modified()
        .unwrap();
    let before_manifest = std::fs::read(destination.join("bundle.json")).unwrap();
    let run = |tag: &str, version: &str| {
        bundle::update_program(
            &source,
            &destination,
            &staging,
            tag,
            Some(&semver::Version::parse(version).unwrap()),
        )
    };

    assert!(
        run("v9.8.8", "9.8.6").is_err(),
        "verified bundle must match the requested tag"
    );
    run("v9.8.7", "9.9.0").unwrap();
    assert_eq!(
        std::fs::read(destination.join(&worker)).unwrap(),
        b"binary fixture"
    );

    put(&destination.join(".localvox-program.lock"), b"");
    let lease = std::fs::File::open(destination.join(".localvox-program.lock")).unwrap();
    lease.try_lock_shared().unwrap();
    assert!(run("v9.8.7", "9.8.6")
        .unwrap_err()
        .to_string()
        .contains("ещё работает"));
    drop(lease);

    put(
        &destination.join(".env.defaults"),
        b"user-customized preset",
    );
    let error = run("v9.8.7", "9.8.6").unwrap_err();
    assert!(error.to_string().contains(".env.defaults"), "{error:#}");
    assert_eq!(
        std::fs::read(destination.join(&vox)).unwrap(),
        b"binary fixture"
    );
    assert_eq!(
        std::fs::read(destination.join("bundle.json")).unwrap(),
        before_manifest
    );
    assert_eq!(
        std::fs::read(destination.join(".env.defaults")).unwrap(),
        b"user-customized preset"
    );
    put(&destination.join(".env.defaults"), b"{}");
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Share reads and writes but refuse replacing the existing image,
        // as a live process would. The worker is published before vox.
        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(destination.join(&vox))
            .unwrap();
        let error = run("v9.8.7", "9.8.6").unwrap_err();
        assert!(error.to_string().contains(&vox), "{error:#}");
        assert_eq!(
            std::fs::read(destination.join(&worker)).unwrap(),
            b"binary fixture"
        );
        assert_eq!(
            std::fs::read(destination.join("bundle.json")).unwrap(),
            before_manifest
        );
        drop(locked);
    }
    put(&destination.join(&worker), b"new worker"); // A previous attempt already replaced it.

    let installer = source.join(bundle::executable("localvox-install"));
    std::fs::copy(env!("CARGO_BIN_EXE_localvox-install"), &installer).unwrap();
    #[cfg(windows)]
    for name in [
        "libvosk.dll",
        "libgcc_s_seh-1.dll",
        "libstdc++-6.dll",
        "libwinpthread-1.dll",
    ] {
        let built = Path::new(env!("CARGO_BIN_EXE_localvox-install"))
            .parent()
            .unwrap()
            .join(name);
        std::fs::copy(built, source.join(name)).unwrap();
    }
    #[cfg(unix)]
    {
        let name = if cfg!(target_os = "macos") {
            "libvosk.dylib"
        } else {
            "libvosk.so"
        };
        let built = Path::new(env!("CARGO_BIN_EXE_localvox-install"))
            .parent()
            .unwrap()
            .join(name);
        std::fs::copy(built, source.join(name)).unwrap();
    }
    manifest(&source);
    set_tag(&source, "v9.8.7");
    let output = std::process::Command::new(&installer)
        .args([
            "--program-update",
            "v9.8.7",
            "--running-version",
            "9.8.6",
            "--install-dir",
        ])
        .arg(&destination)
        .arg("--staging-root")
        .arg(&staging)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(std::fs::read(destination.join(&vox)).unwrap(), b"new vox");
    Bundle::read(&destination).unwrap();
    run("v9.8.7", "9.8.7").unwrap();
    for (name, data) in user_files {
        assert_eq!(std::fs::read(destination.join(name)).unwrap(), data);
    }
    assert_eq!(
        destination
            .join(".env")
            .metadata()
            .unwrap()
            .modified()
            .unwrap(),
        env_modified
    );
    assert!(
        !home.exists(),
        "updating never registers the shell or installation path"
    );
    assert!(
        !destination.join("cache/installation.pending.json").exists(),
        "no wizard state"
    );
}

#[test]
fn missing_config_is_normal_but_bad_syntax_is_rejected_without_exposing_values() {
    let temp = tempfile::tempdir().unwrap();
    assert!(!install::configuration(temp.path()).unwrap().2);
    put(
        &temp.path().join(".env"),
        b"PRIVATE_TOKEN='do-not-log-this\n",
    );
    let error = match install::configuration(temp.path()) {
        Ok(_) => panic!("invalid config accepted"),
        Err(error) => format!("{error:#}"),
    };
    assert!(error.contains("KEY=value"));
    assert!(!error.contains("do-not-log-this"));
}

#[test]
fn selected_download_folder_is_exact_and_disabled_summary_never_schedules_llm() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("staging");
    let destination = temp.path().join("install");
    fixture_bundle(&source);
    let config=format!("LOCALVOX_LIGHT_MODEL='{}'\nLOCALVOX_ASR_MODEL_DIR='{}'\nLOCALVOX_LLM_BASE_URL=http://127.0.0.1:1/v1\nLOCALVOX_LIGHT_AUTOCOOK_SUMMARY=off\n",temp.path().join("absent-vosk").display(),temp.path().join("absent-gigaam").display());
    put(&destination.join(".env"), config.as_bytes());
    let (config, _, _) = install::configuration(&destination).unwrap();
    let layout = install::layout(&config, &source, &destination);
    let model_dir = temp.path().join("Custom weights");
    let selected = Selection {
        asr_backend: Default::default(),
        custom: true,
        features: vec![],
        program_dir: destination.display().to_string(),
        models_dir: model_dir.display().to_string(),
        summary: SummarySource::Ollama("must-not-run".into()),
        model_paths: Default::default(),
    };
    let installation = install::prepare(&source, &selected, &layout).unwrap();
    assert_eq!(installation.plan.actions.len(), 1);
    for action in &installation.plan.actions {
        let Action::Download {
            component,
            destination,
            ..
        } = action
        else {
            panic!("unexpected LLM/system action")
        };
        assert_eq!(destination.parent(), Some(model_dir.as_path()));
        assert_eq!(*component, Component::Gigaam);
    }
    assert!(installation.describe().contains("Сводки: выключены"));
    assert!(!model_dir.exists());

    let mut selected = selected;
    selected.features.push(Feature::Voice);
    let with_voice = install::prepare(&source, &selected, &layout).unwrap();
    assert_eq!(with_voice.plan.actions.len(), 2);
    assert!(with_voice.plan.actions.iter().any(|action| matches!(
        action,
        Action::Download {
            component: Component::Vosk,
            ..
        }
    )));
    assert!(with_voice
        .plan
        .changes
        .contains(&("LOCALVOX_LIGHT_LIVE_ASR".into(), Some("on".into()))));
    assert!(
        !Component::Vosk.valid(&layout),
        "disabled doctor status is not proof of installed weights"
    );
    assert!(Component::Vosk
        .validate(&layout, &layout.vosk_model)
        .is_err());
}

#[test]
fn future_destination_identity_detects_staging_descendants_without_creating_them() {
    let temp = tempfile::tempdir().unwrap();
    let nested = temp.path().join("new/path");
    assert!(bundle::canonical_destination(&nested)
        .unwrap()
        .starts_with(temp.path().canonicalize().unwrap()));
    assert!(!nested.exists());
}

#[test]
fn bundled_player_has_priority_but_never_overrides_an_explicit_user_path() {
    use localvox_light::setup::tools::Tool;
    let temp = tempfile::tempdir().unwrap();
    let player = temp
        .path()
        .join("tools/mpv")
        .join(bundle::executable("mpv"));
    put(&player, b"player fixture");
    assert_eq!(
        Tool::Mpv.find(&Default::default(), temp.path()),
        Some(player)
    );
    let explicit = temp.path().join(bundle::executable("chosen-player"));
    let config = [("LOCALVOX_MPV".into(), explicit.display().to_string())].into();
    assert!(Tool::Mpv.find(&config, temp.path()).is_none());
    put(&explicit, b"chosen fixture");
    assert_eq!(Tool::Mpv.find(&config, temp.path()), Some(explicit));
}
