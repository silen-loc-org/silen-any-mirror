#!/usr/bin/env bash
# End-to-end: one leader and two devices on localhost.
# Checks that a thread created on one device reaches the other through the background sync,
# that only the owner can delete it, and that the deletion syncs back.
set -euo pipefail

ANY="${ANY_BIN:-$(cd "$(dirname "$0")/.." && pwd)/target/debug/any}"
PORT="${ANY_E2E_PORT:-17447}"
KEY="e2e-key-$$"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/any-e2e.XXXXXX")"
LEADER_PID=""

cleanup() {
    for device in laptop desktop; do
        ANY_HOME="$WORK/$device" API_KEY="$KEY" "$ANY" stop >/dev/null 2>&1 || true
    done
    if [[ -n "$LEADER_PID" ]]; then
        kill "$LEADER_PID" 2>/dev/null || true
        wait "$LEADER_PID" 2>/dev/null || true
    fi
    rm -rf "$WORK"
}
trap cleanup EXIT

fail() {
    echo "e2e FAILED: $*" >&2
    echo "--- leader log" >&2
    cat "$WORK/leader.log" >&2 || true
    for device in laptop desktop; do
        echo "--- $device service log" >&2
        cat "$WORK/$device/service.log" >&2 || true
    done
    exit 1
}

device() {
    local name="$1"
    shift
    ANY_HOME="$WORK/$name" API_KEY="$KEY" "$ANY" "$@"
}

wait_for() {
    local description="$1" seconds="$2"
    shift 2
    for _ in $(seq "$((seconds * 10))"); do
        if "$@"; then
            return 0
        fi
        sleep 0.1
    done
    fail "timed out waiting for: $description"
}

leader_up() {
    (exec 3<>"/dev/tcp/127.0.0.1/$PORT") 2>/dev/null
}

git -C "$WORK" init -q -b main repo
git -C "$WORK/repo" -c user.name=e2e -c user.email=e2e@example.invalid commit -q --allow-empty -m init

ANY_HOME="$WORK/leader" API_KEY="$KEY" ANY_LISTEN="127.0.0.1:$PORT" \
    "$ANY" leader >"$WORK/leader.log" 2>&1 &
LEADER_PID=$!
wait_for "leader to listen" 10 leader_up

device laptop auth "http://127.0.0.1:$PORT" >/dev/null
device desktop auth "http://127.0.0.1:$PORT" >/dev/null

device desktop thread list >/dev/null

device laptop thread new --repo "$WORK/repo" --title "from laptop" >/dev/null
LAPTOP_THREAD="$(device laptop thread list | awk '{print $1}' | head -n 1)"
[[ -n "$LAPTOP_THREAD" ]] || fail "laptop did not list its new thread"

desktop_sees_thread() {
    device desktop thread list | grep -q "from laptop"
}
wait_for "desktop to see the laptop thread via background sync" 20 desktop_sees_thread

if device desktop thread delete "$LAPTOP_THREAD" >"$WORK/desktop-delete.out" 2>&1; then
    fail "desktop deleted a thread it does not own"
fi
grep -q "another device" "$WORK/desktop-delete.out" || fail "desktop delete error was not the ownership error"

device laptop thread delete "$LAPTOP_THREAD" >/dev/null

desktop_sees_no_threads() {
    [[ -z "$(device desktop thread list)" ]]
}
wait_for "desktop to drop the deleted thread" 20 desktop_sees_no_threads

echo "e2e passed: create, sync, ownership, delete, and tombstone sync all work"
