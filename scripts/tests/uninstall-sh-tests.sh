#!/usr/bin/env bash
# shellcheck disable=SC1090
# Unit tests for scripts/uninstall.sh (plain bash, no bats, ASCII).
set -u

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
UNINSTALL="$REPO_ROOT/scripts/uninstall.sh"

FAILURES=0
pass() { printf '[ok] %s\n' "$1"; }
fail() { printf '[fail] %s\n' "$1"; FAILURES=$((FAILURES + 1)); }
assert_ok() { # assert_ok NAME COMMAND...
  local name="$1"; shift
  if "$@" >/dev/null 2>&1; then pass "$name"; else fail "$name"; fi
}
assert_deny() { # assert_deny NAME PATH
  if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1 && safe_delete_path "$2" ); then
    fail "$1"
  else
    pass "$1"
  fi
}
assert_allow() { # assert_allow NAME PATH
  if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1 && safe_delete_path "$2" ); then
    pass "$1"
  else
    fail "$1"
  fi
}

TMP_HOME="$(mktemp -d "${TMPDIR:-/tmp}/sfoltire-uninstall-test.XXXXXX")" || {
  printf '[fail] mktemp\n'
  exit 1
}
cleanup() { rm -rf "$TMP_HOME"; }
trap cleanup EXIT

export HOME="$TMP_HOME"
mkdir -p "$HOME/.local/bin" "$HOME/.sfoltire"

# Source once per subshell; SFOLTIRE_NO_MAIN=1 must have no side effects.
( set -u; SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" ) >/dev/null 2>&1

if [ -x "$UNINSTALL" ] || [ -f "$UNINSTALL" ]; then
  pass "uninstall.sh exists"
else
  fail "uninstall.sh exists"
fi

# safe_delete_path: deny list
assert_deny "deny: root" "/"
assert_deny "deny: HOME" "$HOME"
assert_deny "deny: HOME-slash" "$HOME/"
assert_deny "deny: /usr" "/usr"
assert_deny "deny: /etc" "/etc"
assert_deny "deny: /bin" "/bin"
assert_deny "deny: /sbin" "/sbin"
assert_deny "deny: /System" "/System"
assert_deny "deny: relative path" "sfoltire"
assert_deny "deny: empty" ""
assert_deny "deny: unrelated home path" "$HOME/Documents/report.pdf"
assert_deny "deny: .local/bin non-sfoltire" "$HOME/.local/bin/other-tool"

# safe_delete_path: allow list
assert_allow "allow: DATA_DIR" "$HOME/.sfoltire"
assert_allow "allow: DATA_DIR child" "$HOME/.sfoltire/x"
assert_allow "allow: DATA_DIR deep" "$HOME/.sfoltire/a/b/c"
assert_allow "allow: launcher sfoltire" "$HOME/.local/bin/sfoltire"
assert_allow "allow: launcher sfoltire-tray" "$HOME/.local/bin/sfoltire-tray"
assert_allow "allow: launcher sfoltire-embedder" "$HOME/.local/bin/sfoltire-embedder"

# embedder_command: reads "command" field, empty when missing
mkdir -p "$HOME/.sfoltire/embedder"
printf '{"command": "/opt/llama/llama-server", "port": 8090}\n' >"$HOME/.sfoltire/embedder.json"
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     [ "$(embedder_command "$HOME/.sfoltire/embedder.json")" = "/opt/llama/llama-server" ] ); then
  pass "embedder_command reads command"
else
  fail "embedder_command reads command"
fi
printf '{"port": 8090}\n' >"$HOME/.sfoltire/embedder.json"
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     [ -z "$(embedder_command "$HOME/.sfoltire/embedder.json")" ] ); then
  pass "embedder_command empty when no command"
else
  fail "embedder_command empty when no command"
fi
rm -f "$HOME/.sfoltire/embedder.json"

# recorded_tool_ids / recorded_tool_labels: parse installer's JSON records
REC_FILE="$TMP_HOME/installed-by-sfoltire.json"
{
  printf '[\n'
  printf '  {"id": "docker", "name": "Docker Desktop"},\n'
  printf '  {"id": "ffmpeg", "name": "FFmpeg"}\n'
  printf ']\n'
} >"$REC_FILE"
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     [ "$(recorded_tool_ids "$REC_FILE")" = "docker
ffmpeg" ] ); then
  pass "recorded_tool_ids parses ids"
else
  fail "recorded_tool_ids parses ids"
fi
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     case "$(recorded_tool_labels "$REC_FILE")" in
       *"Docker Desktop (docker)"*"FFmpeg (ffmpeg)"*) true ;;
       *) false ;;
     esac ); then
  pass "recorded_tool_labels formats name (id)"
else
  fail "recorded_tool_labels formats name (id)"
fi
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     [ -z "$(recorded_tool_ids "$TMP_HOME/missing.json")" ] ); then
  pass "recorded_tool_ids empty when file missing"
else
  fail "recorded_tool_ids empty when file missing"
fi

# process_stop_targets: only exact paths under the given bin dir
mkdir -p "$TMP_HOME/fakebin"
touch "$TMP_HOME/fakebin/sfoltire"
chmod +x "$TMP_HOME/fakebin/sfoltire"
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     [ "$(process_stop_targets "$TMP_HOME/fakebin")" = "" ] ); then
  pass "process_stop_targets empty when nothing runs"
else
  fail "process_stop_targets empty when nothing runs"
fi
# a path outside the bin dir must never be selected: simulate by pointing at /usr/bin
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     [ "$(process_stop_targets "/usr/bin")" = "" ] ); then
  pass "process_stop_targets ignores foreign bin dir"
else
  fail "process_stop_targets ignores foreign bin dir"
fi

# strip_path_snippet: marker-gated, idempotent
printf 'export A=1\n' >"$TMP_HOME/no-marker.rc"
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     strip_path_snippet "$TMP_HOME/no-marker.rc" >/dev/null 2>&1
     [ "$(cat "$TMP_HOME/no-marker.rc")" = "export A=1" ] ); then
  pass "strip_path_snippet leaves unmarked file"
else
  fail "strip_path_snippet leaves unmarked file"
fi
{
  printf 'export A=1\n'
  printf '# sfoltire\n'
  printf 'export PATH="$HOME/.local/bin:$PATH"\n'
} >"$TMP_HOME/marked.rc"
( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
  strip_path_snippet "$TMP_HOME/marked.rc" >/dev/null 2>&1
  strip_path_snippet "$TMP_HOME/marked.rc" >/dev/null 2>&1 )
if grep -q '# sfoltire' "$TMP_HOME/marked.rc"; then
  fail "strip_path_snippet removes marker block"
else
  pass "strip_path_snippet removes marker block"
fi
if [ "$(cat "$TMP_HOME/marked.rc")" = "export A=1" ]; then
  pass "strip_path_snippet keeps other lines"
else
  fail "strip_path_snippet keeps other lines"
fi

# list_delete_targets: selection of deletion targets
mkdir -p "$HOME/.local/share/applications"
printf 'x' >"$HOME/.local/bin/sfoltire"
printf 'x' >"$HOME/.local/share/applications/sfoltire.desktop"
targets="$( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
  list_delete_targets "$HOME/.local/bin" "$HOME/.sfoltire" "$HOME/.local/share/applications" )"
case "$targets" in
  *"$HOME/.local/bin/sfoltire"*) pass "list_delete_targets includes launcher" ;;
  *) fail "list_delete_targets includes launcher" ;;
esac
case "$targets" in
  *"$HOME/.local/share/applications/sfoltire.desktop"*) pass "list_delete_targets includes desktop file" ;;
  *) fail "list_delete_targets includes desktop file" ;;
esac
case "$targets" in
  *"$HOME/.sfoltire"*) pass "list_delete_targets includes DATA_DIR" ;;
  *) fail "list_delete_targets includes DATA_DIR" ;;
esac
case "$targets" in
  *"$HOME/.local/bin/sfoltire-tray"*) fail "list_delete_targets omits missing tray" ;;
  *) pass "list_delete_targets omits missing tray" ;;
esac

# find_compose_file: picks existing compose file, empty otherwise
mkdir -p "$TMP_HOME/compose-dir"
printf 'services: {}\n' >"$TMP_HOME/compose-dir/compose.yaml"
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     [ "$(find_compose_file "$TMP_HOME/compose-dir")" = "$TMP_HOME/compose-dir/compose.yaml" ] ); then
  pass "find_compose_file finds compose.yaml"
else
  fail "find_compose_file finds compose.yaml"
fi
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     ! find_compose_file "$TMP_HOME" >/dev/null 2>&1 ); then
  pass "find_compose_file empty when none"
else
  fail "find_compose_file empty when none"
fi

# resolve_sfoltire_compose_file: prefers DATA_DIR root (where install.sh writes it),
# accepts sfoltire compose in CWD, and refuses unrelated CWD compose files.
mkdir -p "$TMP_HOME/res-data" "$TMP_HOME/res-foreign" "$TMP_HOME/res-sfoltire-cwd"
printf 'services:\n  postgres:\n' >"$TMP_HOME/res-foreign/docker-compose.yml"
printf 'services:\n  sfoltire:\n' >"$TMP_HOME/res-sfoltire-cwd/docker-compose.yml"
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     ! resolve_sfoltire_compose_file "$TMP_HOME/res-data" "$TMP_HOME/res-foreign" >/dev/null 2>&1 ); then
  pass "resolve_sfoltire_compose_file ignores unrelated docker-compose.yml in CWD"
else
  fail "resolve_sfoltire_compose_file ignores unrelated docker-compose.yml in CWD"
fi
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     [ "$(resolve_sfoltire_compose_file "$TMP_HOME/res-data" "$TMP_HOME/res-sfoltire-cwd")" = "$TMP_HOME/res-sfoltire-cwd/docker-compose.yml" ] ); then
  pass "resolve_sfoltire_compose_file accepts sfoltire docker-compose.yml in CWD"
else
  fail "resolve_sfoltire_compose_file accepts sfoltire docker-compose.yml in CWD"
fi
printf 'services:\n  sfoltire:\n' >"$TMP_HOME/res-data/docker-compose.yml"
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     [ "$(resolve_sfoltire_compose_file "$TMP_HOME/res-data" "$TMP_HOME/res-sfoltire-cwd")" = "$TMP_HOME/res-data/docker-compose.yml" ] ); then
  pass "resolve_sfoltire_compose_file prefers DATA_DIR/docker-compose.yml over CWD"
else
  fail "resolve_sfoltire_compose_file prefers DATA_DIR/docker-compose.yml over CWD"
fi

# docker_compose_v2_standalone_ok: accepts v2, rejects legacy v1
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     have() { [ "$1" = "docker-compose" ]; }
     docker-compose() { printf 'Docker Compose version 2.26.1\n'; }
     docker_compose_v2_standalone_ok ); then
  pass "docker_compose_v2_standalone_ok accepts Compose v2"
else
  fail "docker_compose_v2_standalone_ok accepts Compose v2"
fi
if ( SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
     have() { [ "$1" = "docker-compose" ]; }
     docker-compose() { printf 'docker-compose version 1.29.2, build unknown\n'; }
     ! docker_compose_v2_standalone_ok ); then
  pass "docker_compose_v2_standalone_ok rejects legacy Compose v1"
else
  fail "docker_compose_v2_standalone_ok rejects legacy Compose v1"
fi

# offer_docker_down: finds DATA_DIR/docker-compose.yml, uses sudo + standalone v2 when needed,
# and NEVER runs `down -v` when KEEP_DATA=1 even under PURGE=1.
DOCKER_DOWN_LOG="$( (
  SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
  PURGE=1
  KEEP_DATA=1
  have() {
    case "$1" in
      docker|docker-compose|sudo) return 0 ;;
      *) command -v "$1" >/dev/null 2>&1 ;;
    esac
  }
  id() { [ "${1:-}" = "-u" ] && printf '1000\n' || command id "$@"; }
  docker() { return 1; }
  docker-compose() {
    if [ "${1:-}" = "version" ]; then printf 'Docker Compose version 2.26.1\n'; return 0; fi
    return 0
  }
  sudo() {
    if [ "${1:-}" = "-n" ]; then shift; fi
    if [ "${1:-}" = "docker" ] && [ "${2:-}" = "info" ]; then return 0; fi
    if [ "${1:-}" = "docker" ] && [ "${2:-}" = "compose" ]; then return 1; fi
    printf 'SUDO_CMD:%s\n' "$*"
    return 0
  }
  offer_docker_down "$TMP_HOME/res-data"
) 2>&1 )"
case "$DOCKER_DOWN_LOG" in
  *"SUDO_CMD:docker-compose down"*)
    case "$DOCKER_DOWN_LOG" in
      *"down -v"*) fail "offer_docker_down uses sudo + standalone v2 and respects KEEP_DATA=1" ;;
      *) pass "offer_docker_down uses sudo + standalone v2 and respects KEEP_DATA=1" ;;
    esac
    ;;
  *) fail "offer_docker_down uses sudo + standalone v2 and respects KEEP_DATA=1" ;;
esac

# stop_embedder: inspects both DATA_DIR/embedder.json and BIN_DIR/embedder.json
mkdir -p "$TMP_HOME/emb-data" "$TMP_HOME/emb-bin"
printf '{"command": "/opt/sfoltire/bin/llama-server", "port": 8082}\n' >"$TMP_HOME/emb-bin/embedder.json"
EMB_OUT="$( (
  SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" >/dev/null 2>&1
  running_pids_for() { printf ''; }
  stop_embedder "$TMP_HOME/emb-data" "$TMP_HOME/emb-bin"
) 2>&1 )"
case "$EMB_OUT" in
  *"/opt/sfoltire/bin/llama-server"*) pass "stop_embedder checks BIN_DIR/embedder.json too" ;;
  *) fail "stop_embedder checks BIN_DIR/embedder.json too" ;;
esac

# sourcing has no side effects: fresh empty HOME stays empty after sourcing
EMPTY_HOME="$(mktemp -d "${TMPDIR:-/tmp}/sfoltire-uninstall-empty.XXXXXX")"
( export HOME="$EMPTY_HOME"; set -u; SFOLTIRE_NO_MAIN=1 . "$UNINSTALL" ) >/dev/null 2>&1
if [ -z "$(ls -A "$EMPTY_HOME")" ]; then
  pass "source has no side effects"
  rm -rf "$EMPTY_HOME"
else
  fail "source has no side effects"
  rm -rf "$EMPTY_HOME"
fi

if [ "$FAILURES" = "0" ]; then
  printf 'all tests passed\n'
  exit 0
else
  printf '%d test(s) failed\n' "$FAILURES"
  exit 1
fi