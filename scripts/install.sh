#!/usr/bin/env bash
# Install the Jake agent (a bmo agent proxy) for the current user on Linux or WSL.

set -euo pipefail

# The whole script is one group, read to its end before any of it runs: run as `curl … | bash`, bash reads it
# from standard input, where a program it starts could otherwise swallow the lines not yet run and end the
# install halfway without a word.
{

# The download address and the hub the deployment that publishes this script writes in (docs/install.md,
# 「Where the agent comes from」); a copy no deployment published names neither, and asks for the hub.
BASE="@JAKE_AGENT_DOWNLOAD_URL@"
DATA_DIR="$HOME/.local/share/jake"
BIN="$DATA_DIR/jake"
PREVIOUS_BIN="$DATA_DIR/jake.previous"
ENV_FILE="$DATA_DIR/agent.env"
UNIT_NAME="jake-agent.service"
UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
UNIT="$UNIT_DIR/$UNIT_NAME"
DEFAULT_HUB_URL="@JAKE_PUBLIC_URL@"
case "$BASE" in @*@) BASE="" ;; esac
case "$DEFAULT_HUB_URL" in @*@) DEFAULT_HUB_URL="" ;; esac

# The step under way, which an install that ends without saying why is named by.
CURRENT_STEP="starting"
SAID_WHY=0
step() { CURRENT_STEP="$1"; printf '\033[36m· %s\033[0m\n' "$1"; }
ok()   { printf '\033[32m  %s\033[0m\n' "$1"; }
warn() { printf '\033[33m  ! %s\033[0m\n' "$1"; }
die()  { SAID_WHY=1; printf '\033[31mjake install failed: %s\033[0m\n' "$1" >&2; exit 1; }

usage() {
  cat <<EOF
Install the Jake agent for the current user (Linux/WSL).

  curl -fsSL $BASE/install.sh | bash
  curl -fsSL $BASE/install.sh | bash -s -- --secret '<secret>' --agent-name '<name>'
  ./install.sh                 (from a build folder)

Options:
  --hub-url <url>       the hub to attach to${DEFAULT_HUB_URL:+ (default: $DEFAULT_HUB_URL)}
  --secret <secret>     the shared secret, matching the hub's JAKE_SECRET
  --agent-name <name>   this agent's name
  --stream-ports <list> the local ports a byte stream from the hub may reach, comma-separated, or
                        none (default: 22, this machine's sshd)
  --ssh-key <key>       a public key to add to ~/.ssh/authorized_keys, so ssh over the hub logs in
  --replace             where another Jake already serves this machine, run its own uninstaller
                        first rather than refuse
  --non-interactive     never prompt; the secret and name must be passed or already in agent.env
  --update              an unattended update: never prompt, and put the previous binary back where the
                        new one does not reach the hub
  --print-config        resolve the values, print the hub URL and agent name, and install nothing
  -h, --help            show this help
EOF
}

# --- arguments -----------------------------------------------------------------------------------

HUB_URL=""
SECRET=""
AGENT_NAME=""
STREAM_PORTS=""
SSH_KEY=""
NON_INTERACTIVE=0
UPDATE=0
PRINT_CONFIG=0
REPLACE=0
while [ $# -gt 0 ]; do
  case "$1" in
    --hub-url) HUB_URL="${2:-}"; shift 2 ;;
    --hub-url=*) HUB_URL="${1#*=}"; shift ;;
    --secret) SECRET="${2:-}"; shift 2 ;;
    --secret=*) SECRET="${1#*=}"; shift ;;
    --agent-name) AGENT_NAME="${2:-}"; shift 2 ;;
    --agent-name=*) AGENT_NAME="${1#*=}"; shift ;;
    --stream-ports) STREAM_PORTS="${2:-}"; shift 2 ;;
    --stream-ports=*) STREAM_PORTS="${1#*=}"; shift ;;
    --ssh-key) SSH_KEY="${2:-}"; shift 2 ;;
    --ssh-key=*) SSH_KEY="${1#*=}"; shift ;;
    --replace) REPLACE=1; shift ;;
    --non-interactive) NON_INTERACTIVE=1; shift ;;
    --update) UPDATE=1; NON_INTERACTIVE=1; shift ;;
    --print-config) PRINT_CONFIG=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1 (see --help)" ;;
  esac
done

if [ -n "$STREAM_PORTS" ] && ! [[ "$STREAM_PORTS" =~ ^(none|[0-9]{1,5}(,[0-9]{1,5})*)$ ]]; then
  die "--stream-ports takes port numbers separated by commas, or none (got $STREAM_PORTS)"
fi

# How long the agent is given to report reaching the hub: longer for an update, which puts the previous
# build back where the new one does not. JAKE_INSTALL_WAIT_SECONDS sets it outright.
if [ "$UPDATE" -eq 1 ]; then WAIT_SECONDS=30; else WAIT_SECONDS=15; fi
WAIT_SECONDS="${JAKE_INSTALL_WAIT_SECONDS:-$WAIT_SECONDS}"

# How long a dial to a stream port on this machine's loopback is given to connect or be refused.
PROBE_SECONDS=3

# --- host checks ---------------------------------------------------------------------------------

os="$(uname -s)"
[ "$os" = "Linux" ] || die "this installer runs on Linux, including WSL; detected $os. On Windows use install.ps1."

arch="$(uname -m)"
case "$arch" in
  x86_64|amd64) : ;;
  *) die "the Linux agent is built for x86_64; detected $arch, for which no binary is served." ;;
esac

# WSL is Linux only when systemd runs as its init. Without it there is no per-user service manager, so
# a unit would never run — fail loudly with the same reason the agent's own availability check gives.
if [ ! -d /run/systemd/system ]; then
  die "systemd is not running as this system's init, so \`systemctl --user\` cannot supervise the agent. On WSL, enable systemd (set \`[boot] systemd=true\` in /etc/wsl.conf, then run \`wsl.exe --shutdown\` from Windows) and try again."
fi

# --- payload: the build folder beside this script, or a download from the base -------------------

fetch() { # url dest
  if [ -z "$BASE" ]; then
    die "this copy of the installer was not published by a hub's deployment, so it names no download address: run the install.sh your hub's download address serves, or this one from a build folder"
  fi
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$2" "$1"
  else
    die "need curl or wget to download from $BASE"
  fi
}

src_dir=""
if [ -n "${BASH_SOURCE:-}" ] && [ -f "${BASH_SOURCE[0]:-/nonexistent}" ]; then
  d="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  [ -f "$d/jake" ] && src_dir="$d"
fi

place_from_payload() { # relative-name dest  — from the build folder if present, else the base
  local name="$1" dest="$2"
  if [ -n "$src_dir" ] && [ -f "$src_dir/$name" ]; then
    cp "$src_dir/$name" "$dest"
  else
    fetch "$BASE/$name" "$dest"
  fi
}

echo "Jake agent installer"

# --- resolve config values, offering an existing agent.env's value as the default ----------------

env_value() { # file key  → prints the value, or nothing
  local file="$1" key="$2" line t v
  [ -f "$file" ] || return 0
  while IFS= read -r line || [ -n "$line" ]; do
    t="${line#"${line%%[![:space:]]*}"}"
    case "$t" in ''|'#'*) continue ;; esac
    case "$t" in "$key="*) : ;; *) continue ;; esac
    v="${t#*=}"
    v="${v#"${v%%[![:space:]]*}"}"
    v="${v%"${v##*[![:space:]]}"}"
    case "$v" in
      \"*\") v="${v#\"}"; v="${v%\"}" ;;
      \'*\') v="${v#\'}"; v="${v%\'}" ;;
    esac
    printf '%s' "$v"
    return 0
  done < "$file"
  return 0
}

resolve() { # current key prompt secret fallback  → prints the resolved value
  local current="$1" key="$2" prompt="$3" secret="${4:-0}" fallback="${5:-}" def answer label
  if [ -n "$current" ]; then printf '%s' "$current"; return 0; fi
  def="$(env_value "$ENV_FILE" "$key")"
  if [ "$NON_INTERACTIVE" -eq 1 ] || [ ! -r /dev/tty ]; then
    if [ -n "$def" ]; then printf '%s' "$def"; return 0; fi
    if [ -n "$fallback" ]; then printf '%s' "$fallback"; return 0; fi
    die "$key was not provided and no terminal is available to prompt. Re-run with the values, e.g. curl -fsSL $BASE/install.sh | bash -s -- --secret '<secret>' --agent-name '<name>'"
  fi
  if [ -n "$def" ]; then label="$prompt [Enter to keep the current one]: "
  elif [ -n "$fallback" ]; then label="$prompt [default: $fallback]: "
  else label="$prompt: "; fi
  if [ "$secret" -eq 1 ]; then
    printf '%s' "$label" > /dev/tty
    read -rs answer < /dev/tty
    printf '\n' > /dev/tty
  else
    printf '%s' "$label" > /dev/tty
    read -r answer < /dev/tty
  fi
  if [ -n "$answer" ]; then printf '%s' "$answer"; return 0; fi
  if [ -n "$def" ]; then printf '%s' "$def"; return 0; fi
  if [ -n "$fallback" ]; then printf '%s' "$fallback"; return 0; fi
  die "$key is required."
}

HUB_URL="$(resolve "$HUB_URL" JAKE_HUB_URL 'Hub URL' 0 "$DEFAULT_HUB_URL")"
SECRET="$(resolve "$SECRET" JAKE_SECRET 'Shared secret' 1)"
AGENT_NAME="$(resolve "$AGENT_NAME" JAKE_AGENT_NAME 'Agent name' 0)"

if [ "$PRINT_CONFIG" -eq 1 ]; then
  printf 'JAKE_HUB_URL=%s\nJAKE_AGENT_NAME=%s\n' "$HUB_URL" "$AGENT_NAME"
  [ -z "$STREAM_PORTS" ] || printf 'JAKE_STREAM_PORTS=%s\n' "$STREAM_PORTS"
  exit 0
fi

# --- stage the payload while the agent still runs --------------------------------------------------
# Everything is fetched before the unit is stopped, so a failed download changes nothing. The new
# binary is written beside the target and later moved into place, so a still-open old inode never
# blocks the write. curl and cp do not carry an exec bit reliably, so it is set explicitly.

step "installing to $DATA_DIR"
mkdir -p "$DATA_DIR"
stage="$(mktemp -d)"
new_bin="$DATA_DIR/jake.new"
unit_stopped=0

# Once the unit is stopped, an install that ends early still leaves a binary in place and the unit
# started again: the previous binary is put back where none is left.
finish() {
  local code=$?
  # Every stop says why in one line: one no die explained is named by the step it ended in.
  if [ "$code" -ne 0 ] && [ "$SAID_WHY" -eq 0 ]; then
    printf '\033[31mjake install failed: it stopped while %s (exit code %s)\033[0m\n' "$CURRENT_STEP" "$code" >&2
  fi
  [ -z "$stage" ] || rm -rf "$stage"
  # A binary staged and never put in place, as when the install refused, is not left behind.
  [ ! -f "$new_bin" ] || rm -f "$new_bin"
  if [ "$unit_stopped" -eq 1 ]; then
    warn "the install ended before it started the agent again, so it starts the agent now"
    if [ ! -f "$BIN" ] && [ -f "$PREVIOUS_BIN" ]; then
      cp -f "$PREVIOUS_BIN" "$BIN" && chmod +x "$BIN" || warn "no binary could be put in place"
    fi
    systemctl --user daemon-reload 2>/dev/null || true
    systemctl --user start "$UNIT_NAME" || warn "the agent could not be started"
  fi
  exit "$code"
}
trap finish EXIT

if [ -n "$src_dir" ]; then cp "$src_dir/jake" "$new_bin"; else fetch "$BASE/jake" "$new_bin"; fi
chmod +x "$new_bin"
place_from_payload "jake-agent.service" "$stage/jake-agent.service"
place_from_payload "uninstall.sh" "$stage/uninstall.sh"
if [ "$UPDATE" -eq 1 ] && [ -f "$BIN" ]; then
  cp -f "$BIN" "$PREVIOUS_BIN"
fi

# --- Windows interop, where this is a WSL shell ----------------------------------------------------

ps_quote() { # value → a PowerShell single-quoted literal
  printf "'%s'" "${1//\'/\'\'}"
}

# Windows PowerShell is found through interop: on the PATH, else where wslpath puts its Windows path.
# JAKE_WINDOWS_POWERSHELL, where set, names it outright, or is none for a shell with no interop, as a test
# standing in for either side does, so that no test reaches the Windows of the machine it runs on.
windows_powershell() { # → the path of Windows PowerShell reached through interop, or nothing
  local path
  case "${JAKE_WINDOWS_POWERSHELL-}" in
    none) return 0 ;;
    ?*) printf '%s' "$JAKE_WINDOWS_POWERSHELL"; return 0 ;;
  esac
  if path="$(command -v powershell.exe 2>/dev/null)"; then printf '%s' "$path"; return 0; fi
  path="$(wslpath -u 'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe' 2>/dev/null)" || return 0
  if [ -x "$path" ]; then printf '%s' "$path"; fi
}

run_powershell() { # powershell script → the last line the script printed, in UTF-8 with plain line ends
  local encoded
  encoded="$(printf '%s' "$2" | iconv -f UTF-8 -t UTF-16LE | base64 -w0)"
  "$1" -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand "$encoded" 2>/dev/null </dev/null \
    | tr -d '\r' | sed '/^[[:space:]]*$/d' | tail -n 1
}

# --- one Jake per machine (docs/install.md, 「One Jake per machine」) --------------------------------
# One PC carries one Jake agent whatever its names: a Windows install and an install in one of its WSL
# distributions are two agents of one machine. Before anything is stopped or written, the install looks
# for another and refuses to add a second, unless --replace has the other's own uninstaller run first.
# An update refreshes the install already here, so it looks at none of this.

# The Windows accounts' folders as this distribution mounts them; JAKE_WINDOWS_USERS points elsewhere.
WINDOWS_USERS="${JAKE_WINDOWS_USERS:-/mnt/c/Users}"

# Whether this is a WSL shell: JAKE_WSL, where set to 1 or 0, says so outright, as a test standing in for either
# machine does on any machine; otherwise the distribution's name or the kernel says.
in_wsl() {
  case "${JAKE_WSL:-}" in
    1) return 0 ;;
    0) return 1 ;;
  esac
  [ -n "${WSL_DISTRO_NAME:-}" ] || grep -qi microsoft /proc/sys/kernel/osrelease 2>/dev/null
}

# Each other Jake found: where it is, its name, and the Windows folder its uninstaller stands in, or
# nothing where this install cannot reach it.
other_where=()
other_name=()
other_dir=()
add_other() { other_where+=("$1"); other_name+=("$2"); other_dir+=("$3"); }

find_other_installs() {
  local dir name settings check holder own_name i known
  if in_wsl; then
    # A Windows install of any account, read through the mount with no Windows program started.
    for dir in "$WINDOWS_USERS"/*/AppData/Local/Programs/jake; do
      [ -f "$dir/jake.exe" ] && [ -f "$dir/agent.env" ] || continue
      name="$(env_value "$dir/agent.env" JAKE_AGENT_NAME)"
      [ -n "$name" ] || continue
      add_other "a Windows install in $dir" "$name" "$dir"
    done
    for settings in "$WINDOWS_USERS"/*/AppData/Roaming/io.ahas.jake.desktop/settings.json; do
      [ -f "$settings" ] && grep -q '"consoleUrl"' "$settings" 2>/dev/null || continue
      warn "the BMO desktop app is set up on Windows ($settings); its built-in agent runs beside this install under a name of its own"
    done
  fi
  # The hub's answer: the new binary reads this machine's fingerprint (keeping it, on WSL, where the
  # agent's service reads it) and asks which attached agent holds it.
  check="$(JAKE_HUB_URL="$HUB_URL" JAKE_SECRET="$SECRET" JAKE_AGENT_NAME="$AGENT_NAME" \
    timeout 60 "$new_bin" --machine-check 2>/dev/null </dev/null || true)"
  holder="$(printf '%s\n' "$check" | sed -n 's/^held-by=//p' | head -n 1)"
  name_built_in=0
  if printf '%s\n' "$check" | grep -qx 'name-held-by=built-in'; then name_built_in=1; fi
  case "$(printf '%s\n' "$check" | sed -n 's/^hub=//p' | head -n 1)" in
    answered) : ;;
    unanswered\ *) warn "the hub could not say whether another Jake holds this machine: $(printf '%s\n' "$check" | sed -n 's/^hub=unanswered //p' | head -n 1)" ;;
  esac
  # This install, attached under the name it had before, is the one being replaced in place.
  own_name="$(env_value "$ENV_FILE" JAKE_AGENT_NAME)"
  if [ -n "$holder" ] && [ "$holder" != "$AGENT_NAME" ] && [ "$holder" != "$own_name" ]; then
    known=0
    for i in "${!other_name[@]}"; do [ "${other_name[$i]}" != "$holder" ] || known=1; done
    [ "$known" -eq 1 ] || add_other "an agent the hub says holds this machine" "$holder" ""
  fi
}

# Run a Windows install's own uninstaller, its jake.exe's uninstall command, through interop, naming the
# agent found there so a folder another install has taken meanwhile is refused; it stops that install,
# tells the hub it left and keeps its agent.env.
uninstall_windows() { # folder name
  local said
  said="$("$1/jake.exe" uninstall --name "$2" --yes 2>&1 </dev/null | tr -d '\r')" \
    || die "the Windows install in $1 could not be removed${said:+: $(printf '%s\n' "$said" | tail -n 1)}"
}

settle_other_installs() {
  local i
  [ "$UPDATE" -eq 0 ] || return 0
  step "looking for another Jake on this machine"
  find_other_installs
  if [ "$name_built_in" -eq 1 ]; then
    die "the BMO desktop app's built-in agent is connected to the hub as $AGENT_NAME, and an installed agent under that name would push it off; run this install again with another --agent-name."
  fi
  if [ "${#other_name[@]}" -eq 0 ]; then
    ok "none found"
    return 0
  fi
  for i in "${!other_name[@]}"; do
    warn "${other_where[$i]}: ${other_name[$i]}"
  done
  if [ "$REPLACE" -eq 0 ]; then
    die "another Jake already serves this machine as ${other_name[0]}, and one machine carries one Jake. Either join it: install nothing here, since this machine is ${other_name[0]}'s node, and ask the BMO administrator to bind your account to ${other_name[0]} as a shared node. Or replace it: run this install again with --replace, which runs its own uninstaller first."
  fi
  for i in "${!other_name[@]}"; do
    if [ -z "${other_dir[$i]}" ]; then
      die "${other_name[$i]} holds this machine from where this install cannot reach it, another WSL distribution: run its own uninstaller there (~/.local/share/jake/jake uninstall in that distribution), then run this install again"
    fi
    step "removing ${other_name[$i]} through its own uninstaller"
    uninstall_windows "${other_dir[$i]}" "${other_name[$i]}"
    ok "removed"
  done
}

settle_other_installs

# --- the ports the agent listens on (docs/install.md, 「Ports」) -------------------------------------
# The agent listens only on JAKE_LISTEN_PORTS. A port something else already listens on, on this side
# or on Windows' side, which WSL shares or forwards its loopback to, stops the install rather than being
# taken. The agent being replaced is not counted; nor, on Windows' side, the relay that forwards this
# distribution's own listeners, which this side's check covers.

check_listen_ports() {
  local ports port own_pid line holder powershell answer script
  [ "$UPDATE" -eq 0 ] || return 0
  ports="$(env_value "$ENV_FILE" JAKE_LISTEN_PORTS)"
  case "$ports" in ''|none|NONE|None) return 0 ;; esac
  step "checking that nothing else listens on $ports"
  own_pid="$(systemctl --user show --property=MainPID --value "$UNIT_NAME" 2>/dev/null || true)"
  for port in ${ports//,/ }; do
    line="$(ss -ltnpH "sport = :$port" 2>/dev/null | grep -v "pid=${own_pid:-0}," | head -n 1 || true)"
    if [ -n "$line" ]; then
      holder="$(printf '%s\n' "$line" | sed -n 's/.*users:(("\([^"]*\)".*/\1/p')"
      die "port $port is already held on this machine by ${holder:-another program}; an install never takes a port another program holds. Free it, or take it out of JAKE_LISTEN_PORTS in $ENV_FILE."
    fi
  done
  in_wsl || return 0
  powershell="$(windows_powershell)"
  [ -n "$powershell" ] || return 0
  script="\$held = Get-NetTCPConnection -State Listen -LocalPort ${ports} -ErrorAction SilentlyContinue | ForEach-Object { \$name = (Get-Process -Id \$_.OwningProcess -ErrorAction SilentlyContinue).ProcessName; if (\$name -ne 'wslrelay') { \"\$(\$_.LocalPort) \$name\" } } | Select-Object -First 1; if (\$held) { \$held } else { 'free' }"
  answer="$(run_powershell "$powershell" "$script")" || true
  case "$answer" in
    ''|free) : ;;
    *) die "port ${answer%% *} is already held on Windows by ${answer#* }; an install never takes a port another program holds. Free it, or take it out of JAKE_LISTEN_PORTS in $ENV_FILE." ;;
  esac
}

check_listen_ports

# --- stop any running unit and put the binary in place ----------------------------------------------

step "stopping any running agent"
unit_stopped=1
systemctl --user stop "$UNIT_NAME" 2>/dev/null || true
mv -f "$new_bin" "$BIN"
ok "binary in place"

# --- write agent.env, preserving any hand-edited tuning keys -------------------------------------

set_env_key() { # file key value
  local file="$1" key="$2" value="$3" found=0 out line t
  out="$(mktemp)"
  while IFS= read -r line || [ -n "$line" ]; do
    t="${line#"${line%%[![:space:]]*}"}"
    if [ "$found" -eq 0 ] && [ "$t" != "${t#*=}" ] && [ "${t%%=*}" = "$key" ]; then
      printf '%s=%s\n' "$key" "$value" >> "$out"
      found=1
    else
      printf '%s\n' "$line" >> "$out"
    fi
  done < "$file"
  [ "$found" -eq 1 ] || printf '%s=%s\n' "$key" "$value" >> "$out"
  mv -f "$out" "$file"
}

step "writing agent.env"
tmp_env="$(mktemp)"
if [ -f "$ENV_FILE" ]; then
  cp "$ENV_FILE" "$tmp_env"
else
  printf '# Jake agent configuration, written by the installer. The three required keys below are set;\n' > "$tmp_env"
  printf '# every other key falls back to its built-in default. See agent.env.example for the full list.\n' >> "$tmp_env"
fi
set_env_key "$tmp_env" JAKE_HUB_URL "$HUB_URL"
set_env_key "$tmp_env" JAKE_SECRET "$SECRET"
set_env_key "$tmp_env" JAKE_AGENT_NAME "$AGENT_NAME"
[ -z "$STREAM_PORTS" ] || set_env_key "$tmp_env" JAKE_STREAM_PORTS "$STREAM_PORTS"
mv -f "$tmp_env" "$ENV_FILE"
chmod 600 "$ENV_FILE"
ok "config written (the secret stays on this machine only)"

# --- the SSH side of a byte stream: the key it logs in with, and an sshd to answer -----------------

if [ -n "$SSH_KEY" ]; then
  step "adding the SSH key to ~/.ssh/authorized_keys"
  mkdir -p "$HOME/.ssh"
  chmod 700 "$HOME/.ssh"
  touch "$HOME/.ssh/authorized_keys"
  chmod 600 "$HOME/.ssh/authorized_keys"
  if grep -qxF -- "$SSH_KEY" "$HOME/.ssh/authorized_keys"; then
    ok "the key was already there"
  else
    printf '%s\n' "$SSH_KEY" >> "$HOME/.ssh/authorized_keys"
    ok "key added"
  fi
fi

ports="$(env_value "$ENV_FILE" JAKE_STREAM_PORTS)"
ports="${ports:-22}"
if [ "$ports" != "none" ]; then
  # A dial that neither connects nor is refused within PROBE_SECONDS counts as nothing answering: on some
  # WSL machines a closed loopback port hangs a connect for minutes instead of refusing it.
  for port in ${ports//,/ }; do
    if ! timeout "$PROBE_SECONDS" bash -c 'exec 3<>"/dev/tcp/127.0.0.1/$1"' probe "$port" 2>/dev/null; then
      warn "nothing answers on port $port here, so a stream to it will fail. For ssh, install and start an sshd (on Debian or Ubuntu: sudo apt install openssh-server && sudo systemctl enable --now ssh)."
    fi
  done
fi

# --- register the systemd user service and the uninstaller ---------------------------------------

step "registering the systemd user service"
mkdir -p "$UNIT_DIR"
cp "$stage/jake-agent.service" "$UNIT"
cp "$stage/uninstall.sh" "$DATA_DIR/uninstall.sh"
chmod +x "$DATA_DIR/uninstall.sh"

systemctl --user daemon-reload
if ! loginctl enable-linger "$(id -un)" 2>/dev/null; then
  warn "could not enable linger; the agent starts at login but may not at boot. Run: loginctl enable-linger $(id -un)"
fi
log_file="$DATA_DIR/agent.log"

# The size of the agent's log now, so a wait reads only what the log gains after it.
log_size() { if [ -f "$log_file" ]; then wc -c < "$log_file"; else echo 0; fi; }

# Read what the log gained since the mark for up to WAIT_SECONDS: sets reached, or failure with why not.
wait_for_hub() { # mark
  local mark="$1" log_tail elapsed=0
  reached=0
  failure=""
  while :; do
    if [ -f "$log_file" ]; then
      [ "$(wc -c < "$log_file")" -ge "$mark" ] || mark=0
      log_tail="$(tail -c +"$((mark + 1))" "$log_file" 2>/dev/null || true)"
      case "$log_tail" in
        *'"event":"welcomed"'*) reached=1; return 0 ;;
        *'machine held by another agent'*) failure="another Jake holds this machine (see docs/install.md, One Jake per machine)"; return 0 ;;
        *'"event":"rejected"'*) failure="the hub rejected the agent (the shared secret or the agent name is wrong)"; return 0 ;;
        *'"event":"dial-failed"'*) failure="the agent could not reach the hub (check the hub URL and that the hub is running)" ;;
      esac
    fi
    [ "$elapsed" -lt "$WAIT_SECONDS" ] || return 0
    sleep 1
    elapsed=$((elapsed + 1))
  done
}

log_mark="$(log_size)"
systemctl --user enable --now "$UNIT_NAME"
unit_stopped=0
ok "service enabled and started"

# --- wait briefly for the agent to reach the hub ---------------------------------------------------

step "waiting for the agent to reach the hub"
wait_for_hub "$log_mark"

# An update must leave the machine attached: a new build that does not reach the hub gives way to the
# previous one, and the update fails.
if [ "$UPDATE" -eq 1 ] && [ -f "$PREVIOUS_BIN" ]; then
  if [ "$reached" -eq 1 ]; then
    rm -f "$PREVIOUS_BIN"
  else
    warn "the new build did not reach the hub${failure:+: $failure}"
    step "putting the previous build back"
    unit_stopped=1
    systemctl --user stop "$UNIT_NAME" 2>/dev/null || true
    mv -f "$PREVIOUS_BIN" "$BIN" || die "the update did not take, and the previous build could not be put back"
    log_mark="$(log_size)"
    systemctl --user start "$UNIT_NAME"
    unit_stopped=0
    wait_for_hub "$log_mark"
    if [ "$reached" -eq 1 ]; then
      die "the update did not take; the previous build is back and connected to the hub."
    fi
    die "the update did not take; the previous build is back but has not connected yet${failure:+: $failure}."
  fi
fi

# --- WSL: a Windows task that keeps this distribution running -------------------------------------
# WSL stops a distribution once no Windows process holds a session into it, and its systemd services,
# the agent among them, stop with it. So the install registers a per-user scheduled task on the Windows
# side that holds a windowless session open: from boot, whether or not the user is logged on and with
# no password stored (S4U), where Windows lets this account register that, and otherwise from logon
# through the Windows Jake executable's windowless hold. It needs Windows interop, which a WSL shell
# has and the systemd service an unattended update runs in does not; without it the task is left as
# it is.

# The task's name for one distribution: its name with anything but letters, digits, dots and dashes
# made a dash. The hold's executable, where one is needed, has a folder of the same name.
wsl_task_name() { printf 'JakeWsl-%s' "$(printf '%s' "$1" | tr -c 'A-Za-z0-9.-' '-')"; }

# The script that registers and starts the task for a distribution, ending on one line that names the
# road taken: unattended, at-logon with Windows' refusal of S4U, needs-launcher with the path the hold's
# executable is to be placed at, or failed with why. A WSL distribution's name holds no space or quote,
# so it goes into the task's arguments bare: wsl.exe does not take a quoted name.
keep_alive_script() {
  local distribution="$1"
  cat <<SCRIPT
\$ProgressPreference = 'SilentlyContinue'
\$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
try {
  \$name = $(ps_quote "$(wsl_task_name "$distribution")")
  \$distribution = $(ps_quote "$distribution")
  \$launcher = Join-Path \$env:LOCALAPPDATA ('Programs\\jake-wsl\\' + \$name + '\\jake.exe')
  \$user = "\$env:USERDOMAIN\\\$env:USERNAME"
  \$triggers = @(
    (New-ScheduledTaskTrigger -AtLogOn -User \$user),
    (New-ScheduledTaskTrigger -Once -At (Get-Date) -RepetitionInterval (New-TimeSpan -Minutes 5))
  )
  \$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -MultipleInstances IgnoreNew
  try {
    \$action = New-ScheduledTaskAction -Execute 'wsl.exe' -Argument ('-d ' + \$distribution + ' --exec sleep infinity')
    \$principal = New-ScheduledTaskPrincipal -UserId \$user -LogonType S4U -RunLevel Limited
    Register-ScheduledTask -TaskName \$name -Action \$action -Trigger \$triggers -Settings \$settings -Principal \$principal -Force | Out-Null
    \$road = 'unattended'
  } catch {
    \$refusal = \$_.Exception.Message
    if (-not (Test-Path -LiteralPath \$launcher)) { "needs-launcher \$launcher"; exit 0 }
    \$action = New-ScheduledTaskAction -Execute \$launcher -Argument ('--hold-wsl ' + \$distribution)
    \$principal = New-ScheduledTaskPrincipal -UserId \$user -LogonType Interactive -RunLevel Limited
    Register-ScheduledTask -TaskName \$name -Action \$action -Trigger \$triggers -Settings \$settings -Principal \$principal -Force | Out-Null
    \$road = 'at-logon ' + \$refusal
  }
  Start-ScheduledTask -TaskName \$name -ErrorAction SilentlyContinue
  \$road
} catch {
  'failed ' + \$_.Exception.Message
}
SCRIPT
}

keep_distribution_running() {
  local distribution="${WSL_DISTRO_NAME:-}" powershell answer launcher
  [ -n "$distribution" ] || return 0
  step "registering the Windows task that keeps $distribution running"
  powershell="$(windows_powershell)"
  if [ -z "$powershell" ]; then
    warn "Windows interop is not reachable from here, so the task is left as it is. Run the install again from a WSL shell to register it."
    return 0
  fi
  answer="$(run_powershell "$powershell" "$(keep_alive_script "$distribution")")" || true
  if [ "${answer%% *}" = "needs-launcher" ]; then
    launcher="$(wslpath -u "${answer#needs-launcher }")"
    mkdir -p "$(dirname "$launcher")"
    place_from_payload "jake.exe" "$launcher"
    answer="$(run_powershell "$powershell" "$(keep_alive_script "$distribution")")" || true
  fi
  case "$answer" in
    unattended) ok "registered: it holds $distribution from boot, whether or not you are logged on" ;;
    at-logon\ *) warn "registered to hold $distribution from your logon only, since Windows refused a task that runs without it: ${answer#at-logon }" ;;
    failed\ *) warn "the task could not be registered: ${answer#failed }" ;;
    *) warn "the task registration did not answer as expected${answer:+: $answer}" ;;
  esac
}

keep_distribution_running

echo ""
if [ "$reached" -eq 1 ]; then
  ok "Installed. The agent is connected to the hub."
elif [ -n "$failure" ]; then
  warn "Installed, but the agent has not connected: $failure"
  warn "It keeps retrying. See: journalctl --user -u jake-agent -n 20, or $DATA_DIR/agent.log"
else
  warn "Installed. The agent has not reported a connection yet; it keeps retrying on its own."
  warn "See: journalctl --user -u jake-agent -n 20, or $DATA_DIR/agent.log"
fi
echo "To remove it later, run $DATA_DIR/jake uninstall"

exit
}
