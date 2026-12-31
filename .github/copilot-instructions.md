# Copilot Instructions

## Project overview

This repository's primary implementation goal is to complete the Rust Telegram MTProto uploader by matching the user-visible behavior of `upload.py`. The Rust Cargo project is authoritative; Python scripts are references, not code to port literally:

- `src/main.rs` owns the Rust uploader CLI, environment/session setup, Telegram login, file upload and send, status-message cleanup, and filename-derived caption fallback.
- `Cargo.toml` defines the `telegram-file-uploader` binary and its `grammers-*`, Tokio, `dotenvy`, and `anyhow` dependencies.
- `upload.py` is the primary behavioral specification. Match its upload flow, progress/status updates, file metadata, destination, optional thumbnail contract, and successful-upload source cleanup, while using supported idiomatic Rust APIs rather than copying Telethon internals.
- `create_session.py` is a secondary reference for session authorization and persistence. Do not let separate session-creation features distract from completing and testing the uploader; preserve compatibility with the existing session workflow and only expand explicit session creation when it is required by the active goal.
- `goal-rust.md` records the broader Rust acceptance specification. For uploader work, prioritize the `upload.py` behavior and source-safety requirements; document any deliberate differences or unsupported library features.
- `README-rust.md` is the primary user-facing description. Update it whenever upload CLI arguments, configuration, session behavior, progress, thumbnail handling, or source-file side effects change.

The executable uses Telegram's user API, not the Bot API. Resolve `ADMIN_USER` for uploads, handle session persistence and client-runner cleanup safely, and never claim an optional thumbnail was attached unless the selected Rust API actually attached it.

## Build, format, test, and lint

Use Cargo from the repository root:

```bash
cargo fmt
cargo fmt -- --check
cargo build
cargo build --release
cargo test
cargo test <test-name-filter>
cargo test -- --nocapture
cargo clippy --all-targets --all-features -- -D warnings
```

There are currently no Rust unit tests, so `cargo test` has 0 tests. When adding a test, use a name filter for a single test, for example `cargo test safe_title`.

Run the application only with credentials and a local file you intend to send. Do not run live Telegram operations for routine validation.

```bash
cp .env.example .env
cargo run --release -- <file> [caption] [thumbnail-url]
```

Required environment: `API_ID` and `API_HASH`. Optional environment: `PHONE_NUMBER`, `SESSION_FILE`, and `ADMIN_USER` (defaults to `u_p_l_o_a_d_e_r`). `.env` and `*.session` files are secrets/local state and must remain uncommitted.

## Repository-specific conventions

- Keep the CLI positional contract compatible with `telegram-file-uploader <file> [caption] [thumbnail-url]`. If no caption is supplied, derive it with `safe_title`; pass `""` for the thumbnail argument to disable the current thumbnail note.
- Session selection belongs in `select_session`: use `SESSION_FILE`, otherwise select the only `.session` file at the repository root, or require a clear error when there are multiple or none (creating `telegram.session` when none exist).
- Preserve Telegram login flow behavior: authorize through `grammers-client`, support 2FA via `SignInError::PasswordRequired`, and keep the session in a SQLite-backed `.session` file.
- Use `anyhow::Context`/`with_context` on fallible setup, file access, login, peer resolution, upload, send, and cleanup operations. Keep user-facing errors concise and preserve the underlying error context.
- Keep the upload buffer and MTProto client ownership within the upload workflow. After each upload attempt, abort/stop the sender runner and remove the status message as best-effort cleanup; do not add concurrent session or peer handling without considering runner-task lifecycle.
- `thumbnail_url` is retained for CLI compatibility, but the current grammers document builder does not attach an external thumbnail. Any change to thumbnail behavior must update the code, `README-rust.md`, and CLI notes; never claim attachment unless the selected API actually attached it.
- When implementing `goal-rust.md`, explicitly address the Python uploader's progress reporting and successful-upload source deletion. Never delete the source on upload/send failure; document and test whichever success behavior is implemented, and do not run live uploads for validation.
- Keep legacy Python dependencies in `requirements.txt` and the root scripts as reference tools unless a change explicitly migrates them. Preserve both Python reference files. The Rust build is authoritative for the Cargo project.

## Validation expectations

Run `cargo fmt -- --check`, `cargo test`, and `cargo clippy --all-targets --all-features -- -D warnings` after Rust source changes. Since no unit tests or Telegram integration-test harness currently exist, test argument/safe-title behavior locally with unit tests or `cargo run` only when credentials are not needed. A live upload requires valid Telegram credentials and network access and should not be performed automatically.
