#!/usr/bin/env bash
# sfoltire installer for Linux and macOS.
#
# One line (inspect first if you prefer):
#   curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.sh | bash
#   curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.sh -o install.sh
#   less install.sh && bash install.sh
#
# The binary goes to ~/.local/bin (no sudo). Package installs run only after an
# explicit confirmation; the installer never runs sudo behind your back.
#
# Every menu and prompt accepts `b` (back) and every menu accepts `q` (quit).
set -euo pipefail

REPO="jonidimo/sfoltire"
RAW="https://raw.githubusercontent.com/${REPO}/main"
API="https://api.github.com/repos/${REPO}/releases/latest"
BIN_DIR="${HOME}/.local/bin"
DATA_DIR="${HOME}/.sfoltire"
WEB_UI="http://127.0.0.1:8083"
DOCKER_DESKTOP_URL="https://www.docker.com/products/docker-desktop/"
DOCKER_ENGINE_URL="https://docs.docker.com/engine/install/"
LLAMACPP_URL="https://github.com/ggml-org/llama.cpp/releases"
COMPOSE_URL="https://docs.docker.com/compose/install/"
OLLAMA_URL="https://ollama.com/download"
LMSTUDIO_URL="https://lmstudio.ai/"
FFMPEG_URL="https://ffmpeg.org/download.html"
POSTGRES_URL="https://www.postgresql.org/download/"

# -- output & visual theme (zero external CLI deps) -----------------------
C_TEAL=""
C_OK=""
C_WARN=""
C_DIM=""
C_BOLD=""
C_RST=""
UI_UNICODE=0
AUTO_FLOW=0
DOCKER_NEEDS_SUDO=0
DOCKER_SUDO_NOTE=0
COMPOSE_MODE=""

should_use_unicode_banner() {
  # Honor NO_COLOR (any set value, including empty, disables color/unicode flair).
  if [ -n "${NO_COLOR+x}" ]; then return 1; fi
  if [ "${TERM:-}" = "dumb" ]; then return 1; fi
  if [ "${SFOLTIRE_FORCE_TTY:-0}" != "1" ] && [ ! -t 1 ]; then return 1; fi
  local loc="${LC_ALL:-${LC_CTYPE:-${LANG:-}}}"
  case "$loc" in
    *[Uu][Tt][Ff]-8*|*[Uu][Tt][Ff]8*) return 0 ;;
    C|POSIX) return 1 ;;
  esac
  # Modern macOS and Linux interactive TTYs default to UTF-8 when unset.
  return 0
}

init_ui_theme() {
  C_TEAL=""
  C_OK=""
  C_WARN=""
  C_DIM=""
  C_BOLD=""
  C_RST=""
  UI_UNICODE=0
  if should_use_unicode_banner; then
    UI_UNICODE=1
    case "${COLORTERM:-}" in
      *truecolor*|*24bit*) C_TEAL="$(printf '\033[38;2;94;234;212m')" ;;
      *)                   C_TEAL="$(printf '\033[1;36m')" ;;
    esac
    C_OK="$(printf '\033[32m')"
    C_WARN="$(printf '\033[33m')"
    C_DIM="$(printf '\033[2m')"
    C_BOLD="$(printf '\033[1m')"
    C_RST="$(printf '\033[0m')"
  fi
}

say()  { printf '%s\n' "$*"; }
step() { printf '\n%s== %s ==%s\n' "$C_TEAL" "$*" "$C_RST"; }
step_n() { # step_n CUR TOTAL TITLE
  local cur=$1 total=$2
  shift 2
  printf '\n%s[%s/%s]%s %s%s%s\n' "$C_TEAL" "$cur" "$total" "$C_RST" "$C_BOLD" "$*" "$C_RST"
}
ok()   { printf '  %s[ok]%s %s\n' "$C_OK" "$C_RST" "$*"; }
warn() { printf '  %s[!!]%s %s\n' "$C_WARN" "$C_RST" "$*"; }
info() { printf '  %s--%s   %s\n' "$C_DIM" "$C_RST" "$*"; }
die()  { printf 'error: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

render_banner() {
  if [ "$UI_UNICODE" -eq 1 ]; then
    printf '\n'
    printf '  %s╭───╮%s\n' "$C_TEAL" "$C_RST"
    printf '  %s│ ⠏ │%s  %ssfoltire%s  %s·  offline context gateway & truth ledger%s\n' "$C_TEAL" "$C_RST" "$C_BOLD" "$C_RST" "$C_DIM" "$C_RST"
    printf '  %s╰───╯%s  %sYour AI App → sfoltire (:8083) → Your Local AI%s\n' "$C_TEAL" "$C_RST" "$C_DIM" "$C_RST"
  else
    printf '\n'
    printf '  +---+\n'
    printf '  | S |  sfoltire  -  offline context gateway & truth ledger\n'
    printf '  +---+  Your AI App -> sfoltire (:8083) -> Your Local AI\n'
  fi
}

render_ready_box() { # render_ready_box MODE UPSTREAM_URL [ELAPSED_SECS]
  local mode="${1:-ready}" upstream="${2:-configured in .env}" elapsed="${3:-}"
  local proxy_url="${WEB_UI}/v1" mcp_url="${WEB_UI}/mcp"
  printf '\n'
  if [ "$UI_UNICODE" -eq 1 ]; then
    printf '  %s╭──────────────────────────────────────────────────────────────╮%s\n' "$C_TEAL" "$C_RST"
    printf '  %s│%s  %sReady%s (%s)%s\n' "$C_TEAL" "$C_RST" "$C_BOLD" "$C_RST" "$mode" "${elapsed:+ · ${elapsed}s}"
    printf '  %s├──────────────────────────────────────────────────────────────┤%s\n' "$C_TEAL" "$C_RST"
    printf '  %s│%s  Web UI       : %s%s%s\n' "$C_TEAL" "$C_RST" "$C_TEAL" "$WEB_UI" "$C_RST"
    printf '  %s│%s  OpenAI Proxy : %s%s%s\n' "$C_TEAL" "$C_RST" "$C_BOLD" "$proxy_url" "$C_RST"
    printf '  %s│%s                 (paste into OpenCode / Pi / Cherry Studio)\n' "$C_TEAL" "$C_RST"
    printf '  %s│%s  Claude Code  : %s  +  MCP %s\n' "$C_TEAL" "$C_RST" "$WEB_UI" "$mcp_url"
    printf '  %s│%s  Upstream LLM : %s\n' "$C_TEAL" "$C_RST" "$upstream"
    printf '  %s╰──────────────────────────────────────────────────────────────╯%s\n' "$C_TEAL" "$C_RST"
  else
    printf '  +--------------------------------------------------------------+\n'
    printf '  |  Ready (%s)%s\n' "$mode" "${elapsed:+ - ${elapsed}s}"
    printf '  +--------------------------------------------------------------+\n'
    printf '  |  Web UI       : %s\n' "$WEB_UI"
    printf '  |  OpenAI Proxy : %s\n' "$proxy_url"
    printf '  |                 (paste into OpenCode / Pi / Cherry Studio)\n'
    printf '  |  Claude Code  : %s  +  MCP %s\n' "$WEB_UI" "$mcp_url"
    printf '  |  Upstream LLM : %s\n' "$upstream"
    printf '  +--------------------------------------------------------------+\n'
  fi
  if [ "$DOCKER_SUDO_NOTE" -eq 1 ]; then
    info "run 'newgrp docker' or log out/in to run docker without sudo"
  fi
  if [ "$mode" = "Docker Compose" ] && [ -n "${PREFLIGHT_HARNESSES:-}" ]; then
    info "open Web UI -> Connect Clients to copy ready-to-paste config for: $PREFLIGHT_HARNESSES"
  fi
  if [ "$mode" = "native" ]; then
    if ! port_open 127.0.0.1 8082; then
      info "native mode does not run a Docker embedder sidecar (3-leg search is active immediately)"
      info "install a 1024d local embedder in 1 click at ${WEB_UI} -> Settings (or installer menu [4])"
    fi
    if [ "$OS" = "linux" ]; then
      info "after reboot: PostgreSQL 17 starts automatically; restart the gateway with: $BIN_DIR/sfoltire serve"
    fi
    case ":${PATH}:" in
      *":${BIN_DIR}:"*) ;;
      *) info "to run 'sfoltire' directly, add to your shell profile: export PATH=\"\$HOME/.local/bin:\$PATH\"" ;;
    esac
  fi
}

# -- input (works under `curl | bash`) ------------------------------------
INPUT=""
if [ -t 0 ]; then
  INPUT=/dev/stdin
elif [ -r /dev/tty ] && { : </dev/tty; } 2>/dev/null; then
  INPUT=/dev/tty
fi
RECORDED_TOOLS_FILE="${HOME}/.local/state/sfoltire/installed-by-sfoltire.json"
REPLY=""
NAV=ok
PAUSE_SKIP=0

trim() {
  if [ $# -gt 0 ]; then
    printf '%s' "$1" | tr -d '\r' | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//'
  else
    tr -d '\r' | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//'
  fi
}
lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }

# ask PROMPT [DEFAULT] -> REPLY. NAV is one of ok, skip, back, quit.
ask() {
  REPLY="${2:-}"
  NAV=ok
  [ -n "$INPUT" ] || { NAV=skip; return 0; }
  printf '%s' "$1"
  local line="" rc=0
  IFS= read -r line <"$INPUT" || rc=$?
  if [ "$rc" -ne 0 ] && [ -z "$line" ]; then
    # EOF on an interactive input (Ctrl-D) or a closed pipe: leave cleanly
    # instead of replaying prompts forever with the default answer. A final
    # answer without a trailing newline still counts (rc != 0, line set).
    NAV=quit
    return 0
  fi
  line="$(trim "$line")"
  [ -n "$line" ] && REPLY="$line"
  case "$(lower "$REPLY")" in
    b|back) NAV=back ;;
    q|quit) NAV=quit ;;
  esac
  # The main loop skips its pause after an option whose last answer was an
  # explicit back, so `b` always returns immediately to the parent menu.
  if [ "$NAV" = "back" ]; then PAUSE_SKIP=1; else PAUSE_SKIP=0; fi
  return 0
}

# confirm PROMPT -> 0 yes, 1 no, 2 back. `q` leaves the script cleanly.
confirm() {
  ask "$1 [y/N] (b=back, q=quit): " "n"
  case "$NAV" in
    quit) say ""; info "canceled: exiting the installer"; exit 0 ;;
    back) return 2 ;;
  esac
  case "$(lower "$REPLY")" in y|yes) return 0 ;; esac
  return 1
}

# confirm_yes PROMPT -> 0 yes (default on Enter), 1 no, 2 back.
confirm_yes() {
  ask "$1 [Y/n] (b=back, q=quit): " "y"
  case "$NAV" in
    quit) say ""; info "canceled: exiting the installer"; exit 0 ;;
    back) return 2 ;;
  esac
  case "$(lower "$REPLY")" in n|no) return 1 ;; esac
  return 0
}

# Returns 0 when the last prompt asked to go back; quits on `q`; else 1.
nav_back_or_quit() {
  case "$NAV" in
    quit) say ""; info "canceled: exiting the installer"; exit 0 ;;
    back) return 0 ;;
  esac
  return 1
}

pause() {
  [ -n "$INPUT" ] || return 0
  ask "press Enter to continue (b = back to the menu, q = quit): " ""
  case "$NAV" in quit) return 1 ;; esac
  return 0
}

# -- platform -------------------------------------------------------------
OS=""
ARCH=""
ASSET=""
DISTRO=""
DISTRO_VERSION=""

detect_platform() {
  case "$(uname -s)" in
    Linux)  OS=linux ;;
    Darwin) OS=macos ;;
    *) die "unsupported OS: $(uname -s). Use Docker Compose or the Windows installer." ;;
  esac
  case "$(uname -m)" in
    x86_64|amd64) ARCH=x86_64 ;;
    arm64|aarch64) ARCH=arm64 ;;
    *) ARCH="$(uname -m)" ;;
  esac
  if [ "$OS" = linux ] && [ "$ARCH" = x86_64 ]; then
    ASSET="sfoltire-linux-x86_64.tar.gz"
  elif [ "$OS" = macos ] && [ "$ARCH" = arm64 ]; then
    ASSET="sfoltire-macos-arm64.tar.gz"
  fi
  if [ "$OS" = linux ] && [ -r /etc/os-release ]; then
    # shellcheck disable=SC1091
    . /etc/os-release
    DISTRO="${ID:-linux}"
    DISTRO_VERSION="${VERSION_ID:-}"
  fi
}

port_open() { # port_open HOST PORT
  if have nc; then
    nc -z -w 1 "$1" "$2" >/dev/null 2>&1 && return 0
  fi
  # bash's /dev/tcp works without nc (and covers nc variants lacking -z).
  (exec 3<>"/dev/tcp/$1/$2") 2>/dev/null
}

wait_for_port() { # wait_for_port HOST PORT [SECONDS]
  local host=$1 port=$2 tries=${3:-30} i=0 start tick=15
  start="$SECONDS"
  while [ "$i" -lt "$tries" ]; do
    if port_open "$host" "$port"; then return 0; fi
    i=$((i + 1))
    # Elapsed-seconds tick every 15s: a silent multi-second wait looks frozen.
    if [ $((SECONDS - start)) -ge "$tick" ]; then
      info "still waiting for ${host}:${port}... $((SECONDS - start))s"
      tick=$((tick + 15))
    fi
    sleep 1
  done
  return 1
}

llm_ports() {
  local found="" port
  for port in 8080 1234 11434 5000; do
    if port_open 127.0.0.1 "$port"; then found="$found $port"; fi
  done
  printf '%s' "${found# }"
}

harness_list() {
  local found=""
  if [ -f "$HOME/.config/opencode/opencode.json" ] || [ -f "$HOME/.config/opencode/opencode.jsonc" ] || have opencode; then
    found="$found opencode"
  fi
  if [ -f "$HOME/.claude.json" ] || [ -d "$HOME/.claude" ] || have claude; then
    found="$found claude"
  fi
  if [ -d "$HOME/.pi/agent" ] || have pi; then found="$found pi"; fi
  if [ -d "$HOME/.gentle-shell/agent" ] || [ -d "$HOME/.gentle-shell" ] || have gentle-shell; then
    found="$found gentle-shell"
  fi
  if [ -f "$HOME/.hermes/config.yaml" ]; then found="$found hermes"; fi
  if [ -f "$HOME/.cursor/mcp.json" ] || [ -d "$HOME/.cursor" ]; then found="$found cursor"; fi
  if [ -d "$HOME/.gemini/antigravity" ]; then found="$found antigravity"; fi
  printf '%s' "${found# }"
}

ensure_macos_pg17_path() {
  # postgresql@17 is keg-only in Homebrew: prepend its bin/ whenever present so
  # preflight, tool_present, and setup_native_postgres see psql/createdb/pg_config.
  if [ "$OS" = "macos" ] && have brew; then
    local brew_prefix=""
    brew_prefix="$(brew --prefix postgresql@17 2>/dev/null || true)"
    if [ -n "$brew_prefix" ] && [ -d "$brew_prefix/bin" ]; then
      case ":${PATH}:" in
        *":${brew_prefix}/bin:"*) ;;
        *) PATH="${brew_prefix}/bin:${PATH}"; export PATH ;;
      esac
    fi
  fi
}

detect_ram_mb() {
  local kb="" bytes=""
  if [ "$OS" = "linux" ] && [ -r /proc/meminfo ]; then
    kb="$(awk '/^MemTotal:/ { print $2; exit }' /proc/meminfo 2>/dev/null || true)"
    case "$kb" in ''|*[!0-9]*) ;; *) printf '%s' "$((kb / 1024))"; return 0 ;; esac
  elif [ "$OS" = "macos" ] && have sysctl; then
    bytes="$(sysctl -n hw.memsize 2>/dev/null || true)"
    case "$bytes" in ''|*[!0-9]*) ;; *) printf '%s' "$((bytes / 1048576))"; return 0 ;; esac
  fi
  printf '0'
}

detect_disk_free_mb() { # detect_disk_free_mb [PATH] -> integer MB or -1
  local target="${1:-$HOME}" mb="" kb=""
  while [ -n "$target" ] && [ ! -d "$target" ] && [ "$target" != "/" ]; do
    target="$(dirname "$target")"
  done
  [ -d "$target" ] || target="."
  mb="$(df -Pm "$target" 2>/dev/null | awk 'NR==2 { print $4 }' || true)"
  case "$mb" in
    ''|*[!0-9]*)
      kb="$(df -Pk "$target" 2>/dev/null | awk 'NR==2 { print $4 }' || true)"
      case "$kb" in ''|*[!0-9]*) printf '%s' "-1" ;; *) printf '%s' "$((kb / 1024))" ;; esac
      ;;
    *) printf '%s' "$mb" ;;
  esac
}

check_disk_space_mb() { # check_disk_space_mb FREE_MB [MIN_MB=2048] -> ok | low | unknown
  local free="${1:--1}" req="${2:-2048}"
  case "$free" in
    ''|-*|*[!0-9]*) printf 'unknown'; return 0 ;;
  esac
  if [ "$free" -lt "$req" ]; then
    printf 'low'
  else
    printf 'ok'
  fi
}

check_ram_mb() { # check_ram_mb RAM_MB [ADVISORY_MB=8192] -> ok | low | unknown
  local ram="${1:-0}" req="${2:-8192}"
  case "$ram" in
    ''|0|*[!0-9]*) printf 'unknown'; return 0 ;;
  esac
  if [ "$ram" -lt "$req" ]; then
    printf 'low'
  else
    printf 'ok'
  fi
}

format_gb_from_mb() { # format_gb_from_mb MB -> "15.6 GB"
  local mb="${1:-0}"
  case "$mb" in
    ''|-*|0|*[!0-9]*) printf 'n/a'; return 0 ;;
  esac
  awk -v m="$mb" 'BEGIN { printf "%.1f GB", m / 1024.0 }'
}

classify_docker_error() { # classify_docker_error STDERR -> permission_denied | daemon_down | other
  local msg
  msg="$(lower "${1:-}")"
  case "$msg" in
    *"permission denied"*)
      printf 'permission_denied'
      ;;
    *"cannot connect to the docker daemon"*|*"is the docker daemon running"*|*"error during connect"*|*"connection refused"*)
      printf 'daemon_down'
      ;;
    *)
      printf 'other'
      ;;
  esac
}

PREFLIGHT_RAM_MB=0
PREFLIGHT_DISK_MB=-1
PREFLIGHT_DISK_STATE="unknown"
PREFLIGHT_RAM_STATE="unknown"
PREFLIGHT_DOCKER_STATE="missing"
PREFLIGHT_COMPOSE_OK=0
PREFLIGHT_PG_PORTS=""
PREFLIGHT_PG17_CLI=0
PREFLIGHT_LLM_PORTS=""
PREFLIGHT_HARNESSES=""

run_preflight() {
  ensure_macos_pg17_path
  PREFLIGHT_RAM_MB="$(detect_ram_mb)"
  PREFLIGHT_DISK_MB="$(detect_disk_free_mb "$DATA_DIR")"
  PREFLIGHT_DISK_STATE="$(check_disk_space_mb "$PREFLIGHT_DISK_MB" 2048)"
  PREFLIGHT_RAM_STATE="$(check_ram_mb "$PREFLIGHT_RAM_MB" 8192)"
  PREFLIGHT_DOCKER_STATE="missing"
  PREFLIGHT_COMPOSE_OK=0
  if have docker; then
    local derr="" drc=0
    if have timeout; then
      derr="$(timeout 6 docker info 2>&1 >/dev/null)" || drc=$?
    else
      derr="$(docker info 2>&1 >/dev/null)" || drc=$?
    fi
    if [ "$drc" -eq 0 ]; then
      PREFLIGHT_DOCKER_STATE="ready"
    else
      case "$(classify_docker_error "$derr")" in
        permission_denied) PREFLIGHT_DOCKER_STATE="permission_denied" ;;
        *)
          if docker_service_is_inactive; then
            PREFLIGHT_DOCKER_STATE="service_inactive"
          else
            PREFLIGHT_DOCKER_STATE="daemon_down"
          fi
          ;;
      esac
    fi
    if docker compose version >/dev/null 2>&1 || docker_compose_v2_standalone_ok; then
      PREFLIGHT_COMPOSE_OK=1
    fi
  fi
  PREFLIGHT_PG_PORTS=""
  if port_open 127.0.0.1 5432; then PREFLIGHT_PG_PORTS="${PREFLIGHT_PG_PORTS} :5432"; fi
  if port_open 127.0.0.1 5433; then PREFLIGHT_PG_PORTS="${PREFLIGHT_PG_PORTS} :5433"; fi
  PREFLIGHT_PG_PORTS="${PREFLIGHT_PG_PORTS# }"
  PREFLIGHT_PG17_CLI=0
  if have psql && pg_is_17 "$(psql --version 2>/dev/null)"; then
    PREFLIGHT_PG17_CLI=1
  fi
  PREFLIGHT_LLM_PORTS="$(llm_ports)"
  PREFLIGHT_HARNESSES="$(harness_list)"
}

recommend_install_action() {
  # Prints "docker" or "native" based on OS and preflight state.
  if [ "$OS" = "macos" ]; then
    if [ "$PREFLIGHT_DOCKER_STATE" = "ready" ] || [ -d "/Applications/Docker.app" ]; then
      printf 'docker'
      return 0
    fi
    if have brew && [ -n "$ASSET" ]; then
      printf 'native'
      return 0
    fi
    printf 'docker'
    return 0
  fi
  # Linux: if Docker is missing, prebuilt binary exists, and PG17 is already
  # listening locally, native avoids installing Docker needlessly.
  if [ "$PREFLIGHT_DOCKER_STATE" = "missing" ] && [ -n "$ASSET" ] \
     && [ -n "$PREFLIGHT_PG_PORTS" ] && [ "$PREFLIGHT_PG17_CLI" -eq 1 ]; then
    printf 'native'
    return 0
  fi
  printf 'docker'
}

header() {
  init_ui_theme
  run_preflight
  render_banner

  local os_cell ram_cell docker_cell pg_part llm_cell harness_part
  os_cell="${OS}/${ARCH}${DISTRO:+ (${DISTRO}${DISTRO_VERSION:+ ${DISTRO_VERSION}})}"
  ram_cell="$(format_gb_from_mb "$PREFLIGHT_RAM_MB") RAM / $(format_gb_from_mb "$PREFLIGHT_DISK_MB") free"

  case "$PREFLIGHT_DOCKER_STATE" in
    ready)
      if [ "$PREFLIGHT_COMPOSE_OK" -eq 1 ]; then docker_cell="Docker + Compose v2 ready"
      else docker_cell="Docker ready (Compose v2 missing)"; fi
      ;;
    permission_denied) docker_cell="Docker up (socket needs sudo/group)" ;;
    service_inactive)  docker_cell="Docker installed (service stopped)" ;;
    daemon_down)       docker_cell="Docker installed (daemon stopped)" ;;
    *)                 docker_cell="Docker not installed" ;;
  esac
  if [ -n "$PREFLIGHT_PG_PORTS" ]; then
    pg_part="PG ${PREFLIGHT_PG_PORTS}"
  elif [ "$PREFLIGHT_PG17_CLI" -eq 1 ]; then
    pg_part="psql 17 ready"
  else
    pg_part="PG none"
  fi
  docker_cell="${docker_cell} · ${pg_part}"

  if [ -n "$PREFLIGHT_LLM_PORTS" ]; then
    llm_cell="LLM :${PREFLIGHT_LLM_PORTS// / :}"
  else
    llm_cell="LLM none (:8080/:1234/:11434/:5000)"
  fi
  if [ -n "$PREFLIGHT_HARNESSES" ]; then
    harness_part="$PREFLIGHT_HARNESSES"
  else
    harness_part="no harness detected"
  fi

  say ""
  printf '  %s%-16s%s %-36s %s%-16s%s %s\n' \
    "$C_DIM" "OS / ARCH" "$C_RST" "$os_cell" \
    "$C_DIM" "RAM / DISK FREE" "$C_RST" "$ram_cell"
  printf '  %s%-16s%s %-36s %s%-16s%s %s\n' \
    "$C_DIM" "DOCKER / PG17" "$C_RST" "$docker_cell" \
    "$C_DIM" "LLM / HARNESSES" "$C_RST" "${llm_cell} · ${harness_part}"
  if port_open 127.0.0.1 8082; then
    info "embedder already listening on :8082"
  fi
  if [ "$PREFLIGHT_DISK_STATE" = "low" ]; then
    warn "low disk space: $(format_gb_from_mb "$PREFLIGHT_DISK_MB") free (< 2.0 GB recommended for images + Harrier-0.6B weights)"
  fi
  if [ "$PREFLIGHT_RAM_STATE" = "low" ]; then
    info "advisory: $(format_gb_from_mb "$PREFLIGHT_RAM_MB") total RAM detected (< 8.0 GB; prefer Q4_K_M embedder or /u/<alias>/v1 upstream)"
  fi
}

# -- download / verify ----------------------------------------------------
fetch() { # fetch URL OUT
  # NOTE: no `-s` on curl: the silent flag suppresses the progress bar, so
  # multi-MB downloads looked frozen. `-fSL` keeps failure + redirects and
  # shows the progress meter on stderr (TTY only; harmless when piped).
  if have curl; then
    curl -fSL "$1" -o "$2"
  elif have wget; then
    wget -qO "$2" "$1"
  else
    warn "need curl or wget"
    return 1
  fi
}

fetch_with_backup() { # fetch_with_backup URL OUT (keeps the first copy in OUT.bak)
  if [ -f "$2" ]; then
    [ -f "$2.bak" ] || cp "$2" "$2.bak"
    warn "updating $2 (backup: $2.bak)"
  fi
  fetch "$1" "$2"
}

set_env_value() { # set_env_value FILE KEY VALUE (creates FILE.bak once)
  local file=$1 key=$2 value=$3
  [ -f "$file" ] || return 1
  [ -f "$file.bak" ] || cp "$file" "$file.bak"
  if SFOLTIRE_ENV_KEY="$key" SFOLTIRE_ENV_VALUE="$value" awk '
    BEGIN { key = ENVIRON["SFOLTIRE_ENV_KEY"]; value = ENVIRON["SFOLTIRE_ENV_VALUE"]; done = 0 }
    index($0, key "=") == 1 { print key "=" value; done = 1; next }
    { print }
    END { if (!done) print key "=" value }
  ' "$file" >"$file.tmp" && mv "$file.tmp" "$file"; then
    return 0
  fi
  rm -f "$file.tmp"
  return 1
}

latest_tag() {
  local tmp
  tmp="$(mktemp)"
  fetch "$API" "$tmp" || { rm -f "$tmp"; return 1; }
  sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$tmp" | head -1
  rm -f "$tmp"
}

sha256_of() {
  if have sha256sum; then
    sha256sum "$1" | awk '{print $1}'
  elif have shasum; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    warn "need sha256sum or shasum"
    return 1
  fi
}

verify_sha() { # verify_sha FILE SHA256SUMS
  local file="$1" sums="$2" name want got
  name="$(basename "$file")"
  want="$(awk -v name="$name" '
    {
      sub(/\r$/, "")
      if (NF >= 2 && ($2 == name || $2 == "*" name)) {
        print tolower($1)
        exit
      }
    }
  ' "$sums" 2>/dev/null || true)"
  if ! printf '%s\n' "$want" | grep -Eq '^[0-9a-f]{64}$'; then
    warn "no valid SHA-256 checksum for $name in $(basename "$sums")"
    rm -f "$file"
    return 1
  fi
  got="$(sha256_of "$file" | tr '[:upper:]' '[:lower:]' | tr -d '\r')" || {
    rm -f "$file"
    return 1
  }
  if ! printf '%s\n' "$got" | grep -Eq '^[0-9a-f]{64}$' || [ "$want" != "$got" ]; then
    warn "SHA-256 mismatch for $name (expected $want, got $got)"
    rm -f "$file"
    return 1
  fi
  ok "SHA-256 verified: $name"
}

# -- package helpers ------------------------------------------------------
sudo_run() {
  if [ "$(id -u)" -eq 0 ]; then
    "$@"
    return
  fi
  have sudo || { warn "sudo is not available; run manually: $*" >&2; return 1; }
  info "running: sudo $*" >&2
  sudo "$@"
}

brew_install() {
  have brew || { warn "Homebrew is not installed: https://brew.sh"; return 1; }
  info "running: brew install $*"
  brew install "$@"
}

brew_install_cask() {
  have brew || { warn "Homebrew is not installed: https://brew.sh"; return 1; }
  info "running: brew install --cask $*"
  brew install --cask "$@"
}

# Record an external tool THIS installer installed (id = our tool key). The
# uninstaller offers to remove exactly these - never pre-existing tools.
record_external_tool() { # record_external_tool ID LABEL
  local id="$1" label="$2" dir tmp ids names cur_id cur_name i total first
  dir="$(dirname "$RECORDED_TOOLS_FILE")"
  mkdir -p "$dir" 2>/dev/null || return 0
  ids=""
  names=""
  if [ -f "$RECORDED_TOOLS_FILE" ]; then
    ids="$(grep '"id":' "$RECORDED_TOOLS_FILE" 2>/dev/null | sed 's/.*"id": *"\([^"]*\)".*/\1/' || true)"
    names="$(grep '"name":' "$RECORDED_TOOLS_FILE" 2>/dev/null | sed 's/.*"name": *"\([^"]*\)".*/\1/' || true)"
  fi
  case "
${ids}
" in
    *"
${id}
"*) return 0 ;;
  esac
  if [ -n "$ids" ]; then
    ids="${ids}
${id}"
    names="${names}
${label}"
  else
    ids="$id"
    names="$label"
  fi
  total="$(printf '%s\n' "$ids" | grep -c . || true)"
  tmp="$(mktemp)" || return 0
  {
    printf '[\n'
    first=1
    i=1
    while [ "$i" -le "$total" ]; do
      cur_id="$(printf '%s\n' "$ids" | sed -n "${i}p")"
      cur_name="$(printf '%s\n' "$names" | sed -n "${i}p")"
      if [ "$first" = "1" ]; then first=0; else printf ',\n'; fi
      printf '  {"id": "%s", "name": "%s"}' "$cur_id" "$cur_name"
      i=$((i + 1))
    done
    printf '\n]\n'
  } >"$tmp" && mv "$tmp" "$RECORDED_TOOLS_FILE"
  info "recorded externally installed tool: $id ($RECORDED_TOOLS_FILE)"
}

run_docker() {
  if [ "$DOCKER_NEEDS_SUDO" -eq 1 ]; then
    sudo_run docker "$@"
  else
    docker "$@"
  fi
}

docker_compose_v2_standalone_ok() {
  have docker-compose || return 1
  local ver=""
  ver="$(docker-compose version 2>/dev/null || docker-compose --version 2>/dev/null || true)"
  case "$ver" in
    *"version v2."*|"Docker Compose version v2."*|"Docker Compose version 2."*|"docker-compose version 2."*|*"version 2."*)
      return 0
      ;;
  esac
  return 1
}

docker_compose_ok() {
  if run_docker compose version >/dev/null 2>&1; then
    COMPOSE_MODE="plugin"
    return 0
  fi
  if docker_compose_v2_standalone_ok; then
    COMPOSE_MODE="standalone"
    return 0
  fi
  COMPOSE_MODE=""
  return 1
}

run_docker_compose() {
  if [ "$COMPOSE_MODE" = "standalone" ] || { [ -z "$COMPOSE_MODE" ] && ! run_docker compose version >/dev/null 2>&1 && docker_compose_v2_standalone_ok; }; then
    if [ "$DOCKER_NEEDS_SUDO" -eq 1 ]; then
      sudo_run docker-compose "$@"
    else
      docker-compose "$@"
    fi
    return $?
  fi
  run_docker compose "$@"
}

docker_info_stderr() { # captures stderr of `docker info`; returns docker exit code
  have docker || return 127
  if have timeout; then
    timeout 10 docker info 2>&1 >/dev/null
    return $?
  fi
  docker info 2>&1 >/dev/null
}

docker_daemon_ok() { # -> 0 when `run_docker info` answers (bounded where timeout exists)
  have docker || return 1
  if [ "$DOCKER_NEEDS_SUDO" -eq 1 ]; then
    if have timeout && [ "$(id -u)" -eq 0 ]; then
      timeout 10 docker info >/dev/null 2>&1
      return $?
    fi
    sudo_run docker info >/dev/null 2>&1
    return $?
  fi
  if have timeout; then
    timeout 10 docker info >/dev/null 2>&1
    return $?
  fi
  docker info >/dev/null 2>&1
}

docker_service_is_inactive() {
  [ "$OS" = "linux" ] || return 1
  have systemctl || return 1
  # Verify unit exists on systemd hosts and is not currently active.
  if systemctl list-unit-files docker.service 2>/dev/null | grep -q 'docker\.service'; then
    ! systemctl is-active --quiet docker 2>/dev/null
    return $?
  fi
  return 1
}

ensure_user_in_docker_group() {
  [ "$OS" = "linux" ] || return 0
  [ "$(id -u)" -ne 0 ] || return 0
  local target_user="${SUDO_USER:-${USER:-$(id -un 2>/dev/null || true)}}"
  [ -n "$target_user" ] || return 0
  if id -nG "$target_user" 2>/dev/null | tr ' ' '\n' | grep -qx 'docker'; then
    return 0
  fi
  if have usermod; then
    info "adding user '$target_user' to the 'docker' group for future shells"
    sudo_run usermod -aG docker "$target_user" || warn "could not add '$target_user' to docker group"
  fi
}

handle_docker_socket_permission() {
  warn "Docker socket permission denied (/var/run/docker.sock is not accessible in this shell)"
  ensure_user_in_docker_group
  DOCKER_NEEDS_SUDO=1
  DOCKER_SUDO_NOTE=1
  if ! docker_daemon_ok; then
    if [ "$OS" = "linux" ] && have systemctl; then
      info "enabling and starting docker.service..."
      sudo_run systemctl enable --now docker || true
    fi
  fi
  if docker_daemon_ok; then
    ok "Docker Engine reachable via sudo for this install step"
    info "run 'newgrp docker' or log out/in to run docker without sudo"
    return 0
  fi
  DOCKER_NEEDS_SUDO=0
  warn "Docker Engine is still unreachable via sudo"
  return 1
}

wait_docker_daemon() { # wait_docker_daemon SECONDS -> 0 once the daemon answers
  local tries=$(( (${1:-90} + 1) / 2 )) i=0 start tick=15 err="" rc=0
  start="$SECONDS"
  while [ "$i" -lt "$tries" ]; do
    if docker_daemon_ok; then return 0; fi
    rc=0
    err="$(docker_info_stderr)" || rc=$?
    if [ "$rc" -eq 0 ]; then return 0; fi
    if [ "$(classify_docker_error "$err")" = "permission_denied" ]; then
      handle_docker_socket_permission && return 0
    fi
    i=$((i + 1))
    # Elapsed-seconds tick every 15s: a silent 90s wait looks frozen.
    if [ $((SECONDS - start)) -ge "$tick" ]; then
      info "still waiting for the Docker daemon... $((SECONDS - start))s"
      tick=$((tick + 15))
    fi
    sleep 2 2>/dev/null || sleep 1
  done
  docker_daemon_ok
}

# Installed-but-not-running or socket permission denied: handle Ubuntu socket
# group membership and inactive docker.service cleanly before compose runs.
ensure_docker_daemon() {
  DOCKER_NEEDS_SUDO=0
  if docker_daemon_ok; then return 0; fi
  local err="" rc=0
  err="$(docker_info_stderr)" || rc=$?
  if [ "$rc" -eq 0 ]; then return 0; fi
  if [ "$(classify_docker_error "$err")" = "permission_denied" ]; then
    handle_docker_socket_permission && return 0
  fi

  if [ "$AUTO_FLOW" -eq 1 ]; then
    case "$OS" in
      linux)
        if have systemctl; then
          info "docker.service is inactive; enabling and starting it now..."
          sudo_run systemctl enable --now docker || warn "could not start docker.service"
          if wait_docker_daemon 90; then
            ok "Docker daemon is responding"
            return 0
          fi
        fi
        ;;
      macos)
        if [ -d "/Applications/Docker.app" ]; then
          info "starting Docker Desktop (accept its first-run prompt if shown)..."
          open -a Docker >/dev/null 2>&1 || true
          if wait_docker_daemon 90; then
            ok "Docker daemon is responding"
            return 0
          fi
        fi
        ;;
    esac
  fi

  while :; do
    if docker_service_is_inactive; then
      warn "docker.service is installed via systemd but currently stopped"
      say "  1) Enable and start docker.service now (sudo systemctl enable --now docker)"
    else
      warn "docker is installed but the engine is not running yet"
      say "  1) Launch Docker Desktop / start the Docker engine now and wait up to 90s"
      say "     (accept the first-run prompt if shown)"
    fi
    say "  b) back"
    ask "choose [1, b] (Enter = 1): " "1"
    if nav_back_or_quit; then return 1; fi
    case "$REPLY" in
      1)
        case "$OS" in
          macos)
            if [ -d "/Applications/Docker.app" ]; then
              info "starting Docker Desktop (accept its first-run prompt if shown)"
              open -a Docker >/dev/null 2>&1 || warn "could not launch Docker Desktop; start it manually"
            else
              warn "Docker Desktop not found in /Applications; start the Docker engine manually"
            fi
            ;;
          linux)
            if have systemctl; then
              info "enabling and starting docker.service"
              sudo_run systemctl enable --now docker || warn "could not start docker.service"
            else
              warn "no systemctl found; start the Docker engine manually"
            fi
            ;;
        esac
        if wait_docker_daemon 90; then
          ok "Docker daemon is responding"
          return 0
        fi
        warn "Docker daemon did not come online within 90s; start it and re-run this option"
        ;;
      *) warn "choose 1 or b" ;;
    esac
  done
}

open_url() {
  if [ "$OS" = macos ]; then
    open "$1" >/dev/null 2>&1 || true
  elif have xdg-open && { [ -n "${DISPLAY:-}" ] || [ -n "${WAYLAND_DISPLAY:-}" ]; }; then
    nohup xdg-open "$1" </dev/null >/dev/null 2>&1 &
  else
    info "open $1 in your browser"
  fi
}

# -- PostgreSQL hints -----------------------------------------------------
postgres_hints() {
  step "PostgreSQL 17 + pgvector"
  if have psql; then
    if grep -q 'PostgreSQL) 17\.' <<<"$(psql --version 2>/dev/null)"; then
      ok "$(psql --version 2>/dev/null | head -1)"
    else
      info "psql found but it is not PostgreSQL 17: $(psql --version 2>/dev/null | head -1) (menu option [5] installs 17)"
    fi
  fi
  if port_open 127.0.0.1 5433; then ok "a server is already listening on :5433"; return 0; fi
  if port_open 127.0.0.1 5432; then ok "a server is already listening on :5432"; return 0; fi

  case "$OS" in
    macos)
      info "native path: brew install postgresql@17 + pgvector v0.8.7 built from source (or menu option [5])"
      ;;
    linux)
      case "$DISTRO" in
        debian|ubuntu|linuxmint|pop)
          info "PGDG path: sudo apt install postgresql-17 postgresql-17-pgvector (or menu option [5])"
          ;;
        fedora|rhel|centos|rocky|almalinux)
          info "PGDG: sudo dnf install postgresql17-server postgresql17-pgvector (or menu option [5])"
          ;;
        arch|manjaro)
          info "sudo pacman -S postgresql pgvector (or menu option [5])"
          ;;
        *)
          info "install PostgreSQL 17 + pgvector with your package manager, or use option [1] (Docker)"
          ;;
      esac
      ;;
  esac
}

# -- namespace/config helpers --------------------------------------------
db_ready() { # db_ready BIN_DIR -> true unless `doctor` says the DB is unreachable
  local bin="$1/sfoltire" code=0
  [ -x "$bin" ] || return 0
  ( cd "$1" && "$bin" doctor >/dev/null 2>&1 </dev/null ) || code=$?
  [ "$code" -ne 2 ]
}

env_path() { # primary .env: native binary first, Docker stack as fallback
  if [ -f "$BIN_DIR/.env" ]; then printf '%s' "$BIN_DIR/.env"
  elif [ -f "$DATA_DIR/.env" ]; then printf '%s' "$DATA_DIR/.env"
  elif [ -x "$BIN_DIR/sfoltire" ]; then printf '%s' "$BIN_DIR/.env"
  else printf '%s' "$DATA_DIR/.env"; fi
}

env_stamp() { # env_stamp PATH -> mtime in seconds, empty when missing
  local p=$1
  [ -f "$p" ] || return 0
  if [ "$OS" = macos ]; then stat -f %m "$p" 2>/dev/null
  else stat -c %Y "$p" 2>/dev/null; fi
}

ensure_env_file() {
  local path=$1
  mkdir -p "$(dirname "$path")"
  if [ ! -f "$path" ]; then
    ( umask 077 && : >"$path" )
    info "created $path"
  fi
}

repair_native_env_defaults() { # repair_native_env_defaults ENV_FILE UPSTREAM_PORT
  local env_file="$1" port="${2:-8080}" cur_up="" auto_up=""
  ensure_env_file "$env_file"
  if [ -z "$(env_value_of "$env_file" SFOLTIRE_BIND)" ]; then
    set_env_value "$env_file" SFOLTIRE_BIND "127.0.0.1:8083" || true
  fi
  auto_up="http://127.0.0.1:${port}/v1"
  cur_up="$(env_value_of "$env_file" SFOLTIRE_UPSTREAM)"
  case "$cur_up" in
    ""|*host.docker.internal*|*host.containers.internal*)
      if set_env_value "$env_file" SFOLTIRE_UPSTREAM "$auto_up"; then
        ok "SFOLTIRE_UPSTREAM=$auto_up"
      fi
      ;;
  esac
  if [ -z "$(env_value_of "$env_file" SFOLTIRE_UPSTREAM_MAX_CTX)" ]; then
    set_env_value "$env_file" SFOLTIRE_UPSTREAM_MAX_CTX 0 || true
  fi
}

ensure_docker_env_password() { # ensure_docker_env_password ENV_FILE -> replaces CHANGE_ME with random 24-char password
  local env_file="$1" cur_pw="" new_pw="" cur_db="" enc_pw=""
  [ -f "$env_file" ] || return 1
  cur_pw="$(env_value_of "$env_file" SFOLTIRE_PG_PASSWORD)"
  case "$cur_pw" in
    ""|CHANGE_ME)
      new_pw="$(generate_pg_password)" || return 1
      set_env_value "$env_file" SFOLTIRE_PG_PASSWORD "$new_pw" || return 1
      cur_db="$(env_value_of "$env_file" DATABASE_URL)"
      case "$cur_db" in
        *CHANGE_ME*)
          enc_pw="$(urlencode_component "$new_pw")"
          set_env_value "$env_file" DATABASE_URL "${cur_db/CHANGE_ME/$enc_pw}" || true
          ;;
      esac
      ok "generated random SFOLTIRE_PG_PASSWORD in $env_file"
      ;;
  esac
  return 0
}

gateway_health_db_ok() { # gateway_health_db_ok [HEALTH_URL] -> 0 when /health reports db_ok=true
  local url="${1:-${WEB_UI}/health}" body=""
  if have curl; then
    body="$(curl -fsS --max-time 3 "$url" 2>/dev/null || true)"
  elif have wget; then
    body="$(wget -qO- -T 3 "$url" 2>/dev/null || true)"
  else
    return 1
  fi
  printf '%s' "$body" | grep -Eq '"db_ok"[[:space:]]*:[[:space:]]*true'
}

set_embed_env() { # set_embed_env FILE URL
  local path=$1 url=$2
  ensure_env_file "$path"
  if set_env_value "$path" SFOLTIRE_EMBED_URL "$url" &&
     set_env_value "$path" SFOLTIRE_EMBED_MODEL auto &&
     set_env_value "$path" SFOLTIRE_EMBED_DIM 1024; then
    ok "updated $path (SFOLTIRE_EMBED_URL=$url, SFOLTIRE_EMBED_MODEL=auto)"
    return 0
  fi
  warn "could not update $path"
  return 1
}

# -- llama.cpp ------------------------------------------------------------
llama_server_path() {
  local candidate
  if have llama-server; then command -v llama-server; return 0; fi
  for candidate in \
    "$HOME/.local/bin/llama-server" \
    /usr/local/bin/llama-server \
    /opt/homebrew/bin/llama-server \
    "$HOME/llama.cpp/build/bin/llama-server"; do
    if [ -x "$candidate" ]; then printf '%s\n' "$candidate"; return 0; fi
  done
  return 1
}

build_llama_cpp() {
  local dir="$DATA_DIR/llama.cpp" target ncpu
  have git || { warn "git is required to build llama.cpp"; return 1; }
  have cmake || { warn "cmake is required to build llama.cpp"; return 1; }
  if [ ! -d "$dir" ]; then
    info "cloning llama.cpp into $dir"
    git clone --depth 1 https://github.com/ggml-org/llama.cpp "$dir" || {
      warn "git clone failed"
      return 1
    }
  fi
  ncpu="$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)"
  info "configuring the build (this can take a while)"
  cmake -S "$dir" -B "$dir/build" -DCMAKE_BUILD_TYPE=Release || return 1
  cmake --build "$dir/build" --target llama-server -j "$ncpu" || return 1
  target="$dir/build/bin/llama-server"
  [ -x "$target" ] || { warn "the build finished but $target is missing"; return 1; }
  mkdir -p "$BIN_DIR"
  ln -sf "$target" "$BIN_DIR/llama-server"
  ok "llama-server -> $target"
  llama_server_path >/dev/null
}

install_llama_cpp() {
  if llama_server_path >/dev/null; then
    ok "llama.cpp already installed: $(llama_server_path)"
    return 0
  fi
  if have brew; then
    brew_install llama.cpp || { info "official release: $LLAMACPP_URL"; return 1; }
    record_external_tool llama "llama.cpp"
    if llama_server_path >/dev/null; then return 0; fi
    warn "brew finished but llama-server is not visible yet"
    return 1
  fi
  info "no Homebrew: building llama-server from source"
  build_llama_cpp || { info "official release: $LLAMACPP_URL"; return 1; }
  record_external_tool llama "llama.cpp"
}

# -- Hugging Face reference parsing --------------------------------------
HF_REPO=""
HF_QUANT=""
parse_huggingface_ref() { # parse_huggingface_ref "https://huggingface.co/org/repo" | "org/repo:quant"
  local value org rest
  value="$(trim "$1")"
  HF_REPO=""
  HF_QUANT="Q8_0"
  [ -n "$value" ] || return 1
  value="${value#http://}"
  value="${value#https://}"
  value="${value#www.huggingface.co/}"
  value="${value#huggingface.co/}"
  value="${value%%[?#]*}"
  while [ "${value%/}" != "$value" ]; do value="${value%/}"; done
  case "$value" in
    */*) ;;
    *) return 1 ;;
  esac
  org="${value%%/*}"
  rest="${value#*/}"
  [ -n "$org" ] && [ -n "$rest" ] || return 1
  # Only the first segment after the org is the repo (a pasted URL may carry
  # extra path such as /tree/main); an optional :quant suffix rides on it.
  rest="${rest%%/*}"
  [ -n "$rest" ] || return 1
  case "$rest" in
    *:*) HF_REPO="$org/${rest%%:*}"; HF_QUANT="${rest##*:}" ;;
    *) HF_REPO="$org/$rest" ;;
  esac
  [ -n "$HF_REPO" ] && [ "$HF_REPO" != "$org/" ] || return 1
  [ -n "$HF_QUANT" ] || HF_QUANT="Q8_0"
  return 0
}

# -- embedder -------------------------------------------------------------
MODEL_LABEL=""
MODEL_REPO=""
MODEL_QUANT=""
MODEL_POOLING=""
MODEL_URL=""

select_embedding_model() { # -> 0 picked, 1 back
  while :; do
    say ""
    say "  Embedding models (all 1024d, compatible with halfvec(1024)):"
    say "  1) microsoft/harrier-oss-v1-0.6b  (recommended)"
    say "     1024d, fast multilingual - Q8_0 ~604 MB / Q4_K_M ~373 MB - pooling last"
    say "     https://huggingface.co/microsoft/harrier-oss-v1-0.6b"
    say "  2) Qwen/Qwen3-Embedding-0.6B"
    say "     1024d, 100+ languages - Q8_0 ~639 MB - pooling last"
    say "     https://huggingface.co/Qwen/Qwen3-Embedding-0.6B"
    say "  3) BAAI/bge-m3"
    say "     1024d, 100+ languages - Q8_0 ~610 MB - pooling cls"
    say "     https://huggingface.co/BAAI/bge-m3"
    say "  4) custom Hugging Face URL or org/repo:quant"
    say "  b) back"
    ask "choose [1-4, b]: " "1"
    if nav_back_or_quit; then return 1; fi
    case "$REPLY" in
      1)
        ask "quant [Q8_0] (Q4_K_M is smaller): " "Q8_0"
        if nav_back_or_quit; then continue; fi
        case "$REPLY" in
          Q8_0|Q4_K_M) ;;
          *) warn "choose Q8_0 or Q4_K_M"; continue ;;
        esac
        MODEL_LABEL="harrier-oss-v1-0.6b"
        MODEL_REPO="SuperPauly/harrier-oss-v1-0.6b-gguf"
        MODEL_QUANT="$REPLY"
        MODEL_POOLING="last"
        MODEL_URL="https://huggingface.co/microsoft/harrier-oss-v1-0.6b"
        return 0
        ;;
      2)
        MODEL_LABEL="Qwen3-Embedding-0.6B"
        MODEL_REPO="Qwen/Qwen3-Embedding-0.6B-GGUF"
        MODEL_QUANT="Q8_0"
        MODEL_POOLING="last"
        MODEL_URL="https://huggingface.co/Qwen/Qwen3-Embedding-0.6B"
        return 0
        ;;
      3)
        MODEL_LABEL="bge-m3"
        MODEL_REPO="cstr/bge-m3-GGUF"
        MODEL_QUANT="Q8_0"
        MODEL_POOLING="cls"
        MODEL_URL="https://huggingface.co/BAAI/bge-m3"
        return 0
        ;;
      4)
        ask "HF URL or org/repo:quant (b=back): " ""
        if nav_back_or_quit; then continue; fi
        if ! parse_huggingface_ref "$REPLY"; then
          warn "unrecognized reference; use https://huggingface.co/org/repo or org/repo:quant"
          continue
        fi
        ask "pooling [last] (last/cls/mean): " "last"
        if nav_back_or_quit; then continue; fi
        case "$REPLY" in
          last|cls|mean) ;;
          *) warn "choose last, cls or mean"; continue ;;
        esac
        MODEL_LABEL="$HF_REPO"
        MODEL_REPO="$HF_REPO"
        MODEL_QUANT="$HF_QUANT"
        MODEL_POOLING="$REPLY"
        MODEL_URL="https://huggingface.co/$HF_REPO"
        return 0
        ;;
      *) warn "choose 1-4 or b" ;;
    esac
  done
}

write_embedder_launcher() { # DIR LLAMA REPO QUANT POOLING LABEL
  local dir=$1 llama=$2 repo=$3 quant=$4 pooling=$5 label=$6 path
  mkdir -p "$dir"
  path="$dir/start-embedder.sh"
  # shellcheck disable=SC2016
  {
    printf '#!/usr/bin/env bash\n'
    printf '# sfoltire local embedder: %s (%s:%s, pooling %s)\n' "$label" "$repo" "$quant" "$pooling"
    printf 'set -euo pipefail\n'
    printf 'LLAMA="${LLAMA_SERVER:-%s}"\n' "$llama"
    printf 'if [ ! -x "$LLAMA" ] && ! command -v "$LLAMA" >/dev/null 2>&1; then\n'
    printf '  echo "llama-server not found. Install llama.cpp (brew install llama.cpp) or grab a release: %s" >&2\n' "$LLAMACPP_URL"
    printf '  exit 1\n'
    printf 'fi\n'
    printf 'exec "$LLAMA" -hf %s:%s --embedding --pooling %s --port 8082 --host 127.0.0.1\n' "$repo" "$quant" "$pooling"
  } >"$path"
  chmod 0755 "$path"
  ok "wrote $path"
}

install_embedder() {
  step "Local embedder (llama.cpp)"
  local llama
  llama="$(llama_server_path || true)"
  while [ -z "$llama" ]; do
    warn "llama-server (llama.cpp) was not found on PATH"
    say "  1) install llama.cpp now ($([ "$OS" = macos ] && echo 'Homebrew' || echo 'Homebrew or source build'))"
    say "  2) show the official release page"
    say "  b) back"
    ask "choose [1-2, b]: " "1"
    if nav_back_or_quit; then return 0; fi
    case "$REPLY" in
      1)
        install_llama_cpp || true
        llama="$(llama_server_path || true)"
        ;;
      2) open_url "$LLAMACPP_URL" ;;
      *) warn "choose 1, 2 or b" ;;
    esac
  done
  ok "llama-server: $llama"

  if ! select_embedding_model; then return 0; fi

  local env_file env_dir url
  env_file="$(env_path)"
  env_dir="$(dirname "$env_file")"
  write_embedder_launcher "$env_dir" "$llama" "$MODEL_REPO" "$MODEL_QUANT" "$MODEL_POOLING" "$MODEL_LABEL"

  url="http://127.0.0.1:8082"
  if [ "$env_dir" = "$DATA_DIR" ]; then
    url="http://host.docker.internal:8082"
    info "Docker stack environment detected: using host.docker.internal:8082"
  fi
  set_embed_env "$env_file" "$url" || true
  info "model page: $MODEL_URL"

  local rc=0
  confirm "start the embedder now? (the first run downloads the model)" || rc=$?
  case "$rc" in
    0)
      mkdir -p "$DATA_DIR"
      nohup "$env_dir/start-embedder.sh" >"$DATA_DIR/embedder.log" 2>&1 &
      ok "embedder starting (first run downloads the model; log: $DATA_DIR/embedder.log)"
      ;;
    2) return 0 ;;
    *) info "start it later: $env_dir/start-embedder.sh" ;;
  esac
}

# -- PostgreSQL install ---------------------------------------------------
install_macos_pgvector() { # build pgvector v0.8.7 against Homebrew postgresql@17
  # The Homebrew pgvector formula only builds for the newest PostgreSQL
  # majors (currently @18/@19), so `brew install pgvector` never lands a
  # vector extension a PG17 server can load. Build the same v0.8.7 pin the
  # Windows release uses, against the PG17 pg_config instead.
  local pg_prefix pg_config share_dir lib_dir src rc=0
  pg_prefix="$(brew --prefix postgresql@17 2>/dev/null || true)"
  pg_config="$pg_prefix/bin/pg_config"
  if [ -z "$pg_prefix" ] || [ ! -x "$pg_config" ]; then
    warn "pg_config not found under ${pg_prefix:-<unknown>} (install postgresql@17 first)"
    return 1
  fi
  share_dir="$("$pg_config" --sharedir 2>/dev/null || true)"
  lib_dir="$("$pg_config" --pkglibdir 2>/dev/null || true)"
  if [ -n "$share_dir" ] && [ -f "$share_dir/extension/vector.control" ] \
    && [ -n "$lib_dir" ] && [ -f "$lib_dir/vector.so" ]; then
    info "pgvector already installed for PostgreSQL 17 ($lib_dir/vector.so)"
    return 0
  fi
  have git || { warn "git is required to build pgvector from source"; return 1; }
  have make || { warn "make is required to build pgvector (run: xcode-select --install)"; return 1; }
  if ! have cc && ! have clang; then
    warn "no C compiler found to build pgvector (run: xcode-select --install)"
    return 1
  fi
  src="$(mktemp -d "${TMPDIR:-/tmp}/sfoltire-pgvector.XXXXXX")" || return 1
  info "building pgvector v0.8.7 against PostgreSQL 17 from source"
  git clone --depth 1 --branch v0.8.7 https://github.com/pgvector/pgvector.git "$src/pgvector" || rc=$?
  if [ "$rc" -eq 0 ]; then make -C "$src/pgvector" PG_CONFIG="$pg_config" || rc=$?; fi
  if [ "$rc" -eq 0 ]; then make -C "$src/pgvector" install PG_CONFIG="$pg_config" || rc=$?; fi
  rm -rf "$src"
  if [ "$rc" -ne 0 ]; then warn "pgvector build failed (exit $rc)"; return 1; fi
  ok "pgvector installed for PostgreSQL 17"
}

install_postgres() {
  case "$OS" in
    macos)
      if [ "$AUTO_FLOW" -ne 1 ]; then
        confirm "install PostgreSQL 17 + pgvector with Homebrew now?" || return 1
      fi
      brew_install postgresql@17 || return 1
      ensure_macos_pg17_path
      install_macos_pgvector
      ;;
    linux)
      case "$DISTRO" in
        debian|ubuntu|linuxmint|pop) install_postgres_apt ;;
        fedora|rhel|centos|rocky|almalinux)
          if [ "$AUTO_FLOW" -ne 1 ]; then
            confirm "install PostgreSQL 17 + pgvector with dnf now?" || return 1
          fi
          sudo_run dnf install -y postgresql17-server postgresql17-pgvector
          ;;
        arch|manjaro)
          if [ "$AUTO_FLOW" -ne 1 ]; then
            confirm "install PostgreSQL + pgvector with pacman now?" || return 1
          fi
          sudo_run pacman -S --needed --noconfirm postgresql pgvector
          ;;
        *) warn "no package recipe for $DISTRO"; info "official downloads: $POSTGRES_URL"; return 1 ;;
      esac
      ;;
  esac
}

pgdg_apt_codename() { # pgdg_apt_codename DISTRO VERSION_CODENAME [UBUNTU_CODENAME]
  local distro="${1:-}" ver_code="${2:-}" ub_code="${3:-}"
  case "$distro" in
    linuxmint|pop|elementary|zorin)
      printf '%s' "${ub_code:-$ver_code}"
      ;;
    *)
      printf '%s' "${ver_code:-$ub_code}"
      ;;
  esac
}

pg17_pgvector_installed() {
  local ext_dir=""
  for ext_dir in \
    /usr/share/postgresql/17/extension \
    /usr/pgsql-17/share/extension \
    /usr/share/postgresql/extension; do
    [ -f "$ext_dir/vector.control" ] && return 0
  done
  if have pg_config; then
    ext_dir="$(pg_config --sharedir 2>/dev/null || true)"
    [ -n "$ext_dir" ] && [ -f "$ext_dir/extension/vector.control" ] && return 0
  fi
  if [ "$OS" = "macos" ] && have brew; then
    local brew_prefix=""
    brew_prefix="$(brew --prefix postgresql@17 2>/dev/null || true)"
    [ -n "$brew_prefix" ] && [ -f "$brew_prefix/share/postgresql@17/extension/vector.control" ] && return 0
  fi
  return 1
}

install_postgres_apt() {
  local codename="" ub_codename="" repo_line="" rc=0
  sudo_run apt-get update || return 1
  if apt_pkg_exists postgresql-17 && apt_pkg_exists postgresql-17-pgvector; then
    if [ "$AUTO_FLOW" -ne 1 ]; then
      confirm "install postgresql-17 + postgresql-17-pgvector from distro apt repositories now?" || rc=$?
      [ "$rc" -eq 0 ] || return 1
    fi
    info "installing postgresql-17 + postgresql-17-pgvector from distro repositories..."
    sudo_run env DEBIAN_FRONTEND=noninteractive apt-get install -y postgresql-17 postgresql-17-pgvector
    return $?
  fi
  if [ "$AUTO_FLOW" -ne 1 ]; then
    confirm "add the PGDG repository and install PostgreSQL 17 + pgvector now?" || rc=$?
    case "$rc" in
      0) ;;
      2) return 1 ;;
      *) return 1 ;;
    esac
  fi
  # shellcheck disable=SC1091
  codename="$(. /etc/os-release >/dev/null 2>&1 && printf '%s' "${VERSION_CODENAME:-}")"
  # shellcheck disable=SC1091
  ub_codename="$(. /etc/os-release >/dev/null 2>&1 && printf '%s' "${UBUNTU_CODENAME:-}")"
  codename="$(pgdg_apt_codename "$DISTRO" "$codename" "$ub_codename")"
  [ -n "$codename" ] || { warn "could not read VERSION_CODENAME from /etc/os-release"; return 1; }
  sudo_run install -d /usr/share/postgresql-common/pgdg || return 1
  sudo_run curl -fsSL https://www.postgresql.org/media/keys/ACCC4CF8.asc -o /usr/share/postgresql-common/pgdg/apt.postgresql.org.asc || return 1
  repo_line="$(pgdg_repo_line "$codename")"
  [ -n "$repo_line" ] || { warn "no PGDG repository mapping for codename $codename; add https://apt.postgresql.org/pub/repos/apt manually"; return 1; }
  printf '%s\n' "$repo_line" |
    sudo_run tee /etc/apt/sources.list.d/pgdg.list >/dev/null || return 1
  sudo_run apt-get update || return 1
  sudo_run env DEBIAN_FRONTEND=noninteractive apt-get install -y postgresql-17 postgresql-17-pgvector
}

# -- native PostgreSQL 17 setup (pure helpers first) ----------------------
pg_major_of() { # pg_major_of VERSION_OUTPUT -> major version or empty
  printf '%s' "$1" | sed -n 's/.*PostgreSQL) \([0-9][0-9]*\)\..*/\1/p' | head -1
}

pg_is_17() { # pg_is_17 VERSION_OUTPUT
  [ "$(pg_major_of "$1")" = "17" ]
}

pgdg_repo_line() { # pgdg_repo_line CODENAME -> apt source line, empty if unknown
  case "$1" in
    noble|jammy|oracular|plucky|bookworm|trixie|bullseye)
      printf 'deb [signed-by=/usr/share/postgresql-common/pgdg/apt.postgresql.org.asc] https://apt.postgresql.org/pub/repos/apt %s-pgdg main\n' "$1"
      ;;
  esac
}

generate_pg_password() { # crypto-random 24-char alphanumeric, or empty+rc1
  local pw=""
  if have openssl; then
    pw="$(openssl rand -base64 24 2>/dev/null | tr -dc 'A-Za-z0-9' | head -c 24)" || pw=""
  fi
  if [ "${#pw}" -ne 24 ]; then
    pw="$(head -c 512 /dev/urandom 2>/dev/null | tr -dc 'A-Za-z0-9' | head -c 24)" || pw=""
  fi
  [ "${#pw}" -eq 24 ] || return 1
  printf '%s' "$pw"
}

env_value_of() { # env_value_of FILE KEY -> last value, quotes stripped
  local file=$1 key=$2 line value
  [ -f "$file" ] || return 0
  line="$(grep "^${key}=" "$file" 2>/dev/null | tail -1 || true)"
  [ -n "$line" ] || return 0
  value="$(trim "${line#*=}")"
  case "$value" in
    \"*\") value="${value#\"}"; value="${value%\"}" ;;
    \'*\') value="${value#\'}"; value="${value%\'}" ;;
  esac
  printf '%s' "$value"
}

pg_port_from_url() { # pg_port_from_url URL DEFAULT_PORT
  local rest="${1#*://}" hostport p
  case "$rest" in
    *@*) hostport="${rest##*@}" ;;
    *) hostport="$rest" ;;
  esac
  hostport="${hostport%%/*}"
  p=""
  case "$hostport" in
    \[*\]:*) p="${hostport##*:}" ;;
    *:*)
      p="${hostport##*:}"
      case "$p" in *[!0-9]*) p="" ;; esac
      ;;
  esac
  case "$p" in
    ""|*[!0-9]*) printf '%s' "$2" ;;
    *) printf '%s' "$p" ;;
  esac
}

pg_password_from_url() { # pg_password_from_url URL -> decoded password or empty
  local rest="${1#*://}" userinfo pw decoded
  case "$rest" in *@*) ;; *) return 0 ;; esac
  userinfo="${rest%@*}"
  case "$userinfo" in
    *:*)
      pw="${userinfo#*:}"
      decoded="$(printf '%s' "$pw" | sed 's/%/\\x/g')"
      printf '%b' "$decoded"
      ;;
  esac
}

urlencode_component() { # urlencode_component VALUE -> percent-encoded
  printf '%s' "$1" | sed -e 's/%/%25/g' -e 's/@/%40/g' -e 's/:/%3A/g' -e 's|/|%2F|g' \
    -e 's/?/%3F/g' -e 's/#/%23/g' -e 's/ /%20/g'
}

sql_literal() { # sql_literal VALUE -> single-quoted SQL literal
  printf "'%s'" "$(printf '%s' "$1" | sed "s/'/''/g")"
}

pg_admin_psql() { # pg_admin_psql PORT [psql args...] (local socket, admin auth; never logs SQL/passwords to stdout)
  local port=$1
  shift
  if [ "$OS" = "linux" ]; then
    (
      cd /tmp 2>/dev/null || cd / || true
      if [ "$(id -u)" -eq 0 ]; then
        if have runuser; then
          runuser -u postgres -- psql -p "$port" -v ON_ERROR_STOP=1 "$@"
        else
          sudo -u postgres psql -p "$port" -v ON_ERROR_STOP=1 "$@"
        fi
      else
        have sudo || { warn "sudo is not available; run manually as user postgres" >&2; exit 1; }
        sudo -u postgres psql -p "$port" -v ON_ERROR_STOP=1 "$@"
      fi
    )
  else
    psql -p "$port" -v ON_ERROR_STOP=1 "$@"
  fi
}

pg_admin_createdb() { # pg_admin_createdb PORT DBNAME OWNER
  local port=$1 db=$2 owner=$3
  if [ "$OS" = "linux" ]; then
    (
      cd /tmp 2>/dev/null || cd / || true
      if [ "$(id -u)" -eq 0 ]; then
        if have runuser; then
          runuser -u postgres -- createdb -p "$port" -O "$owner" "$db"
        else
          sudo -u postgres createdb -p "$port" -O "$owner" "$db"
        fi
      else
        sudo_run -u postgres createdb -p "$port" -O "$owner" "$db"
      fi
    )
  else
    createdb -p "$port" -O "$owner" "$db"
  fi
}

setup_native_postgres() {
  step "Native PostgreSQL 17 + pgvector"
  local env_file url pw port rc=0 migrate_pid migrate_start migrate_tick
  env_file="$(env_path)"
  url="$(env_value_of "$env_file" DATABASE_URL)"
  pw="$(pg_password_from_url "$url")"
  port="$(pg_port_from_url "$url" 5433)"
  case "$pw" in
    ""|CHANGE_ME) pw=""; url="" ;;
  esac

  ensure_macos_pg17_path

  if have psql && pg_is_17 "$(psql --version 2>/dev/null)" && pg17_pgvector_installed; then
    ok "PostgreSQL 17 + pgvector found: $(psql --version 2>/dev/null | head -1)"
  else
    rc=0
    if [ "$AUTO_FLOW" -ne 1 ]; then
      confirm "install PostgreSQL 17 + pgvector locally now (no Docker)?" || rc=$?
    fi
    case "$rc" in
      2) return 1 ;;
      0)
        install_postgres || { warn "PostgreSQL install did not finish"; return 1; }
        ensure_macos_pg17_path
        record_external_tool postgres "PostgreSQL 17"
        ;;
      *) warn "skipping local PostgreSQL; the gateway stays red until a database is reachable"; return 1 ;;
    esac
  fi

  # When .env does not pin a port yet, prefer an already-listening local :5432
  # (standard distro PG17 port) immediately instead of stalling 30s on :5433.
  if [ -z "$url" ] && ! port_open 127.0.0.1 "$port" && port_open 127.0.0.1 5432; then
    port=5432
    info "PostgreSQL is already listening on :5432; using that port"
  fi

  if ! port_open 127.0.0.1 "$port"; then
    info "starting the local PostgreSQL server..."
    if [ "$OS" = "macos" ]; then
      brew services start postgresql@17 >/dev/null 2>&1 || true
    elif have pg_ctlcluster; then
      sudo_run pg_ctlcluster 17 main start || true
    else
      sudo_run service postgresql start || true
    fi
    local wait_i=0
    while [ "$wait_i" -lt 30 ]; do
      if port_open 127.0.0.1 "$port"; then break; fi
      if [ -z "$url" ] && [ "$port" != "5432" ] && port_open 127.0.0.1 5432; then
        port=5432
        info "PostgreSQL is listening on :5432; using that port"
        break
      fi
      wait_i=$((wait_i + 1))
      sleep 1
    done
    if ! port_open 127.0.0.1 "$port"; then
      warn "PostgreSQL did not start listening on :$port"
      info "manual commands: start your PostgreSQL 17 server, then re-run menu option [2]"
      return 1
    fi
  fi
  ok "PostgreSQL server reachable on :$port"

  local generated_pw=0
  if [ -z "$pw" ]; then
    pw="$(generate_pg_password)" || { warn "could not generate a database password"; return 1; }
    generated_pw=1
  fi
  local role_now db_now ext_now=""
  role_now="$(pg_admin_psql "$port" -d postgres -Atqc "SELECT 1 FROM pg_roles WHERE rolname='sfoltire'" 2>/dev/null | trim || true)"
  if [ "$role_now" != "1" ]; then
    pg_admin_psql "$port" -d postgres -c "CREATE ROLE sfoltire LOGIN PASSWORD $(sql_literal "$pw")" >/dev/null \
      || { warn "could not create the sfoltire role"; return 1; }
    ok "created role sfoltire"
  elif [ "$generated_pw" -eq 1 ]; then
    # Role existed from an earlier run, while .env had no working DATABASE_URL:
    # sync the role password with the new .env credential so migrate succeeds.
    pg_admin_psql "$port" -d postgres -c "ALTER ROLE sfoltire WITH LOGIN PASSWORD $(sql_literal "$pw")" >/dev/null \
      || { warn "could not update password for existing sfoltire role"; return 1; }
    ok "synchronized password for existing role sfoltire"
  else
    info "role sfoltire already exists; keeping its password"
  fi
  db_now="$(pg_admin_psql "$port" -d postgres -Atqc "SELECT 1 FROM pg_database WHERE datname='sfoltire'" 2>/dev/null | trim || true)"
  if [ "$db_now" != "1" ]; then
    pg_admin_createdb "$port" sfoltire sfoltire \
      || { warn "could not create database sfoltire"; return 1; }
    ok "created database sfoltire"
  fi
  # On PostgreSQL 17, `CREATE EXTENSION vector` and touching `template1` require
  # superuser privileges; execute them via `pg_admin_psql`, then verify `sfoltire`
  # TCP login separately.
  local db=""
  for db in sfoltire template1; do
    pg_admin_psql "$port" -d "$db" \
      -c "CREATE EXTENSION IF NOT EXISTS vector;" \
      -c "CREATE EXTENSION IF NOT EXISTS pg_trgm;" >/dev/null \
      || { warn "could not create extensions in $db (pgvector package missing?)"; return 1; }
  done
  ext_now="$(pg_admin_psql "$port" -d sfoltire -Atqc "SELECT 1 FROM pg_available_extensions WHERE name='vector'" 2>/dev/null | trim || true)"
  if [ "$ext_now" != "1" ]; then
    warn "pgvector extension is not available on this server (no pgvector package for PostgreSQL 17 installed)"
    return 1
  fi
  PGPASSWORD="$pw" psql -h 127.0.0.1 -p "$port" -U sfoltire -d sfoltire -Atqc "SELECT 1" >/dev/null 2>&1 \
    || { warn "TCP login as role sfoltire on 127.0.0.1:$port failed (check pg_hba.conf / password)"; return 1; }
  ok "extensions vector + pg_trgm ready in sfoltire and template1"

  if [ -z "$url" ]; then
    url="postgres://sfoltire:$(urlencode_component "$pw")@127.0.0.1:${port}/sfoltire"
    ensure_env_file "$env_file"
    set_env_value "$env_file" DATABASE_URL "$url" || { warn "could not write DATABASE_URL to $env_file"; return 1; }
    ok "DATABASE_URL written to $env_file"
  else
    info "keeping the existing DATABASE_URL in $env_file"
  fi
  # 0 = auto-detect: the gateway probes the upstream context window at boot
  # instead of trusting a hardcoded ceiling. Only written when absent, so an
  # explicit SFOLTIRE_UPSTREAM_MAX_CTX=<window> in .env is preserved.
  ensure_env_file "$env_file"
  if [ -z "$(env_value_of "$env_file" SFOLTIRE_UPSTREAM_MAX_CTX)" ]; then
    if set_env_value "$env_file" SFOLTIRE_UPSTREAM_MAX_CTX 0; then
      ok "SFOLTIRE_UPSTREAM_MAX_CTX=0 (auto-detect)"
    else
      warn "could not write SFOLTIRE_UPSTREAM_MAX_CTX to $env_file"
    fi
  fi
  if [ -x "$BIN_DIR/sfoltire" ]; then
    info "running: sfoltire migrate (the first run creates the schema; this can take a while)..."
    # Elapsed-tick indicator (same style as wait_for_port): a multi-minute
    # first-run migrate must not render nothing after the pre-step line. Redirect
    # stdin from /dev/null so `--auto` (where INPUT="") never fails on `<""`.
    ( cd "$BIN_DIR" && "$BIN_DIR/sfoltire" migrate </dev/null ) &
    migrate_pid=$!
    migrate_start=$SECONDS
    migrate_tick=15
    while kill -0 "$migrate_pid" 2>/dev/null; do
      if [ $((SECONDS - migrate_start)) -ge "$migrate_tick" ]; then
        info "sfoltire migrate still running... $((SECONDS - migrate_start))s"
        migrate_tick=$((migrate_tick + 15))
      fi
      sleep 1
    done
    wait "$migrate_pid" || { warn "sfoltire migrate failed; check DATABASE_URL in $env_file"; return 1; }
    ok "sfoltire migrate finished"
  fi
  return 0
}

inline_uninstall_fallback() {
  warn "running the minimal inline cleanup instead of uninstall.sh"
  local exe pid=""
  for exe in sfoltire-tray sfoltire; do
    for pid in $(pgrep -f "${BIN_DIR}/${exe}" 2>/dev/null || true); do
      kill "$pid" 2>/dev/null || true
    done
  done
  if [ -f "$DATA_DIR/docker-compose.yml" ] && have docker && ensure_docker_daemon && docker_compose_ok; then
    local drc=0
    confirm_yes "stop & remove sfoltire Docker containers in $DATA_DIR?" || drc=$?
    if [ "$drc" -eq 0 ]; then
      ( cd "$DATA_DIR" && run_docker_compose down ) || warn "docker compose down failed"
    fi
  fi
  if [ -x "$BIN_DIR/sfoltire" ]; then
    "$BIN_DIR/sfoltire" integrate --uninstall --all || warn "integrate --uninstall did not finish"
  fi
  rm -f "$BIN_DIR/sfoltire" "$BIN_DIR/sfoltire-tray" "$BIN_DIR/sfoltire-embedder" "$BIN_DIR/embedder.json"
  rm -f "$HOME"/.local/share/applications/sfoltire*.desktop
  ok "removed sfoltire binaries and desktop entries"
  local rc=0
  confirm "also delete user data in $DATA_DIR (pgdata, .env, models)?" || rc=$?
  if [ "$rc" -eq 0 ]; then
    rm -rf "$DATA_DIR"
    ok "deleted $DATA_DIR"
  else
    info "kept user data: $DATA_DIR"
  fi
}

uninstall_sfoltire() {
  step "Uninstall sfoltire"
  local script_dir="" local_uninstall="" tmp=""
  script_dir="$(cd "$(dirname "${BASH_SOURCE[0]:-install.sh}")" 2>/dev/null && pwd || true)"
  if [ -n "$script_dir" ]; then local_uninstall="$script_dir/uninstall.sh"; fi
  if [ -n "$local_uninstall" ] && [ -f "$local_uninstall" ]; then
    bash "$local_uninstall" || warn "uninstall.sh exited non-zero"
    return 0
  fi
  tmp="$(mktemp)" || { inline_uninstall_fallback; return 0; }
  if fetch "$RAW/scripts/uninstall.sh" "$tmp" && head -1 "$tmp" | grep -q '^#!.*\(bash\|sh\)'; then
    bash "$tmp" || warn "uninstall.sh exited non-zero"
  else
    warn "could not download a valid uninstall.sh from $RAW/scripts/uninstall.sh"
    inline_uninstall_fallback
  fi
  rm -f "$tmp"
}

# -- Docker ---------------------------------------------------------------
apt_pkg_candidate_version() { # apt_pkg_candidate_version PKG -> prints candidate version or rc 1
  local pkg="$1" cand=""
  have apt-cache || return 1
  cand="$(LC_ALL=C apt-cache policy "$pkg" 2>/dev/null | awk '/^[[:space:]]*Candidate:/ { print $2; exit }' || true)"
  if [ -z "$cand" ] || [ "$cand" = "(none)" ]; then
    cand="$(LC_ALL=C apt-cache show "$pkg" 2>/dev/null | awk '/^Version:/ { print $2; exit }' || true)"
  fi
  case "$cand" in
    ""|"(none)") return 1 ;;
  esac
  printf '%s' "$cand"
}

apt_pkg_exists() {
  local pkg="$1"
  have apt-cache || return 1
  if apt_pkg_candidate_version "$pkg" >/dev/null 2>&1; then
    return 0
  fi
  LC_ALL=C apt-cache show "$pkg" 2>/dev/null | grep -q '^Package:'
}

version_major_ge_2() { # version_major_ge_2 "2.26.1+ds1-4" | "1:2.26.1" -> 0 if major >= 2
  local ver="${1:-}" major=""
  ver="${ver#*:}"
  major="$(printf '%s' "$ver" | sed -n 's/^\([0-9][0-9]*\).*/\1/p')"
  case "$major" in
    ''|*[!0-9]*) return 1 ;;
  esac
  [ "$major" -ge 2 ]
}

resolve_apt_compose_package() {
  # Pick the right Compose v2 package for the active APT repositories:
  # - Ubuntu 22.04/24.04+: `docker-compose-v2`
  # - Official Docker CE repo: `docker-compose-plugin`
  # - Debian 13 (trixie)+: `docker-compose` (2.26.x+, rejecting Debian 12's legacy 1.29.x)
  # Returns empty + exit 1 when no Compose v2 package exists (triggers Docker CE repo setup).
  local ver=""
  have apt-cache || return 1
  if apt_pkg_exists docker-compose-v2; then
    printf 'docker-compose-v2'
    return 0
  fi
  if apt_pkg_exists docker-compose-plugin; then
    printf 'docker-compose-plugin'
    return 0
  fi
  ver="$(apt_pkg_candidate_version docker-compose 2>/dev/null || true)"
  if [ -n "$ver" ] && version_major_ge_2 "$ver"; then
    printf 'docker-compose'
    return 0
  fi
  return 1
}

docker_ce_apt_repo_spec() { # docker_ce_apt_repo_spec DISTRO VERSION_CODENAME [UBUNTU_CODENAME] -> "<distro>|<codename>"
  local distro="${1:-}" ver_code="${2:-}" ub_code="${3:-}" repo_distro="" repo_code=""
  case "$distro" in
    debian)
      repo_distro="debian"
      repo_code="$ver_code"
      ;;
    ubuntu)
      repo_distro="ubuntu"
      repo_code="$ver_code"
      ;;
    linuxmint|pop|elementary|zorin)
      repo_distro="ubuntu"
      repo_code="${ub_code:-$ver_code}"
      ;;
    *) return 1 ;;
  esac
  case "$repo_code" in
    ""|*[!a-z0-9_-]*) return 1 ;;
  esac
  printf '%s|%s' "$repo_distro" "$repo_code"
}

install_docker_ce_apt() { # install_docker_ce_apt [engine|plugin]
  local what="${1:-engine}" codename="" ub_codename="" spec="" repo_distro="" repo_code="" arch=""
  # shellcheck disable=SC1091
  codename="$(. /etc/os-release >/dev/null 2>&1 && printf '%s' "${VERSION_CODENAME:-}")"
  # shellcheck disable=SC1091
  ub_codename="$(. /etc/os-release >/dev/null 2>&1 && printf '%s' "${UBUNTU_CODENAME:-}")"
  spec="$(docker_ce_apt_repo_spec "$DISTRO" "$codename" "$ub_codename")" || {
    warn "could not determine Docker CE APT repository for ${DISTRO}/${codename:-unknown}"
    info "official install: $DOCKER_ENGINE_URL"
    return 1
  }
  repo_distro="${spec%%|*}"
  repo_code="${spec#*|}"
  arch="$(dpkg --print-architecture 2>/dev/null || printf 'amd64')"
  info "configuring official Docker CE APT repository (${repo_distro}/${repo_code}, ${arch})..."
  sudo_run env DEBIAN_FRONTEND=noninteractive apt-get install -y ca-certificates curl || return 1
  sudo_run install -m 0755 -d /etc/apt/keyrings || return 1
  sudo_run curl -fsSL "https://download.docker.com/linux/${repo_distro}/gpg" -o /etc/apt/keyrings/docker.asc || return 1
  sudo_run chmod a+r /etc/apt/keyrings/docker.asc || return 1
  printf 'deb [arch=%s signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/%s %s stable\n' \
    "$arch" "$repo_distro" "$repo_code" | sudo_run tee /etc/apt/sources.list.d/docker.list >/dev/null || return 1
  sudo_run apt-get update || return 1
  if [ "$what" = "plugin" ]; then
    sudo_run env DEBIAN_FRONTEND=noninteractive apt-get install -y docker-compose-plugin || return 1
  else
    sudo_run env DEBIAN_FRONTEND=noninteractive apt-get install -y \
      docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin || return 1
  fi
}

install_docker_engine() {
  local rc=0 compose_pkg=""
  case "$DISTRO" in
    debian|ubuntu|linuxmint|pop)
      if [ "$AUTO_FLOW" -ne 1 ]; then
        confirm "install Docker Engine + Compose v2 with apt now?" || rc=$?
        [ "$rc" -eq 0 ] || return 1
      fi
      sudo_run apt-get update || return 1
      compose_pkg="$(resolve_apt_compose_package || true)"
      if [ -n "$compose_pkg" ]; then
        if [ "$compose_pkg" = "docker-compose-plugin" ] && apt_pkg_exists docker-ce; then
          info "installing Docker CE + Compose v2 plugin from configured APT repository..."
          sudo_run env DEBIAN_FRONTEND=noninteractive apt-get install -y \
            docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin || return 1
        else
          info "installing distro packages: docker.io + $compose_pkg"
          sudo_run env DEBIAN_FRONTEND=noninteractive apt-get install -y docker.io "$compose_pkg" || return 1
        fi
      else
        info "distro repositories do not ship Docker Compose v2; falling back to official Docker CE APT repo..."
        install_docker_ce_apt engine || return 1
      fi
      if have systemctl; then
        sudo_run systemctl enable --now docker || true
      fi
      ;;
    fedora|rhel|centos|rocky|almalinux)
      if [ "$AUTO_FLOW" -ne 1 ]; then
        confirm "install docker + docker-compose-plugin with dnf now?" || rc=$?
        [ "$rc" -eq 0 ] || return 1
      fi
      sudo_run dnf install -y docker docker-compose-plugin || return 1
      sudo_run systemctl enable --now docker || return 1
      ;;
    arch|manjaro)
      if [ "$AUTO_FLOW" -ne 1 ]; then
        confirm "install docker + docker-compose with pacman now?" || rc=$?
        [ "$rc" -eq 0 ] || return 1
      fi
      sudo_run pacman -S --needed --noconfirm docker docker-compose || return 1
      sudo_run systemctl enable --now docker || return 1
      ;;
    *)
      warn "no package recipe for $DISTRO"
      info "official install: $DOCKER_ENGINE_URL"
      return 1
      ;;
  esac
  ensure_user_in_docker_group
  DOCKER_SUDO_NOTE=1
  info "run 'newgrp docker' or log out/in to run docker without sudo"
  have docker
}

install_docker_convenience_script() {
  local rc=0 tmp
  confirm "run the official convenience script (downloads and installs Docker Engine)?" || rc=$?
  [ "$rc" -eq 0 ] || return 1
  tmp="$(mktemp)"
  fetch https://get.docker.com "$tmp" || { rm -f "$tmp"; warn "download failed"; return 1; }
  info "running: sudo sh $tmp"
  sudo sh "$tmp" || { rm -f "$tmp"; warn "the convenience script failed"; return 1; }
  rm -f "$tmp"
  have docker
}

docker_missing_menu() { # -> 0 if docker appeared
  case "$OS" in
    macos)
      while :; do
        warn "docker is not installed"
        say "  1) install Docker Desktop now (recommended)"
        say "     official page: $DOCKER_DESKTOP_URL"
        say "  2) install Colima + docker CLI (no Docker Desktop)"
        say "  b) back"
        ask "choose [1-2, b]: " "1"
        if nav_back_or_quit; then return 1; fi
        case "$REPLY" in
          1)
            brew_install_cask docker || { info "official page: $DOCKER_DESKTOP_URL"; return 1; }
            info "start Docker Desktop once from Applications; the engine and Compose are bundled"
            ;;
          2)
            brew_install colima docker docker-compose || { info "official page: $DOCKER_DESKTOP_URL"; return 1; }
            info "running: colima start"
            colima start || warn "colima start failed; run it later"
            ;;
          *) warn "choose 1, 2 or b"; continue ;;
        esac
        if have docker; then record_external_tool docker "$(tool_label docker)"; return 0; fi
        info "docker is still not on PATH; open a new terminal and pick option [1] again"
        return 1
      done
      ;;
    linux)
      while :; do
        warn "docker is not installed"
        say "  1) install Docker Engine from the distro packages (apt/dnf/pacman)"
        say "  2) install Docker Engine with the official convenience script"
        say "  b) back"
        ask "choose [1-2, b]: " "1"
        if nav_back_or_quit; then return 1; fi
        case "$REPLY" in
          1) install_docker_engine || true ;;
          2) install_docker_convenience_script || true ;;
          *) warn "choose 1, 2 or b"; continue ;;
        esac
        if have docker; then record_external_tool docker "$(tool_label docker)"; return 0; fi
        return 1
      done
      ;;
  esac
}

install_compose_plugin() {
  local pkg=""
  case "$OS" in
    macos) brew_install docker-compose ;;
    linux)
      case "$DISTRO" in
        debian|ubuntu|linuxmint|pop)
          if [ "$AUTO_FLOW" -ne 1 ]; then
            confirm "install Docker Compose v2 with apt now?" || return 1
          fi
          sudo_run apt-get update || true
          pkg="$(resolve_apt_compose_package || true)"
          if [ -n "$pkg" ]; then
            info "installing Compose v2 package: $pkg"
            sudo_run env DEBIAN_FRONTEND=noninteractive apt-get install -y "$pkg"
          else
            info "distro repositories do not ship Docker Compose v2; configuring official Docker CE APT repo..."
            install_docker_ce_apt plugin
          fi
          ;;
        fedora|rhel|centos|rocky|almalinux)
          if [ "$AUTO_FLOW" -ne 1 ]; then
            confirm "install docker-compose-plugin with dnf now?" || return 1
          fi
          sudo_run dnf install -y docker-compose-plugin
          ;;
        arch|manjaro)
          if [ "$AUTO_FLOW" -ne 1 ]; then
            confirm "install docker-compose with pacman now?" || return 1
          fi
          sudo_run pacman -S --needed --noconfirm docker-compose
          ;;
        *) warn "install the Compose plugin manually: $COMPOSE_URL"; return 1 ;;
      esac
      ;;
  esac
}

# -- native binary ------------------------------------------------
install_binary_archive_only() {
  if [ -z "$ASSET" ]; then
    warn "no prebuilt archive for $OS/$ARCH"
    info "build from source: cargo build --release -p sfoltire-gateway"
    info "or use option [1] (Docker Compose)"
    return 1
  fi
  local tag tmp dl_start
  dl_start="$SECONDS"
  tag="$(latest_tag)" || { warn "could not read the latest release from GitHub"; return 1; }
  [ -n "$tag" ] || { warn "GitHub returned no release tag"; return 1; }
  ok "latest release: $tag"
  tmp="$(mktemp -d)"
  info "downloading ${ASSET} (SHA-256 verified)..."
  fetch "https://github.com/${REPO}/releases/download/${tag}/${ASSET}" "$tmp/${ASSET}" \
    || { warn "download failed: $ASSET"; rm -rf "$tmp"; return 1; }
  fetch "https://github.com/${REPO}/releases/download/${tag}/SHA256SUMS.txt" "$tmp/SHA256SUMS.txt" \
    || { warn "download failed: SHA256SUMS.txt"; rm -rf "$tmp"; return 1; }
  verify_sha "$tmp/${ASSET}" "$tmp/SHA256SUMS.txt" \
    || { rm -rf "$tmp"; return 1; }
  tar -xzf "$tmp/${ASSET}" -C "$tmp" \
    || { warn "could not extract $ASSET"; rm -rf "$tmp"; return 1; }
  stop_running_gateway >/dev/null 2>&1 || true
  mkdir -p "$BIN_DIR"
  cp "$tmp/sfoltire" "$BIN_DIR/sfoltire" \
    || { warn "could not copy sfoltire to $BIN_DIR"; rm -rf "$tmp"; return 1; }
  chmod 0755 "$BIN_DIR/sfoltire"
  rm -rf "$tmp"
  ok "installed $BIN_DIR/sfoltire ($((SECONDS - dl_start))s)"

  case ":${PATH}:" in
    *":${BIN_DIR}:"*) ;;
    *) warn "$BIN_DIR is not on PATH; add this to your shell profile:"
       say "    export PATH=\"\$HOME/.local/bin:\$PATH\"" ;;
  esac
  return 0
}

install_binary() {
  local flow_start="$SECONDS"
  step_n 1 4 "Download & verify sfoltire native binary"
  install_binary_archive_only || return 1

  step_n 2 4 "Configure .env & PostgreSQL 17 + pgvector"
  postgres_hints

  local run_init=1 init_rc=0
  if [ -f "$BIN_DIR/.env" ]; then
    if [ "$AUTO_FLOW" -eq 1 ]; then
      run_init=0
      ok "keeping existing $BIN_DIR/.env"
    elif [ -n "$INPUT" ]; then
      confirm "existing $BIN_DIR/.env found. Re-run sfoltire init wizard?" || init_rc=$?
      case "$init_rc" in
        0) run_init=1 ;;
        2) return 0 ;;
        *) run_init=0; ok "keeping existing $BIN_DIR/.env (skipped sfoltire init)" ;;
      esac
    fi
  fi

  if [ "$AUTO_FLOW" -eq 1 ]; then
    choose_upstream_port || return 1
    repair_native_env_defaults "$BIN_DIR/.env" "$CHOSEN_UPSTREAM_PORT"
  elif [ "$run_init" -eq 1 ]; then
    if [ -n "$INPUT" ]; then
      info "running: sfoltire init (config: $BIN_DIR/.env)"
      local env_before env_after
      env_before="$(env_stamp "$BIN_DIR/.env")"
      ( cd "$BIN_DIR" && "$BIN_DIR/sfoltire" init <"$INPUT" ) || warn "init did not finish; re-run it later"
      env_after="$(env_stamp "$BIN_DIR/.env")"
      if [ -z "$env_after" ] || [ "$env_after" = "$env_before" ]; then
        warn "init was canceled or did not finish; returning to the menu (.env unchanged)"
        return 1
      fi
    else
      info "no terminal available: run '$BIN_DIR/sfoltire init' when you have one"
    fi
  fi

  if ! db_ready "$BIN_DIR"; then
    info "no reachable PostgreSQL yet: setting up a local PostgreSQL 17 + pgvector (native)"
    if ! setup_native_postgres; then
      warn "local PostgreSQL 17 + pgvector setup did not finish"
      if [ "$AUTO_FLOW" -eq 1 ]; then
        return 1
      fi
    fi
  elif [ -f "$BIN_DIR/.env" ]; then
    ( cd "$BIN_DIR" && "$BIN_DIR/sfoltire" migrate </dev/null ) || warn "sfoltire migrate did not finish"
  fi

  step_n 3 4 "Harnesses & local embedder"
  if [ "$AUTO_FLOW" -eq 1 ]; then
    local harnesses
    harnesses="$(harness_list)"
    if [ -n "$harnesses" ] && [ -n "$INPUT" ]; then
      local hrc=0
      confirm_yes "connect detected coding harnesses ($harnesses) now?" || hrc=$?
      if [ "$hrc" -eq 0 ]; then
        ( cd "$BIN_DIR" && "$BIN_DIR/sfoltire" integrate --all ) || warn "integrate did not finish"
      fi
    fi
    if ! port_open 127.0.0.1 8082; then
      info "1024d local embedder can be installed in 1 click from Web UI -> Settings (or menu [4])"
    fi
    step_n 4 4 "Start gateway & verify health"
    start_gateway || return 1
    render_ready_box "native" "$(env_value_of "$BIN_DIR/.env" SFOLTIRE_UPSTREAM)" "$((SECONDS - flow_start))"
    return 0
  fi

  local step_no=0 rc=0
  while :; do
    if [ "$step_no" -eq 0 ]; then
      rc=0
      confirm "connect detected coding harnesses (MCP + Agent Skill) now?" || rc=$?
      case "$rc" in
        2) return 0 ;;
        0) ( cd "$BIN_DIR" && "$BIN_DIR/sfoltire" integrate <"$INPUT" ) || warn "integrate did not finish" ;;
      esac
      step_no=1
      continue
    fi

    if [ "$step_no" -eq 1 ]; then
      if ! port_open 127.0.0.1 8082; then
        rc=0
        confirm "no embedder on :8082 — install via CLI now? (answer 'n' to install in 1 click from Web UI -> Settings)" || rc=$?
        case "$rc" in
          2) step_no=0; continue ;;
          0) install_embedder ;;
        esac
      fi
      step_no=2
      continue
    fi

    step_n 4 4 "Start gateway"
    if ! db_ready "$BIN_DIR"; then
      warn "PostgreSQL is not reachable with the current DATABASE_URL"
      info "the Web UI stays red until the database is up (check $BIN_DIR/.env)"
      say "  1) launch the Docker stack now (brings PostgreSQL 17 + pgvector; installs Docker first if needed)"
      say "  2) start the gateway anyway (it stays red until the DB is up)"
      say "  b) back"
      ask "choose [1-2, b]: " "b"
      if nav_back_or_quit; then step_no=1; continue; fi
      case "$REPLY" in
        1) install_docker_stack; return 0 ;;
        2) start_gateway; return 0 ;;
        *) warn "choose 1, 2 or b"; continue ;;
      esac
    fi

    rc=0
    confirm "start the gateway in the background and open the Web UI?" || rc=$?
    case "$rc" in
      2) step_no=1; continue ;;
      0)
        start_gateway
        render_ready_box "native" "$(env_value_of "$BIN_DIR/.env" SFOLTIRE_UPSTREAM)" "$((SECONDS - flow_start))"
        ;;
    esac
    return 0
  done
}

start_gateway() {
  local gw_pid="" i=0 health_ok=0
  if port_open 127.0.0.1 8083; then
    ok "the gateway is already listening on :8083"
    open_url "$WEB_UI"
    return 0
  fi
  mkdir -p "$DATA_DIR"
  (
    cd "$BIN_DIR"
    nohup "$BIN_DIR/sfoltire" serve </dev/null >"$DATA_DIR/sfoltire.log" 2>&1 &
    echo $! >"$DATA_DIR/sfoltire.pid"
  )
  gw_pid="$(tr -d '[:space:]' <"$DATA_DIR/sfoltire.pid" 2>/dev/null || true)"
  while [ "$i" -lt 15 ]; do
    if port_open 127.0.0.1 8083; then
      break
    fi
    if [ -n "$gw_pid" ] && ! kill -0 "$gw_pid" 2>/dev/null; then
      warn "sfoltire exited before binding :8083 (log: $DATA_DIR/sfoltire.log):"
      if [ -f "$DATA_DIR/sfoltire.log" ]; then
        tail -n 12 "$DATA_DIR/sfoltire.log" | sed 's/^/    /'
      fi
      return 1
    fi
    i=$((i + 1))
    sleep 1
  done
  if ! port_open 127.0.0.1 8083; then
    warn "the gateway did not answer on :8083 within 15s (log: $DATA_DIR/sfoltire.log):"
    if [ -f "$DATA_DIR/sfoltire.log" ]; then
      tail -n 12 "$DATA_DIR/sfoltire.log" | sed 's/^/    /'
    fi
    return 1
  fi
  for i in 1 2 3 4 5 6 7 8; do
    if gateway_health_db_ok; then
      health_ok=1
      break
    fi
    sleep 1
  done
  if [ "$health_ok" -eq 1 ]; then
    ok "gateway healthy (db_ok=true): $WEB_UI (log: $DATA_DIR/sfoltire.log)"
  else
    ok "gateway listening on :8083: $WEB_UI (log: $DATA_DIR/sfoltire.log)"
    warn "health check did not confirm db_ok=true yet; verify DATABASE_URL or check $DATA_DIR/sfoltire.log"
  fi
  open_url "$WEB_UI"
  return 0
}

CHOSEN_UPSTREAM_PORT="8080"
choose_upstream_port() { # sets CHOSEN_UPSTREAM_PORT without subshell stdout capture
  local ports count first
  ports="$(llm_ports)"
  first="$(printf '%s' "$ports" | awk '{print $1}')"
  count="$(printf '%s' "$ports" | wc -w | tr -d '[:space:]')"
  CHOSEN_UPSTREAM_PORT="${first:-8080}"
  if [ "${count:-0}" -gt 1 ] && [ -n "$INPUT" ]; then
    info "multiple local LLM ports detected (${ports}) — pick primary SFOLTIRE_UPSTREAM:"
    ask "  primary LLM port [${first}] (b=back): " "$first"
    if nav_back_or_quit; then return 1; fi
    case "$REPLY" in
      ''|*[!0-9]*) CHOSEN_UPSTREAM_PORT="$first" ;;
      *)           CHOSEN_UPSTREAM_PORT="$REPLY" ;;
    esac
  fi
  return 0
}

# -- Docker Compose stack -----------------------------------------------
install_docker_stack() {
  local flow_start="$SECONDS"
  step_n 1 4 "Verify Docker Engine & Compose v2"
  if [ "$PREFLIGHT_DISK_STATE" = "low" ] && [ -n "$INPUT" ]; then
    local drc=0
    confirm "less than 2.0 GB free disk space detected. Continue anyway?" || drc=$?
    [ "$drc" -eq 0 ] || return 1
  fi
  if ! have docker; then
    if [ "$AUTO_FLOW" -eq 1 ] && [ "$OS" = "linux" ]; then
      info "Docker not installed yet; installing distro Docker Engine + Compose v2..."
      install_docker_engine || return 1
      record_external_tool docker "$(tool_label docker)"
    else
      docker_missing_menu || return 1
    fi
  fi
  # CLI present does not mean the engine is up or socket is accessible.
  ensure_docker_daemon || return 1
  if ! docker_compose_ok; then
    warn "Docker Compose v2 is missing (neither 'docker compose' nor standalone v2 'docker-compose' found)"
    local crc=0
    if [ "$AUTO_FLOW" -ne 1 ]; then
      confirm_yes "install Docker Compose v2 now?" || crc=$?
      case "$crc" in
        2) return 1 ;;
        0) install_compose_plugin || true ;;
      esac
    else
      install_compose_plugin || true
    fi
    if ! docker_compose_ok; then
      warn "Docker Compose v2 is still unavailable"
      info "install it manually: $COMPOSE_URL"
      return 1
    fi
  fi
  ok "Docker + Compose v2 ready (${COMPOSE_MODE:-plugin})"

  if port_open 127.0.0.1 5433 && [ ! -f "$DATA_DIR/docker-compose.yml" ] && [ -n "$INPUT" ]; then
    local prc=0
    warn "port 127.0.0.1:5433 is already in use by an existing PostgreSQL server"
    confirm "continue launching the Docker stack on :5433 anyway?" || prc=$?
    [ "$prc" -eq 0 ] || return 1
  fi

  step_n 2 4 "Prepare Compose manifest & .env in $DATA_DIR"
  mkdir -p "$DATA_DIR"
  fetch_with_backup "$RAW/docker-compose.yml" "$DATA_DIR/docker-compose.yml" \
    || { warn "could not download docker-compose.yml"; return 1; }
  mkdir -p "$DATA_DIR/docker"
  fetch_with_backup "$RAW/docker/init.sql" "$DATA_DIR/docker/init.sql" \
    || { warn "could not download docker/init.sql"; return 1; }
  ok "saved $DATA_DIR/docker-compose.yml (+ docker/init.sql)"
  local env_preexisting=0
  if [ -f "$DATA_DIR/.env" ]; then
    env_preexisting=1
    warn "$DATA_DIR/.env already exists; preserving your existing configuration"
  else
    fetch "$RAW/.env.example" "$DATA_DIR/.env" \
      || { warn "could not download .env.example"; return 1; }
    chmod 0600 "$DATA_DIR/.env" 2>/dev/null || true
    ok "saved $DATA_DIR/.env"
    ensure_docker_env_password "$DATA_DIR/.env" || warn "could not rotate SFOLTIRE_PG_PASSWORD in $DATA_DIR/.env"
  fi

  step_n 3 4 "Configure upstream LLM"
  local port suggestion rc=0 step_no=0 chosen_upstream=""
  choose_upstream_port || return 1
  port="$CHOSEN_UPSTREAM_PORT"
  suggestion="http://host.docker.internal:${port}/v1"

  if [ "$AUTO_FLOW" -eq 1 ]; then
    if [ "$env_preexisting" -eq 1 ]; then
      chosen_upstream="$(env_value_of "$DATA_DIR/.env" SFOLTIRE_UPSTREAM)"
      if [ -n "$INPUT" ]; then
        ask "keep existing SFOLTIRE_UPSTREAM [${chosen_upstream:-$suggestion}] (Enter = keep, or paste new URL): " "${chosen_upstream:-$suggestion}"
        if nav_back_or_quit; then return 0; fi
        if [ -n "$REPLY" ] && [ "$REPLY" != "$chosen_upstream" ]; then
          set_env_value "$DATA_DIR/.env" SFOLTIRE_UPSTREAM "$REPLY" && ok "SFOLTIRE_UPSTREAM=$REPLY (backup: .env.bak)"
          chosen_upstream="$REPLY"
        fi
      fi
    else
      if set_env_value "$DATA_DIR/.env" SFOLTIRE_UPSTREAM "$suggestion"; then
        ok "SFOLTIRE_UPSTREAM=$suggestion"
        chosen_upstream="$suggestion"
      fi
    fi
  else
    ask "SFOLTIRE_UPSTREAM [${suggestion}] (b=back): " "${suggestion}"
    if nav_back_or_quit; then return 0; fi
    if [ -n "$REPLY" ]; then
      if set_env_value "$DATA_DIR/.env" SFOLTIRE_UPSTREAM "$REPLY"; then
        ok "SFOLTIRE_UPSTREAM=$REPLY (backup: .env.bak)"
        chosen_upstream="$REPLY"
      else
        warn "could not update $DATA_DIR/.env"
      fi
    fi
  fi

  # Avoid host port :8082 conflict if a non-Compose embedder is already listening on the host.
  if port_open 127.0.0.1 8082 && [ "$env_preexisting" -eq 0 ] && [ -z "$(env_value_of "$DATA_DIR/.env" SFOLTIRE_EMBED_PORT)" ]; then
    set_env_value "$DATA_DIR/.env" SFOLTIRE_EMBED_PORT 8085 || true
    info "port :8082 is already in use on this host; mapped bundled Docker embedder to :8085 (SFOLTIRE_EMBED_PORT=8085)"
  fi

  step_n 4 4 "Pull images & launch stack"
  info "pulling images (first boot downloads ~373 MB of Harrier-0.6B ONNX weights)"
  ( cd "$DATA_DIR" && { run_docker_compose pull || true; } && run_docker_compose up -d ) || { warn "docker compose failed"; return 1; }
  if wait_for_port 127.0.0.1 5433 30; then
    ok "PostgreSQL 17 + pgvector listening on :5433"
  else
    warn "PostgreSQL is not listening on :5433 yet; check: docker compose ps"
  fi
  if wait_for_port 127.0.0.1 8083 45; then
    local dh_ok=0 dh_i=0
    while [ "$dh_i" -lt 10 ]; do
      if gateway_health_db_ok; then dh_ok=1; break; fi
      dh_i=$((dh_i + 1))
      sleep 1
    done
    if [ "$dh_ok" -eq 1 ]; then
      ok "sfoltire gateway healthy (db_ok=true) on :8083"
    else
      ok "sfoltire gateway listening on :8083"
      warn "health check did not confirm db_ok=true yet; check: cd $DATA_DIR && docker compose logs --tail=30 sfoltire"
    fi
  else
    warn "sfoltire gateway did not answer on :8083 yet; check: cd $DATA_DIR && docker compose ps"
  fi
  render_ready_box "Docker Compose" "${chosen_upstream:-$(env_value_of "$DATA_DIR/.env" SFOLTIRE_UPSTREAM)}" "$((SECONDS - flow_start))"
  open_url "$WEB_UI"
}

# -- menu 3: harnesses only ----------------------------------------------
integrate_only() {
  step "Connect coding harnesses"
  local bin="$BIN_DIR/sfoltire" bin_dir=""
  if [ ! -x "$bin" ]; then
    if have sfoltire; then bin="$(command -v sfoltire)"; else
      warn "sfoltire is not installed; run option [2] first"
      return 1
    fi
  fi
  bin_dir="$(dirname "$bin")"
  if [ -n "$INPUT" ]; then
    ( cd "$bin_dir" && "$bin" integrate <"$INPUT" )
  else
    ( cd "$bin_dir" && "$bin" integrate --all )
  fi
}

# -- menu 5: install missing tools ---------------------------------------
tool_present() {
  case "$1" in
    docker) have docker ;;
    llama) llama_server_path >/dev/null ;;
    ffmpeg) have ffmpeg ;;
    ollama) have ollama ;;
    lmstudio)
      [ -d "/Applications/LM Studio.app" ] || have lms || [ -d "$HOME/.lmstudio" ]
      ;;
    postgres)
      ensure_macos_pg17_path
      have psql || return 1
      grep -q 'PostgreSQL) 17\.' <<<"$(psql --version 2>/dev/null)"
      ;;
    *) return 1 ;;
  esac
}

tool_label() {
  case "$1" in
    docker) [ "$OS" = macos ] && printf 'Docker Desktop' || printf 'Docker Engine' ;;
    llama) printf 'llama.cpp' ;;
    ffmpeg) printf 'FFmpeg' ;;
    ollama) printf 'Ollama' ;;
    lmstudio) printf 'LM Studio' ;;
    postgres) printf 'PostgreSQL 17' ;;
    *) printf '%s' "$1" ;;
  esac
}

tool_group() { # grouped menu; LLM runtimes are alternatives - pick ONE
  case "$1" in
    llama|ollama|lmstudio) printf 'LLM runtime (pick ONE)' ;;
    ffmpeg) printf 'Media' ;;
    docker) printf 'Container' ;;
    postgres) printf 'Database' ;;
    *) printf '%s' "$1" ;;
  esac
}

install_tool() {
  case "$1" in
    docker)
      case "$OS" in
        macos)
          brew_install_cask docker && info "start Docker Desktop once from Applications"
          ;;
        linux) install_docker_engine ;;
      esac
      ;;
    llama) install_llama_cpp ;;
    ffmpeg)
      case "$OS" in
        macos) brew_install ffmpeg ;;
        linux)
          case "$DISTRO" in
            debian|ubuntu|linuxmint|pop)
              confirm "install ffmpeg with apt now?" || return 1
              sudo_run env DEBIAN_FRONTEND=noninteractive apt-get install -y ffmpeg
              ;;
            fedora|rhel|centos|rocky|almalinux)
              confirm "install ffmpeg with dnf now?" || return 1
              sudo_run dnf install -y ffmpeg
              ;;
            arch|manjaro)
              confirm "install ffmpeg with pacman now?" || return 1
              sudo_run pacman -S --needed --noconfirm ffmpeg
              ;;
            *) warn "no package recipe for $DISTRO"; info "official downloads: $FFMPEG_URL"; return 1 ;;
          esac
          ;;
      esac
      ;;
    ollama)
      case "$OS" in
        macos) brew_install ollama ;;
        linux)
          confirm "run the official Ollama installer now (curl https://ollama.com/install.sh | sh)?" || return 1
          info "official page: $OLLAMA_URL"
          curl -fsSL https://ollama.com/install.sh | sh
          ;;
      esac
      ;;
    lmstudio)
      case "$OS" in
        macos) brew_install_cask lm-studio ;;
        linux)
          warn "LM Studio ships as an AppImage on Linux"
          info "official download: $LMSTUDIO_URL"
          open_url "$LMSTUDIO_URL"
          return 1
          ;;
      esac
      ;;
    postgres) install_postgres ;;
    *) warn "unknown tool: $1"; return 1 ;;
  esac
}

install_missing_tools() {
  step "Install missing tools"
  local ids missing_ids missing_labels missing_groups count index n id label group last_group rc=0
  ids="llama ollama lmstudio ffmpeg docker postgres"
  while :; do
    missing_ids=""
    missing_labels=""
    missing_groups=""
    for id in $ids; do
      if tool_present "$id"; then continue; fi
      missing_ids="${missing_ids}${id}"$'\n'
      missing_labels="${missing_labels}$(tool_label "$id")"$'\n'
      missing_groups="${missing_groups}$(tool_group "$id")"$'\n'
    done
    count="$(printf '%s' "$missing_ids" | grep -c . || true)"
    if [ "$count" -eq 0 ]; then
      ok "all catalogued tools are installed"
      return 0
    fi
    info "missing tools (LLM runtime: pick ONE of llama.cpp / Ollama / LM Studio):"
    index=0
    last_group=""
    while IFS= read -r id; do
      [ -n "$id" ] || continue
      index=$((index + 1))
      label="$(printf '%s' "$missing_labels" | sed -n "${index}p")"
      group="$(printf '%s' "$missing_groups" | sed -n "${index}p")"
      if [ "$group" != "$last_group" ]; then
        say "  [${group}]"
        last_group="$group"
      fi
      say "    ${index}) $label"
    done <<EOF
$missing_ids
EOF
    say "  b) back"
    ask "choose [1-${count}, b]: " "b"
    if nav_back_or_quit; then return 0; fi
    n=0
    case "$REPLY" in
      ''|*[!0-9]*) warn "choose 1-${count} or b"; continue ;;
      *) n="$REPLY" ;;
    esac
    if [ "$n" -lt 1 ] || [ "$n" -gt "$count" ]; then
      warn "choose 1-${count} or b"
      continue
    fi
    id="$(printf '%s' "$missing_ids" | sed -n "${n}p")"
    rc=0
    install_tool "$id" || rc=$?
    if [ "$rc" -ne 0 ]; then
      warn "$(tool_label "$id") did not install"
    else
      record_external_tool "$id" "$(tool_label "$id")"
    fi
  done
}

# -- update ---------------------------------------------------------------
stop_running_gateway() {
  local pid="" stopped=0 i
  if [ -f "$DATA_DIR/sfoltire.pid" ]; then
    pid="$(tr -d '[:space:]' <"$DATA_DIR/sfoltire.pid" 2>/dev/null || true)"
    if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
      kill "$pid" 2>/dev/null || true
      stopped=1
      for i in 1 2 3 4 5 6 7 8 9 10; do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.5
      done
    fi
    rm -f "$DATA_DIR/sfoltire.pid"
  fi
  if [ "$stopped" -eq 0 ] && have pgrep; then
    local pids
    pids="$(pgrep -f "$BIN_DIR/sfoltire serve" 2>/dev/null || true)"
    if [ -n "$pids" ]; then
      stopped=1
      for pid in $pids; do
        kill "$pid" 2>/dev/null || true
      done
      sleep 1
    fi
  fi
  return $((1 - stopped))
}

update_sfoltire() {
  step "Update sfoltire"
  local updated=0
  local has_native=0 has_docker=0
  [ -x "$BIN_DIR/sfoltire" ] && has_native=1
  [ -f "$DATA_DIR/docker-compose.yml" ] && has_docker=1

  if [ "$has_native" -eq 1 ] || [ "$has_docker" -eq 0 ]; then
    if [ -z "$ASSET" ]; then
      warn "no prebuilt archive for $OS/$ARCH"
      if [ "$has_docker" -eq 0 ]; then return 1; fi
    else
      local tag tmp staged was_running=0
      tag="$(latest_tag)" || { warn "could not read the latest release from GitHub"; return 1; }
      [ -n "$tag" ] || { warn "GitHub returned no release tag"; return 1; }
      ok "latest release: $tag"
      tmp="$(mktemp -d)"
      info "downloading ${ASSET} and SHA256SUMS.txt..."
      fetch "https://github.com/${REPO}/releases/download/${tag}/${ASSET}" "$tmp/${ASSET}"         || { warn "download failed: $ASSET"; rm -rf "$tmp"; return 1; }
      fetch "https://github.com/${REPO}/releases/download/${tag}/SHA256SUMS.txt" "$tmp/SHA256SUMS.txt"         || { warn "download failed: SHA256SUMS.txt"; rm -rf "$tmp"; return 1; }
      # Verify SHA-256 BEFORE stopping any running process or touching the installed binary.
      verify_sha "$tmp/${ASSET}" "$tmp/SHA256SUMS.txt"         || { rm -rf "$tmp"; return 1; }
      tar -xzf "$tmp/${ASSET}" -C "$tmp"         || { warn "could not extract $ASSET"; rm -rf "$tmp"; return 1; }
      if [ ! -f "$tmp/sfoltire" ]; then
        warn "archive $ASSET did not contain sfoltire binary"
        rm -rf "$tmp"
        return 1
      fi
      if stop_running_gateway; then
        was_running=1
        info "stopped running sfoltire gateway for upgrade"
      fi
      mkdir -p "$BIN_DIR"
      staged="$BIN_DIR/.sfoltire.new.$$"
      cp "$tmp/sfoltire" "$staged"         || { warn "could not stage sfoltire in $BIN_DIR"; rm -rf "$tmp" "$staged"; return 1; }
      chmod 0755 "$staged"
      mv -f "$staged" "$BIN_DIR/sfoltire"         || { warn "could not replace $BIN_DIR/sfoltire"; rm -rf "$tmp" "$staged"; return 1; }
      rm -rf "$tmp"
      ok "updated $BIN_DIR/sfoltire to $tag (.env preserved)"
      if [ -f "$BIN_DIR/.env" ] && db_ready "$BIN_DIR"; then
        info "running: sfoltire migrate"
        ( cd "$BIN_DIR" && "$BIN_DIR/sfoltire" migrate </dev/null ) || warn "sfoltire migrate did not finish"
      fi
      if [ "$was_running" -eq 1 ]; then
        start_gateway
      fi
      updated=1
    fi
  fi

  if [ "$has_docker" -eq 1 ]; then
    if have docker && ensure_docker_daemon && docker_compose_ok; then
      info "updating Docker Compose stack in $DATA_DIR (preserving .env)"
      fetch_with_backup "$RAW/docker-compose.yml" "$DATA_DIR/docker-compose.yml"         || { warn "could not download docker-compose.yml"; return 1; }
      mkdir -p "$DATA_DIR/docker"
      fetch_with_backup "$RAW/docker/init.sql" "$DATA_DIR/docker/init.sql"         || { warn "could not download docker/init.sql"; return 1; }
      ( cd "$DATA_DIR" && run_docker_compose pull && run_docker_compose up -d )         || { warn "docker compose update failed"; return 1; }
      ok "Docker stack updated (.env preserved)"
      updated=1
    else
      warn "Docker Compose stack found in $DATA_DIR, but Docker daemon / Compose v2 is not ready"
    fi
  fi

  [ "$updated" -eq 1 ]
}

install_usage() {
  cat <<'EOF'
Usage: install.sh [--auto] [--docker] [--native] [--manual] [--update] [--help]

  (default)  Smart prompt: choose [1] Docker or [2] Native (Enter = recommended), or [m] full menu
  --auto     Install & launch the recommended path automatically (non-interactive safe)
  --docker   Install & launch the Docker Compose stack directly
  --native   Install & launch the Native binary + local PostgreSQL 17 stack directly
  --manual   Open the full numbered menu directly
  --update   Upgrade an existing binary / Docker Compose stack in place (.env preserved)
  --help     Show this help
EOF
}

parse_install_mode() { # parse_install_mode "$@" -> auto | docker | native | manual | update | help | prompt | invalid:<arg>
  local mode="${SFOLTIRE_INSTALL_MODE:-prompt}"
  while [ $# -gt 0 ]; do
    case "$1" in
      --auto|-y|--yes) mode="auto" ;;
      --docker)        mode="docker" ;;
      --native)        mode="native" ;;
      --manual|-m)     mode="manual" ;;
      --update)        mode="update" ;;
      --help|-h)       mode="help" ;;
      *)               printf 'invalid:%s' "$1"; return 1 ;;
    esac
    shift
  done
  case "$mode" in
    auto|docker|native|manual|update|help|prompt) printf '%s' "$mode"; return 0 ;;
    *) printf 'invalid:%s' "$mode"; return 1 ;;
  esac
}

run_recommended_auto() {
  local action="$1" prev_auto="$AUTO_FLOW" rc=0
  AUTO_FLOW=1
  case "$action" in
    native) install_binary || rc=$? ;;
    *)      install_docker_stack || rc=$? ;;
  esac
  AUTO_FLOW="$prev_auto"
  return "$rc"
}

run_quick_install_with_recovery() { # run_quick_install_with_recovery "docker"|"native" -> 0 done, 2 open menu
  local chosen="$1" alt="" alt_label=""
  if run_recommended_auto "$chosen"; then
    return 0
  fi
  if [ "$chosen" = "docker" ]; then
    alt="native"
    alt_label="Native Binary (no Docker)"
  else
    alt="docker"
    alt_label="Docker Stack"
  fi
  warn "${chosen} install did not finish."
  [ -n "$INPUT" ] || return 1
  say ""
  say "  Next step:"
  say "    [s] Switch to ${alt_label}"
  say "    [m] Open full menu (step-by-step)"
  say "    [q] Quit"
  ask "  Choose [s/m/q] (Enter = m): " "m"
  case "$NAV" in
    quit) return 0 ;;
  esac
  case "$(lower "$REPLY")" in
    s|switch)
      run_recommended_auto "$alt" || warn "${alt} install did not finish (re-run with --manual for full options)"
      return 0
      ;;
    q|quit|0)
      return 0
      ;;
    *)
      return 2
      ;;
  esac
}

# -- main -----------------------------------------------------------------
main() {
  local mode="" rec="" docker_desc="" native_desc="" rec_tag_docker="" rec_tag_native="" quick_prompt="" rc=0
  mode="$(parse_install_mode "$@")" || {
    warn "unknown option: ${mode#invalid:}"
    install_usage >&2
    return 2
  }
  if [ "$mode" = "help" ]; then
    install_usage
    return 0
  fi

  detect_platform
  if [ "$mode" = "update" ]; then
    init_ui_theme
    update_sfoltire
    return $?
  fi

  header
  rec="$(recommend_install_action)"
  docker_desc="Docker Stack  (PostgreSQL 17 + pgvector + Harrier-0.6B embedder + Web UI)"
  if [ "$OS" = "macos" ]; then
    native_desc="Native Stack  (sfoltire + Homebrew PostgreSQL 17 + pgvector v0.8.7, no Docker)"
  elif [ -n "$ASSET" ]; then
    native_desc="Native Binary (~/.local/bin/sfoltire + local PG17 + pgvector, no Docker)"
  else
    native_desc="Native Binary (no prebuilt archive for ${OS}/${ARCH}; requires Rust/cargo)"
  fi

  if [ "$mode" = "auto" ]; then
    INPUT=""
    run_recommended_auto "$rec"
    return $?
  fi
  if [ "$mode" = "docker" ]; then
    run_recommended_auto "docker"
    return $?
  fi
  if [ "$mode" = "native" ]; then
    run_recommended_auto "native"
    return $?
  fi

  if [ -z "$INPUT" ]; then
    say ""
    info "non-interactive stdin: nothing to ask. Re-run in a terminal, or use:"
    info "  bash install.sh --auto     (automatic recommended install)"
    info "  bash install.sh --docker   (Docker Compose stack)"
    info "  bash install.sh --native   (Native binary + local PostgreSQL 17)"
    info "  bash install.sh --manual   (full interactive menu)"
    info "  bash install.sh --update   (upgrade installed binary / Docker stack)"
    return 0
  fi

  if [ "$mode" = "prompt" ]; then
    if [ "$rec" = "native" ]; then
      rec_tag_native="  ${C_OK}[recommended]${C_RST}"
      quick_prompt="  Press [Enter] for [2] Native (recommended), [1] Docker, [m] menu, [u] uninstall, [q] quit: "
    else
      rec_tag_docker="  ${C_OK}[recommended]${C_RST}"
      quick_prompt="  Press [Enter] for [1] Docker (recommended), [2] Native, [m] menu, [u] uninstall, [q] quit: "
    fi
    say ""
    printf '  %sChoose how to install sfoltire:%s\n' "$C_BOLD" "$C_RST"
    printf '    %s[1]%s %s%s\n' "$C_TEAL" "$C_RST" "$docker_desc" "$rec_tag_docker"
    printf '    %s[2]%s %s%s\n' "$C_TEAL" "$C_RST" "$native_desc" "$rec_tag_native"
    say ""
    ask "$quick_prompt" "auto"
    case "$NAV" in
      quit) return 0 ;;
    esac
    case "$(lower "$REPLY")" in
      ""|auto|a|y|yes)
        rc=0
        run_quick_install_with_recovery "$rec" || rc=$?
        [ "$rc" -eq 2 ] || return 0
        ;;
      1|d|docker)
        rc=0
        run_quick_install_with_recovery "docker" || rc=$?
        [ "$rc" -eq 2 ] || return 0
        ;;
      2|n|native)
        rc=0
        run_quick_install_with_recovery "native" || rc=$?
        [ "$rc" -eq 2 ] || return 0
        ;;
      u|uninstall)
        uninstall_sfoltire || warn "uninstall did not finish"
        return 0
        ;;
      m|menu|manual)
        ;;
      3) integrate_only || warn "option 3 did not finish"; return 0 ;;
      4) install_embedder || warn "option 4 did not finish"; return 0 ;;
      5) install_missing_tools || warn "option 5 did not finish"; return 0 ;;
      6) update_sfoltire || warn "option 6 did not finish"; return 0 ;;
      0) return 0 ;;
      *)
        info "opening full menu..."
        ;;
    esac
  fi

  while :; do
    say ""
    say "  1) Full Docker stack (recommended - includes PostgreSQL 17 + pgvector + embedder + Web UI)"
    say "  2) Native binary (~/.local/bin/sfoltire + local or LAN PostgreSQL 17 + pgvector)"
    say "  3) Connect coding harnesses only (MCP + Agent Skill)"
    say "  4) Local embedder (llama.cpp + embedding model picker)"
    say "  5) Install Optional Tools (LLM runtime - pick one, FFmpeg, Docker, PostgreSQL)"
    say "  6) Update sfoltire (upgrade binary / Docker stack, keep .env & data)"
    say "  u) Uninstall sfoltire"
    say "  0) Exit"
    ask "choose [0-6, u, b]: " "0"
    case "$NAV" in
      quit) return 0 ;;
      back) info "already at the main menu"; continue ;;
    esac
    PAUSE_SKIP=0
    case "$REPLY" in
      1) install_docker_stack || warn "option 1 did not finish" ;;
      2) install_binary || warn "option 2 did not finish" ;;
      3) integrate_only || warn "option 3 did not finish" ;;
      4) install_embedder || warn "option 4 did not finish" ;;
      5) install_missing_tools || warn "option 5 did not finish" ;;
      6) update_sfoltire || warn "option 6 did not finish" ;;
      u|U) uninstall_sfoltire || warn "uninstall did not finish" ;;
      0|q|Q) return 0 ;;
      *) warn "choose 0-6 or u" ;;
    esac
    # `b` exits return immediately; the pause is only after real work.
    if [ "$PAUSE_SKIP" = "1" ]; then continue; fi
    pause || return 0
  done
}

if [ "${SFOLTIRE_NO_MAIN:-0}" != "1" ]; then
  main "$@"
fi
