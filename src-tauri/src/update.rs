//! GitHub Releases based update checks, downloads and installation.
//!
//! The repository is private, so requests may carry a fine-grained GitHub
//! token. The token is stored next to the settings, encrypted with Windows
//! DPAPI for the current user, and is only ever sent to GitHub.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{BufReader, ErrorKind, Read, Write};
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
const REPOSITORY_URL: &str = "https://api.github.com/repos/moe0men/tiny-dictate";
const TOKEN_FILE: &str = "github_token.dat";
const TOKEN_TMP_FILE: &str = "github_token.tmp";
const HELPER_FLAG: &str = "--apply-portable-update";
const AUTO_CHECK_INTERVAL: Duration = Duration::from_secs(10 * 60);
const MAX_TOKEN_LEN: usize = 512;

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
    NeedsToken,
    Error,
}

#[derive(Clone, Debug, Serialize)]
pub struct UpdateState {
    pub phase: UpdatePhase,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub progress: Option<u8>,
    pub message: Option<String>,
    pub has_token: bool,
    pub portable: bool,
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
    NeedsToken(String),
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
pub fn initial_state(config_dir: &Path) -> UpdateState {
    UpdateState {
        phase: UpdatePhase::Idle,
        current_version: CURRENT_VERSION.to_owned(),
        latest_version: None,
        progress: None,
        message: None,
        has_token: has_token(config_dir),
        portable: detect_portable(),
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
    {
        let last = lock(&LAST_CHECK);
        if let Some(at) = *last
            && at.elapsed() < AUTO_CHECK_INTERVAL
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
    request_check(shared);
}

/// Starts an update check in a background thread. Repeated requests while an
/// operation is in progress are ignored.
pub fn request_check(shared: &Arc<AppShared>) {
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
            check_worker(&shared_for_thread);
        });
    if let Err(error) = result {
        update_state(shared, |state| {
            state.phase = UpdatePhase::Error;
            state.latest_version = None;
            state.message = Some(format!("не удалось запустить проверку обновлений: {error}"));
        });
    }
}

fn check_worker(shared: &Arc<AppShared>) {
    let token = match load_token(&shared.config_dir) {
        Ok(token) => token,
        Err(error) => {
            update_state(shared, |state| {
                state.phase = UpdatePhase::Error;
                state.latest_version = None;
                state.progress = None;
                state.message = Some(error);
                state.has_token = has_token(&shared.config_dir);
            });
            mark_checked();
            return;
        }
    };

    let portable = detect_portable();
    match fetch_latest_release(token.as_deref()) {
        Ok(release) => apply_release(shared, &release, portable),
        Err(CheckError::NeedsToken(message)) => {
            update_state(shared, |state| {
                state.phase = UpdatePhase::NeedsToken;
                state.latest_version = None;
                state.progress = None;
                state.message = Some(message);
                state.has_token = token.is_some();
                state.portable = portable;
            });
        }
        Err(CheckError::Failed(message)) => {
            update_state(shared, |state| {
                state.phase = UpdatePhase::Error;
                state.latest_version = None;
                state.progress = None;
                state.message = Some(message);
                state.has_token = token.is_some();
                state.portable = portable;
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
            state.has_token = has_token(&shared.config_dir);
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

    *lock(&shared.pending_update) = Some(PendingUpdate {
        version: version.clone(),
        name: asset.name.clone(),
        url: asset.url.clone(),
        size: asset.size,
        digest: asset.digest.clone(),
        portable,
    });
    update_state(shared, |state| {
        state.phase = UpdatePhase::Available;
        state.latest_version = Some(version);
        state.progress = None;
        state.message = None;
        state.has_token = has_token(&shared.config_dir);
        state.portable = portable;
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
        .user_agent(USER_AGENT)
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build())
}

fn fetch_latest_release(token: Option<&str>) -> Result<Release, CheckError> {
    let agent = api_agent().map_err(CheckError::Failed)?;
    let mut request = agent
        .get(LATEST_RELEASE_URL)
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28");
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }

    match request.call() {
        Ok(response) => {
            let body = response.into_string().map_err(|error| {
                CheckError::Failed(format!("не удалось прочитать ответ GitHub: {error}"))
            })?;
            serde_json::from_str::<Release>(&body)
                .map_err(|error| CheckError::Failed(format!("некорректный ответ GitHub: {error}")))
        }
        Err(ureq::Error::Status(404, _)) if token.is_none() => {
            Err(private_repository_or_no_release(&agent))
        }
        Err(ureq::Error::Status(404, _)) => Err(CheckError::Failed(
            "релиз не найден или у токена нет доступа к репозиторию".to_owned(),
        )),
        Err(ureq::Error::Status(401, _)) => Err(CheckError::NeedsToken(
            "токен GitHub не принят. Проверьте его и срок действия".to_owned(),
        )),
        Err(ureq::Error::Status(code, response)) if code == 403 || code == 429 => {
            let limited = response
                .header("X-RateLimit-Remaining")
                .is_some_and(|value| value.trim() == "0");
            Err(CheckError::Failed(if limited {
                "GitHub временно ограничил число проверок. Попробуйте позже или укажите токен"
                    .to_owned()
            } else {
                "GitHub запретил доступ. Проверьте права токена: нужно Contents — Read-only"
                    .to_owned()
            }))
        }
        Err(ureq::Error::Status(code, _)) => {
            Err(CheckError::Failed(format!("GitHub ответил ошибкой {code}")))
        }
        Err(ureq::Error::Transport(error)) => Err(CheckError::Failed(format!(
            "не удалось связаться с GitHub: {error}"
        ))),
    }
}

/// GitHub answers 404 both for private repositories and for repositories
/// without releases. A second, anonymous request tells these cases apart.
fn private_repository_or_no_release(agent: &ureq::Agent) -> CheckError {
    match agent.get(REPOSITORY_URL).call() {
        Ok(_) => CheckError::Failed("в репозитории пока нет опубликованных релизов".to_owned()),
        Err(ureq::Error::Status(404, _)) => CheckError::NeedsToken(
            "репозиторий приватный. Укажите токен GitHub, чтобы проверять обновления".to_owned(),
        ),
        Err(_) => CheckError::NeedsToken(
            "не удалось получить список релизов. Если репозиторий приватный, укажите токен GitHub"
                .to_owned(),
        ),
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
        .user_agent(USER_AGENT)
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .build();
    let mut request = agent
        .get(&pending.url)
        .set("Accept", "application/octet-stream");
    if let Some(token) = load_token(&shared.config_dir)? {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    let response = request.call().map_err(|error| match error {
        ureq::Error::Status(404, _) => "файл обновления не найден в релизе GitHub".to_owned(),
        ureq::Error::Status(401, _) | ureq::Error::Status(403, _) => {
            "GitHub не разрешил скачать обновление. Проверьте токен и его права".to_owned()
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
    if let Some(digest) = pending.digest.as_deref() {
        let expected = digest.strip_prefix("sha256:").unwrap_or(digest);
        let actual = hex_digest(&hasher.finalize());
        if !expected.eq_ignore_ascii_case(&actual) {
            let _ = fs::remove_file(&partial);
            return Err("контрольная сумма обновления не совпала. Загрузка отменена".to_owned());
        }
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
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("не удалось распаковать обновление: {error}"))?;
        let Some(relative) = entry.enclosed_name() else {
            return Err("архив обновления содержит недопустимый путь".to_owned());
        };
        let destination = staging.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&destination)
                .map_err(|error| format!("не удалось распаковать обновление: {error}"))?;
            continue;
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("не удалось распаковать обновление: {error}"))?;
        }
        let mut output = File::create(&destination)
            .map_err(|error| format!("не удалось распаковать обновление: {error}"))?;
        std::io::copy(&mut entry, &mut output)
            .map_err(|error| format!("не удалось распаковать обновление: {error}"))?;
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
        if skip_data && name.to_string_lossy() == "data" {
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

fn token_path(config_dir: &Path) -> PathBuf {
    config_dir.join(TOKEN_FILE)
}

/// Whether a GitHub token is stored locally.
#[must_use]
pub fn has_token(config_dir: &Path) -> bool {
    token_path(config_dir).is_file()
}

/// Saves a GitHub token encrypted for the current Windows user.
///
/// # Errors
///
/// Returns a message when the token is malformed or cannot be stored.
pub fn save_token(config_dir: &Path, token: &str) -> Result<(), String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("Введите токен GitHub".to_owned());
    }
    if token.len() > MAX_TOKEN_LEN || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err("Токен GitHub содержит недопустимые символы".to_owned());
    }
    let encrypted = protect(token.as_bytes())?;
    fs::create_dir_all(config_dir)
        .map_err(|error| format!("не удалось создать папку настроек: {error}"))?;
    let temporary = config_dir.join(TOKEN_TMP_FILE);
    fs::write(&temporary, encrypted)
        .map_err(|error| format!("не удалось сохранить токен GitHub: {error}"))?;
    fs::rename(&temporary, token_path(config_dir))
        .map_err(|error| format!("не удалось заменить токен GitHub: {error}"))
}

/// Removes the stored GitHub token, if any.
///
/// # Errors
///
/// Returns a message when the file exists but cannot be removed.
pub fn clear_token(config_dir: &Path) -> Result<(), String> {
    match fs::remove_file(token_path(config_dir)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("не удалось удалить токен GitHub: {error}")),
    }
}

fn load_token(config_dir: &Path) -> Result<Option<String>, String> {
    let encrypted = match fs::read(token_path(config_dir)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("не удалось прочитать токен GitHub: {error}")),
    };
    let plain = unprotect(&encrypted)
        .map_err(|error| format!("не удалось расшифровать сохранённый токен GitHub: {error}"))?;
    String::from_utf8(plain)
        .map(Some)
        .map_err(|_| "сохранённый токен GitHub повреждён".to_owned())
}

/// Resets the update state after the token was changed. The next check can
/// run immediately, including the automatic check on the next menu opening.
pub fn token_changed(shared: &AppShared) {
    *lock(&shared.pending_update) = None;
    *lock(&LAST_CHECK) = None;
    update_state(shared, |state| {
        state.phase = UpdatePhase::Idle;
        state.latest_version = None;
        state.progress = None;
        state.message = None;
        state.has_token = has_token(&shared.config_dir);
        state.portable = detect_portable();
    });
}

fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
    crypt(plain, true)
}

fn unprotect(encrypted: &[u8]) -> Result<Vec<u8>, String> {
    crypt(encrypted, false)
}

fn crypt(input: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    if input.is_empty() {
        return Err("пустые данные".to_owned());
    }
    let data_in = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input.len()).map_err(|_| "слишком длинные данные".to_owned())?,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut data_out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `data_in` points to `input` for the duration of the call;
    // `data_out` is a valid writable blob that the OS fills with a LocalAlloc
    // buffer, which is released with `LocalFree` below.
    let result = unsafe {
        if encrypt {
            CryptProtectData(
                &data_in,
                windows::core::PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut data_out,
            )
        } else {
            CryptUnprotectData(
                &data_in,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut data_out,
            )
        }
    };
    result.map_err(|error| error.to_string())?;
    let bytes = if data_out.pbData.is_null() || data_out.cbData == 0 {
        Vec::new()
    } else {
        // SAFETY: the OS returned a buffer of `cbData` readable bytes.
        unsafe { std::slice::from_raw_parts(data_out.pbData, data_out.cbData as usize) }.to_vec()
    };
    // SAFETY: `data_out.pbData` was allocated by the OS for this call and is
    // freed exactly once. `LocalFree` accepts null handles.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(data_out.pbData.cast::<c_void>())));
    }
    Ok(bytes)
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
    fn token_survives_a_dpapi_round_trip() {
        let dir = temp_dir("token");
        assert!(!has_token(&dir));
        save_token(&dir, "  github_pat_test_value  ").expect("token is saved");
        assert!(has_token(&dir));
        let stored = fs::read(dir.join(TOKEN_FILE)).expect("token file exists");
        assert_ne!(stored, b"github_pat_test_value");
        assert_eq!(
            load_token(&dir).expect("token is readable").as_deref(),
            Some("github_pat_test_value")
        );
        clear_token(&dir).expect("token is removed");
        assert!(!has_token(&dir));
        assert!(save_token(&dir, "with space").is_err());
        let _ = fs::remove_dir_all(&dir);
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

    #[test]
    #[ignore = "uses the network and a real GitHub token from TINYDICTATE_TEST_TOKEN"]
    fn live_github_release_and_asset_are_reachable() {
        let token = std::env::var("TINYDICTATE_TEST_TOKEN").expect("test token");
        let release = fetch_latest_release(Some(&token)).expect("latest release is readable");
        println!("latest release: {}", release.tag_name);
        let asset = release.assets.first().expect("release has assets");
        let agent = ureq::AgentBuilder::new()
            .tls_connector(tls_connector().expect("TLS connector"))
            .user_agent(USER_AGENT)
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(60))
            .build();
        let response = agent
            .get(&asset.url)
            .set("Accept", "application/octet-stream")
            .set("Authorization", &format!("Bearer {token}"))
            .call()
            .expect("asset download starts");
        let mut reader = response.into_reader();
        let mut buffer = [0_u8; 4096];
        let read = reader.read(&mut buffer).expect("asset bytes are readable");
        assert!(read > 0);
        println!("downloaded first {read} bytes of {}", asset.name);
    }
}
