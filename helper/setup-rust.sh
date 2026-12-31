#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
project_root=$(cd -- "$script_dir/.." && pwd)
cd "$project_root"

usage() {
    cat <<'EOF'
Set up the Rust Telegram uploader from a fresh terminal.

Usage:
  ./helper/setup-rust.sh
  ./helper/setup-rust.sh --help

Creates a private .env file if one does not already exist, then builds the
release binary. It does not log in to Telegram or upload a file.
EOF
}

if [[ ${1:-} == "--help" || ${1:-} == "-h" ]]; then
    usage
    exit 0
elif [[ $# -ne 0 ]]; then
    usage >&2
    exit 2
fi

if ! command -v cargo >/dev/null 2>&1; then
    printf 'Error: Cargo was not found. Install Rust from https://rustup.rs/ and rerun this helper.\n' >&2
    exit 1
fi

tmp_file=""
cleanup() {
    if [[ -n "$tmp_file" && -f "$tmp_file" ]]; then
        rm -f -- "$tmp_file"
    fi
}
trap cleanup EXIT

if [[ ! -e .env ]]; then
    printf 'First-time configuration. Get API_ID and API_HASH from https://my.telegram.org.\n'
    read -r -p "API_ID: " api_id || {
        printf 'Error: input closed while reading API_ID.\n' >&2
        exit 1
    }
    if [[ ! $api_id =~ ^[1-9][0-9]{0,9}$ ]] || (( api_id > 2147483647 )); then
        printf 'Error: API_ID must be a positive 32-bit integer.\n' >&2
        exit 1
    fi

    read -r -s -p "API_HASH: " api_hash || {
        printf '\nError: input closed while reading API_HASH.\n' >&2
        exit 1
    }
    printf '\n'
    if [[ ! $api_hash =~ ^[[:xdigit:]]{32}$ ]]; then
        printf 'Error: API_HASH must be 32 hexadecimal characters.\n' >&2
        exit 1
    fi

    while true; do
        read -r -p "Authenticate as a user or bot? [u/b]: " auth_mode || {
            printf 'Error: input closed while choosing an authentication mode.\n' >&2
            exit 1
        }
        case ${auth_mode,,} in
            u|user)
                auth_mode=user
                break
                ;;
            b|bot)
                auth_mode=bot
                break
                ;;
            *)
                printf 'Enter "u" for phone login or "b" for a BotFather token.\n'
                ;;
        esac
    done

    bot_token=""
    phone_number=""
    if [[ $auth_mode == bot ]]; then
        read -r -s -p "BOT_TOKEN: " bot_token || {
            printf '\nError: input closed while reading BOT_TOKEN.\n' >&2
            exit 1
        }
        printf '\n'
        if [[ ! $bot_token =~ ^[0-9]+:[A-Za-z0-9_-]+$ ]]; then
            printf 'Error: BOT_TOKEN does not have the expected BotFather token format.\n' >&2
            exit 1
        fi
        session_file=telegram-bot.session
    else
        read -r -p "PHONE_NUMBER (optional; press Enter to enter it at first login): " phone_number || {
            printf 'Error: input closed while reading PHONE_NUMBER.\n' >&2
            exit 1
        }
        if [[ -n $phone_number && ! $phone_number =~ ^\+[0-9]{5,20}$ ]]; then
            printf 'Error: PHONE_NUMBER must use international format, for example +15551234567.\n' >&2
            exit 1
        fi
        session_file=telegram.session
    fi

    read -r -p "Telegram destination username [u_p_l_o_a_d_e_r]: " admin_user || {
        printf 'Error: input closed while reading the destination username.\n' >&2
        exit 1
    }
    admin_user=${admin_user:-u_p_l_o_a_d_e_r}
    admin_user=${admin_user#@}
    if [[ ! $admin_user =~ ^[A-Za-z0-9_]+$ ]]; then
        printf 'Error: destination must be a Telegram username, with no @ prefix required.\n' >&2
        exit 1
    fi

    umask 077
    tmp_file=$(mktemp "$project_root/.env.setup.XXXXXX")
    chmod 600 "$tmp_file"
    {
        printf 'API_ID=%s\n' "$api_id"
        printf 'API_HASH=%s\n' "$api_hash"
        if [[ $auth_mode == bot ]]; then
            printf 'BOT_TOKEN=%s\n' "$bot_token"
        elif [[ -n $phone_number ]]; then
            printf 'PHONE_NUMBER=%s\n' "$phone_number"
        fi
        printf 'SESSION_FILE=%s\n' "$session_file"
        printf 'ADMIN_USER=%s\n' "$admin_user"
        printf 'DELETE_SOURCE=false\n'
        printf 'SHOW_2FA_HINT=false\n'
    } >"$tmp_file"

    if ! ln -- "$tmp_file" "$project_root/.env"; then
        printf 'Error: another setup created .env; the existing file was not overwritten. Review it before rerunning.\n' >&2
        exit 1
    fi
    rm -- "$tmp_file"
    tmp_file=""
    printf 'Created .env with owner-only permissions. Keep it private; it contains Telegram credentials.\n'
else
    printf 'Found .env; leaving the existing configuration unchanged.\n'
fi

printf 'Building the release binary (this may download Rust dependencies on the first run)...\n'
cargo build --release

printf '\nSetup complete.\n'
printf 'Upload with: ./target/release/telegram-file-uploader <file> [caption] [thumbnail-url]\n'
printf 'See docs/setup.md for optional session-creation commands and next steps.\n'
