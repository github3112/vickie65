# Agent Handoff

## Current task
Automatically split inputs larger than 1900 MB into sequentially uploaded parts named `<original-filename>.part.aa`, `.part.ab`, and so on.

## Completed
- Added bounded streaming split into 1,900,000,000-byte parts.
- Added sequential upload orchestration; smaller files retain the existing upload path.
- Large-file inputs and generated parts are retained, even when `DELETE_SOURCE=true`.
- Added tests for suffix order, part boundaries and bytes, source retention, collision handling, and the exact threshold.
- Documented the behavior in `docs/setup.md`.

## Changes
- `src/main.rs`: split-file logic and multi-part upload sequence.
- `docs/setup.md`: large-file behavior and retained-part semantics.

## Decisions and context
- Splitting happens only when size is greater than 1,900,000,000 bytes (decimal 1900 MB).
- Parts are streamed with a 64 KiB buffer, written beside the input, and opened with create-new semantics; existing files are never overwritten.
- Every part is sent as a separate Telegram document with the CLI caption. The original and all completed parts remain on disk for retry.
- No live Telegram upload was performed.

## Verification
- `cargo fmt -- --check`: passed.
- `cargo test split_file`: 2 passed.
- `cargo test`: 17 passed.
- `cargo clippy --all-targets --all-features -- -D warnings`: passed.
- `cargo build`: passed.
- `python /home/patrick/.agents/skills/goal-persistence/scripts/goal.py verify 12`: passed.
- `git diff --check`: passed.
- No live Telegram upload performed.

## Remaining work
None for implementation. A live upload of an actual >1900 MB file remains untested and requires user credentials, network, and an appropriate destination.
