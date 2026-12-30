#!/usr/bin/env bash
# sfoltire uninstaller.
# POSIX-friendly bash, bash 3.2 compatible, ASCII only.
set -u

BIN_DIR="${HOME}/.local/bin"
DATA_DIR="${HOME}/.sfoltire"
APPS_DIR="${HOME}/.local/share/applications"
RECORDED_TOOLS_FILE="${HOME}/.local/state/sfoltire/installed-by-sfoltire.json"
PATH_MARKER="# sfoltire"

PURGE=0
ASSUME_YES=0
KEEP_DATA=0
TTY=0
UNINSTALL_DOCKER_SUDO=0
UNINSTALL_COMPOSE_MODE=""

usage() {
  cat <<'EOF'
Usage: uninstall.sh [--purge] [--yes] [--keep-data] [--help]

  --purge      also delete user data
  --yes        non-interactive: approve destructive steps without prompting
  --keep-data  never delete user data (overrides --purge)
  --help       show this help
EOF
}

ok() { printf '  [ok] %s\n' "$1"; }
warn() { printf '  [!!] %s\n' "$1"; }
info() { printf '  --   %s\n' "$1"; }
have() { command -v "$1" >/dev/null 2>&1; }

sudo_run() {
  if [ "$(id -u)" -eq 0 ]; then
    "$@"
    return $?
  fi
  if ! have sudo; then
    warn "sudo is not available; run manually: $*"
    return 1
  fi
  info "running: sudo $*"
  sudo "$@"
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

detect_docker_compose_runner() { # sets UNINSTALL_DOCKER_SUDO (0/1) and UNINSTALL_COMPOSE_MODE (plugin/standalone)
  UNINSTALL_DOCKER_SUDO=0
  UNINSTALL_COMPOSE_MODE=""
  if ! have docker && ! have docker-compose; then
    return 1
  fi
  if have docker; then
    if ! docker info >/dev/null 2>&1; then
      if [ "$(id -u)" -ne 0 ] && have sudo; then
        if [ "$TTY" = "1" ]; then
          sudo docker info >/dev/null 2>&1 && UNINSTALL_DOCKER_SUDO=1
        else
          sudo -n docker info >/dev/null 2>&1 && UNINSTALL_DOCKER_SUDO=1
        fi
      fi
    fi
    if [ "$UNINSTALL_DOCKER_SUDO" = "1" ]; then
      if [ "$TTY" = "1" ]; then
        if sudo docker compose version >/dev/null 2>&1; then
          UNINSTALL_COMPOSE_MODE="plugin"
          return 0
        fi
      else
        if sudo -n docker compose version >/dev/null 2>&1; then
          UNINSTALL_COMPOSE_MODE="plugin"
          return 0
        fi
      fi
    else
      if docker compose version >/dev/null 2>&1; then
        UNINSTALL_COMPOSE_MODE="plugin"
        return 0
      fi
    fi
  fi
  if docker_compose_v2_standalone_ok; then
    UNINSTALL_COMPOSE_MODE="standalone"
    return 0
  fi
  return 1
}

run_docker_compose() {
  if [ "$UNINSTALL_COMPOSE_MODE" = "standalone" ]; then
    if [ "$UNINSTALL_DOCKER_SUDO" = "1" ]; then
      sudo_run docker-compose "$@"
    else
      docker-compose "$@"
    fi
    return $?
  fi
  if [ "$UNINSTALL_DOCKER_SUDO" = "1" ]; then
    sudo_run docker compose "$@"
  else
    docker compose "$@"
  fi
}

confirm() { # confirm PROMPT -> 0 approved; never prompts without a TTY
  [ "$TTY" = "1" ] || return 1
  printf '  %s [y/N] ' "$1"
  local ans="" input=/dev/stdin
  # Under `curl | bash` stdin IS the script stream: reading answers from it
  # would desync execution. Prefer the controlling terminal when present.
  if { : </dev/tty; } 2>/dev/null; then input=/dev/tty; fi
  if ! read -r ans <"$input"; then ans=""; fi
  case "$(printf '%s' "$ans" | tr '[:upper:]' '[:lower:]')" in
    y|yes) return 0 ;;
    *) return 1 ;;
  esac
}

confirm_default_yes() { # confirm_default_yes PROMPT -> 0 yes (default), 1 no; never prompts without a TTY
  [ "$TTY" = "1" ] || return 0
  printf '  %s [Y/n] ' "$1"
  local ans="" input=/dev/stdin
  if { : </dev/tty; } 2>/dev/null; then input=/dev/tty; fi
  if ! read -r ans <"$input"; then ans=""; fi
  case "$(printf '%s' "$ans" | tr '[:upper:]' '[:lower:]')" in
    n|no) return 1 ;;
    *) return 0 ;;
  esac
}

recorded_tool_ids() { # recorded_tool_ids FILE -> one package id per line
  local f="$1"
  [ -f "$f" ] || return 0
  grep '"id":' "$f" 2>/dev/null | sed 's/.*"id": *"\([^"]*\)".*/\1/' || true
}

recorded_tool_labels() { # recorded_tool_labels FILE -> "name (id), ..." for prompts
  local f="$1" ids names out="" id name i=1
  [ -f "$f" ] || return 0
  ids="$(recorded_tool_ids "$f")"
  names="$(grep '"name":' "$f" 2>/dev/null | sed 's/.*"name": *"\([^"]*\)".*/\1/' || true)"
  while IFS= read -r id; do
    [ -n "$id" ] || continue
    name="$(printf '%s\n' "$names" | sed -n "${i}p")"
    [ -n "$name" ] || name="$id"
    if [ -n "$out" ]; then out="${out}, "; fi
    out="${out}${name} (${id})"
    i=$((i + 1))
  done <<EOF
$ids
EOF
  printf '%s' "$out"
}

installed_apt_pkgs() { # installed_apt_pkgs PKG... -> prints only installed package names
  local pkg=""
  have dpkg-query || return 0
  for pkg in "$@"; do
    if dpkg-query -W -f='${Status}\n' "$pkg" 2>/dev/null | grep -q 'install ok installed'; then
      printf '%s\n' "$pkg"
    fi
  done
}

remove_external_tool() { # remove_external_tool ID -> best-effort removal of OUR recorded tool
  local id="$1" pkgs="" target=""
  case "$(uname -s)" in
    Darwin)
      if ! have brew; then
        warn "brew is not available; remove ${id} manually"
        return 1
      fi
      case "$id" in
        docker) brew uninstall --cask docker ;;
        llama) brew uninstall llama.cpp ;;
        ffmpeg) brew uninstall ffmpeg ;;
        ollama) brew uninstall ollama ;;
        lmstudio) brew uninstall --cask lm-studio ;;
        postgres) brew uninstall postgresql@17 ;;
        *) warn "no removal recipe for ${id}; remove it manually"; return 1 ;;
      esac
      ;;
    Linux)
      case "$id" in
        docker)
          if have apt-get; then
            pkgs="$(installed_apt_pkgs docker.io docker-compose docker-compose-v2 docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin | tr '\n' ' ')"
            if [ -n "${pkgs% }" ]; then
              # shellcheck disable=SC2086
              sudo_run env DEBIAN_FRONTEND=noninteractive apt-get remove -y $pkgs
              return $?
            fi
            info "no recorded Docker apt packages remain installed"
            return 0
          elif have dnf; then
            sudo_run dnf remove -y docker docker-compose-plugin
            return $?
          elif have pacman; then
            sudo_run pacman -Rs --noconfirm docker docker-compose
            return $?
          fi
          info "  sudo apt-get remove -y docker.io docker-compose docker-compose-v2 docker-ce docker-compose-plugin (or your distro equivalent)"
          return 1
          ;;
        llama)
          if [ -L "$BIN_DIR/llama-server" ]; then
            target="$(readlink "$BIN_DIR/llama-server" 2>/dev/null || true)"
            case "$target" in
              "$DATA_DIR"/llama.cpp/*) rm -f "$BIN_DIR/llama-server" ;;
            esac
          fi
          if [ -d "$DATA_DIR/llama.cpp" ] && safe_delete_path "$DATA_DIR/llama.cpp"; then
            rm -rf "$DATA_DIR/llama.cpp"
            return $?
          fi
          info "llama.cpp source directory already gone"
          return 0
          ;;
        ffmpeg)
          if have apt-get; then
            sudo_run env DEBIAN_FRONTEND=noninteractive apt-get remove -y ffmpeg
            return $?
          elif have dnf; then
            sudo_run dnf remove -y ffmpeg
            return $?
          elif have pacman; then
            sudo_run pacman -Rs --noconfirm ffmpeg
            return $?
          fi
          info "  sudo apt-get remove -y ffmpeg (or your distro equivalent)"
          return 1
          ;;
        postgres)
          if [ "$PURGE" != "1" ] && ! confirm "Really uninstall system PostgreSQL 17 packages? (other databases on this server may be affected)"; then
            info "kept PostgreSQL 17 packages"
            return 1
          fi
          if have apt-get; then
            pkgs="$(installed_apt_pkgs postgresql-17 postgresql-17-pgvector | tr '\n' ' ')"
            if [ -n "${pkgs% }" ]; then
              # shellcheck disable=SC2086
              sudo_run env DEBIAN_FRONTEND=noninteractive apt-get remove -y $pkgs
              return $?
            fi
            info "no PostgreSQL 17 apt packages remain installed"
            return 0
          elif have dnf; then
            sudo_run dnf remove -y postgresql17-server postgresql17-pgvector
            return $?
          elif have pacman; then
            sudo_run pacman -Rs --noconfirm postgresql pgvector
            return $?
          fi
          info "  sudo apt-get remove -y postgresql-17 postgresql-17-pgvector (or your distro equivalent)"
          return 1
          ;;
        ollama)
          warn "remove Ollama with its official uninstall instructions: https://ollama.com"
          return 1
          ;;
        lmstudio)
          warn "remove the LM Studio AppImage/application manually"
          return 1
          ;;
        *)
          warn "no automatic removal for ${id}; remove it manually"
          return 1
          ;;
      esac
      ;;
    *)
      warn "no automatic removal on this OS for ${id}; remove it manually"
      return 1
      ;;
  esac
}

offer_recorded_tools() { # offer_recorded_tools FILE -> offer removal of tools WE installed
  local f="$1" ids labels approved=0 id failures=0
  [ -f "$f" ] || return 0
  ids="$(recorded_tool_ids "$f")"
  [ -n "$ids" ] || return 0
  labels="$(recorded_tool_labels "$f")"
  if [ "$ASSUME_YES" = "1" ] || [ "$PURGE" = "1" ]; then
    approved=1
  elif confirm "Also uninstall external tools installed by sfoltire (${labels})? (default: keep them)"; then
    approved=1
  fi
  if [ "$approved" != "1" ]; then
    info "kept external tools installed by sfoltire: ${labels}"
    return 0
  fi
  while IFS= read -r id; do
    [ -n "$id" ] || continue
    info "removing externally installed tool: ${id}"
    if remove_external_tool "$id"; then
      ok "removed ${id}"
    else
      warn "could not remove ${id} automatically (see above)"
      failures=$((failures + 1))
    fi
  done <<EOF
$ids
EOF
  if [ "$failures" = "0" ]; then
    rm -f "$f" && ok "cleared ${f}"
  else
    info "kept ${f} for the tools that remain installed"
  fi
  return 0
}

safe_delete_path() { # safe_delete_path PATH -> 0 only for paths we may delete
  local p="${1:-}"
  [ -n "$p" ] || return 1
  case "$p" in
    /*) ;;
    *) return 1 ;;
  esac
  case "$p" in
    /|"$HOME"|"$HOME"/|/usr|/etc|/bin|/sbin|/System) return 1 ;;
    *) ;;
  esac
  case "$p" in
    "$HOME"/.sfoltire|"$HOME"/.sfoltire/*) return 0 ;;
    "$HOME"/.local/bin/sfoltire*) return 0 ;;
  esac
  return 1
}

running_pids_for() { # running_pids_for ABS_PATH -> pids whose argv[0] matches exactly
  local target="$1"
  ps -axo pid=,args= 2>/dev/null | awk -v t="$target" '$2 == t { print $1 }'
}

process_stop_targets() { # process_stop_targets BIN_DIR -> exact paths of our running binaries
  local bin_dir="$1" name f
  for name in sfoltire sfoltire-tray; do
    f="${bin_dir}/${name}"
    [ -x "$f" ] || continue
    if [ -n "$(running_pids_for "$f")" ]; then
      printf '%s\n' "$f"
    fi
  done
}

stop_process_targets() { # stop_process_targets [BIN_DIR] -> stops our running binaries + pidfile
  local bin_dir="${1:-$BIN_DIR}" t pid rc=0 stopped_pids="" i still=0
  while IFS= read -r t; do
    [ -n "$t" ] || continue
    for pid in $(running_pids_for "$t"); do
      if kill "$pid" 2>/dev/null; then
        ok "stopped $(basename "$t") (pid $pid)"
        stopped_pids="$stopped_pids $pid"
      else
        warn "could not stop $(basename "$t") (pid $pid)"
        rc=1
      fi
    done
  done <<EOF
$(process_stop_targets "$bin_dir")
EOF
  if [ -f "$DATA_DIR/sfoltire.pid" ]; then
    pid="$(tr -d '[:space:]' <"$DATA_DIR/sfoltire.pid" 2>/dev/null || true)"
    case "$pid" in
      ''|*[!0-9]*) pid="" ;;
    esac
    if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
      case "$(ps -p "$pid" -o args= 2>/dev/null || true)" in
        *sfoltire*)
          if kill "$pid" 2>/dev/null; then
            ok "stopped sfoltire (pid $pid)"
            stopped_pids="$stopped_pids $pid"
          fi
          ;;
      esac
    fi
    rm -f "$DATA_DIR/sfoltire.pid"
  fi
  if [ -n "$stopped_pids" ]; then
    for i in 1 2 3 4 5 6; do
      still=0
      for pid in $stopped_pids; do
        if kill -0 "$pid" 2>/dev/null; then still=1; fi
      done
      [ "$still" = "0" ] && break
      sleep 0.5 2>/dev/null || sleep 1
    done
  fi
  return "$rc"
}

embedder_command() { # embedder_command EMBEDDER_JSON -> "command" field or empty
  local f="$1"
  [ -f "$f" ] || return 0
  sed -n 's/.*"command"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$f" | head -n 1
}

stop_embedder() { # stop_embedder DATA_DIR [BIN_DIR] -> stops llama-server only if it matches embedder.json
  local data_dir="$1" bin_dir="${2:-}" json="" cfg="" pid="" rc=0 found_any=0 seen_cmds=""
  for json in "$data_dir/embedder.json" "${bin_dir:+$bin_dir/embedder.json}"; do
    [ -n "$json" ] && [ -f "$json" ] || continue
    found_any=1
    cfg="$(embedder_command "$json")"
    [ -n "$cfg" ] || continue
    case "
${seen_cmds}
" in
      *"
${cfg}
"*) continue ;;
    esac
    seen_cmds="${seen_cmds}
${cfg}"
    if [ -n "$(running_pids_for "$cfg")" ]; then
      for pid in $(running_pids_for "$cfg"); do
        if kill "$pid" 2>/dev/null; then
          ok "stopped embedder (pid $pid)"
        else
          warn "could not stop embedder (pid $pid)"
          rc=1
        fi
      done
    else
      info "embedder not running (configured: $cfg)"
    fi
  done
  if [ "$found_any" = "0" ]; then
    info "no embedder.json, nothing to stop"
  fi
  return "$rc"
}

remove_managed_embedder_files() { # remove_managed_embedder_files BIN_DIR -> cleans sfoltire-owned embedder descriptors
  local bin_dir="$1" cfg=""
  if [ -f "$bin_dir/embedder.json" ]; then
    cfg="$(embedder_command "$bin_dir/embedder.json")"
    rm -f "$bin_dir/embedder.json" && ok "removed $bin_dir/embedder.json"
    case "$cfg" in
      "$bin_dir"/llama/*)
        if [ -d "$bin_dir/llama" ]; then
          rm -rf "$bin_dir/llama" && ok "removed managed $bin_dir/llama"
        fi
        ;;
    esac
  fi
  if [ -f "$bin_dir/start-embedder.sh" ] && grep -q '^# sfoltire local embedder:' "$bin_dir/start-embedder.sh" 2>/dev/null; then
    rm -f "$bin_dir/start-embedder.sh" && ok "removed $bin_dir/start-embedder.sh"
  fi
}

find_pg_ctl() { # find_pg_ctl -> path of a pg_ctl that may belong to our local cluster
  local cand
  for cand in \
    /opt/homebrew/opt/postgresql@17/bin/pg_ctl \
    /usr/local/opt/postgresql@17/bin/pg_ctl \
    /usr/lib/postgresql/17/bin/pg_ctl; do
    [ -x "$cand" ] && { printf '%s\n' "$cand"; return 0; }
  done
  if have pg_ctl; then
    command -v pg_ctl
    return 0
  fi
  return 1
}

stop_local_postgres() { # stop_local_postgres DATA_DIR -> pg_ctl stop -m fast if the cluster is ours
  local pgdata="$1/pgdata" ctl
  [ -f "${pgdata}/PG_VERSION" ] || { info "no local pgdata cluster, nothing to stop"; return 0; }
  if ! ctl="$(find_pg_ctl)"; then
    warn "local cluster found but no pg_ctl available, leaving it running"
    return 0
  fi
  if "$ctl" stop -D "$pgdata" -m fast >/dev/null 2>&1; then
    ok "stopped local PostgreSQL cluster"
  else
    info "local PostgreSQL cluster not running"
  fi
  return 0
}

offer_system_postgres() { # offer_system_postgres -> system service/package removal, gated
  local found=0 unit=""
  if have brew && brew services list 2>/dev/null | grep -q '^postgresql@17 '; then
    found=1
    if confirm "Stop the system brew service postgresql@17?"; then
      brew services stop postgresql@17 && ok "stopped brew postgresql@17" || warn "brew services stop failed"
    else
      info "kept system brew postgresql@17"
    fi
  fi
  if have systemctl; then
    for unit in postgresql@17-main.service postgresql-17.service postgresql@17.service; do
      if systemctl list-units --type=service --all --no-legend 2>/dev/null | awk '{print $1}' | grep -qx "$unit" \
         || systemctl list-unit-files --no-legend 2>/dev/null | awk '{print $1}' | grep -qx "$unit"; then
        found=1
        if systemctl is-active --quiet "$unit" 2>/dev/null; then
          if confirm "Stop the system service ${unit}?"; then
            sudo_run systemctl stop "$unit" && ok "stopped system ${unit}" || warn "systemctl stop ${unit} failed"
          else
            info "kept system ${unit}"
          fi
        else
          info "system service ${unit} is already stopped"
        fi
        break
      fi
    done
  fi
  [ "$found" = "1" ] || info "no system postgresql 17 service detected"
  return 0
}

integrate_uninstall() { # integrate_uninstall BIN_DIR -> delegate to the binary when present
  local bin="$1/sfoltire"
  if [ -x "$bin" ]; then
    if "$bin" integrate --uninstall --all; then
      ok "sfoltire integrate --uninstall --all"
    else
      warn "sfoltire integrate --uninstall --all exited non-zero (continuing)"
    fi
  else
    info "no sfoltire binary, skipping integrate --uninstall"
  fi
  return 0
}

remove_desktop_files() { # remove_desktop_files APPS_DIR -> our .desktop files only
  local apps="$1" f removed=0
  for f in "$apps"/sfoltire*.desktop; do
    [ -f "$f" ] || continue
    if rm -f "$f"; then
      ok "removed $(basename "$f")"
      removed=1
    else
      warn "could not remove $f"
    fi
  done
  [ "$removed" = "1" ] || info "no sfoltire .desktop files"
  return 0
}

remove_launcher_if_ours() { # remove_launcher_if_ours PATH -> delete only when safe_delete_path accepts
  local f="$1"
  [ -e "$f" ] || return 0
  if safe_delete_path "$f"; then
    if rm -f "$f"; then
      ok "removed $f"
    else
      warn "could not remove $f"
    fi
  else
    warn "refusing to remove $f (outside allowed paths)"
  fi
  return 0
}

strip_path_snippet() { # strip_path_snippet FILE -> remove the block we added, marker-gated
  local f="$1" tmp
  [ -f "$f" ] || return 0
  grep -q "$PATH_MARKER" "$f" 2>/dev/null || { info "$f has no marker, untouched"; return 0; }
  tmp="$(mktemp)" || { warn "mktemp failed for $f"; return 1; }
  awk -v marker="$PATH_MARKER" '
    index($0, marker) && !inblock { inblock = 1; next }
    inblock && $0 ~ /^[[:space:]]*$/ { next }
    inblock && $0 !~ /export[[:space:]]+PATH=|\.local\/bin/ { inblock = 0 }
    !inblock { print }
  ' "$f" >"$tmp" || { rm -f "$tmp"; return 1; }
  if mv "$tmp" "$f"; then
    ok "removed PATH snippet from $f"
  else
    rm -f "$tmp"
    warn "could not update $f"
    return 1
  fi
  return 0
}

find_compose_file() { # find_compose_file DIR -> first compose file that exists, else empty
  local d="$1" f
  for f in "$d/docker-compose.yml" "$d/compose.yaml" "$d/compose.yml"; do
    [ -f "$f" ] && { printf '%s\n' "$f"; return 0; }
  done
  return 1
}

resolve_sfoltire_compose_file() { # resolve_sfoltire_compose_file DATA_DIR [CWD] -> sfoltire compose path or rc 1
  local data_dir="$1" cwd="${2:-$PWD}" dir="" f=""
  for dir in "$data_dir" "$data_dir/docker"; do
    if f="$(find_compose_file "$dir")"; then
      printf '%s\n' "$f"
      return 0
    fi
  done
  if [ -n "$cwd" ] && f="$(find_compose_file "$cwd")"; then
    if grep -qi 'sfoltire' "$f" 2>/dev/null; then
      printf '%s\n' "$f"
      return 0
    fi
  fi
  return 1
}

offer_docker_down() { # offer_docker_down DATA_DIR -> docker compose down with confirmations
  local compose="" compose_dir="" do_down=0 do_vols=0
  compose="$(resolve_sfoltire_compose_file "$1" "$PWD")" || { info "no sfoltire docker compose file found, skipping"; return 0; }
  compose_dir="$(dirname "$compose")"
  if ! detect_docker_compose_runner; then
    warn "Docker Compose v2 is unavailable; stop containers in ${compose_dir} manually"
    return 0
  fi
  if [ "$ASSUME_YES" = "1" ] || [ "$PURGE" = "1" ]; then
    do_down=1
  elif confirm_default_yes "Stop & remove sfoltire Docker containers in ${compose_dir}?"; then
    do_down=1
  fi
  if [ "$do_down" != "1" ]; then
    info "kept docker containers for $compose"
    return 0
  fi
  if [ "$KEEP_DATA" != "1" ]; then
    if [ "$PURGE" = "1" ]; then
      do_vols=1
    elif confirm "Also delete Docker volumes in ${compose_dir} (deletes the database volume)?"; then
      if confirm "Really delete the Docker database volume? Last confirmation."; then
        do_vols=1
      else
        info "kept docker volumes"
      fi
    else
      info "kept docker volumes"
    fi
  else
    info "--keep-data: keeping Docker volumes"
  fi
  if [ "$do_vols" = "1" ]; then
    if (cd "$compose_dir" && run_docker_compose down -v); then
      ok "docker compose down -v (${compose_dir})"
    else
      warn "docker compose down -v failed in ${compose_dir}"
    fi
  else
    if (cd "$compose_dir" && run_docker_compose down); then
      ok "docker compose down (${compose_dir})"
    else
      warn "docker compose down failed in ${compose_dir}"
    fi
  fi
  return 0
}

remove_data_dir() { # remove_data_dir DATA_DIR -> rm -rf only with purge/yes/confirm
  local dir="$1"
  if [ "$KEEP_DATA" = "1" ]; then
    info "--keep-data: kept $dir"
    return 0
  fi
  if [ "$PURGE" = "1" ] || [ "$ASSUME_YES" = "1" ]; then
    : # approved via flags
  elif ! confirm "Delete $dir (data, config, cache)? (default: keep data)"; then
    info "kept $dir"
    return 0
  fi
  if safe_delete_path "$dir"; then
    if rm -rf "$dir"; then
      ok "removed $dir"
    else
      warn "could not remove $dir"
    fi
  else
    warn "refusing to remove $dir (outside allowed paths)"
  fi
  if [ -f "$BIN_DIR/.env" ] && grep -Eq '^(SFOLTIRE_|DATABASE_URL=.*sfoltire)' "$BIN_DIR/.env" 2>/dev/null; then
    rm -f "$BIN_DIR/.env" "$BIN_DIR/.env.bak" && ok "removed $BIN_DIR/.env"
  fi
  return 0
}

list_delete_targets() { # list_delete_targets BIN_DIR DATA_DIR APPS_DIR -> paths that would be removed
  local bin="$1" data="$2" apps="$3" f
  for f in "$bin/sfoltire" "$bin/sfoltire-tray" "$bin/sfoltire-embedder"; do
    [ -e "$f" ] && printf '%s\n' "$f"
  done
  for f in "$apps"/sfoltire*.desktop; do
    [ -f "$f" ] && printf '%s\n' "$f"
  done
  [ -d "$data" ] && printf '%s\n' "$data"
  return 0
}

main() {
  while [ $# -gt 0 ]; do
    case "$1" in
      --purge) PURGE=1 ;;
      --yes) ASSUME_YES=1 ;;
      --keep-data) KEEP_DATA=1 ;;
      --help) usage; return 0 ;;
      *) printf 'unknown option: %s\n' "$1" >&2; usage >&2; return 2 ;;
    esac
    shift
  done
  if [ -t 0 ] || { [ -r /dev/tty ] && { : </dev/tty; } 2>/dev/null; }; then TTY=1; else TTY=0; fi

  # Confirming the uninstall itself defaults to Yes: Enter proceeds.
  # (User data further down keeps its safe [y/N] default.)
  if [ "$ASSUME_YES" != "1" ] && [ "$PURGE" != "1" ]; then
    if ! confirm_default_yes "Uninstall sfoltire?"; then
      info "uninstall canceled; nothing was changed"
      return 0
    fi
  fi

  printf '\n== stopping processes ==\n'
  stop_process_targets "$BIN_DIR"
  stop_embedder "$DATA_DIR" "$BIN_DIR"

  printf '\n== postgresql ==\n'
  stop_local_postgres "$DATA_DIR"
  offer_system_postgres

  printf '\n== integrations ==\n'
  integrate_uninstall "$BIN_DIR"

  printf '\n== files ==\n'
  remove_desktop_files "$APPS_DIR"
  remove_managed_embedder_files "$BIN_DIR"
  remove_launcher_if_ours "$BIN_DIR/sfoltire"
  remove_launcher_if_ours "$BIN_DIR/sfoltire-tray"
  remove_launcher_if_ours "$BIN_DIR/sfoltire-embedder"
  strip_path_snippet "${HOME}/.profile"
  strip_path_snippet "${HOME}/.bashrc"
  strip_path_snippet "${HOME}/.zshrc"
  strip_path_snippet "${HOME}/.zprofile"

  printf '\n== docker ==\n'
  offer_docker_down "$DATA_DIR"

  printf '\n== data ==\n'
  remove_data_dir "$DATA_DIR"

  printf '\n== external tools installed by sfoltire ==\n'
  offer_recorded_tools "$RECORDED_TOOLS_FILE"

  printf '\nuninstall complete\n'
  return 0
}

if [ "${SFOLTIRE_NO_MAIN:-0}" != "1" ]; then main "$@"; fi