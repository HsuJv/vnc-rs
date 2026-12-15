#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cargo build --release --manifest-path "$root/example/Cargo.toml" --bin ard_probe
encoding_count=$("$root/example/target/release/ard_probe" --list-encodings | wc -l)

cargo() { return 0; }
ssh() { return 99; }
sshpass() { return 99; }
timeout() {
    local supplied
    [[ "$*" != *'fake test password'* ]] || return 90
    [[ "$1" == --foreground ]] || return 98
    shift
    case "$1" in
        15s)
            [[ "$2" == sshpass && "$3" == -d0 && "$4" == ssh ]] || return 91
            [[ " $* " == *' StrictHostKeyChecking=no '* ]] || return 92
            [[ " $* " == *' UserKnownHostsFile=/dev/null '* ]] || return 92
            [[ " $* " != *'test-user@mac-two.test:5901'* ]] || return 93
            IFS= read -r supplied
            [[ "$supplied" == 'fake test password' ]] || return 94
            if [[ "$MODE" == interrupt-ssh ]]; then
                printf 'WAITING FOR INTERRUPT\n' >&2
                command timeout --foreground 30s sleep 30
                return $?
            fi
            if [[ " $* " == *'test-user@mac-one.test '* ]]; then
                case "$MODE" in
                    ssh-failure) return 255 ;;
                    ssh-malformed) printf 'not a macOS version\n'; return 0 ;;
                esac
            fi
            printf '15.2\n24C101\narm64\n'
            ;;
        45s)
            shift 2
            if (( $# == 1 )); then
                if [[ "$MODE" == interrupt-probe ]]; then
                    printf 'WAITING FOR INTERRUPT\n' >&2
                    command timeout --foreground 30s sleep 30
                    return $?
                fi
                if [[ "$MODE" == probe-failure && "$1" == mac-one.test ]]; then
                    return 124
                fi
                return 0
            fi
            [[ $# == 6 && "$2" == --connect && "$3" == test-user &&
                "$4" == --password-stdin && "$5" == --encoding ]] || return 95
            IFS= read -r supplied
            [[ "$supplied" == 'fake test password' ]] || return 96
            if [[ "$MODE" == interrupt-encoding ]]; then
                printf 'WAITING FOR INTERRUPT\n' >&2
                command timeout --foreground 30s sleep 30
                return $?
            fi
            if [[ "$1" == mac-one.test ]]; then
                case "$MODE/$6" in
                    not-observed/tight) return 3 ;;
                    raw-failure/raw | encoding-failure/zrle) return 1 ;;
                esac
            fi
            ;;
        *) return 97 ;;
    esac
}
export -f cargo ssh sshpass timeout

log_dir=$(mktemp -d)
trap 'rm -rf "$log_dir"' EXIT
for MODE in success not-observed probe-failure raw-failure encoding-failure ssh-failure ssh-malformed; do
    export MODE
    rm -f "$log_dir"/full-*.log "$log_dir"/result-*.log
    status=0
    output=$(cd "$log_dir" &&
        printf 'test-user\nfake test password\n' |
        bash "$root/tests/verify-macos-vnc.sh" \
            <(printf 'mac-one.test\nmac-two.test:5901\n') 2>&1) || status=$?
    passes=$((encoding_count * 2))
    expected_status=0
    case "$MODE" in
        not-observed)
            passes=$((passes - 1))
            expected_status=3
            grep -q ': NOT OBSERVED' <<< "$output"
            ;;
        probe-failure | raw-failure)
            passes=$encoding_count
            expected_status=1
            ;;
        encoding-failure)
            passes=$((passes - 1))
            expected_status=1
            ;;
        ssh-failure | ssh-malformed)
            expected_status=3
            grep -q ': UNKNOWN' <<< "$output"
            ;;
    esac
    full_logs=("$log_dir"/full-*.log)
    result_logs=("$log_dir"/result-*.log)
    if [[ "$MODE" != ssh-* ]]; then
        grep -q 'macOS 15.2 (build 24C101, arm64, Apple silicon)' "${result_logs[0]}"
    fi
    if [[ "$status" != "$expected_status" ||
        $(grep -c ': PASS' <<< "$output") != "$passes" ||
        "$output" == *'fake test password'* ||
        "$output" == *'mac-one.test'* ||
        "$output" == *'mac-two.test'* ||
        ${#full_logs[@]} -ne 1 ||
        ${#result_logs[@]} -ne 1 ||
        ! -s "${full_logs[0]}" ||
        ! -s "${result_logs[0]}" ]] ||
        grep -Eq 'mac-(one|two)\.test|([0-9]{1,3}\.){3}[0-9]{1,3}' \
            "${full_logs[0]}" "${result_logs[0]}"; then
        printf 'FAILED: %s (exit %s, expected %s; expected %s passes)\n%s\n' \
            "$MODE" "$status" "$expected_status" "$passes" "$output" >&2
        exit 1
    fi
    printf '%s: passed\n' "$MODE"
done

printf 'mac-one.test\nmac-two.test:5901\n' > "$log_dir/hosts"
printf 'test-user\nfake test password\n' > "$log_dir/credentials"
signal_job() {
    local signal=$1 job=$2 member group
    while read -r member group; do
        if [[ "$group" == "$job" ]]; then
            kill -s "$signal" "$member" 2>/dev/null || true
        fi
    done < <(ps -eo pid=,pgid=)
}
set -m
for MODE in interrupt-ssh interrupt-probe interrupt-encoding; do
    export MODE
    rm -f "$log_dir"/full-*.log "$log_dir"/result-*.log
    (cd "$log_dir"; exec bash "$root/tests/verify-macos-vnc.sh" hosts) \
        < "$log_dir/credentials" > "$log_dir/output" 2>&1 &
    pid=$!
    for ((attempt = 0; attempt < 100; attempt++)); do
        grep -q 'WAITING FOR INTERRUPT' "$log_dir/output" && break
        sleep 0.05
    done
    if ! grep -q 'WAITING FOR INTERRUPT' "$log_dir/output"; then
        signal_job TERM "$pid"
        wait "$pid" || true
        printf 'FAILED: %s did not reach the interruption point\n' "$MODE" >&2
        exit 1
    fi
    signal_job INT "$pid"
    for ((attempt = 0; attempt < 100; attempt++)); do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.05
    done
    if kill -0 "$pid" 2>/dev/null; then
        signal_job TERM "$pid"
        wait "$pid" || true
        printf 'FAILED: %s did not stop after Ctrl-C\n' "$MODE" >&2
        exit 1
    fi
    status=0
    wait "$pid" || status=$?
    full_logs=("$log_dir"/full-*.log)
    if [[ "$status" != 130 ]] ||
        ! grep -q 'WAITING FOR INTERRUPT' "${full_logs[0]}" ||
        grep -q '=== host-2 ===' "$log_dir/output"; then
        printf 'FAILED: %s exited %s or continued to another host\n' "$MODE" "$status" >&2
        exit 1
    fi
    printf '%s: passed\n' "$MODE"
done
set +m
printf 'Offline helper tests passed; no SSH or VNC hosts were contacted.\n'
