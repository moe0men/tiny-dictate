//! GitHub Releases based update checks, downloads and installation.
//!
//! The check is anonymous against the public repository. A missing release
//! (404) is treated as unavailable; GitHub rate limits (403/429) are reported
//! on manual checks and stay silent on automatic ones.

use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};

use crate::state::{AppShared, Phase, lock};

pub const EVENT_UPDATE: &str = "update:state";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const USER_AGENT: &str = concat!("TinyDictate/", env!("CARGO_PKG_VERSION"));
const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/moe0men/tiny-dictate/releases/latest";
const HELPER_FLAG: &str = "--apply-portable-update";
const AUTO_CHECK_INTERVAL: Duration = Duration::from_secs(10 * 60);
const PERIODIC_CHECK_INTERVAL: Duration = Duration::from_secs(3 * 60 * 60);
const MAX_UPDATE_ENTRIES: usize = 4096;
const MAX_UPDATE_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;

static BUSY: AtomicBool = AtomicBool::new(false);
static LAST_CHECK: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdatePhase {
    Idle,
    Checking,
    Available,
    Downloading,
    Installing,
    UpToDate,
    Error,
}

#[derive(Clone, Debug, Serialize)]
pub struct UpdateState {
    pub phase: UpdatePhase,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub progress: Option<u8>,
    pub message: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PendingUpdate {
    pub version: String,
    pub name: String,
    pub url: String,
    pub size: u64,
    pub digest: Option<String>,
    pub portable: bool,
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct ReleaseAsset {
    name: String,
    url: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Debug)]
enum CheckError {
    Unavailable(String),
    Failed(String),
}

struct BusyGuard;

impl BusyGuard {
    fn acquire() -> Option<Self> {
        BUSY.compare_exchange(false, true, AtomicOrdering::AcqRel, AtomicOrdering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, AtomicOrdering::Release);
    }
}

/// State of a freshly started application.
#[must_use]
pub fn initial_state() -> UpdateState {
    UpdateState {
        phase: UpdatePhase::Idle,
        current_version: CURRENT_VERSION.to_owned(),
        latest_version: None,
        progress: None,
        message: None,
    }
}

fn detect_portable() -> bool {
    #[cfg(not(debug_assertions))]
    {
        crate::portable::is_portable()
    }
    #[cfg(debug_assertions)]
    {
        false
    }
}

fn emit_update(shared: &AppShared, state: &UpdateState) {
    if let Err(error) = shared.app.emit(EVENT_UPDATE, state) {
        eprintln!("event {EVENT_UPDATE}: {error}");
    }
}

fn update_state<F>(shared: &AppShared, change: F)
where
    F: FnOnce(&mut UpdateState),
{
    let snapshot = {
        let mut state = lock(&shared.update);
        change(&mut state);
        state.clone()
    };
    emit_update(shared, &snapshot);
}

fn mark_checked() {
    *lock(&LAST_CHECK) = Some(Instant::now());
}

/// Starts a background check when the tray menu is opened, at most once per
/// ten minutes. An already found update is kept visible until it is installed.
pub fn auto_check(shared: &Arc<AppShared>) {
    automatic_check(shared, Some(AUTO_CHECK_INTERVAL));
}

fn automatic_check(shared: &Arc<AppShared>, min_interval: Option<Duration>) {
    if let Some(interval) = min_interval {
        let last = lock(&LAST_CHECK);
        if let Some(at) = *last
            && at.elapsed() < interval
        {
            return;
        }
    }
    let phase = lock(&shared.update).phase;
    if matches!(
        phase,
        UpdatePhase::Checking
            | UpdatePhase::Available
            | UpdatePhase::Downloading
            | UpdatePhase::Installing
    ) {
        return;
    }
    request_check(shared, false);
}

/// Starts a detached background timer that checks for updates every three
/// hours while the app is running. The first tick is three hours after
/// startup. Unlike the tray-menu check, the timer is not throttled by the
/// ten-minute menu interval.
pub fn spawn_periodic_check(shared: Arc<AppShared>) -> std::io::Result<()> {
    thread::Builder::new()
        .name("tiny-dictate-update-timer".to_owned())
        .spawn(move || {
            loop {
                thread::sleep(PERIODIC_CHECK_INTERVAL);
                automatic_check(&shared, None);
            }
        })
        .map(|_| ())
}

/// Starts an update check in a background thread. Repeated requests while an
/// operation is in progress are ignored. `manual` requests report failures;
/// automatic checks stay silent (important while the repository is private).
pub fn request_check(shared: &Arc<AppShared>, manual: bool) {
    let Some(busy) = BusyGuard::acquire() else {
        return;
    };
    update_state(shared, |state| {
        state.phase = UpdatePhase::Checking;
        state.latest_version = None;
        state.progress = None;
        state.message = None;
    });
    *lock(&shared.pending_update) = None;

    let shared_for_thread = shared.clone();
    let result = thread::Builder::new()
        .name("tiny-dictate-update".to_owned())
        .spawn(move || {
            let _busy = busy;
            check_worker(&shared_for_thread, manual);
        });
    if let Err(error) = result {
        update_state(shared, |state| {
            state.phase = UpdatePhase::Error;
            state.latest_version = None;
            state.message = Some(format!("не удалось запустить проверку обновлений: {error}"));
        });
    }
}

fn check_worker(shared: &Arc<AppShared>, manual: bool) {
    let portable = detect_portable();
    match fetch_latest_release() {
        Ok(release) => apply_release(shared, &release, portable),
        Err(CheckError::Unavailable(message)) | Err(CheckError::Failed(message)) => {
            update_state(shared, |state| {
                state.phase = if manual {
                    UpdatePhase::Error
                } else {
                    UpdatePhase::Idle
                };
                state.latest_version = None;
                state.progress = None;
                state.message = manual.then_some(message);
            });
        }
    }
    mark_checked();
}

fn apply_release(shared: &Arc<AppShared>, release: &Release, portable: bool) {
    let Some(version) = version_from_tag(&release.tag_name) else {
        update_state(shared, |state| {
            state.phase = UpdatePhase::Error;
            state.latest_version = None;
            state.progress = None;
            state.message = Some(format!(
                "не удалось разобрать версию последнего релиза: {}",
                release.tag_name
            ));
        });
        return;
    };

    let current = parse_version(CURRENT_VERSION).unwrap_or((0, 0, 0));
    let latest = parse_version(&version).unwrap_or((0, 0, 0));
    if latest <= current {
        *lock(&shared.pending_update) = None;
        update_state(shared, |state| {
            state.phase = UpdatePhase::UpToDate;
            state.latest_version = Some(version.clone());
            state.progress = None;
            state.message = None;
        });
        return;
    }

    let Some(asset) = find_asset(release, &version, portable) else {
        update_state(shared, |state| {
            state.phase = UpdatePhase::Error;
            state.latest_version = Some(version.clone());
            state.progress = None;
            state.message = Some(format!(
                "в релизе v{version} нет нужного файла: {}",
                expected_asset_name(&version, portable)
            ));
        });
        return;
    };
    let Some(sha256) = sha256_hex(asset.digest.as_deref()) else {
        update_state(shared, |state| {
            state.phase = UpdatePhase::Error;
            state.latest_version = Some(version.clone());
            state.progress = None;
            state.message = Some(format!(
                "в релизе v{version} нет корректной контрольной суммы SHA-256 для файла: {}",
                asset.name
            ));
        });
        return;
    };

    *lock(&shared.pending_update) = Some(PendingUpdate {
        version: version.clone(),
        name: asset.name.clone(),
        url: asset.url.clone(),
        size: asset.size,
        digest: Some(format!("sha256:{sha256}")),
        portable,
    });
    update_state(shared, |state| {
        state.phase = UpdatePhase::Available;
        state.latest_version = Some(version);
        state.progress = None;
        state.message = None;
    });
}

/// ureq's `native-tls` feature only provides the adapter; the Schannel
/// connector has to be attached explicitly. This keeps the build free of
/// `ring`/OpenSSL and trusts the Windows certificate store.
fn tls_connector() -> Result<Arc<ureq::native_tls::TlsConnector>, String> {
    ureq::native_tls::TlsConnector::new()
        .map(Arc::new)
        .map_err(|error| format!("не удалось подготовить TLS Windows: {error}"))
}

fn api_agent() -> Result<ureq::Agent, String> {
    let connector = tls_connector()?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(connector)
        .https_only(true)
        .user_agent(USER_AGENT)
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build())
}

fn fetch_latest_release() -> Result<Release, CheckError> {
    let agent = api_agent().map_err(CheckError::Failed)?;
    let request = agent
        .get(LATEST_RELEASE_URL)
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28");

    match request.call() {
        Ok(response) => {
            let body = response.into_string().map_err(|error| {
                CheckError::Failed(format!("не удалось прочитать ответ GitHub: {error}"))
            })?;
            serde_json::from_str::<Release>(&body)
                .map_err(|error| CheckError::Failed(format!("некорректный ответ GitHub: {error}")))
        }
        Err(ureq::Error::Status(404, _)) => Err(CheckError::Unavailable(
            "обновления пока недоступны: в репозитории нет опубликованных релизов".to_owned(),
        )),
        Err(ureq::Error::Status(code, _)) if code == 403 || code == 429 => Err(CheckError::Failed(
            "GitHub временно ограничил число проверок. Попробуйте позже".to_owned(),
        )),
        Err(ureq::Error::Status(code, _)) => {
            Err(CheckError::Failed(format!("GitHub ответил ошибкой {code}")))
        }
        Err(ureq::Error::Transport(error)) => Err(CheckError::Failed(format!(
            "не удалось связаться с GitHub: {error}"
        ))),
    }
}

fn version_from_tag(tag: &str) -> Option<String> {
    let version = tag.trim().trim_start_matches(['v', 'V']).to_owned();
    parse_version(&version)?;
    Some(version)
}

fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn expected_asset_name(version: &str, portable: bool) -> String {
    if portable {
        format!("TinyDictate_{version}_portable_x64.zip")
    } else {
        format!("TinyDictate_{version}_x64-setup.exe")
    }
}

fn find_asset<'a>(release: &'a Release, version: &str, portable: bool) -> Option<&'a ReleaseAsset> {
    let expected = expected_asset_name(version, portable);
    release.assets.iter().find(|asset| asset.name == expected)
}

/// Starts downloading and installing the update that was found by the last
/// check. Refuses to run during an active dictation session.
///
/// # Errors
///
/// Returns a message when no update is ready, a recording is active, or
/// another update operation is already running.
pub fn request_install(shared: &Arc<AppShared>) -> Result<(), String> {
    if matches!(
        lock(&shared.status).phase,
        Phase::Recording | Phase::Finishing
    ) {
        return Err("Дождитесь окончания записи, затем повторите обновление".to_owned());
    }
    if lock(&shared.update).phase != UpdatePhase::Available {
        return Err("Обновление недоступно. Сначала проверьте обновления".to_owned());
    }
    let Some(pending) = lock(&shared.pending_update).clone() else {
        return Err("Данные обновления устарели. Проверьте обновления ещё раз".to_owned());
    };
    let Some(busy) = BusyGuard::acquire() else {
        return Err("Обновление уже выполняется".to_owned());
    };

    update_state(shared, |state| {
        state.phase = UpdatePhase::Downloading;
        state.progress = Some(0);
        state.message = None;
    });

    let shared_for_thread = shared.clone();
    let result = thread::Builder::new()
        .name("tiny-dictate-update-install".to_owned())
        .spawn(move || {
            let _busy = busy;
            if let Err(message) = install_worker(&shared_for_thread, &pending) {
                update_state(&shared_for_thread, |state| {
                    state.phase = UpdatePhase::Error;
                    state.progress = None;
                    state.message = Some(message);
                });
            }
        });
    if let Err(error) = result {
        update_state(shared, |state| {
            state.phase = UpdatePhase::Error;
            state.progress = None;
            state.message = Some(format!(
                "не удалось запустить установку обновления: {error}"
            ));
        });
        return Err(format!(
            "не удалось запустить установку обновления: {error}"
        ));
    }
    Ok(())
}

fn install_worker(shared: &Arc<AppShared>, pending: &PendingUpdate) -> Result<(), String> {
    let archive = download_update(shared, pending)?;
    if pending.portable {
        launch_portable_update(shared, &archive)
    } else {
        launch_installer(shared, &archive)
    }
}

fn download_update(shared: &Arc<AppShared>, pending: &PendingUpdate) -> Result<PathBuf, String> {
    let expected = sha256_hex(pending.digest.as_deref())
        .ok_or_else(|| {
            "у обновления нет корректной контрольной суммы SHA-256. Установка отменена".to_owned()
        })?
        .to_owned();
    let directory = std::env::temp_dir()
        .join("TinyDictate")
        .join("updates")
        .join(&pending.version);
    fs::create_dir_all(&directory)
        .map_err(|error| format!("не удалось создать папку загрузки: {error}"))?;
    let destination = directory.join(&pending.name);
    let partial = directory.join(format!("{}.part", pending.name));
    let _ = fs::remove_file(&partial);

    let agent = ureq::AgentBuilder::new()
        .tls_connector(tls_connector()?)
        .https_only(true)
        .user_agent(USER_AGENT)
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .build();
    let request = agent
        .get(&pending.url)
        .set("Accept", "application/octet-stream");
    let response = request.call().map_err(|error| match error {
        ureq::Error::Status(404, _) => "файл обновления не найден в релизе GitHub".to_owned(),
        ureq::Error::Status(401, _) | ureq::Error::Status(403, _) => {
            "GitHub не разрешил скачать обновление".to_owned()
        }
        ureq::Error::Status(code, _) => {
            format!("GitHub ответил ошибкой {code} при скачивании обновления")
        }
        ureq::Error::Transport(error) => format!("не удалось скачать обновление: {error}"),
    })?;

    let mut reader = response.into_reader();
    let mut file = File::create(&partial)
        .map_err(|error| format!("не удалось создать файл обновления: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut downloaded = 0_u64;
    let mut last_percent = 0_u8;
    let mut last_emit = Instant::now();
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| format!("не удалось загрузить обновление: {error}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|error| format!("не удалось сохранить обновление: {error}"))?;
        hasher.update(&buffer[..read]);
        downloaded += read as u64;
        let percent = downloaded
            .saturating_mul(100)
            .checked_div(pending.size)
            .map_or(0, |value| u8::try_from(value.min(100)).unwrap_or(100));
        if percent != last_percent
            && (last_emit.elapsed() >= Duration::from_millis(150) || percent == 100)
        {
            last_percent = percent;
            last_emit = Instant::now();
            update_state(shared, |state| state.progress = Some(percent));
        }
    }
    file.flush()
        .map_err(|error| format!("не удалось сохранить обновление: {error}"))?;
    drop(file);

    if pending.size > 0 && downloaded != pending.size {
        let _ = fs::remove_file(&partial);
        return Err("загруженный файл неполный. Попробуйте ещё раз".to_owned());
    }
    let actual = hex_digest(&hasher.finalize());
    if !expected.eq_ignore_ascii_case(&actual) {
        let _ = fs::remove_file(&partial);
        return Err("контрольная сумма обновления не совпала. Загрузка отменена".to_owned());
    }

    let _ = fs::remove_file(&destination);
    fs::rename(&partial, &destination)
        .map_err(|error| format!("не удалось сохранить обновление: {error}"))?;
    Ok(destination)
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

fn sha256_hex(digest: Option<&str>) -> Option<&str> {
    let hex = digest?.strip_prefix("sha256:")?;
    if hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(hex)
    } else {
        None
    }
}

/// Launches the NSIS installer elevated through `ShellExecuteW` and exits the
/// running application so the installer can replace its files.
fn launch_installer(shared: &Arc<AppShared>, installer: &Path) -> Result<(), String> {
    update_state(shared, |state| {
        state.phase = UpdatePhase::Installing;
        state.progress = Some(100);
        state.message = None;
    });

    let operation = wide_str("runas");
    let file = wide_os(installer.as_os_str());
    // SAFETY: both strings are valid, null-terminated UTF-16 buffers that
    // live until the call returns. `ShellExecuteW` only reads them.
    let result = unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            None,
            windows::core::PCWSTR(operation.as_ptr()),
            windows::core::PCWSTR(file.as_ptr()),
            windows::core::PCWSTR::null(),
            windows::core::PCWSTR::null(),
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    if (result.0 as isize) <= 32 {
        return Err(format!(
            "не удалось запустить установщик (код {}). Запустите его вручную: {}",
            result.0 as isize,
            installer.display()
        ));
    }
    exit_soon(shared.app.clone());
    Ok(())
}

/// Copies the running executable into the temporary folder, starts it in
/// helper mode and exits. The helper waits for this process to end, unpacks
/// the downloaded ZIP over the portable folder (keeping `data`), and starts
/// the new version.
fn launch_portable_update(shared: &Arc<AppShared>, archive: &Path) -> Result<(), String> {
    update_state(shared, |state| {
        state.phase = UpdatePhase::Installing;
        state.progress = Some(100);
        state.message = None;
    });

    let current = std::env::current_exe()
        .map_err(|error| format!("не удалось определить путь приложения: {error}"))?;
    let install_dir = current
        .parent()
        .ok_or_else(|| "не удалось определить папку приложения".to_owned())?
        .to_path_buf();
    let helper_dir = std::env::temp_dir().join("TinyDictate").join("updates");
    fs::create_dir_all(&helper_dir)
        .map_err(|error| format!("не удалось подготовить обновление: {error}"))?;
    let helper = helper_dir.join(format!("TinyDictate-updater-{}.exe", std::process::id()));
    fs::copy(&current, &helper)
        .map_err(|error| format!("не удалось подготовить помощник обновления: {error}"))?;

    let mut command = Command::new(&helper);
    command
        .arg(HELPER_FLAG)
        .arg(archive)
        .arg(&install_dir)
        .arg(std::process::id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
        .spawn()
        .map_err(|error| format!("не удалось запустить помощник обновления: {error}"))?;
    exit_soon(shared.app.clone());
    Ok(())
}

fn exit_soon(app: AppHandle) {
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(700));
        app.exit(0);
    });
}

fn wide_str(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_os(value: &std::ffi::OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

/// Intercepts the helper mode used by portable self-updates. Returns `None`
/// for a normal launch and `Some(exit_code)` for a helper run.
#[must_use]
pub fn helper_main(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some(HELPER_FLAG) {
        return None;
    }
    Some(portable_helper(args))
}

fn portable_helper(args: &[String]) -> i32 {
    match apply_portable_helper(args) {
        Ok(()) => 0,
        Err(error) => {
            if let Some(install_dir) = args.get(3) {
                let exe = Path::new(install_dir).join("tiny-dictate.exe");
                if exe.is_file() {
                    let _ = Command::new(&exe).spawn();
                }
            }
            show_error(&format!(
                "Не удалось установить обновление TinyDictate.\n\n{error}\n\nПриложение запускается заново со старой версией."
            ));
            1
        }
    }
}

fn apply_portable_helper(args: &[String]) -> Result<(), String> {
    let archive = args
        .get(2)
        .ok_or_else(|| "не указан архив обновления".to_owned())?;
    let install_dir = Path::new(
        args.get(3)
            .ok_or_else(|| "не указана папка установки".to_owned())?,
    );
    let parent_pid: u32 = args
        .get(4)
        .ok_or_else(|| "не указан процесс приложения".to_owned())?
        .parse()
        .map_err(|_| "некорректный номер процесса".to_owned())?;
    if !wait_for_process_exit(parent_pid, Duration::from_secs(60)) {
        return Err("приложение не завершилось вовремя. Обновление отменено".to_owned());
    }

    let staging = std::env::temp_dir()
        .join("TinyDictate")
        .join("updates")
        .join(format!("stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    extract_archive(Path::new(archive), &staging)?;
    let root = if staging.join("TinyDictate").is_dir() {
        staging.join("TinyDictate")
    } else {
        staging.clone()
    };
    if !root.join("tiny-dictate.exe").is_file() {
        return Err("в архиве обновления нет tiny-dictate.exe".to_owned());
    }
    copy_update_tree(&root, install_dir, true)?;

    let exe = install_dir.join("tiny-dictate.exe");
    Command::new(&exe)
        .current_dir(install_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("не удалось запустить обновлённое приложение: {error}"))?;
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_file(archive);
    Ok(())
}

fn wait_for_process_exit(pid: u32, timeout: Duration) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    // SAFETY: `OpenProcess` only opens a handle to the given process id. The
    // handle is closed exactly once below; failures mean the process is gone.
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else {
        return true;
    };
    let milliseconds = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: `handle` is a valid process handle with SYNCHRONIZE access.
    let result = unsafe { WaitForSingleObject(handle, milliseconds) };
    // SAFETY: `handle` is owned by this function and is closed exactly once.
    unsafe {
        let _ = CloseHandle(handle);
    }
    result == WAIT_OBJECT_0
}

fn extract_archive(archive: &Path, staging: &Path) -> Result<(), String> {
    let file = File::open(archive)
        .map_err(|error| format!("не удалось открыть архив обновления: {error}"))?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|error| format!("не удалось прочитать архив обновления: {error}"))?;
    if archive.len() > MAX_UPDATE_ENTRIES {
        return Err("архив обновления содержит слишком много файлов".to_owned());
    }
    let mut unpacked = 0_u64;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("не удалось распаковать обновление: {error}"))?;
        let Some(relative) = entry.enclosed_name() else {
            return Err("архив обновления содержит недопустимый путь".to_owned());
        };
        if relative.to_string_lossy().contains(':') {
            return Err("архив обновления содержит недопустимое имя файла".to_owned());
        }
        let destination = staging.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&destination)
                .map_err(|error| format!("не удалось распаковать обновление: {error}"))?;
            continue;
        }
        let declared = entry.size();
        if unpacked.saturating_add(declared) > MAX_UPDATE_UNPACKED_BYTES {
            return Err("архив обновления слишком большой после распаковки".to_owned());
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("не удалось распаковать обновление: {error}"))?;
        }
        let mut output = File::create(&destination)
            .map_err(|error| format!("не удалось распаковать обновление: {error}"))?;
        let remaining = MAX_UPDATE_UNPACKED_BYTES - unpacked;
        let copied = std::io::copy(
            &mut (&mut entry).take(remaining.saturating_add(1)),
            &mut output,
        )
        .map_err(|error| format!("не удалось распаковать обновление: {error}"))?;
        if copied > remaining {
            return Err("архив обновления слишком большой после распаковки".to_owned());
        }
        unpacked += copied;
    }
    Ok(())
}

fn copy_update_tree(source: &Path, destination: &Path, skip_data: bool) -> Result<(), String> {
    fs::create_dir_all(destination).map_err(|error| {
        format!(
            "не удалось создать папку {}: {error}",
            destination.display()
        )
    })?;
    let entries = fs::read_dir(source)
        .map_err(|error| format!("не удалось прочитать папку {}: {error}", source.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("не удалось прочитать обновление: {error}"))?;
        let name = entry.file_name();
        if skip_data && name.to_string_lossy().eq_ignore_ascii_case("data") {
            continue;
        }
        let from = entry.path();
        let to = destination.join(&name);
        let file_type = entry
            .file_type()
            .map_err(|error| format!("не удалось прочитать {}: {error}", from.display()))?;
        if file_type.is_dir() {
            copy_update_tree(&from, &to, false)?;
        } else if file_type.is_file() {
            fs::copy(&from, &to)
                .map_err(|error| format!("не удалось заменить {}: {error}", to.display()))?;
        }
    }
    Ok(())
}

fn show_error(message: &str) {
    let text = wide_str(message);
    let caption = wide_str("TinyDictate");
    // SAFETY: both pointers reference valid null-terminated UTF-16 buffers
    // that outlive the call.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
            None,
            windows::core::PCWSTR(text.as_ptr()),
            windows::core::PCWSTR(caption.as_ptr()),
            windows::Win32::UI::WindowsAndMessaging::MB_OK
                | windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("update-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    #[test]
    fn compares_versions_by_number() {
        assert_eq!(parse_version("v0.4.0"), Some((0, 4, 0)));
        assert_eq!(parse_version("0.10.0"), Some((0, 10, 0)));
        assert_eq!(parse_version("1.0.0-beta.1"), Some((1, 0, 0)));
        assert!(parse_version("latest").is_none());
        assert!(parse_version("1.2.3.4").is_none());
        assert!((0, 10, 0) > (0, 9, 9));
        assert_eq!(version_from_tag("v0.5.0").as_deref(), Some("0.5.0"));
        assert!(version_from_tag("nightly").is_none());
    }

    #[test]
    fn checks_background_updates_every_three_hours() {
        assert_eq!(PERIODIC_CHECK_INTERVAL, Duration::from_secs(10_800));
        assert_eq!(AUTO_CHECK_INTERVAL, Duration::from_secs(600));
    }

    #[test]
    fn picks_the_asset_for_the_running_distribution() {
        let release: Release = serde_json::from_str(
            r#"{
                "tag_name": "v0.9.0",
                "assets": [
                    {"name": "TinyDictate_0.9.0_x64-setup.exe", "url": "https://api.github.com/a", "size": 10, "digest": "sha256:abc"},
                    {"name": "TinyDictate_0.9.0_portable_x64.zip", "url": "https://api.github.com/b", "size": 20, "digest": null}
                ]
            }"#,
        )
        .expect("release JSON parses");
        let version = version_from_tag(&release.tag_name).expect("version parses");
        let installed = find_asset(&release, &version, false).expect("installer asset");
        assert_eq!(installed.name, "TinyDictate_0.9.0_x64-setup.exe");
        assert_eq!(installed.digest.as_deref(), Some("sha256:abc"));
        let portable = find_asset(&release, &version, true).expect("portable asset");
        assert_eq!(portable.name, "TinyDictate_0.9.0_portable_x64.zip");
        assert!(find_asset(&release, "1.0.0", false).is_none());
    }

    #[test]
    fn formats_the_sha256_digest_as_lowercase_hex() {
        let digest = Sha256::digest(b"abc");
        assert_eq!(
            hex_digest(&digest),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn requires_a_full_sha256_digest() {
        let valid = "a".repeat(64);
        assert_eq!(
            sha256_hex(Some(&format!("sha256:{valid}"))),
            Some(valid.as_str())
        );
        assert!(sha256_hex(None).is_none());
        assert!(sha256_hex(Some("sha256:abc")).is_none());
        assert!(sha256_hex(Some(&format!("sha256:{}", "g".repeat(64)))).is_none());
        assert!(sha256_hex(Some(&format!("md5:{valid}"))).is_none());
    }

    #[test]
    fn copies_update_files_but_keeps_user_data() {
        let dir = temp_dir("copy");
        let source = dir.join("stage");
        let destination = dir.join("app");
        fs::create_dir_all(source.join("models")).expect("create source");
        fs::write(source.join("tiny-dictate.exe"), b"new exe").expect("write exe");
        fs::write(source.join("models/model.bin"), b"new model").expect("write model");
        fs::create_dir_all(source.join("data")).expect("create source data");
        fs::write(source.join("data/settings.json"), b"new settings").expect("write new data");
        fs::create_dir_all(destination.join("data")).expect("create destination");
        fs::write(destination.join("data/settings.json"), b"user settings")
            .expect("write user data");
        fs::write(destination.join("tiny-dictate.exe"), b"old exe").expect("write old exe");

        copy_update_tree(&source, &destination, true).expect("copy succeeds");

        assert_eq!(
            fs::read(destination.join("tiny-dictate.exe")).expect("read exe"),
            b"new exe"
        );
        assert_eq!(
            fs::read(destination.join("models/model.bin")).expect("read model"),
            b"new model"
        );
        assert_eq!(
            fs::read(destination.join("data/settings.json")).expect("read settings"),
            b"user settings"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keeps_user_data_when_archive_uses_uppercase_data() {
        let dir = temp_dir("copy-data-case");
        let source = dir.join("stage");
        let destination = dir.join("app");
        fs::create_dir_all(source.join("DATA")).expect("create source data");
        fs::write(source.join("DATA/settings.json"), b"new settings").expect("write new data");
        fs::write(source.join("tiny-dictate.exe"), b"new exe").expect("write exe");
        fs::create_dir_all(destination.join("data")).expect("create destination data");
        fs::write(destination.join("data/settings.json"), b"user settings")
            .expect("write user data");

        copy_update_tree(&source, &destination, true).expect("copy succeeds");

        assert_eq!(
            fs::read(destination.join("data/settings.json")).expect("read settings"),
            b"user settings"
        );
        assert_eq!(
            fs::read(destination.join("DATA/settings.json")).expect("read settings via alias"),
            b"user settings"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_a_portable_archive() {
        let dir = temp_dir("extract");
        let archive_path = dir.join("update.zip");
        {
            let file = File::create(&archive_path).expect("create archive");
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer
                .start_file("TinyDictate/tiny-dictate.exe", options)
                .expect("start exe entry");
            writer.write_all(b"exe bytes").expect("write exe entry");
            writer
                .start_file("TinyDictate/portable.txt", options)
                .expect("start marker entry");
            writer.write_all(b"portable").expect("write marker entry");
            writer.finish().expect("finish archive");
        }
        let staging = dir.join("stage");
        extract_archive(&archive_path, &staging).expect("archive extracts");
        assert_eq!(
            fs::read(staging.join("TinyDictate/tiny-dictate.exe")).expect("read extracted exe"),
            b"exe bytes"
        );
        assert!(staging.join("TinyDictate/portable.txt").is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
