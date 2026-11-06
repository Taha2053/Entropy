#!/usr/bin/env bash
# Headless GTK UI smoke harness for Entropy
# Deterministically exercises the app under Xvfb using repo-local binaries,
# xdotool key actions, and captures/validates screenshots.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

# Resolve repo-local sysroot tools
XVFB_BIN="${REPO_ROOT}/.sysroot/root/usr/bin/Xvfb"
XDOTOOL_BIN="${REPO_ROOT}/.sysroot/root/usr/bin/xdotool"
APP_BIN="${REPO_ROOT}/target/debug/entropy"
HELPER_PY="${REPO_ROOT}/scripts/smoke-ui.py"

# Ensure local sysroot shared libraries are discoverable (e.g. libxdo.so)
SYSROOT_LIB_DIR="${REPO_ROOT}/.sysroot/root/usr/lib/x86_64-linux-gnu"
if [[ -d "${SYSROOT_LIB_DIR}" ]]; then
    export LD_LIBRARY_PATH="${SYSROOT_LIB_DIR}${LD_LIBRARY_PATH:+:${LD_LIBRARY_PATH}}"
fi

# Validation of prerequisite binaries
if [[ ! -x "${XVFB_BIN}" ]]; then
    echo "ERROR: Xvfb binary not found or not executable at ${XVFB_BIN}" >&2
    exit 1
fi

if [[ ! -x "${XDOTOOL_BIN}" ]]; then
    echo "ERROR: xdotool binary not found or not executable at ${XDOTOOL_BIN}" >&2
    exit 1
fi

if [[ ! -x "${APP_BIN}" ]]; then
    echo "ERROR: Target application binary not found or not executable at ${APP_BIN}" >&2
    echo "Please build target/debug/entropy before running smoke harness." >&2
    exit 1
fi

# Create isolated scratch environment
RUN_ID="smoke-ui-$$"
TMP_DIR="$(mktemp -d -t "entropy-${RUN_ID}-XXXXXX")"
SCREENSHOT_PATH="${TMP_DIR}/entropy-smoke.png"
APP_LOG="${TMP_DIR}/entropy-app.log"
XVFB_LOG="${TMP_DIR}/xvfb.log"

export XDG_CONFIG_HOME="${TMP_DIR}/xdg/config"
export XDG_DATA_HOME="${TMP_DIR}/xdg/data"
export XDG_CACHE_HOME="${TMP_DIR}/xdg/cache"
export XDG_RUNTIME_DIR="${TMP_DIR}/xdg/runtime"
mkdir -p "${XDG_CONFIG_HOME}" "${XDG_DATA_HOME}" "${XDG_CACHE_HOME}" "${XDG_RUNTIME_DIR}"
chmod 0700 "${XDG_RUNTIME_DIR}"

# Find an available X11 display number
DISPLAY_NUM=99
while [[ -e "/tmp/.X11-unix/X${DISPLAY_NUM}" || -e "/tmp/.X${DISPLAY_NUM}-lock" ]]; do
    ((DISPLAY_NUM++))
done
export DISPLAY=":${DISPLAY_NUM}"

XVFB_PID=""
APP_PID=""

cleanup() {
    local exit_code=$?
    echo "Cleaning up child processes..."

    if [[ -n "${APP_PID}" ]] && kill -0 "${APP_PID}" 2>/dev/null; then
        echo "Terminating application (PID ${APP_PID})..."
        kill -TERM "${APP_PID}" 2>/dev/null || true
        for _ in {1..20}; do
            if ! kill -0 "${APP_PID}" 2>/dev/null; then
                break
            fi
            sleep 0.1
        done
        if kill -0 "${APP_PID}" 2>/dev/null; then
            kill -KILL "${APP_PID}" 2>/dev/null || true
        fi
    fi

    if [[ -n "${XVFB_PID}" ]] && kill -0 "${XVFB_PID}" 2>/dev/null; then
        echo "Terminating Xvfb (PID ${XVFB_PID})..."
        kill -TERM "${XVFB_PID}" 2>/dev/null || true
        for _ in {1..20}; do
            if ! kill -0 "${XVFB_PID}" 2>/dev/null; then
                break
            fi
            sleep 0.1
        done
        if kill -0 "${XVFB_PID}" 2>/dev/null; then
            kill -KILL "${XVFB_PID}" 2>/dev/null || true
        fi
    fi

    # Verify termination with python helper if available
    if [[ -n "${APP_PID}" || -n "${XVFB_PID}" ]]; then
        python3 "${HELPER_PY}" verify-terminated ${APP_PID:-0} ${XVFB_PID:-0} || true
    fi

    if [[ ${exit_code} -ne 0 ]]; then
        echo "=== Application stdout/stderr log ==="
        cat "${APP_LOG}" 2>/dev/null || true
        echo "=== Xvfb log ==="
        cat "${XVFB_LOG}" 2>/dev/null || true
    fi

    # Remove temporary directories
    rm -rf "${TMP_DIR}"
    exit ${exit_code}
}

trap cleanup EXIT INT TERM

echo "Starting isolated Xvfb on display ${DISPLAY}..."
"${XVFB_BIN}" "${DISPLAY}" -screen 0 1280x1024x24 -ac +extension GLX +render -noreset > "${XVFB_LOG}" 2>&1 &
XVFB_PID=$!

# Wait for Xvfb server to be responsive
echo "Waiting for X display ${DISPLAY} to initialize..."
XVFB_READY=0
for _ in {1..50}; do
    if ! kill -0 "${XVFB_PID}" 2>/dev/null; then
        echo "ERROR: Xvfb failed to start. Log output:" >&2
        cat "${XVFB_LOG}" >&2
        exit 1
    fi
    if "${XDOTOOL_BIN}" getdisplaygeometry >/dev/null 2>&1; then
        XVFB_READY=1
        break
    fi
    sleep 0.1
done

if [[ ${XVFB_READY} -ne 1 ]]; then
    echo "ERROR: Timed out waiting for Xvfb on ${DISPLAY}" >&2
    exit 1
fi
echo "Xvfb ready (PID ${XVFB_PID}) on ${DISPLAY}."

# Launch Entropy GTK app
echo "Launching Entropy application: ${APP_BIN}..."
"${APP_BIN}" > "${APP_LOG}" 2>&1 &
APP_PID=$!

# Poll for window existence
echo "Waiting for Entropy GTK window to map..."
WINDOW_ID=""
for _ in {1..100}; do
    if ! kill -0 "${APP_PID}" 2>/dev/null; then
        echo "ERROR: Application exited prematurely with code $?." >&2
        exit 1
    fi
    # Search for window by class or name "Entropy" / "entropy"
    WINDOW_ID="$("${XDOTOOL_BIN}" search --onlyvisible --name "Entropy" 2>/dev/null | head -n 1 || true)"
    if [[ -z "${WINDOW_ID}" ]]; then
        WINDOW_ID="$("${XDOTOOL_BIN}" search --onlyvisible --class "entropy" 2>/dev/null | head -n 1 || true)"
    fi
    if [[ -n "${WINDOW_ID}" ]]; then
        break
    fi
    sleep 0.1
done

if [[ -z "${WINDOW_ID}" ]]; then
    echo "ERROR: Timed out waiting for Entropy window." >&2
    exit 1
fi

echo "EVIDENCE: Entropy window detected: ID ${WINDOW_ID}"
"${XDOTOOL_BIN}" windowactivate --sync "${WINDOW_ID}" 2>/dev/null || true
sleep 0.2

# Exercise Open Files shortcut (Ctrl+O)
echo "Exercising keyboard action: Open Files (ctrl+o)..."
"${XDOTOOL_BIN}" key --window "${WINDOW_ID}" "ctrl+o"
sleep 0.3

# Check app process is alive
if ! kill -0 "${APP_PID}" 2>/dev/null; then
    echo "ERROR: Application crashed after ctrl+o action." >&2
    exit 1
fi

# Exercise Escape to close file dialog / cancel
echo "Exercising keyboard action: Escape..."
"${XDOTOOL_BIN}" key "Escape"
sleep 0.3

if ! kill -0 "${APP_PID}" 2>/dev/null; then
    echo "ERROR: Application crashed after Escape action." >&2
    exit 1
fi

# Exercise Settings shortcut (Ctrl+comma)
echo "Exercising keyboard action: Settings (ctrl+comma)..."
"${XDOTOOL_BIN}" key --window "${WINDOW_ID}" "ctrl+comma"
sleep 0.3

if ! kill -0 "${APP_PID}" 2>/dev/null; then
    echo "ERROR: Application crashed after ctrl+comma action." >&2
    exit 1
fi

# Exercise Escape to close settings dialog
echo "Exercising keyboard action: Escape (close settings)..."
"${XDOTOOL_BIN}" key "Escape"
sleep 0.3

if ! kill -0 "${APP_PID}" 2>/dev/null; then
    echo "ERROR: Application crashed after Escape action." >&2
    exit 1
fi

# Screenshot capture
IMPORT_BIN="$(which import 2>/dev/null || true)"
if [[ -n "${IMPORT_BIN}" && -x "${IMPORT_BIN}" ]]; then
    echo "Capturing screenshot using ${IMPORT_BIN}..."
    if "${IMPORT_BIN}" -window "${WINDOW_ID}" "${SCREENSHOT_PATH}" 2>/dev/null || \
       "${IMPORT_BIN}" -window root "${SCREENSHOT_PATH}" 2>/dev/null; then
        echo "EVIDENCE: Screenshot captured at ${SCREENSHOT_PATH}"
        python3 "${HELPER_PY}" inspect-screenshot "${SCREENSHOT_PATH}" --min-width 400 --min-height 300
    else
        echo "WARNING: import binary failed to capture window screenshot." >&2
    fi
else
    echo "NOTICE: ImageMagick 'import' binary is unavailable. Screenshot capture skipped."
fi

# Final survival check
if ! kill -0 "${APP_PID}" 2>/dev/null; then
    echo "ERROR: Application process terminated prematurely." >&2
    exit 1
fi

echo "EVIDENCE: UI smoke test sequence completed successfully."
exit 0
