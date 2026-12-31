# Rust uploader setup

From the repository root in a fresh terminal, run:

```sh
./helper/setup-rust.sh
```

The helper locates the repository from its own path, so you can also invoke it
by its absolute path from another directory. It checks for Cargo, guides
first-time configuration, writes a private `.env` only if one is not already
present, and runs `cargo build --release`. The first build may download Rust
dependencies.

For a new `.env`, have your Telegram API ID and hash from
[my.telegram.org](https://my.telegram.org). Choose phone-based user login or
bot login; for bot login, have the token from BotFather ready. Secret fields
are entered without terminal echo. The helper configures distinct default
sessions (`telegram.session` for a user or `telegram-bot.session` for a bot),
and source-file deletion remains disabled.

The helper never overwrites an existing `.env`, existing session, or other
project data. If `.env` already exists, check that its `SESSION_FILE` matches
the configured account type before running. It does not authorize a session,
contact Telegram, or upload anything; those actions happen only when you run
the uploader. To create and authorize the configured session explicitly:

```sh
./target/release/telegram-file-uploader session create telegram
# For bot authentication, use:
./target/release/telegram-file-uploader session create telegram-bot
```

Then upload a file:

```sh
./target/release/telegram-file-uploader /path/to/file
```

Files larger than 1900 MB (1,900,000,000 bytes) are split into same-directory
parts named `<original-filename>.part.aa`, `.part.ab`, and so on. Each part is
uploaded sequentially as a separate Telegram document with the supplied
caption. The original file and generated parts are retained, including when an
upload fails, so parts can be retried; `DELETE_SOURCE=true` does not delete
these generated parts.

Keep `.env` and `.session` files private. Do not paste API credentials or a bot
token into commands, source control, or chat. Ignore rules do not remove a file
that Git already tracks; if `.env` is tracked, remove it from version control
and rotate its credentials if they were real.
