#!/usr/bin/env bash
set +x
set -euo pipefail

if [[ ${1:-} == --help ]]; then
    printf 'Usage: bash %s HOSTS_FILE\n' "$0"
    printf 'Requires Bash 4+, Cargo, example build dependencies, GNU timeout, ssh and sshpass.\n'
    exit 0
fi
if (( $# != 1 )); then
    printf 'Usage: bash %s HOSTS_FILE\n' "$0" >&2
    exit 2
fi
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
probe="$root/example/target/release/ard_probe"

hosts=()
while IFS= read -r address || [[ -n "$address" ]]; do
    address=${address%$'\r'}
    if [[ -z "$address" || "$address" == \#* ]]; then
        continue
    fi
    address=${address#vnc://}
    address=${address%/}
    case "$address" in
        ''|-*|*[[:space:]@/?#]*)
            printf 'Invalid host entry: use a hostname or IP, optionally with a port, without credentials or a URL path.\n' >&2
            exit 2
            ;;
    esac
    hosts+=("$address")
done < "$1"
if (( ${#hosts[@]} == 0 )); then
    printf 'The host list contains no hosts.\n' >&2
    exit 2
fi

ssh_hosts=()
host_labels=()
for index in "${!hosts[@]}"; do
    ssh_host=${hosts[index]}
    if [[ "$ssh_host" == \[* ]]; then
        ssh_host=${ssh_host#\[}
        ssh_host=${ssh_host%%\]*}
    elif [[ "$ssh_host" == *:* && "${ssh_host#*:}" != *:* ]]; then
        ssh_host=${ssh_host%:*}
    fi
    ssh_hosts+=("$ssh_host")
    host_labels+=("host-$((index + 1))")
done

for dependency in cargo tee timeout ssh sshpass; do
    if ! command -v "$dependency" >/dev/null 2>&1; then
        printf 'Required command not found: %s. Run inside your Rust development environment.\n' "$dependency" >&2
        exit 1
    fi
done

timestamp=$(date '+%Y%m%d-%H%M%S')
log_suffix=
counter=1
while [[ -e "$PWD/full-$timestamp$log_suffix.log" ||
    -e "$PWD/result-$timestamp$log_suffix.log" ]]; do
    log_suffix="-$counter"
    ((counter += 1))
done
full_log=$PWD/full-$timestamp$log_suffix.log
result_log=$PWD/result-$timestamp$log_suffix.log
: > "$full_log"
: > "$result_log"

redact_output() {
    local line index
    while IFS= read -r line || [[ -n "$line" ]]; do
        for index in "${!hosts[@]}"; do
            line=${line//"${hosts[index]}"/"${host_labels[index]}"}
            line=${line//"${ssh_hosts[index]}"/"${host_labels[index]}"}
        done
        printf '%s\n' "$line"
    done
}

exec 4>&1 5>&2
exec > >(redact_output | tee "$full_log") 2>&1
log_pid=$!
finish_logging() {
    unset password
    exec 1>&4 2>&5
    exec 4>&- 5>&-
    wait "$log_pid"
}
trap finish_logging EXIT
trap 'exit 130' INT

printf '\nBuilding ard_probe...\n'
cargo build --release --manifest-path "$root/example/Cargo.toml" --bin ard_probe
encoding_names=$("$probe" --list-encodings)
if [[ -z "$encoding_names" ]]; then
    printf 'The probe returned an empty encoding list.\n' >&2
    exit 1
fi
mapfile -t encodings <<< "$encoding_names"

run_probe() {
    local status=0
    timeout --foreground 45s "$probe" "$@" || status=$?
    if (( status == 124 )); then
        printf 'The Mac test timed out after 45 seconds.\n' >&2
    fi
    return "$status"
}

printf '\nTesting these hosts with the same credentials:\n'
printf '  %s\n' "${host_labels[@]}"
printf '\nARD cannot verify the server identity and leaves the desktop session unencrypted.\n'
printf 'An active attacker on this connection can recover the Mac account password.\n'
printf 'Continue only on a trusted network/tunnel. Each encoding uses a separate login.\n'
printf 'No keyboard/mouse input or desktop resize commands will be sent.\n'
printf 'The same credentials will be used for SSH version lookup without host-key verification.\n'

printf 'Shared Mac short account name: \n'
read -r username || {
    printf 'Cancelled.\n' >&2
    exit 1
}
if [[ ! "$username" =~ ^[[:alnum:]_.-]+$ || "$username" == -* ]]; then
    printf 'Enter a short account name using letters, numbers, underscores, dots or hyphens.\n' >&2
    exit 2
fi

printf 'Shared Mac password (hidden): \n'
if ! read -r -s password; then
    printf '\nCancelled.\n' >&2
    exit 1
fi
printf '\n'
failed=0
incomplete=0
results=()
versions=()
for index in "${!hosts[@]}"; do
    address=${hosts[index]}
    ssh_host=${ssh_hosts[index]}
    label=${host_labels[index]}
    printf '\n=== %s ===\n' "$label"
    printf 'Reading macOS version over SSH...\n'
    if ssh_output=$(printf '%s\n' "$password" |
        timeout --foreground 15s sshpass -d0 ssh -n -T \
            -o StrictHostKeyChecking=no \
            -o UserKnownHostsFile=/dev/null \
            -o LogLevel=ERROR \
            -o BatchMode=no \
            -o ConnectTimeout=5 \
            -o ConnectionAttempts=1 \
            -o PreferredAuthentications=password \
            -o NumberOfPasswordPrompts=1 \
            -- "$username@$ssh_host" \
            'sw_vers -productVersion && sw_vers -buildVersion && uname -m'); then
        mapfile -t macos_info <<< "$ssh_output"
        if (( ${#macos_info[@]} == 3 )) &&
            [[ "${macos_info[0]}" =~ ^[0-9]+(\.[0-9]+)+$ && "${macos_info[1]}" =~ ^[[:alnum:]]+$ &&
                "${macos_info[2]}" =~ ^[[:alnum:]_]+$ ]]; then
            case "${macos_info[2]}" in
                arm64) cpu='arm64, Apple silicon' ;;
                x86_64) cpu='x86_64, Intel' ;;
                *) cpu=${macos_info[2]} ;;
            esac
            versions+=("$label: macOS ${macos_info[0]} (build ${macos_info[1]}, $cpu)")
            printf '%s\n' "${versions[-1]}"
        else
            printf 'Unexpected SSH sw_vers response; version unknown. Continuing VNC tests.\n' >&2
            versions+=("$label: UNKNOWN (unexpected sw_vers response)")
            incomplete=1
        fi
    else
        status=$?
        printf 'SSH version lookup failed (exit %s); continuing VNC tests.\n' "$status" >&2
        versions+=("$label: UNKNOWN (SSH exit $status)")
        incomplete=1
    fi
    printf 'Checking the version and offered security types without credentials...\n'
    if run_probe "$address" </dev/null; then
        for encoding in "${encodings[@]}"; do
            printf '\n--- %s / %s ---\n' "$label" "$encoding"
            status=0
            printf '%s\n' "$password" |
                run_probe "$address" --connect "$username" --password-stdin --encoding "$encoding" || status=$?
            case "$status" in
                0) results+=("$label / $encoding: PASS (requested wire encoding processed)") ;;
                3)
                    results+=("$label / $encoding: NOT OBSERVED")
                    incomplete=1
                    ;;
                *)
                    results+=("$label / $encoding: FAIL (exit $status)")
                    failed=1
                    if [[ "$encoding" == raw ]]; then
                        results+=("$label: remaining encodings NOT RUN (Raw baseline failed)")
                        break
                    fi
                    ;;
            esac
        done
    else
        status=$?
        results+=("$label: FAIL (security probe, exit $status; no credentials sent)")
        failed=1
    fi
done
unset password
printf '\nmacOS versions:\n'
printf '  %s\n' "${versions[@]}"
printf '\nResults:\n'
printf '  %s\n' "${results[@]}"
{
    printf 'macOS versions:\n'
    printf '  %s\n' "${versions[@]}"
    printf '\nResults:\n'
    printf '  %s\n' "${results[@]}"
} > "$result_log"
printf '\nLogs: %s and %s\n' "$full_log" "$result_log"
if (( failed )); then
    exit 1
fi
if (( incomplete )); then
    printf '\nCoverage is incomplete: check UNKNOWN versions and NOT OBSERVED encodings.\n'
    printf 'NOT OBSERVED does not mean unsupported.\n'
    exit 3
fi
exit 0
