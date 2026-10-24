#!/usr/bin/env bash
# End-to-end: one leader and two devices on localhost.
# Checks that each device gets its own key, that a thread created on one device reaches the other
# through the background sync, that only the owner can delete it, that the deletion syncs back,
# that a revoked device is refused, and that the TUI draws in a real pseudo-terminal.
set -euo pipefail

ANY="${ANY_BIN:-$(cd "$(dirname "$0")/.." && pwd)/target/debug/any}"
PORT="${ANY_E2E_PORT:-17447}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/any-e2e.XXXXXX")"
LEADER_PID=""

cleanup() {
    for device in laptop desktop; do
        ANY_HOME="$WORK/$device" "$ANY" stop >/dev/null 2>&1 || true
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
    ANY_HOME="$WORK/$name" "$ANY" "$@"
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

# Registers a device on the leader and prints "<id> <key>".
register() {
    local output id key
    output="$(ANY_HOME="$WORK/leader" "$ANY" leader device add "$1")"
    id="$(sed -n 's/.*--device \([0-9a-f]*\) --key.*/\1/p' <<<"$output")"
    key="$(sed -n 's/.*--key \([0-9a-f]*\)$/\1/p' <<<"$output")"
    [[ -n "$id" && -n "$key" ]] || fail "could not read the id and key for $1"
    echo "$id $key"
}

git -C "$WORK" init -q -b main repo
git -C "$WORK/repo" -c user.name=e2e -c user.email=e2e@example.invalid commit -q --allow-empty -m init

ANY_HOME="$WORK/leader" ANY_LISTEN="127.0.0.1:$PORT" \
    "$ANY" leader >"$WORK/leader.log" 2>&1 &
LEADER_PID=$!
wait_for "leader to listen" 10 leader_up

read -r LAPTOP_ID LAPTOP_KEY < <(register laptop)
read -r DESKTOP_ID DESKTOP_KEY < <(register desktop)

device laptop auth "http://127.0.0.1:$PORT" --device "$LAPTOP_ID" --key "$LAPTOP_KEY" >/dev/null
device desktop auth "http://127.0.0.1:$PORT" --device "$DESKTOP_ID" --key "$DESKTOP_KEY" >/dev/null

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

device laptop sync >/dev/null
device desktop sync >/dev/null
ANY_HOME="$WORK/leader" "$ANY" leader device list | grep -q "laptop" || fail "leader does not list laptop"

# A device whose key was removed on the leader must be refused.
ANY_HOME="$WORK/leader" "$ANY" leader device remove "$DESKTOP_ID" >/dev/null
if device desktop sync >"$WORK/revoked.out" 2>&1; then
    fail "a revoked device still synced"
fi
grep -q "refused" "$WORK/revoked.out" || fail "revoked device error did not say refused"

# The TUI must draw and quit inside a real pseudo-terminal.
(sleep 2; printf 'q') | ANY_HOME="$WORK/laptop" timeout 30 script -qec "$ANY" /dev/null >"$WORK/tui.out" \
    || fail "the TUI did not exit cleanly in a pseudo-terminal"
grep -q "thread(s)" "$WORK/tui.out" || fail "the TUI did not draw its header"

echo "e2e passed: keys, create, sync, ownership, delete, tombstone sync, revocation, and the TUI in a pty all work"
