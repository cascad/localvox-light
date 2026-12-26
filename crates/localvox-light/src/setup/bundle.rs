//! Validate a complete staging tree before publishing any program files.
use anyhow::{Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions, TryLockError},
    io::{ErrorKind, Read},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Deserialize)]
struct Member {
    name: String,
    sha256: String,
    bytes: u64,
}
#[derive(Deserialize)]
pub struct Bundle {
    schema: u32,
    target: String,
    #[serde(default)]
    release_tag: Option<String>,
    files: Vec<Member>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReleaseState {
    Current,
    InstalledNewer,
    Different,
}

pub fn target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        _ => "unsupported",
    }
}

pub fn executable(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Identify a not-yet-created destination through its nearest existing parent.
pub fn canonical_destination(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut parent = absolute.as_path();
    let mut suffix = vec![];
    while !parent.exists() {
        suffix.push(
            parent
                .file_name()
                .context("Неверная папка назначения")?
                .to_owned(),
        );
        parent = parent.parent().context("Родитель папки назначения")?;
    }
    let mut resolved = parent.canonicalize()?;
    for part in suffix.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

pub fn digest(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn checked(root: &Path, name: &str) -> Result<PathBuf> {
    let relative = Path::new(name);
    anyhow::ensure!(
        !name.is_empty()
            && !name.contains(['\\', ':'])
            && name.split('/').all(|part| {
                !part.is_empty()
                    && !part.ends_with(['.', ' '])
                    && !part.eq_ignore_ascii_case(".env")
            })
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
        "Недопустимый файл комплекта: {name}"
    );
    let mut path = root.to_owned();
    for part in relative.components() {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) => {
                let link = metadata.file_type().is_symlink();
                #[cfg(windows)]
                let link = {
                    use std::os::windows::fs::MetadataExt;
                    link || metadata.file_attributes() & 0x400 != 0
                };
                anyhow::ensure!(!link, "Ссылка в пути комплекта: {}", path.display());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(path)
}

impl Bundle {
    pub fn release_state(&self, offered: &str) -> ReleaseState {
        let Some(installed) = self.release_tag.as_deref() else {
            return ReleaseState::Different;
        };
        if installed == offered {
            return ReleaseState::Current;
        }
        let parse = |tag: &str| semver::Version::parse(tag.strip_prefix('v')?).ok();
        match (parse(installed), parse(offered)) {
            (Some(installed), Some(offered)) if installed.cmp_precedence(&offered).is_gt() => {
                ReleaseState::InstalledNewer
            }
            _ => ReleaseState::Different,
        }
    }

    pub fn read(root: &Path) -> Result<Self> {
        let bundle = Self::manifest(root)?;
        bundle.verify(root)?;
        Ok(bundle)
    }

    fn manifest(root: &Path) -> Result<Self> {
        let data = std::fs::read(checked(root, "bundle.json")?)
            .context("Не найден манифест полного комплекта")?;
        let bundle: Self = serde_json::from_slice(&data).context("Повреждён bundle.json")?;
        anyhow::ensure!(
            bundle.schema == 1 && bundle.target == target(),
            "Комплект для другой платформы или версии installer"
        );
        let mut names = BTreeSet::new();
        for member in &bundle.files {
            checked(root, &member.name)?;
            anyhow::ensure!(
                !member.name.eq_ignore_ascii_case("bundle.json")
                    && !member.name.eq_ignore_ascii_case(RUNTIME_LOCK)
                    && names.insert(member.name.as_str()),
                "Повтор файла в комплекте"
            );
            anyhow::ensure!(
                member.sha256.len() == 64 && member.sha256.bytes().all(|c| c.is_ascii_hexdigit()),
                "Неверный hash в комплекте"
            );
        }
        for name in [
            "localvox-light",
            "localvox-process",
            "localvox-tui",
            "vox",
            "localvox-install",
        ] {
            anyhow::ensure!(
                names.contains(executable(name).as_str()),
                "Неполный комплект: {name}"
            );
        }
        let native = if cfg!(windows) {
            "libvosk.dll"
        } else if cfg!(target_os = "macos") {
            "libvosk.dylib"
        } else {
            "libvosk.so"
        };
        for name in [native, ".env.defaults", "scripts/models.json"] {
            anyhow::ensure!(names.contains(name), "Неполный комплект: {name}");
        }
        for script in ["fetch-models", "model-paths", "setup-ollama", "setup-tools"] {
            let name = format!(
                "scripts/{script}.{}",
                if cfg!(windows) { "ps1" } else { "sh" }
            );
            anyhow::ensure!(names.contains(name.as_str()), "Неполный комплект: {name}");
        }
        if cfg!(windows) {
            for name in [
                "libgcc_s_seh-1.dll",
                "libstdc++-6.dll",
                "libwinpthread-1.dll",
            ] {
                anyhow::ensure!(names.contains(name), "Неполный комплект: {name}");
            }
        }
        Ok(bundle)
    }

    pub fn verify(&self, root: &Path) -> Result<()> {
        for member in &self.files {
            let path = checked(root, &member.name)?;
            let metadata = path
                .metadata()
                .with_context(|| format!("Нет файла: {}", member.name))?;
            anyhow::ensure!(
                metadata.is_file()
                    && metadata.len() == member.bytes
                    && digest(&path)? == member.sha256.to_ascii_lowercase(),
                "Не совпала контрольная сумма: {}",
                member.name
            );
        }
        Ok(())
    }

    pub fn publish(&self, source: &Path, destination: &Path) -> Result<()> {
        self.verify(source)?;
        // All paths are checked before the first mutation. The manifest is published last,
        // so an interrupted update is detected as incomplete and can be reconciled.
        for member in &self.files {
            checked(destination, &member.name)?;
        }
        for name in self
            .files
            .iter()
            .map(|m| m.name.as_str())
            .chain(std::iter::once("bundle.json"))
        {
            let from = source.join(name);
            let to = checked(destination, name)?;
            if to.is_file() && digest(&from)? == digest(&to)? {
                continue;
            }
            let staged = stage(&from, &to)?;
            staged.persist(&to).map_err(|e| e.error).with_context(|| format!("Не удалось обновить {}. Закройте запущенные приложения LocalVox и повторите мастер.", to.display()))?;
        }
        Ok(())
    }
}

const RUNTIME_LOCK: &str = ".localvox-program.lock";

fn runtime_lock(root: &Path) -> Result<File> {
    let path = checked(root, RUNTIME_LOCK)?;
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?)
}

/// Keep the daemon and publication of its program files mutually exclusive.
pub fn hold_runtime() -> Result<Option<File>> {
    let exe = std::env::current_exe()?;
    let root = exe.parent().context("Не найдена папка программы")?;
    if !root.join("bundle.json").is_file() {
        return Ok(None);
    }
    let lock = match runtime_lock(root) {
        Ok(file) => file,
        // A read-only installation can still run. The same access restrictions
        // prevent the updater from acquiring the exclusive write lease.
        Err(error)
            if error.downcast_ref::<std::io::Error>().is_some_and(|e| {
                matches!(
                    e.kind(),
                    ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
                )
            }) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    match lock.try_lock_shared() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => {
            anyhow::bail!("LocalVox обновляется. Повторите запуск после завершения.")
        }
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

pub fn update_program(
    source: &Path,
    destination: &Path,
    staging: &Path,
    offered: &str,
    running: Option<&semver::Version>,
) -> Result<()> {
    let source = source.canonicalize()?;
    let staging = staging.canonicalize()?;
    let destination = destination.canonicalize()?;
    anyhow::ensure!(
        source.starts_with(&staging) && !destination.starts_with(&staging),
        "Обновление требует отдельную папку для загруженного комплекта"
    );
    let offered_version =
        semver::Version::parse(offered.strip_prefix('v').context("Неверный тег релиза")?)?;
    let incoming = Bundle::read(&source)?;
    anyhow::ensure!(
        incoming.release_tag.as_deref() == Some(offered),
        "Тег комплекта не совпадает с опубликованным релизом {offered}"
    );
    let setup = checked(&destination, "cache/setup/.localvox.lock")?;
    let _installer = localvox_light_core::session::try_instance_lock(setup.parent().unwrap())?
        .context("Другой установщик уже работает с этой папкой")?;
    let installed = Bundle::manifest(&destination)?;
    if installed.release_state(offered) == ReleaseState::InstalledNewer
        || running.is_some_and(|v| v.cmp_precedence(&offered_version).is_gt())
    {
        println!("Установленная версия LocalVox новее {offered}.");
        return Ok(());
    }
    if installed.release_state(offered) == ReleaseState::Current
        && installed.verify(&destination).is_ok()
    {
        println!("LocalVox {offered} уже установлен.");
        return Ok(());
    }
    let lock = runtime_lock(&destination)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            anyhow::bail!("LocalVox ещё работает. Завершите приложение и повторите vox update.");
        }
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }
    publish_update(&incoming, &installed, &source, &destination)?;
    println!("LocalVox обновлён до {offered}. Запуск: vox");
    Ok(())
}

fn stage(source: &Path, destination: &Path) -> Result<NamedTempFile> {
    let parent = destination.parent().context("Папка файла комплекта")?;
    fs::create_dir_all(parent)?;
    let staged = NamedTempFile::new_in(parent)?;
    fs::copy(source, staged.path())?;
    staged.as_file().sync_all()?;
    Ok(staged)
}

fn publish_update(
    incoming: &Bundle,
    installed: &Bundle,
    source: &Path,
    destination: &Path,
) -> Result<()> {
    let old: BTreeMap<_, _> = installed
        .files
        .iter()
        .map(|m| (m.name.as_str(), m))
        .collect();
    let vox = executable("vox");
    // Keep vox usable for a retry if the operation is interrupted. The bundle
    // identity changes only after every member has been published.
    let members = incoming
        .files
        .iter()
        .filter(|m| m.name != vox)
        .chain(incoming.files.iter().filter(|m| m.name == vox));
    let mut changes = Vec::new();
    for member in members {
        let to = checked(destination, &member.name)?;
        let exists = match fs::metadata(&to) {
            Ok(meta) if meta.is_file() => {
                let hash = digest(&to)?;
                if hash.eq_ignore_ascii_case(&member.sha256) {
                    continue;
                }
                anyhow::ensure!(
                    old.get(member.name.as_str())
                        .is_some_and(|m| hash.eq_ignore_ascii_case(&m.sha256)),
                    "Обновление остановлено: файл отличается от поставки: {}",
                    to.display()
                );
                true
            }
            Ok(_) => anyhow::bail!("Путь обновления занят: {}", to.display()),
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        changes.push((source.join(&member.name), to, exists));
    }
    changes.push((
        source.join("bundle.json"),
        checked(destination, "bundle.json")?,
        true,
    ));
    let prepared = changes
        .into_iter()
        .map(|(from, to, exists)| {
            let replacement = stage(&from, &to)?;
            let backup = exists.then(|| stage(&to, &to)).transpose()?;
            Ok((to, replacement, backup))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut replaced: Vec<(PathBuf, Option<NamedTempFile>)> = Vec::new();
    for (to, replacement, backup) in prepared {
        if let Err(error) = replacement.persist(&to) {
            let mut rollback_errors = Vec::new();
            for (path, backup) in replaced.into_iter().rev() {
                let result = match backup {
                    Some(file) => file.persist(&path).map(|_| ()).map_err(|e| e.error),
                    None => fs::remove_file(&path),
                };
                if let Err(error) = result {
                    rollback_errors.push(format!("{}: {error}", path.display()));
                }
            }
            return Err(error.error).with_context(|| {
                let mut message = format!(
                    "Не удалось обновить {}. Закройте LocalVox и повторите vox update.",
                    to.display()
                );
                if !rollback_errors.is_empty() {
                    message.push_str(&format!(" Ошибки отката: {}", rollback_errors.join(", ")));
                }
                message
            });
        }
        replaced.push((to, backup));
    }
    Ok(())
}
