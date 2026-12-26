use anyhow::{Context, Result};
use std::{path::Path, process::Command};

pub(super) fn run(install: &Path) -> Result<()> {
    anyhow::ensure!(
        install.join("bundle.json").is_file(),
        "Полный комплект LocalVox не найден рядом с vox. Обновите установленный комплект из README."
    );
    bootstrap(install)
}

#[cfg(unix)]
fn bootstrap(install: &Path) -> Result<()> {
    use std::os::unix::process::CommandExt;

    Err(Command::new("bash")
        .args([
            "-c",
            include_str!("../../../../scripts/install.sh"),
            "vox update",
        ])
        .arg("--install-dir")
        .arg(install)
        .args([
            "--program-only",
            "--running-version",
            env!("CARGO_PKG_VERSION"),
        ])
        .exec())
    .context("Не удалось запустить обновление LocalVox")
}

#[cfg(windows)]
fn bootstrap(install: &Path) -> Result<()> {
    windows_handoff(install, include_str!("../../../../scripts/install.ps1"))
}

#[cfg(windows)]
fn windows_handoff(install: &Path, script: &str) -> Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0},
            System::Threading::{CreateEventW, WaitForMultipleObjects},
        },
    };

    // PowerShell keeps the original process handle and signals readiness before
    // we exit. It cannot replace vox.exe until Windows has released its image.
    const HANDOFF: &str = r#"
$ErrorActionPreference = 'Stop'
$parent = Get-Process -Id ([int]$env:LOCALVOX_UPDATE_PID)
$null = $parent.Handle
$ready = [Threading.EventWaitHandle]::OpenExisting($env:LOCALVOX_UPDATE_EVENT)
try { $null = $ready.Set() } finally { $ready.Dispose() }
$parent.WaitForExit()
$parent.Dispose()
& ([scriptblock]::Create($env:LOCALVOX_UPDATE_BOOTSTRAP)) -InstallDir $env:LOCALVOX_UPDATE_INSTALL -ProgramOnly -RunningVersion $env:LOCALVOX_UPDATE_VERSION
"#;

    let pid = std::process::id();
    let event_name = format!(r"Local\LocalVox.Update.{pid}");
    let wide: Vec<u16> = event_name.encode_utf16().chain([0]).collect();
    // The UTF-16 name is terminated and lives through the call. The handle is
    // owned until the handoff completes, including when spawning fails.
    let ready = unsafe {
        let handle = CreateEventW(None, true, false, PCWSTR(wide.as_ptr()))?;
        let existing = GetLastError() == ERROR_ALREADY_EXISTS;
        let owned = OwnedHandle::from_raw_handle(handle.0);
        anyhow::ensure!(!existing, "Событие запуска обновления уже существует");
        owned
    };
    let system = std::env::var_os("SystemRoot").context("Не найден каталог Windows")?;
    let powershell = Path::new(&system).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut child = Command::new(powershell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            HANDOFF,
        ])
        .env("LOCALVOX_UPDATE_PID", pid.to_string())
        .env("LOCALVOX_UPDATE_EVENT", event_name)
        .env("LOCALVOX_UPDATE_BOOTSTRAP", script)
        .env("LOCALVOX_UPDATE_INSTALL", install)
        .env("LOCALVOX_UPDATE_VERSION", env!("CARGO_PKG_VERSION"))
        .spawn()
        .context("Не удалось запустить PowerShell для обновления")?;
    let handles = [HANDLE(ready.as_raw_handle()), HANDLE(child.as_raw_handle())];
    // Both handles stay live during the wait. Only the helper just spawned
    // above can be stopped on a handoff failure.
    if unsafe { WaitForMultipleObjects(&handles, false, 15_000) } != WAIT_OBJECT_0 {
        let _ = child.kill();
        let _ = child.wait();
        anyhow::bail!("Не удалось передать обновление PowerShell");
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn windows_worker_waits_for_the_original_executable_to_close() {
        let directory = tempfile::Builder::new()
            .prefix("vox обновление ' ")
            .tempdir()
            .unwrap();
        let executable = directory.path().join("vox update child.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        let output = Command::new(&executable)
            .args(["--exact", "entry::update::tests::windows_handoff_child"])
            .env("LOCALVOX_TEST_UPDATE_INSTALL", directory.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(std::fs::read(&executable).unwrap(), b"replaced");
    }

    #[test]
    fn windows_handoff_child() {
        let Some(install) = std::env::var_os("LOCALVOX_TEST_UPDATE_INSTALL") else {
            return;
        };
        windows_handoff(
            Path::new(&install),
            r#"
param($InstallDir, [switch]$ProgramOnly, $RunningVersion)
if (!$ProgramOnly -or !$RunningVersion) { throw 'Missing update options' }
[IO.File]::WriteAllText((Join-Path $InstallDir 'vox update child.exe'), 'replaced')
"#,
        )
        .unwrap();
        // A live image denies this write even after returning out of the
        // test body. The helper must wait until the entire harness exits.
    }
}
