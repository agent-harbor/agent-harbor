#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Serve test repositories via HTTP for install.sh CI verification.
#
# This script starts a Python HTTP server to serve the test repository directory.
# It supports running in the foreground or background mode with PID file management.
#
# Usage:
#   ./scripts/serve-test-repos.sh [OPTIONS]
#
# Options:
#   -d, --directory DIR    Directory to serve (default: dist/test-repos)
#   -p, --port PORT        Port to listen on (default: 8080)
#   -b, --background       Run in background mode
#   --pid-file FILE        PID file location (default: /tmp/serve-test-repos.pid)
#   --stop                 Stop background server using PID file
#   --status               Check if server is running
#   -h, --help             Show this help message
#
# Example:
#   # Start server in foreground
#   ./scripts/serve-test-repos.sh -d dist/test-repos -p 8080
#
#   # Start server in background
#   ./scripts/serve-test-repos.sh -d dist/test-repos -p 8080 --background
#
#   # Check server status
#   ./scripts/serve-test-repos.sh --status
#
#   # Stop background server
#   ./scripts/serve-test-repos.sh --stop
#
# References:
#   - M19: Install Script CI Verification

set -euo pipefail

# Default values
SERVE_DIR="dist/test-repos"
PORT="8080"
BACKGROUND=false
PID_FILE="/tmp/serve-test-repos.pid"
ACTION="start" # start, stop, or status

# Color output helpers (disabled in CI or when not a tty)
if [[ -t 1 ]] && [[ "${CI:-}" != "true" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[1;33m'
  BLUE='\033[0;34m'
  NC='\033[0m'
else
  RED=''
  GREEN=''
  YELLOW=''
  BLUE=''
  NC=''
fi

log_info() { echo -e "${GREEN}[INFO]${NC} $*"; }
log_warn() { echo -e "${YELLOW}[WARN]${NC} $*"; }
log_error() { echo -e "${RED}[ERROR]${NC} $*" >&2; }

usage() {
  cat <<EOF
Usage: $0 [OPTIONS]

Serve test repositories via HTTP for install.sh CI verification.

Options:
  -d, --directory DIR    Directory to serve (default: dist/test-repos)
  -p, --port PORT        Port to listen on (default: 8080)
  -b, --background       Run in background mode
  --pid-file FILE        PID file location (default: /tmp/serve-test-repos.pid)
  --stop                 Stop background server using PID file
  --status               Check if server is running
  -h, --help             Show this help message

Example:
  # Start server in foreground
  $0 -d dist/test-repos -p 8080

  # Start server in background
  $0 -d dist/test-repos -p 8080 --background

  # Stop background server
  $0 --stop
EOF
}

# Check if server is running
check_server_running() {
  if [[ -f "${PID_FILE}" ]]; then
    local pid
    pid=$(cat "${PID_FILE}")
    if kill -0 "${pid}" 2>/dev/null; then
      return 0 # Running
    fi
    # PID file exists but process is not running - clean up
    rm -f "${PID_FILE}"
  fi
  return 1 # Not running
}

# Stop the server
stop_server() {
  if [[ -f "${PID_FILE}" ]]; then
    local pid
    pid=$(cat "${PID_FILE}")
    if kill -0 "${pid}" 2>/dev/null; then
      log_info "Stopping server (PID: ${pid})..."
      kill "${pid}" 2>/dev/null || true
      sleep 1
      # Force kill if still running
      if kill -0 "${pid}" 2>/dev/null; then
        kill -9 "${pid}" 2>/dev/null || true
      fi
      rm -f "${PID_FILE}"
      log_info "Server stopped."
      return 0
    else
      log_warn "Server not running (PID file exists but process is dead)"
      rm -f "${PID_FILE}"
      return 0
    fi
  else
    log_warn "No PID file found at ${PID_FILE}"
    return 0
  fi
}

# Check server status
server_status() {
  if check_server_running; then
    local pid
    pid=$(cat "${PID_FILE}")
    log_info "Server is running (PID: ${pid})"
    return 0
  else
    log_info "Server is not running"
    return 1
  fi
}

# Start the server
start_server() {
  # Validate directory
  if [[ ! -d "${SERVE_DIR}" ]]; then
    log_error "Directory does not exist: ${SERVE_DIR}"
    exit 1
  fi

  # Make path absolute
  SERVE_DIR="$(cd "${SERVE_DIR}" && pwd)"

  # Check if already running
  if check_server_running; then
    local pid
    pid=$(cat "${PID_FILE}")
    log_error "Server is already running (PID: ${pid})"
    log_info "Use --stop to stop it first, or --status to check"
    exit 1
  fi

  # Check if port is available
  if command -v lsof >/dev/null 2>&1; then
    if lsof -i ":${PORT}" >/dev/null 2>&1; then
      log_error "Port ${PORT} is already in use"
      lsof -i ":${PORT}" 2>/dev/null || true
      exit 1
    fi
  fi

  # Find Python executable
  local python_cmd=""
  if command -v python3 >/dev/null 2>&1; then
    python_cmd="python3"
  elif command -v python >/dev/null 2>&1; then
    python_cmd="python"
  else
    log_error "Python not found. Please install Python 3."
    exit 1
  fi

  log_info "Starting HTTP server..."
  log_info "Directory: ${SERVE_DIR}"
  log_info "Port: ${PORT}"
  log_info "URL: http://localhost:${PORT}"
  echo ""

  if [[ "${BACKGROUND}" == "true" ]]; then
    # Start in background
    cd "${SERVE_DIR}"
    nohup ${python_cmd} -m http.server "${PORT}" --bind 0.0.0.0 >/dev/null 2>&1 &
    local pid=$!
    echo "${pid}" >"${PID_FILE}"
    sleep 1

    # Verify it started
    if kill -0 "${pid}" 2>/dev/null; then
      log_info "Server started in background (PID: ${pid})"
      log_info "PID file: ${PID_FILE}"
      echo ""
      echo "Repository URLs:"
      echo "  APT:    http://localhost:${PORT}/apt"
      echo "  YUM:    http://localhost:${PORT}/yum"
      echo "  APK:    http://localhost:${PORT}/apk"
      echo "  Arch:   http://localhost:${PORT}/arch"
      echo ""
      echo "To stop: $0 --stop"
    else
      log_error "Server failed to start"
      rm -f "${PID_FILE}"
      exit 1
    fi
  else
    # Start in foreground
    echo "Repository URLs:"
    echo "  APT:    http://localhost:${PORT}/apt"
    echo "  YUM:    http://localhost:${PORT}/yum"
    echo "  APK:    http://localhost:${PORT}/apk"
    echo "  Arch:   http://localhost:${PORT}/arch"
    echo ""
    echo "Press Ctrl+C to stop"
    echo ""

    cd "${SERVE_DIR}"
    exec ${python_cmd} -m http.server "${PORT}" --bind 0.0.0.0
  fi
}

# Parse command line arguments
while [[ $# -gt 0 ]]; do
  case $1 in
  -d | --directory)
    SERVE_DIR="$2"
    shift 2
    ;;
  -p | --port)
    PORT="$2"
    shift 2
    ;;
  -b | --background)
    BACKGROUND=true
    shift
    ;;
  --pid-file)
    PID_FILE="$2"
    shift 2
    ;;
  --stop)
    ACTION="stop"
    shift
    ;;
  --status)
    ACTION="status"
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    log_error "Unknown option: $1"
    usage
    exit 1
    ;;
  esac
done

# Execute the requested action
case "${ACTION}" in
stop)
  stop_server
  ;;
status)
  server_status
  ;;
start)
  start_server
  ;;
esac
