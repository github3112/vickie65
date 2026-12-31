use anyhow::{anyhow, bail, Context, Result};
use grammers_client::{media::Uploaded, message::InputMessage, Client, SignInError};
use grammers_mtsender::SenderPool;
use grammers_session::storages::SqliteSession;
use std::{
    env,
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf};

const DEFAULT_THUMBNAIL: &str =
    "https://raw.githubusercontent.com/aN4ksaL4y/uploader/refs/heads/main/thumbnail.jpg";
const MAX_UPLOAD_PART_SIZE: u64 = 1_900_000_000;

struct ApiConfig {
    api_id: i32,
    api_hash: String,
    bot_token: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AuthMode {
    User,
    Bot,
}

struct SourceSnapshot {
    size: usize,
    modified: std::time::SystemTime,
}

struct SessionLease {
    path: PathBuf,
    _lock: File,
}

fn parse_api_id(value: &str) -> Result<i32> {
    let api_id: i32 = value.trim().parse().context("API_ID must be an integer")?;
    if api_id <= 0 {
        bail!("API_ID must be greater than zero");
    }
    Ok(api_id)
}

fn api_config() -> Result<ApiConfig> {
    let api_id = parse_api_id(&env::var("API_ID").context("API_ID is required")?)?;

    let api_hash = env::var("API_HASH")
        .context("API_HASH is required")?
        .trim()
        .to_owned();
    if api_hash.is_empty() {
        bail!("API_HASH cannot be blank");
    }

    let bot_token = env::var("BOT_TOKEN").ok();
    let bot_token = parse_bot_token(bot_token.as_deref())?;

    Ok(ApiConfig {
        api_id,
        api_hash,
        bot_token,
    })
}

fn parse_bot_token(value: Option<&str>) -> Result<Option<String>> {
    match value.map(str::trim).filter(|token| !token.is_empty()) {
        Some(token) if !token.contains(char::is_whitespace) => Ok(Some(token.to_owned())),
        Some(_) => bail!("BOT_TOKEN cannot contain whitespace"),
        None => Ok(None),
    }
}

fn configured_auth_mode(bot_token: Option<&str>) -> AuthMode {
    if bot_token.is_some() {
        AuthMode::Bot
    } else {
        AuthMode::User
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    let args = env::args().skip(1).collect::<Vec<_>>();

    match args.first().map(String::as_str) {
        Some("session") | Some("create-session") => create_session_cli(&args).await,
        Some("--help") | Some("-h") => {
            print_usage();
            Ok(())
        }
        _ => upload_cli(&args).await,
    }
}

fn print_usage() {
    println!("Usage:");
    println!("  telegram-file-uploader <file> [caption] [thumbnail-url]");
    println!("  telegram-file-uploader session create <session-name>");
}

async fn upload_cli(args: &[String]) -> Result<()> {
    if args.is_empty() {
        bail!("usage: telegram-file-uploader <file> [caption] [thumbnail-url]");
    }
    let path = PathBuf::from(&args[0]);
    let caption = args.get(1).cloned().unwrap_or_else(|| safe_title(&path));
    let thumbnail_url = args
        .get(2)
        .cloned()
        .unwrap_or_else(|| DEFAULT_THUMBNAIL.to_owned());
    if args.len() > 3 {
        bail!("too many arguments; expected file, optional caption, optional thumbnail URL");
    }
    upload_file(&path, &caption, &thumbnail_url).await
}

async fn create_session_cli(args: &[String]) -> Result<()> {
    let name = match args.first().map(String::as_str) {
        Some("session") => {
            if args.get(1).map(String::as_str) != Some("create") {
                bail!("usage: telegram-file-uploader session create <session-name>");
            }
            args.get(2)
                .context("usage: telegram-file-uploader session create <session-name>")?
        }
        Some("create-session") => args
            .get(1)
            .context("usage: telegram-file-uploader create-session <session-name>")?,
        _ => unreachable!(),
    };
    if args.len() > (if args[0] == "session" { 3 } else { 2 }) {
        bail!("too many arguments for session creation");
    }

    create_session(name).await
}

fn validate_source(path: &Path) -> Result<SourceSnapshot> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("reading source file metadata for {}", path.display()))?;
    if !metadata.is_file() {
        bail!("source {} is not a regular file", path.display());
    }
    if metadata.len() == 0 {
        bail!("cannot upload an empty file: {}", path.display());
    }
    let file = std::fs::File::open(path)
        .with_context(|| format!("source file is not readable: {}", path.display()))?;
    drop(file);
    let size = usize::try_from(metadata.len()).context("file is too large for this platform")?;
    let modified = metadata
        .modified()
        .with_context(|| format!("reading source modification time for {}", path.display()))?;
    Ok(SourceSnapshot { size, modified })
}

fn verify_source_unchanged(path: &Path, snapshot: &SourceSnapshot) -> Result<()> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("checking source file after upload: {}", path.display()))?;
    let size = usize::try_from(metadata.len())
        .context("changed source file is too large for this platform")?;
    let modified = metadata
        .modified()
        .with_context(|| format!("checking source modification time: {}", path.display()))?;
    if size != snapshot.size {
        bail!(
            "source file changed during upload: size was {} bytes, now {} bytes",
            snapshot.size,
            size
        );
    }
    if modified != snapshot.modified {
        bail!("source file changed during upload: modification time changed");
    }
    Ok(())
}

fn clamped_progress(bytes: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        ((bytes as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
    }
}

fn needs_splitting(file_size: u64) -> bool {
    file_size > MAX_UPLOAD_PART_SIZE
}

async fn upload(path: &Path, caption: &str, thumbnail_url: &str) -> Result<()> {
    upload_with_source_deletion(path, caption, thumbnail_url, delete_source_enabled()).await
}

async fn upload_file(path: &Path, caption: &str, thumbnail_url: &str) -> Result<()> {
    let source = validate_source(path)?;
    path.file_name()
        .and_then(|name| name.to_str())
        .context("file path must have a UTF-8 filename")?;

    if !needs_splitting(source.size as u64) {
        return upload(path, caption, thumbnail_url).await;
    }

    let parts = split_file(path, MAX_UPLOAD_PART_SIZE).await?;
    println!(
        "File exceeds 1900 MB; uploading {} parts sequentially. Original and generated parts will be retained.",
        parts.len()
    );
    for (index, part) in parts.iter().enumerate() {
        println!(
            "Uploading part {}/{}: {}",
            index + 1,
            parts.len(),
            part.display()
        );
        upload_with_source_deletion(part, caption, thumbnail_url, false)
            .await
            .with_context(|| format!("uploading part {}", part.display()))?;
    }
    Ok(())
}

async fn split_file(path: &Path, max_part_size: u64) -> Result<Vec<PathBuf>> {
    if max_part_size == 0 {
        bail!("maximum part size must be greater than zero");
    }
    let source = validate_source(path)?;
    let original_name = path
        .file_name()
        .context("source path must have a filename")?;
    if original_name.to_str().is_none() {
        bail!("file path must have a UTF-8 filename");
    }
    let source_size = source.size as u64;
    let part_count = (source_size - 1) / max_part_size + 1;
    let part_count = usize::try_from(part_count)
        .context("file requires too many upload parts for this platform")?;
    let mut part_paths = Vec::with_capacity(part_count);
    let mut source_file = tokio::fs::File::open(path)
        .await
        .with_context(|| format!("opening source file for splitting: {}", path.display()))?;
    let mut remaining = source_size;

    let split_result: Result<()> = async {
        for index in 0..part_count {
            let suffix = part_suffix(index);
            let mut part_name = path.as_os_str().to_os_string();
            part_name.push(format!(".part.{suffix}"));
            let part_path = PathBuf::from(part_name);
            let mut part_file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&part_path)
                .await
                .with_context(|| format!("creating upload part {}", part_path.display()))?;
            part_paths.push(part_path.clone());

            let part_size = remaining.min(max_part_size);
            let mut bytes_remaining = part_size;
            let mut buffer = vec![0_u8; 64 * 1024];
            while bytes_remaining > 0 {
                let read_size = usize::try_from(bytes_remaining.min(buffer.len() as u64))
                    .context("upload part size exceeds platform limits")?;
                let bytes_read = source_file
                    .read(&mut buffer[..read_size])
                    .await
                    .with_context(|| format!("reading source file {}", path.display()))?;
                if bytes_read == 0 {
                    bail!("source file became shorter while it was being split");
                }
                part_file
                    .write_all(&buffer[..bytes_read])
                    .await
                    .with_context(|| format!("writing upload part {}", part_path.display()))?;
                bytes_remaining -= bytes_read as u64;
            }
            part_file
                .flush()
                .await
                .with_context(|| format!("flushing upload part {}", part_path.display()))?;
            remaining -= part_size;
        }
        verify_source_unchanged(path, &source)?;
        Ok(())
    }
    .await;

    if let Err(error) = split_result {
        for part_path in &part_paths {
            if let Err(cleanup_error) = tokio::fs::remove_file(part_path).await {
                if cleanup_error.kind() != io::ErrorKind::NotFound {
                    eprintln!(
                        "Warning: could not remove incomplete upload part {}: {cleanup_error}",
                        part_path.display()
                    );
                }
            }
        }
        return Err(error);
    }

    Ok(part_paths)
}

fn part_suffix(index: usize) -> String {
    let mut index = index as u128;
    let mut width = 2_u32;
    let mut capacity = 26_u128.pow(width);
    while index >= capacity {
        index -= capacity;
        width += 1;
        capacity = 26_u128.pow(width);
    }

    let mut suffix = vec![b'a'; width as usize];
    for character in suffix.iter_mut().rev() {
        *character += (index % 26) as u8;
        index /= 26;
    }
    String::from_utf8(suffix).expect("lowercase ASCII suffix is valid UTF-8")
}

async fn upload_with_source_deletion(
    path: &Path,
    caption: &str,
    thumbnail_url: &str,
    delete_source: bool,
) -> Result<()> {
    let source = validate_source(path)?;
    let config = api_config()?;
    let peer_name = env::var("ADMIN_USER")
        .unwrap_or_else(|_| "u_p_l_o_a_d_e_r".to_owned())
        .trim()
        .trim_start_matches('@')
        .to_owned();
    if peer_name.is_empty() {
        bail!("ADMIN_USER cannot be blank");
    }
    let (session_lease, session) = select_session(config.bot_token.is_some()).await?;
    let session_path = &session_lease.path;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("file path must have a UTF-8 filename")?
        .to_owned();
    let file_size_usize = source.size;

    let SenderPool { runner, handle, .. } = SenderPool::new(Arc::clone(&session), config.api_id);
    let client = Client::new(handle);
    let runner_task = tokio::spawn(runner.run());

    let result = async {
        ensure_authorized(&client, &config).await?;
        println!("Authenticated session: {}", session_path.display());

        let resolved = client
            .resolve_username(peer_name.trim_start_matches('@'))
            .await?
            .ok_or_else(|| anyhow!("Telegram peer @{peer_name} was not found"))?;
        let peer = resolved
            .to_ref()
            .await
            .map_err(|error| anyhow!("converting peer reference: {error}"))?
            .ok_or_else(|| anyhow!("could not resolve Telegram peer @{peer_name}"))?;
        let status = match client.send_message(peer, "Uploading started").await {
            Ok(status) => Some(status),
            Err(error) => {
                eprintln!("Warning: could not create upload status message; continuing: {error}");
                None
            }
        };

        let upload_result: Result<bool> = async {
            let file = tokio::fs::File::open(path)
                .await
                .with_context(|| format!("opening source file {}", path.display()))?;
            let bytes_read = Arc::new(AtomicUsize::new(0));
            let mut reader = ProgressReader {
                inner: file,
                bytes_read: Arc::clone(&bytes_read),
            };

            let progress_task = if let Some(progress_status) = status.clone() {
                let bytes_read = Arc::clone(&bytes_read);
                let edit_warning_shown = Arc::new(AtomicBool::new(false));
                let edit_warning_shown_task = Arc::clone(&edit_warning_shown);
                Some(tokio::spawn(async move {
                    let mut last_report = Instant::now();
                    loop {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        let sent = bytes_read.load(Ordering::Relaxed);
                        if sent >= file_size_usize {
                            break;
                        }
                        if last_report.elapsed() >= Duration::from_secs(2) {
                            last_report = Instant::now();
                            let percent = clamped_progress(sent, file_size_usize);
                            println!("\tReading for upload: {:.2}%", percent);
                            if let Err(error) = progress_status
                                .edit(format!("Reading for upload: {:.2}%", percent))
                                .await
                            {
                                if !edit_warning_shown_task.swap(true, Ordering::Relaxed) {
                                    eprintln!("Warning: could not update upload status message: {error}");
                                }
                            }
                        }
                    }
                }))
            } else {
                None
            };

            let uploaded = client
                .upload_stream(&mut reader, file_size_usize, file_name)
                .await
                .context("MTProto file upload failed");

            if let Some(task) = progress_task {
                task.abort();
                let _ = task.await;
            }

            let uploaded: Uploaded = uploaded?;
            verify_source_unchanged(path, &source)?;

            if !thumbnail_url.trim().is_empty() {
                eprintln!("Note: thumbnail URL is retained for compatibility but grammers' document builder does not attach thumbnails.");
            }
            let message = InputMessage::new().text(caption.to_owned()).document(uploaded);
            client
                .send_message(peer, message)
                .await
                .context("sending uploaded document")?;
            println!("Upload and send complete.");
            Ok(true)
        }
        .await;

        if let Some(status) = status {
            if let Err(error) = client.delete_messages(peer, &[status.id()]).await {
                eprintln!("Warning: could not remove upload status message: {error}");
            }
        }

        let sent_successfully = upload_result
            .with_context(|| format!("upload workflow failed for {}", path.display()))?;

        if sent_successfully && delete_source {
            tokio::fs::remove_file(path)
                .await
                .with_context(|| format!("removing uploaded source file {}", path.display()))?;
            println!("Source file deleted.");
        } else {
            println!("Source file retained.");
        }

        Ok::<(), anyhow::Error>(())
    }
    .await;

    runner_task.abort();
    let _ = runner_task.await;
    result
}

async fn create_session(name: &str) -> Result<()> {
    let session_path = session_path_for_name(name)?;

    let _session_lease = match try_lock_session(&session_path)? {
        Some(lock) => SessionLease {
            path: session_path.clone(),
            _lock: lock,
        },
        None => bail!("session '{}' is currently in use", session_path.display()),
    };

    let reservation = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&session_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            println!(
                "Session file '{}' already exists. No new session created.",
                session_path.display()
            );
            return Ok(());
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!("atomically reserving session {}", session_path.display())
            });
        }
    };
    drop(reservation);

    let config = match api_config() {
        Ok(config) => config,
        Err(error) => {
            cleanup_owned_session(&session_path);
            return Err(error);
        }
    };

    let session = match SqliteSession::open(&session_path).await {
        Ok(session) => Arc::new(session),
        Err(error) => {
            cleanup_owned_session(&session_path);
            return Err(error)
                .with_context(|| format!("creating session {}", session_path.display()));
        }
    };
    let SenderPool { runner, handle, .. } = SenderPool::new(Arc::clone(&session), config.api_id);
    let client = Client::new(handle);
    let runner_task = tokio::spawn(runner.run());

    let result = async {
        ensure_authorized(&client, &config).await?;
        println!("Session '{}' created successfully.", session_path.display());
        Ok::<(), anyhow::Error>(())
    }
    .await;

    runner_task.abort();
    let _ = runner_task.await;
    drop(client);
    drop(session);

    if result.is_err() {
        cleanup_owned_session(&session_path);
    }
    result
}

fn cleanup_owned_session(session_path: &Path) {
    for path in [
        session_path.to_path_buf(),
        PathBuf::from(format!("{}-wal", session_path.display())),
        PathBuf::from(format!("{}-shm", session_path.display())),
    ] {
        if let Err(error) = std::fs::remove_file(&path) {
            if error.kind() != io::ErrorKind::NotFound {
                eprintln!(
                    "Warning: could not remove incomplete session data {}: {error}",
                    path.display()
                );
            }
        }
    }
}

async fn authorize(client: &Client, api_hash: &str) -> Result<()> {
    let phone = match env::var("PHONE_NUMBER") {
        Ok(phone) => {
            let phone = phone.trim();
            if phone.is_empty() {
                bail!("PHONE_NUMBER cannot be blank");
            }
            phone.to_owned()
        }
        Err(_) => prompt("Phone number (international format): ")?,
    };
    let token = client
        .request_login_code(&phone, api_hash)
        .await
        .context("requesting Telegram login code")?;
    let code = prompt("Telegram login code: ")?;
    match client.sign_in(&token, code.trim()).await {
        Ok(_) => Ok(()),
        Err(SignInError::PasswordRequired(password_token)) => {
            let password_prompt = if env::var("SHOW_2FA_HINT").ok().is_some_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            }) {
                let hint = password_token.hint().unwrap_or("not provided");
                format!("Two-step verification password (hint {hint}): ")
            } else {
                "Two-step verification password: ".to_owned()
            };
            let password = prompt(&password_prompt)?;
            client
                .check_password(password_token, password.trim())
                .await
                .context("Telegram two-step verification failed")?;
            Ok(())
        }
        Err(error) => Err(anyhow!("Telegram sign-in failed: {error}")),
    }
}

async fn ensure_authorized(client: &Client, config: &ApiConfig) -> Result<()> {
    let auth_mode = configured_auth_mode(config.bot_token.as_deref());
    if client
        .is_authorized()
        .await
        .context("checking Telegram authorization")?
    {
        let user = client
            .get_me()
            .await
            .context("reading authorized Telegram account")?;
        if user.is_bot() != (auth_mode == AuthMode::Bot) {
            bail!(
                "selected session account type does not match configured authentication; use a separate session for {} authentication",
                match auth_mode {
                    AuthMode::Bot => "bot-token",
                    AuthMode::User => "phone",
                }
            );
        }
        return Ok(());
    }

    match auth_mode {
        AuthMode::Bot => {
            let token = config
                .bot_token
                .as_deref()
                .context("BOT_TOKEN is required for bot authentication")?;
            client
                .bot_sign_in(token, &config.api_hash)
                .await
                .map_err(|_| {
                    anyhow!(
                        "Telegram bot authorization failed; verify BOT_TOKEN and API credentials"
                    )
                })?;
        }
        AuthMode::User => authorize(client, &config.api_hash).await?,
    }

    if !client
        .is_authorized()
        .await
        .context("verifying Telegram authorization")?
    {
        bail!("Telegram authorization did not persist; session is not authorized");
    }
    let user = client
        .get_me()
        .await
        .context("checking the authorized Telegram account type")?;
    if user.is_bot() != (auth_mode == AuthMode::Bot) {
        bail!("Telegram authorized an account whose type does not match the configured authentication mode");
    }
    Ok(())
}

struct ProgressReader {
    inner: tokio::fs::File,
    bytes_read: Arc<AtomicUsize>,
}

impl AsyncRead for ProgressReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) {
            let read = buf.filled().len() - before;
            self.bytes_read.fetch_add(read, Ordering::Relaxed);
        }
        result
    }
}

async fn select_session(bot_auth: bool) -> Result<(SessionLease, Arc<SqliteSession>)> {
    if let Ok(path) = env::var("SESSION_FILE") {
        let path = PathBuf::from(path);
        let lease = try_lock_session(&path)?
            .map(|lock| SessionLease { path, _lock: lock })
            .context("configured session is currently in use")?;
        let session = SqliteSession::open(&lease.path).await.with_context(|| {
            format!(
                "opening configured session {}; Telethon session databases are incompatible. Create a Rust session with `cargo run -- session create rust` and set SESSION_FILE=rust.session",
                lease.path.display()
            )
        })?;
        return Ok((lease, Arc::new(session)));
    }
    if bot_auth {
        let path = default_session_path(true);
        let lease = try_lock_session(&path)?
            .map(|lock| SessionLease { path, _lock: lock })
            .context("default bot session is currently in use")?;
        let session = SqliteSession::open(&lease.path)
            .await
            .with_context(|| format!("opening default bot session {}", lease.path.display()))?;
        return Ok((lease, Arc::new(session)));
    }
    let mut sessions = std::fs::read_dir(".")
        .context("listing session files in the current directory")?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .context("reading session file entries")?;
    sessions.retain(|path| path.extension().is_some_and(|ext| ext == "session") && path.is_file());
    sessions.sort();
    select_unoccupied_session(sessions).await
}

async fn select_unoccupied_session(
    sessions: Vec<PathBuf>,
) -> Result<(SessionLease, Arc<SqliteSession>)> {
    if sessions.is_empty() {
        let path = default_session_path(false);
        let lease = try_lock_session(&path)?
            .map(|lock| SessionLease { path, _lock: lock })
            .context("default session is currently in use")?;
        let session = SqliteSession::open(&lease.path)
            .await
            .with_context(|| format!("opening default Rust session {}", lease.path.display()))?;
        return Ok((lease, Arc::new(session)));
    }

    let mut any_unoccupied = false;
    for path in sessions {
        let Some(lock) = try_lock_session(&path)? else {
            continue;
        };
        any_unoccupied = true;
        match SqliteSession::open(&path).await {
            Ok(session) => {
                return Ok((SessionLease { path, _lock: lock }, Arc::new(session)));
            }
            Err(error) => {
                eprintln!(
                    "Warning: skipping incompatible session {}: {error}",
                    path.display()
                );
            }
        }
    }

    if !any_unoccupied {
        bail!("all available .session files are currently in use; set SESSION_FILE to select one explicitly");
    }

    let path = default_session_path(false);
    let lease = try_lock_session(&path)?
        .map(|lock| SessionLease { path, _lock: lock })
        .context("default Rust session is currently in use")?;
    let session = SqliteSession::open(&lease.path)
        .await
        .with_context(|| format!("opening default Rust session {}", lease.path.display()))?;
    Ok((lease, Arc::new(session)))
}

fn default_session_path(bot_auth: bool) -> PathBuf {
    PathBuf::from(if bot_auth {
        "telegram-bot.session"
    } else {
        "telegram.session"
    })
}

fn try_lock_session(session_path: &Path) -> Result<Option<File>> {
    let lock_path = session_lock_path(session_path);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("opening session lock {}", lock_path.display()))?;

    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("locking session {}", session_path.display()))
        }
    }
}

fn session_lock_path(session_path: &Path) -> PathBuf {
    let mut lock_path = session_path.as_os_str().to_os_string();
    lock_path.push(".lock");
    PathBuf::from(lock_path)
}

fn session_path_for_name(name: &str) -> Result<PathBuf> {
    let name = name.trim();
    if name.is_empty() {
        bail!("session name cannot be empty");
    }
    if name == "." || name == ".." {
        bail!("session name cannot be '.' or '..'");
    }
    if name.chars().any(|c| c.is_control()) {
        bail!("session name cannot contain control characters");
    }
    if name.contains('/') || name.contains('\\') {
        bail!("session name must be a single filename without path separators");
    }
    if name.contains(['<', '>', ':', '"', '|', '?', '*']) {
        bail!("session name contains a character that is invalid in a filename");
    }
    if name.ends_with(".session") {
        Ok(PathBuf::from(name))
    } else {
        Ok(PathBuf::from(format!("{}.session", name)))
    }
}

fn delete_source_enabled() -> bool {
    delete_source_enabled_from(env::var("DELETE_SOURCE").ok().as_deref())
}

fn delete_source_enabled_from(value: Option<&str>) -> bool {
    value
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

fn prompt(message: &str) -> Result<String> {
    print!("{message}");
    io::stdout().flush()?;
    let mut value = String::new();
    let bytes_read = io::stdin().read_line(&mut value)?;
    if bytes_read == 0 {
        bail!("input closed while waiting for a value");
    }
    if value.trim().is_empty() {
        bail!("input cannot be empty");
    }
    Ok(value.trim().to_owned())
}

fn safe_title(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("upload")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == ' ' {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_title_normalizes_separators() {
        assert_eq!(safe_title(Path::new("/tmp/My--Video.mp4")), "My Video mp4");
        assert_eq!(
            safe_title(Path::new("release 2027.tar.gz")),
            "release 2027 tar gz"
        );
    }

    #[test]
    fn session_name_adds_extension() {
        assert_eq!(
            session_path_for_name("rustly").unwrap(),
            PathBuf::from("rustly.session")
        );
        assert_eq!(
            session_path_for_name(" rustly ").unwrap(),
            PathBuf::from("rustly.session")
        );
    }

    #[test]
    fn session_name_rejects_paths_and_empty_names() {
        assert!(session_path_for_name("").is_err());
        assert!(session_path_for_name(".").is_err());
        assert!(session_path_for_name("..").is_err());
        assert!(session_path_for_name("../rustly").is_err());
        assert!(session_path_for_name("folder\\rustly").is_err());
        assert!(session_path_for_name("rust\nly").is_err());
        assert!(session_path_for_name("rust:ly").is_err());
    }

    #[test]
    fn existing_session_reservation_collides_atomically() {
        let path = std::env::temp_dir().join(format!(
            "telegram-uploader-test-{}.session",
            std::process::id()
        ));
        let first = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let second = OpenOptions::new().write(true).create_new(true).open(&path);
        assert_eq!(second.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        drop(first);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn selects_an_unoccupied_compatible_session_when_multiple_exist() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let first = std::env::temp_dir().join(format!("telegram-uploader-first-{unique}.session"));
        let second =
            std::env::temp_dir().join(format!("telegram-uploader-second-{unique}.session"));
        std::fs::write(&first, b"").unwrap();
        std::fs::write(&second, b"").unwrap();
        let busy_lock = try_lock_session(&first).unwrap().unwrap();

        let (lease, session) = select_unoccupied_session(vec![first.clone(), second.clone()])
            .await
            .unwrap();
        assert_eq!(lease.path, second);

        drop(session);
        drop(lease);
        drop(busy_lock);
        for path in [&first, &second] {
            std::fs::remove_file(path).unwrap();
            std::fs::remove_file(session_lock_path(path)).unwrap();
        }
    }

    #[test]
    fn source_deletion_policy_is_opt_in() {
        assert!(!delete_source_enabled_from(None));
        assert!(delete_source_enabled_from(Some("true")));
        assert!(delete_source_enabled_from(Some("1")));
        assert!(!delete_source_enabled_from(Some("false")));
        assert!(!delete_source_enabled_from(Some("0")));
    }

    #[test]
    fn source_validation_rejects_missing_and_directory_paths() {
        let missing = std::env::temp_dir().join(format!(
            "telegram-uploader-missing-{}.bin",
            std::process::id()
        ));
        assert!(validate_source(&missing).is_err());
        assert!(validate_source(&std::env::temp_dir()).is_err());
    }

    #[test]
    fn api_id_must_be_a_positive_integer() {
        assert_eq!(parse_api_id(" 12345 ").unwrap(), 12345);
        assert!(parse_api_id("0").is_err());
        assert!(parse_api_id("-1").is_err());
        assert!(parse_api_id("not-a-number").is_err());
    }

    #[test]
    fn bot_token_selects_bot_auth_without_leaking_or_accepting_whitespace() {
        assert_eq!(parse_bot_token(None).unwrap(), None);
        assert_eq!(parse_bot_token(Some("  ")).unwrap(), None);
        assert_eq!(
            parse_bot_token(Some(" 123456:secret ")).unwrap(),
            Some("123456:secret".to_owned())
        );
        assert!(parse_bot_token(Some("123:bad token")).is_err());
        assert_eq!(configured_auth_mode(None), AuthMode::User);
        assert_eq!(configured_auth_mode(Some("token")), AuthMode::Bot);
    }

    #[test]
    fn bot_auth_uses_a_dedicated_default_session() {
        assert_eq!(
            default_session_path(true),
            PathBuf::from("telegram-bot.session")
        );
        assert_eq!(
            default_session_path(false),
            PathBuf::from("telegram.session")
        );
    }

    #[test]
    fn upload_part_suffixes_use_sequential_lowercase_letters() {
        assert_eq!(part_suffix(0), "aa");
        assert_eq!(part_suffix(25), "az");
        assert_eq!(part_suffix(26), "ba");
        assert_eq!(part_suffix(675), "zz");
        assert_eq!(part_suffix(676), "aaa");
        assert_eq!(MAX_UPLOAD_PART_SIZE, 1_900_000_000);
    }

    #[test]
    fn only_files_larger_than_the_limit_are_split() {
        assert!(!needs_splitting(MAX_UPLOAD_PART_SIZE - 1));
        assert!(!needs_splitting(MAX_UPLOAD_PART_SIZE));
        assert!(needs_splitting(MAX_UPLOAD_PART_SIZE + 1));
    }

    #[tokio::test]
    async fn split_file_writes_ordered_parts_and_preserves_source() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "telegram-uploader-split-test-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).unwrap();
        let source = directory.join("archive.tar");
        let original = b"abcdefgh";
        std::fs::write(&source, original).unwrap();

        let parts = split_file(&source, 3).await.unwrap();

        assert_eq!(
            parts,
            vec![
                directory.join("archive.tar.part.aa"),
                directory.join("archive.tar.part.ab"),
                directory.join("archive.tar.part.ac"),
            ]
        );
        assert_eq!(tokio::fs::read(&parts[0]).await.unwrap(), b"abc");
        assert_eq!(tokio::fs::read(&parts[1]).await.unwrap(), b"def");
        assert_eq!(tokio::fs::read(&parts[2]).await.unwrap(), b"gh");
        assert_eq!(tokio::fs::read(&source).await.unwrap(), original);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn split_file_does_not_overwrite_existing_parts() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "telegram-uploader-split-collision-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).unwrap();
        let source = directory.join("archive.tar");
        let existing_part = directory.join("archive.tar.part.aa");
        std::fs::write(&source, b"original-data").unwrap();
        std::fs::write(&existing_part, b"keep-me").unwrap();

        assert!(split_file(&source, 3).await.is_err());

        assert_eq!(tokio::fs::read(&source).await.unwrap(), b"original-data");
        assert_eq!(tokio::fs::read(&existing_part).await.unwrap(), b"keep-me");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn progress_is_clamped_and_handles_zero_total() {
        assert_eq!(clamped_progress(0, 100), 0.0);
        assert_eq!(clamped_progress(50, 100), 50.0);
        assert_eq!(clamped_progress(150, 100), 100.0);
        assert_eq!(clamped_progress(10, 0), 0.0);
    }

    #[test]
    fn filename_edge_cases_produce_safe_titles() {
        assert_eq!(safe_title(Path::new(".hidden-file")), "hidden file");
        assert_eq!(safe_title(Path::new("  a__b  ")), "a b");
        assert_eq!(safe_title(Path::new("你好.txt")), "txt");
    }

    #[test]
    fn existing_session_extension_is_not_duplicated() {
        assert_eq!(
            session_path_for_name("rustly.session").unwrap(),
            PathBuf::from("rustly.session")
        );
    }
}
