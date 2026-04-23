#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
LOG_DIR="$ROOT_DIR/logs"
PIDS=()

mkdir -p "$LOG_DIR"
: > "$LOG_DIR/dev.log"

log_dev() {
  local message="$1"
  printf '%s\n' "$message" | tee -a "$LOG_DIR/dev.log"
}

cleanup() {
  for pid in "${PIDS[@]:-}"; do
    if kill -0 "$pid" >/dev/null 2>&1; then
      kill "$pid" >/dev/null 2>&1 || true
      wait "$pid" >/dev/null 2>&1 || true
    fi
  done
}

trap cleanup EXIT INT TERM

is_listening() {
  local port="$1"
  lsof -nP -iTCP:"$port" -sTCP:LISTEN >/dev/null 2>&1
}

start_component() {
  local name="$1"
  local log_file="$2"
  shift 2
  (
    cd "$ROOT_DIR"
    exec "$@" > >(tee -a "$log_file") 2>&1
  ) &
  local pid=$!
  PIDS+=("$pid")
  log_dev "[start] $name (pid=$pid, log=$log_file)"
}

if [[ -n "${OMLX_RUN_CMD:-}" ]]; then
  : > "$LOG_DIR/omlx.log"
  start_component "oMLX" "$LOG_DIR/omlx.log" zsh -lc "$OMLX_RUN_CMD"
elif is_listening 8888; then
  log_dev "[ok] oMLX is already listening on 127.0.0.1:8888"
else
  log_dev "[warn] oMLX is not running. Set OMLX_RUN_CMD to start it automatically."
fi

: > "$LOG_DIR/speech.log"
: > "$LOG_DIR/gateway.log"
start_component "speech" "$LOG_DIR/speech.log" mise run speech-run
start_component "gateway" "$LOG_DIR/gateway.log" mise run gateway-run

log_dev ""
log_dev "StackChan local dev stack"
log_dev "  emulator: http://127.0.0.1:8787/"
log_dev "  speech:   http://127.0.0.1:8788/"
log_dev "  oMLX:     http://127.0.0.1:8888/v1"
log_dev "  logs:     $LOG_DIR/"
log_dev ""
log_dev "Ctrl-C でまとめて停止します。"

wait
