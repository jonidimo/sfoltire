#!/usr/bin/env bash
# Unit tests for the pure helpers of scripts/install.sh (no bats dependency).
# Sources install.sh with SFOLTIRE_NO_MAIN=1. Exit 1 on any failure.
set -u
FAILURES=0

check() { # check NAME CONDITION(0/1 via $@ as string result of test)
  local name=$1 result=$2
  if [ "$result" = "ok" ]; then
    printf '[ok] %s\n' "$name"
  else
    printf '[fail] %s\n' "$name"
    FAILURES=$((FAILURES + 1))
  fi
}

TMP_HOME="$(mktemp -d "${TMPDIR:-/tmp}/sfoltire-install-sh-tests.XXXXXX")"
trap 'rm -rf "$TMP_HOME"' EXIT
export HOME="$TMP_HOME"
export SFOLTIRE_NO_MAIN=1

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck disable=SC1091
. "$SCRIPT_DIR/../install.sh"
set +e

# pg_major_of / pg_is_17
[ "$(pg_major_of 'psql (PostgreSQL) 17.4 (Debian 17.4-1.pgdg12+1)')" = "17" ] && check "pg_major_of extracts 17" ok || check "pg_major_of extracts 17" fail
[ "$(pg_major_of 'psql (PostgreSQL) 16.2')" = "16" ] && check "pg_major_of extracts 16" ok || check "pg_major_of extracts 16" fail
[ -z "$(pg_major_of 'nonsense')" ] && check "pg_major_of garbage is empty" ok || check "pg_major_of garbage is empty" fail
pg_is_17 'psql (PostgreSQL) 17.12' && check "pg_is_17 true for 17" ok || check "pg_is_17 true for 17" fail
pg_is_17 'psql (PostgreSQL) 16.9' && check "pg_is_17 false for 16" fail || check "pg_is_17 false for 16" ok

# pgdg_repo_line
pgdg_repo_line noble | grep -q 'noble-pgdg main' && check "pgdg noble" ok || check "pgdg noble" fail
pgdg_repo_line jammy | grep -q 'jammy-pgdg main' && check "pgdg jammy" ok || check "pgdg jammy" fail
pgdg_repo_line bookworm | grep -q 'bookworm-pgdg main' && check "pgdg bookworm" ok || check "pgdg bookworm" fail
pgdg_repo_line trixie | grep -q 'trixie-pgdg main' && check "pgdg trixie" ok || check "pgdg trixie" fail
[ -z "$(pgdg_repo_line unknown-distro)" ] && check "pgdg unknown is empty" ok || check "pgdg unknown is empty" fail

# generate_pg_password
GEN_PW="$(generate_pg_password || true)"
case "$GEN_PW" in
  *[!A-Za-z0-9]*|"") check "generate_pg_password 24 alnum" fail ;;
  *) [ "${#GEN_PW}" -eq 24 ] && check "generate_pg_password 24 alnum" ok || check "generate_pg_password 24 alnum" fail ;;
esac

# pg_port_from_url
[ "$(pg_port_from_url 'postgres://sfoltire:pw@127.0.0.1:5433/sfoltire' 5432)" = "5433" ] && check "port from url" ok || check "port from url" fail
[ "$(pg_port_from_url 'postgres://sfoltire:pw@127.0.0.1/sfoltire' 5432)" = "5432" ] && check "port default when absent" ok || check "port default when absent" fail
[ "$(pg_port_from_url 'postgres://sfoltire:pw@[::1]:5433/sfoltire' 5432)" = "5433" ] && check "port from ipv6 url" ok || check "port from ipv6 url" fail
[ "$(pg_port_from_url 'nonsense' 5433)" = "5433" ] && check "port default on garbage" ok || check "port default on garbage" fail

# pg_password_from_url
[ "$(pg_password_from_url 'postgres://sfoltire:p%40ss@127.0.0.1:5433/sfoltire')" = 'p@ss' ] && check "password url-decoded" ok || check "password url-decoded" fail
[ -z "$(pg_password_from_url 'postgres://sfoltire@127.0.0.1/sfoltire')" ] && check "password empty when absent" ok || check "password empty when absent" fail

# urlencode_component / sql_literal
[ "$(urlencode_component 'a@b:c/d e')" = 'a%40b%3Ac%2Fd%20e' ] && check "urlencode_component" ok || check "urlencode_component" fail
[ "$(sql_literal "o'brien")" = "'o''brien'" ] && check "sql_literal doubles quotes" ok || check "sql_literal doubles quotes" fail

# env_value_of (last wins, quotes stripped)
ENV_FILE="$TMP_HOME/.env"
printf '%s\n' 'DATABASE_URL=postgres://old:old@127.0.0.1:5432/old' 'DATABASE_URL="postgres://sfoltire:pw@127.0.0.1:5433/sfoltire"' >"$ENV_FILE"
[ "$(env_value_of "$ENV_FILE" DATABASE_URL)" = 'postgres://sfoltire:pw@127.0.0.1:5433/sfoltire' ] && check "env_value_of last wins unquoted" ok || check "env_value_of last wins unquoted" fail
[ -z "$(env_value_of "$ENV_FILE" MISSING_KEY)" ] && check "env_value_of missing is empty" ok || check "env_value_of missing is empty" fail
[ -z "$(env_value_of "$TMP_HOME/nope.env" DATABASE_URL)" ] && check "env_value_of missing file is empty" ok || check "env_value_of missing file is empty" fail

# tool_group / optional-tools grouping (LLM runtimes are alternatives)
[ "$(tool_group llama)" = "LLM runtime (pick ONE)" ] && check "tool_group llama" ok || check "tool_group llama" fail
[ "$(tool_group ollama)" = "LLM runtime (pick ONE)" ] && check "tool_group ollama" ok || check "tool_group ollama" fail
[ "$(tool_group ffmpeg)" = "Media" ] && check "tool_group ffmpeg" ok || check "tool_group ffmpeg" fail
[ "$(tool_group docker)" = "Container" ] && check "tool_group docker" ok || check "tool_group docker" fail

# record_external_tool: persists ids, dedupes, valid two-entry array shape
RECORDED_TOOLS_FILE="$TMP_HOME/.local/state/sfoltire/installed-by-sfoltire.json"
record_external_tool docker "Docker Desktop" >/dev/null
record_external_tool docker "Docker Desktop" >/dev/null
record_external_tool ffmpeg "FFmpeg" >/dev/null
REC_COUNT="$(grep -c '"id":' "$RECORDED_TOOLS_FILE" || true)"
[ "$REC_COUNT" = "2" ] && check "record_external_tool dedupes by id" ok || check "record_external_tool dedupes by id" fail
grep -Fq '"id": "docker"' "$RECORDED_TOOLS_FILE" && check "recorded file contains docker id" ok || check "recorded file contains docker id" fail
grep -Fq '"name": "FFmpeg"' "$RECORDED_TOOLS_FILE" && check "recorded file contains FFmpeg name" ok || check "recorded file contains FFmpeg name" fail


# verify_sha: valid space & binary `*` mode, rejects malformed/mismatch, deletes file on failure, no regex `.` confusion
SHA_DIR="$TMP_HOME/sha-tests"
mkdir -p "$SHA_DIR"
printf 'hello sfoltire\n' >"$SHA_DIR/sfoltire-linux-x86_64.tar.gz"
VALID_HASH="$(sha256_of "$SHA_DIR/sfoltire-linux-x86_64.tar.gz")"
printf '%s  sfoltire-linux-x86_64.tar.gz\n' "$VALID_HASH" >"$SHA_DIR/SHA256SUMS.space"
verify_sha "$SHA_DIR/sfoltire-linux-x86_64.tar.gz" "$SHA_DIR/SHA256SUMS.space" >/dev/null   && check "verify_sha accepts valid 64-hex (space)" ok || check "verify_sha accepts valid 64-hex (space)" fail

printf '%s *sfoltire-linux-x86_64.tar.gz\r\n' "$(printf '%s' "$VALID_HASH" | tr '[:lower:]' '[:upper:]')" >"$SHA_DIR/SHA256SUMS.star"
verify_sha "$SHA_DIR/sfoltire-linux-x86_64.tar.gz" "$SHA_DIR/SHA256SUMS.star" >/dev/null   && check "verify_sha accepts valid 64-hex (* binary + CRLF + uppercase)" ok || check "verify_sha accepts valid 64-hex (* binary + CRLF + uppercase)" fail

# Regex dot-confusion guard: `sfoltire-linux-x86_64Xtar.gz` must NOT match `sfoltire-linux-x86_64.tar.gz`
cp "$SHA_DIR/sfoltire-linux-x86_64.tar.gz" "$SHA_DIR/dot-test.tar.gz"
printf '%s  sfoltire-linux-x86_64Xtar.gz\n' "$VALID_HASH" >"$SHA_DIR/SHA256SUMS.dot"
cp "$SHA_DIR/dot-test.tar.gz" "$SHA_DIR/sfoltire-linux-x86_64.tar.gz"
if verify_sha "$SHA_DIR/sfoltire-linux-x86_64.tar.gz" "$SHA_DIR/SHA256SUMS.dot" >/dev/null 2>&1; then
  check "verify_sha rejects regex dot-confused name" fail
else
  [ ! -e "$SHA_DIR/sfoltire-linux-x86_64.tar.gz" ]     && check "verify_sha rejects regex dot-confused name and deletes file" ok     || check "verify_sha rejects regex dot-confused name and deletes file" fail
fi

# Mismatch deletes file
printf 'tampered' >"$SHA_DIR/sfoltire-linux-x86_64.tar.gz"
if verify_sha "$SHA_DIR/sfoltire-linux-x86_64.tar.gz" "$SHA_DIR/SHA256SUMS.space" >/dev/null 2>&1; then
  check "verify_sha rejects mismatch" fail
else
  [ ! -e "$SHA_DIR/sfoltire-linux-x86_64.tar.gz" ]     && check "verify_sha deletes file on mismatch" ok     || check "verify_sha deletes file on mismatch" fail
fi

# Malformed checksum (not 64 hex) deletes file
printf 'hello' >"$SHA_DIR/sfoltire-linux-x86_64.tar.gz"
printf 'not-a-valid-sha  sfoltire-linux-x86_64.tar.gz\n' >"$SHA_DIR/SHA256SUMS.bad"
if verify_sha "$SHA_DIR/sfoltire-linux-x86_64.tar.gz" "$SHA_DIR/SHA256SUMS.bad" >/dev/null 2>&1; then
  check "verify_sha rejects malformed hash" fail
else
  [ ! -e "$SHA_DIR/sfoltire-linux-x86_64.tar.gz" ]     && check "verify_sha deletes file on malformed hash" ok     || check "verify_sha deletes file on malformed hash" fail
fi

# update_sfoltire: valid SHA-256 replaces binary & preserves .env; invalid SHA-256 leaves binary untouched
UPD_ROOT="$TMP_HOME/update-test"
BIN_DIR="$UPD_ROOT/bin"
DATA_DIR="$UPD_ROOT/data"
ASSET="sfoltire-linux-x86_64.tar.gz"
mkdir -p "$BIN_DIR" "$DATA_DIR" "$UPD_ROOT/server"
printf '#!/usr/bin/env bash\necho old-version\n' >"$BIN_DIR/sfoltire"
chmod +x "$BIN_DIR/sfoltire"
printf 'DATABASE_URL=postgres://keep:me@127.0.0.1:5433/sfoltire\n' >"$BIN_DIR/.env"

# Build release tarball for new version
mkdir -p "$UPD_ROOT/pkg"
printf '#!/usr/bin/env bash\nif [ "${1:-}" = "migrate" ]; then exit 0; fi\necho new-version\n' >"$UPD_ROOT/pkg/sfoltire"
chmod +x "$UPD_ROOT/pkg/sfoltire"
tar -czf "$UPD_ROOT/server/$ASSET" -C "$UPD_ROOT/pkg" sfoltire
NEW_TAR_SHA="$(sha256_of "$UPD_ROOT/server/$ASSET")"
printf '%s  %s\n' "$NEW_TAR_SHA" "$ASSET" >"$UPD_ROOT/server/SHA256SUMS.txt"

latest_tag() { printf '%s' "v9.9.9"; }
db_ready() { return 1; }
fetch() {
  local url="$1" out="$2"
  case "$url" in
    *"/$ASSET") cp "$UPD_ROOT/server/$ASSET" "$out" ;;
    *"/SHA256SUMS.txt") cp "$UPD_ROOT/server/SHA256SUMS.txt" "$out" ;;
    *) return 1 ;;
  esac
}

# First: invalid SHA-256 must fail without touching existing binary or .env
printf '0000000000000000000000000000000000000000000000000000000000000000  %s\n' "$ASSET" >"$UPD_ROOT/server/SHA256SUMS.txt"
if update_sfoltire >/dev/null 2>&1; then
  check "update_sfoltire rejects bad SHA-256" fail
else
  [ "$("$BIN_DIR/sfoltire")" = "old-version" ]     && grep -Fq "keep:me" "$BIN_DIR/.env"     && check "update_sfoltire rejects bad SHA-256 without touching binary or .env" ok     || check "update_sfoltire rejects bad SHA-256 without touching binary or .env" fail
fi

# Second: valid SHA-256 replaces binary and keeps .env intact
printf '%s  %s\n' "$NEW_TAR_SHA" "$ASSET" >"$UPD_ROOT/server/SHA256SUMS.txt"
if update_sfoltire >/dev/null 2>&1; then
  [ "$("$BIN_DIR/sfoltire")" = "new-version" ]     && grep -Fq "keep:me" "$BIN_DIR/.env"     && check "update_sfoltire upgrades binary on valid SHA-256 and preserves .env" ok     || check "update_sfoltire upgrades binary on valid SHA-256 and preserves .env" fail
else
  check "update_sfoltire upgrades binary on valid SHA-256 and preserves .env" fail
fi

# Ubuntu Docker socket `permission denied` classification & handling
[ "$(classify_docker_error 'Got permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock')" = "permission_denied" ] \
  && check "classify_docker_error detects Ubuntu socket permission denied" ok \
  || check "classify_docker_error detects Ubuntu socket permission denied" fail
[ "$(classify_docker_error 'Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?')" = "daemon_down" ] \
  && check "classify_docker_error detects stopped daemon" ok \
  || check "classify_docker_error detects stopped daemon" fail

# Simulate Ubuntu fresh Docker install where non-root `docker info` fails with
# permission denied, while `sudo docker info` succeeds: ensure_docker_daemon must
# NOT claim the daemon is down, must set DOCKER_NEEDS_SUDO=1, and emit the newgrp note.
PERM_LOG="$( (
  OS="linux"
  DOCKER_NEEDS_SUDO=0
  DOCKER_SUDO_NOTE=0
  have() {
    case "$1" in
      docker|sudo|usermod) return 0 ;;
      timeout) return 1 ;;
      *) command -v "$1" >/dev/null 2>&1 ;;
    esac
  }
  docker() {
    if [ "${1:-}" = "info" ]; then
      printf 'Got permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock\n' >&2
      return 1
    fi
    return 0
  }
  sudo_run() {
    if [ "${1:-}" = "docker" ] && [ "${2:-}" = "info" ]; then
      return 0
    fi
    if [ "${1:-}" = "usermod" ]; then
      printf 'MOCK_USERMOD:%s\n' "$*"
      return 0
    fi
    return 0
  }
  id() {
    if [ "${1:-}" = "-u" ]; then printf '1000\n'; return 0; fi
    if [ "${1:-}" = "-nG" ]; then printf 'dev sudo\n'; return 0; fi
    if [ "${1:-}" = "-un" ]; then printf 'dev\n'; return 0; fi
    command id "$@"
  }
  if ensure_docker_daemon; then
    printf 'NEEDS_SUDO=%s NOTE=%s\n' "$DOCKER_NEEDS_SUDO" "$DOCKER_SUDO_NOTE"
  fi
) 2>&1 )"
printf '%s\n' "$PERM_LOG" | grep -Fq "NEEDS_SUDO=1 NOTE=1" \
  && printf '%s\n' "$PERM_LOG" | grep -Fq "newgrp docker" \
  && ! printf '%s\n' "$PERM_LOG" | grep -Fq "daemon is not responding" \
  && check "ensure_docker_daemon handles Ubuntu socket permission denied via sudo + newgrp hint" ok \
  || check "ensure_docker_daemon handles Ubuntu socket permission denied via sudo + newgrp hint" fail

# Missing `docker compose` package resolution on Debian/Ubuntu (`docker-compose-v2` vs `docker-compose-plugin`)
PKG_V2="$( (
  have() { [ "$1" = "apt-cache" ]; }
  apt-cache() {
    if [ "${2:-}" = "docker-compose-v2" ]; then printf 'Package: docker-compose-v2\n'; fi
  }
  resolve_apt_compose_package
) )"
[ "$PKG_V2" = "docker-compose-v2" ] \
  && check "resolve_apt_compose_package prefers docker-compose-v2 on Ubuntu archives" ok \
  || check "resolve_apt_compose_package prefers docker-compose-v2 on Ubuntu archives" fail

PKG_PLUGIN="$( (
  have() { [ "$1" = "apt-cache" ]; }
  apt-cache() {
    if [ "${2:-}" = "docker-compose-plugin" ]; then printf 'Package: docker-compose-plugin\n'; fi
  }
  resolve_apt_compose_package
) )"
[ "$PKG_PLUGIN" = "docker-compose-plugin" ] \
  && check "resolve_apt_compose_package falls back to docker-compose-plugin" ok \
  || check "resolve_apt_compose_package falls back to docker-compose-plugin" fail

# Debian 13 (trixie): ships Compose v2 as `docker-compose` (2.26.x+) -> accepted
PKG_DEBIAN13="$( (
  have() { [ "$1" = "apt-cache" ]; }
  apt-cache() {
    if [ "${1:-}" = "policy" ] && [ "${2:-}" = "docker-compose" ]; then
      printf 'docker-compose:\n  Installed: (none)\n  Candidate: 2.26.1+ds1-4\n'
    fi
  }
  resolve_apt_compose_package
) )"
[ "$PKG_DEBIAN13" = "docker-compose" ] \
  && check "resolve_apt_compose_package accepts docker-compose >= 2 on Debian 13 (trixie)" ok \
  || check "resolve_apt_compose_package accepts docker-compose >= 2 on Debian 13 (trixie)" fail

# Debian 12 (bookworm): ships legacy Compose v1 as `docker-compose` (1.29.2-3) -> rejected (empty, triggers Docker CE repo)
PKG_DEBIAN12="$( (
  have() { [ "$1" = "apt-cache" ]; }
  apt-cache() {
    if [ "${1:-}" = "policy" ] && [ "${2:-}" = "docker-compose" ]; then
      printf 'docker-compose:\n  Installed: (none)\n  Candidate: 1.29.2-3\n'
    fi
  }
  resolve_apt_compose_package || true
) )"
[ -z "$PKG_DEBIAN12" ] \
  && check "resolve_apt_compose_package rejects legacy docker-compose v1 (1.29.x) on Debian 12" ok \
  || check "resolve_apt_compose_package rejects legacy docker-compose v1 (1.29.x) on Debian 12" fail

# version_major_ge_2 handles Debian epochs and rejects v1
version_major_ge_2 "2.26.1+ds1-4" \
  && version_major_ge_2 "1:2.24.0-1" \
  && ! version_major_ge_2 "1.29.2-3" \
  && ! version_major_ge_2 "(none)" \
  && check "version_major_ge_2 handles v2, epochs, v1, and (none)" ok \
  || check "version_major_ge_2 handles v2, epochs, v1, and (none)" fail

# Docker CE APT repo mapping & PGDG codename mapping (Debian, Ubuntu, Linux Mint)
[ "$(docker_ce_apt_repo_spec debian trixie '')" = "debian|trixie" ] \
  && [ "$(docker_ce_apt_repo_spec debian bookworm '')" = "debian|bookworm" ] \
  && [ "$(docker_ce_apt_repo_spec ubuntu noble '')" = "ubuntu|noble" ] \
  && [ "$(docker_ce_apt_repo_spec linuxmint wilma noble)" = "ubuntu|noble" ] \
  && [ "$(pgdg_apt_codename linuxmint wilma noble)" = "noble" ] \
  && check "docker_ce_apt_repo_spec and pgdg_apt_codename map Debian/Ubuntu/Mint cleanly" ok \
  || check "docker_ce_apt_repo_spec and pgdg_apt_codename map Debian/Ubuntu/Mint cleanly" fail

# docker_compose_v2_standalone_ok accepts v2 standalone and rejects legacy v1
STANDALONE_V2_OK="$( (
  have() { [ "$1" = "docker-compose" ]; }
  docker-compose() { printf 'Docker Compose version 2.26.1\n'; }
  docker_compose_v2_standalone_ok && printf 'yes' || printf 'no'
) )"
STANDALONE_V1_OK="$( (
  have() { [ "$1" = "docker-compose" ]; }
  docker-compose() { printf 'docker-compose version 1.29.2, build unknown\n'; }
  docker_compose_v2_standalone_ok && printf 'yes' || printf 'no'
) )"
[ "$STANDALONE_V2_OK" = "yes" ] && [ "$STANDALONE_V1_OK" = "no" ] \
  && check "docker_compose_v2_standalone_ok accepts v2 and rejects legacy v1" ok \
  || check "docker_compose_v2_standalone_ok accepts v2 and rejects legacy v1" fail

# Low disk-space warning & RAM advisory thresholds
[ "$(check_disk_space_mb 1536 2048)" = "low" ] \
  && check "check_disk_space_mb flags < 2 GB as low" ok \
  || check "check_disk_space_mb flags < 2 GB as low" fail
[ "$(check_disk_space_mb 2048 2048)" = "ok" ] \
  && check "check_disk_space_mb passes >= 2 GB" ok \
  || check "check_disk_space_mb passes >= 2 GB" fail
[ "$(check_disk_space_mb -1 2048)" = "unknown" ] \
  && check "check_disk_space_mb handles unknown free space" ok \
  || check "check_disk_space_mb handles unknown free space" fail
[ "$(check_ram_mb 4096 8192)" = "low" ] \
  && check "check_ram_mb flags < 8 GB advisory" ok \
  || check "check_ram_mb flags < 8 GB advisory" fail
[ "$(check_ram_mb 16384 8192)" = "ok" ] \
  && check "check_ram_mb passes >= 8 GB" ok \
  || check "check_ram_mb passes >= 8 GB" fail

# 1-Enter auto vs --manual CLI parsing and smart recommendation
[ "$(SFOLTIRE_INSTALL_MODE="" parse_install_mode)" = "prompt" ] \
  && check "parse_install_mode defaults to 1-Enter prompt" ok \
  || check "parse_install_mode defaults to 1-Enter prompt" fail
[ "$(parse_install_mode --auto)" = "auto" ] \
  && check "parse_install_mode recognizes --auto" ok \
  || check "parse_install_mode recognizes --auto" fail
[ "$(parse_install_mode --manual)" = "manual" ] \
  && check "parse_install_mode recognizes --manual" ok \
  || check "parse_install_mode recognizes --manual" fail
[ "$(parse_install_mode -m)" = "manual" ] \
  && check "parse_install_mode recognizes -m" ok \
  || check "parse_install_mode recognizes -m" fail
[ "$(parse_install_mode --update)" = "update" ] \
  && check "parse_install_mode recognizes --update" ok \
  || check "parse_install_mode recognizes --update" fail
[ "$(parse_install_mode --docker)" = "docker" ] \
  && check "parse_install_mode recognizes --docker" ok \
  || check "parse_install_mode recognizes --docker" fail
[ "$(parse_install_mode --native)" = "native" ] \
  && check "parse_install_mode recognizes --native" ok \
  || check "parse_install_mode recognizes --native" fail

# trim works with both argument and stdin pipe (and never strips trailing 'r' on BSD sed)
[ "$(trim "$(printf '  docker\r')")" = "docker" ] \
  && [ "$(printf '  1 \r\n' | trim)" = "1" ] \
  && check "trim supports both argument and piped stdin cleanly" ok \
  || check "trim supports both argument and piped stdin cleanly" fail

# setup_native_postgres runs REAL pg_admin_psql/pg_admin_createdb as non-root Linux user
# (no stdout pollution from sudo_run, no password leaked to terminal, extensions via superuser, migrate with INPUT="")
NATIVE_PG_LOG="$( (
  PG_MOCK_ROOT="$TMP_HOME/native-pg-test"
  BIN_DIR="$PG_MOCK_ROOT/bin"
  DATA_DIR="$PG_MOCK_ROOT/data"
  mkdir -p "$BIN_DIR" "$DATA_DIR"
  printf '#!/usr/bin/env bash\nprintf "MIGRATE_OK\\n"\n' >"$BIN_DIR/sfoltire"
  chmod +x "$BIN_DIR/sfoltire"
  OS="linux"
  AUTO_FLOW=1
  INPUT=""
  have() {
    case "$1" in
      psql|sudo) return 0 ;;
      *) command -v "$1" >/dev/null 2>&1 ;;
    esac
  }
  id() { [ "${1:-}" = "-u" ] && printf '1000\n' || command id "$@"; }
  pg17_pgvector_installed() { return 0; }
  port_open() { [ "${2:-}" = "5432" ]; }
  generate_pg_password() { printf 'MockSecretPass1234567890'; }
  psql() {
    if [ "${1:-}" = "--version" ]; then
      printf 'psql (PostgreSQL) 17.4 (Debian 17.4-1)\n'
      return 0
    fi
    printf 'USER_PSQL:%s\n' "$*" >&2
    printf '1\n'
  }
  sudo() {
    if [ "${1:-}" = "-u" ] && [ "${2:-}" = "postgres" ]; then
      shift 2
      case "${1:-}" in
        psql)
          shift
          case "$*" in
            *"CREATE ROLE"*|*"ALTER ROLE"*) printf 'ADMIN_ROLE_SQL\n' >&2 ;;
            *) printf 'ADMIN_PSQL:%s\n' "$*" >&2 ;;
          esac
          case "$*" in
            *"pg_roles"*) printf '0\n' ;;
            *"pg_database"*) printf '0\n' ;;
            *"pg_available_extensions"*) printf '1\n' ;;
          esac
          return 0
          ;;
        createdb)
          shift
          printf 'ADMIN_CREATEDB:%s\n' "$*" >&2
          return 0
          ;;
      esac
    fi
    return 0
  }
  setup_native_postgres && grep -q '^DATABASE_URL=postgres://sfoltire:MockSecretPass1234567890@127\.0\.0\.1:5432/sfoltire$' "$BIN_DIR/.env" && printf 'SETUP_NATIVE_PG_OK\n'
) 2>&1 )"
printf '%s\n' "$NATIVE_PG_LOG" | grep -Fq "ADMIN_PSQL:-p 5432 -v ON_ERROR_STOP=1 -d sfoltire -c CREATE EXTENSION IF NOT EXISTS vector;" \
  && printf '%s\n' "$NATIVE_PG_LOG" | grep -Fq "ADMIN_PSQL:-p 5432 -v ON_ERROR_STOP=1 -d template1 -c CREATE EXTENSION IF NOT EXISTS vector;" \
  && printf '%s\n' "$NATIVE_PG_LOG" | grep -Fq "MIGRATE_OK" \
  && printf '%s\n' "$NATIVE_PG_LOG" | grep -Fq "SETUP_NATIVE_PG_OK" \
  && ! printf '%s\n' "$NATIVE_PG_LOG" | grep -Fq "MockSecretPass1234567890" \
  && check "setup_native_postgres creates extensions via real pg_admin_psql without stdout pollution or password leak" ok \
  || check "setup_native_postgres creates extensions via real pg_admin_psql without stdout pollution or password leak" fail

# Re-running setup_native_postgres when role + db already exist must detect role_now=1 / db_now=1 (no duplicate CREATE ROLE / createdb)
NATIVE_PG_RERUN_LOG="$( (
  PG_MOCK_ROOT="$TMP_HOME/native-pg-rerun"
  BIN_DIR="$PG_MOCK_ROOT/bin"
  DATA_DIR="$PG_MOCK_ROOT/data"
  mkdir -p "$BIN_DIR" "$DATA_DIR"
  printf '#!/usr/bin/env bash\nexit 0\n' >"$BIN_DIR/sfoltire"
  chmod +x "$BIN_DIR/sfoltire"
  OS="linux"
  AUTO_FLOW=1
  INPUT=""
  have() {
    case "$1" in
      psql|sudo) return 0 ;;
      *) command -v "$1" >/dev/null 2>&1 ;;
    esac
  }
  id() { [ "${1:-}" = "-u" ] && printf '1000\n' || command id "$@"; }
  pg17_pgvector_installed() { return 0; }
  port_open() { [ "${2:-}" = "5432" ]; }
  psql() {
    if [ "${1:-}" = "--version" ]; then printf 'psql (PostgreSQL) 17.4\n'; return 0; fi
    printf '1\n'
  }
  sudo() {
    if [ "${1:-}" = "-u" ] && [ "${2:-}" = "postgres" ]; then
      shift 2
      case "${1:-}" in
        psql)
          shift
          case "$*" in
            *"CREATE ROLE"*) printf 'DUP_CREATE_ROLE\n' >&2; return 1 ;;
            *"ALTER ROLE"*) printf 'SYNCED_ALTER_ROLE\n' >&2; return 0 ;;
            *"pg_roles"*) printf '1\n' ;;
            *"pg_database"*) printf '1\n' ;;
            *"pg_available_extensions"*) printf '1\n' ;;
          esac
          return 0
          ;;
        createdb)
          printf 'DUP_CREATEDB\n' >&2
          return 1
          ;;
      esac
    fi
    return 0
  }
  setup_native_postgres && printf 'RERUN_OK\n'
) 2>&1 )"
printf '%s\n' "$NATIVE_PG_RERUN_LOG" | grep -Fq "SYNCED_ALTER_ROLE" \
  && printf '%s\n' "$NATIVE_PG_RERUN_LOG" | grep -Fq "RERUN_OK" \
  && ! printf '%s\n' "$NATIVE_PG_RERUN_LOG" | grep -Fq "DUP_CREATE_ROLE" \
  && ! printf '%s\n' "$NATIVE_PG_RERUN_LOG" | grep -Fq "DUP_CREATEDB" \
  && check "setup_native_postgres re-run detects existing role/db and syncs password cleanly" ok \
  || check "setup_native_postgres re-run detects existing role/db and syncs password cleanly" fail

REC_LINUX_DOCKER="$( (
  OS="linux"; ASSET="sfoltire-linux-x86_64.tar.gz"
  PREFLIGHT_DOCKER_STATE="permission_denied"; PREFLIGHT_PG_PORTS=""; PREFLIGHT_PG17_CLI=0
  recommend_install_action
) )"
[ "$REC_LINUX_DOCKER" = "docker" ] \
  && check "recommend_install_action picks docker on Ubuntu even with socket permission_denied" ok \
  || check "recommend_install_action picks docker on Ubuntu even with socket permission_denied" fail

REC_MAC_BREW="$( (
  OS="macos"; ASSET="sfoltire-macos-arm64.tar.gz"
  PREFLIGHT_DOCKER_STATE="missing"
  have() { [ "$1" = "brew" ]; }
  [ ! -d "/Applications/Docker.app" ] || true
  recommend_install_action
) )"
if [ ! -d "/Applications/Docker.app" ]; then
  [ "$REC_MAC_BREW" = "native" ] \
    && check "recommend_install_action picks native Homebrew stack on macOS without Docker" ok \
    || check "recommend_install_action picks native Homebrew stack on macOS without Docker" fail
fi

# NO_COLOR / non-TTY ASCII fallback vs TTY Unicode Braille banner
ASCII_BANNER="$( (
  export NO_COLOR=1
  export SFOLTIRE_FORCE_TTY=1
  export LANG="en_US.UTF-8"
  init_ui_theme
  render_banner
) )"
printf '%s\n' "$ASCII_BANNER" | grep -Fq "| S |  sfoltire" \
  && ! printf '%s\n' "$ASCII_BANNER" | grep -Fq "⠏" \
  && check "NO_COLOR forces clean ASCII banner without Braille or ANSI codes" ok \
  || check "NO_COLOR forces clean ASCII banner without Braille or ANSI codes" fail

PIPE_BANNER="$( (
  unset NO_COLOR
  export SFOLTIRE_FORCE_TTY=0
  export LANG="en_US.UTF-8"
  init_ui_theme
  render_banner
) )"
printf '%s\n' "$PIPE_BANNER" | grep -Fq "| S |  sfoltire" \
  && check "non-TTY stdout forces clean ASCII banner" ok \
  || check "non-TTY stdout forces clean ASCII banner" fail

UNICODE_BANNER="$( (
  unset NO_COLOR
  export SFOLTIRE_FORCE_TTY=1
  export TERM="xterm-256color"
  export LANG="en_US.UTF-8"
  init_ui_theme
  render_banner
) )"
printf '%s\n' "$UNICODE_BANNER" | grep -Fq "⠏" \
  && check "TTY UTF-8 without NO_COLOR renders Braille emblem" ok \
  || check "TTY UTF-8 without NO_COLOR renders Braille emblem" fail

# choose_upstream_port: interactive selection with 2+ LLM ports never pollutes CHOSEN_UPSTREAM_PORT with prompt text
MULTI_PORT_PICK="$( (
  PORT_INPUT="$TMP_HOME/port-input.txt"
  printf '11434\n' >"$PORT_INPUT"
  INPUT="$PORT_INPUT"
  llm_ports() { printf '8080 11434'; }
  choose_upstream_port >/dev/null
  printf '%s' "$CHOSEN_UPSTREAM_PORT"
) )"
[ "$MULTI_PORT_PICK" = "11434" ] \
  && check "choose_upstream_port sets clean numeric port when multiple LLMs are active" ok \
  || check "choose_upstream_port sets clean numeric port when multiple LLMs are active" fail

# repair_native_env_defaults fills missing bind/upstream and replaces Docker hostnames with 127.0.0.1
NATIVE_ENV_TEST="$TMP_HOME/repair-native.env"
printf 'SFOLTIRE_UPSTREAM=http://host.docker.internal:8080/v1\n' >"$NATIVE_ENV_TEST"
repair_native_env_defaults "$NATIVE_ENV_TEST" 11434 >/dev/null
[ "$(env_value_of "$NATIVE_ENV_TEST" SFOLTIRE_BIND)" = "127.0.0.1:8083" ] \
  && [ "$(env_value_of "$NATIVE_ENV_TEST" SFOLTIRE_UPSTREAM)" = "http://127.0.0.1:11434/v1" ] \
  && [ "$(env_value_of "$NATIVE_ENV_TEST" SFOLTIRE_UPSTREAM_MAX_CTX)" = "0" ] \
  && check "repair_native_env_defaults replaces host.docker.internal and sets bind/max_ctx defaults" ok \
  || check "repair_native_env_defaults replaces host.docker.internal and sets bind/max_ctx defaults" fail

# ensure_docker_env_password rotates CHANGE_ME and preserves existing real passwords
DOCKER_ENV_TEST="$TMP_HOME/docker-pw.env"
printf 'DATABASE_URL=postgres://sfoltire:CHANGE_ME@127.0.0.1:5433/sfoltire\nSFOLTIRE_PG_PASSWORD=CHANGE_ME\n' >"$DOCKER_ENV_TEST"
ensure_docker_env_password "$DOCKER_ENV_TEST" >/dev/null
NEW_DK_PW="$(env_value_of "$DOCKER_ENV_TEST" SFOLTIRE_PG_PASSWORD)"
NEW_DK_DB="$(env_value_of "$DOCKER_ENV_TEST" DATABASE_URL)"
[ "${#NEW_DK_PW}" -eq 24 ] && [ "$NEW_DK_PW" != "CHANGE_ME" ] \
  && printf '%s' "$NEW_DK_DB" | grep -Fq "$NEW_DK_PW" \
  && ! printf '%s' "$NEW_DK_DB" | grep -Fq "CHANGE_ME" \
  && check "ensure_docker_env_password rotates CHANGE_ME in both SFOLTIRE_PG_PASSWORD and DATABASE_URL" ok \
  || check "ensure_docker_env_password rotates CHANGE_ME in both SFOLTIRE_PG_PASSWORD and DATABASE_URL" fail
ensure_docker_env_password "$DOCKER_ENV_TEST" >/dev/null
[ "$(env_value_of "$DOCKER_ENV_TEST" SFOLTIRE_PG_PASSWORD)" = "$NEW_DK_PW" ] \
  && check "ensure_docker_env_password preserves an already-configured password" ok \
  || check "ensure_docker_env_password preserves an already-configured password" fail

# render_ready_box in native mode explains missing Docker embedder sidecar + reboot + PATH
READY_NATIVE_OUT="$( (
  OS="linux"
  BIN_DIR="$TMP_HOME/not-on-path-bin"
  UI_UNICODE=0
  port_open() { return 1; }
  render_ready_box "native" "http://127.0.0.1:8080/v1" "12"
) )"
printf '%s\n' "$READY_NATIVE_OUT" | grep -Fq "does not run a Docker embedder sidecar" \
  && printf '%s\n' "$READY_NATIVE_OUT" | grep -Fq "Settings" \
  && printf '%s\n' "$READY_NATIVE_OUT" | grep -Fq "after reboot" \
  && printf '%s\n' "$READY_NATIVE_OUT" | grep -Fq 'export PATH="$HOME/.local/bin:$PATH"' \
  && check "render_ready_box native mode surfaces sidecar, 1-click embedder, reboot, and PATH hints" ok \
  || check "render_ready_box native mode surfaces sidecar, 1-click embedder, reboot, and PATH hints" fail

# gateway_health_db_ok checks db_ok=true accurately
GW_HEALTH_OK="$( (
  have() { [ "$1" = "curl" ]; }
  curl() { printf '{"ok":true,"db_ok":true}\n'; }
  gateway_health_db_ok && printf 'yes' || printf 'no'
) )"
GW_HEALTH_BAD="$( (
  have() { [ "$1" = "curl" ]; }
  curl() { printf '{"ok":false,"db_ok":false}\n'; }
  gateway_health_db_ok && printf 'yes' || printf 'no'
) )"
[ "$GW_HEALTH_OK" = "yes" ] && [ "$GW_HEALTH_BAD" = "no" ] \
  && check "gateway_health_db_ok distinguishes db_ok=true from db_ok=false" ok \
  || check "gateway_health_db_ok distinguishes db_ok=true from db_ok=false" fail

if [ "$FAILURES" -ne 0 ]; then
  printf 'FAILURES: %s\n' "$FAILURES"
  exit 1
fi
printf 'all install-sh tests passed\n'
