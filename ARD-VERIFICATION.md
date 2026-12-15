# ARD Authentication: Real-Machine Verification Guide

Goal: check whether the Apple ARD authentication (RFB security type 30) added in
this repository can connect to a real macOS Screen Sharing service and get past
the login window that plain VNC authentication hits on macOS 10.7 and later.

Protocol logic is already covered by the fake-server tests (`cargo test`). This
document only covers interoperability against a real Mac.

**Security:** type 30 does not authenticate the server. An active MITM can
recover the Mac account password, and the subsequent desktop session is
unencrypted. Test only over a trusted network or an authenticated SSH/WireGuard
tunnel. Viewer-to-proxy TLS does not protect the proxy-to-Mac connection.
DH size and range checks do not certify group strength or prevent small-subgroup
attacks.

## 1. Prepare the test machine

Requirements: Linux or Windows, on the same LAN as the MacBook, able to reach
port 5900 on the Mac.

```bash
# Install Rust (skip if already installed)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"

# Get the code (ARD is already merged upstream)
git clone https://github.com/HsuJv/vnc-rs.git
cd vnc-rs

# Sanity check: the fake-server unit and integration tests must all pass
cargo test
```

If `cargo test` is green, the code and toolchain are fine and you can move on to
the real-machine steps. On Windows, install Rust through rustup-init and run the
same commands from a Git Bash shell.

Additional platform development packages may be required by the example's
`minifb` dependency.

## 2. Configure the MacBook (host being controlled)

1. Turn on Screen Sharing:
   - macOS 13 and later: System Settings -> General -> Sharing -> enable Screen Sharing
   - older macOS: System Preferences -> Sharing -> check Screen Sharing
2. Do **not** check "VNC viewers may control screen with password".
   With it checked the server also offers type 2 (plain VNC authentication);
   without it the server offers only type 30 (ARD), which is the scenario under
   test.
3. Confirm the account you will use is allowed in: the ⓘ next to Screen Sharing
   -> "Allow access for" -> All users, or a list that includes that account
   (administrators are allowed by default).
4. Note the Mac's LAN address (the sharing pane shows `vnc://192.168.x.x`, or
   run `ifconfig | grep "inet "`).
5. Firewall: System Settings -> Network -> Firewall -> allow Screen Sharing
   (or switch the firewall off for the duration of the verification).
6. Keep the Mac awake: system sleep drops the connection, display sleep does not.
   On AC power, `caffeinate -dis` works.
7. Disable High Performance mode; this client requests standard RFB encodings,
   not Apple's high-performance protocol. Start with a desktop within the
   documented 8,294,400-pixel limit (for example 1920x1080).

## 3. Verification steps

Run every command below from the repository root on the test machine. The first
run compiles the dependencies and takes a few minutes.

### 3.1 Probe the security types the server offers

```bash
cargo run --manifest-path example/Cargo.toml --bin ard_probe -- <mac-ip>
```

Expected output. A real macOS server lists several Apple types at once; seeing
`003.889`, `apple server: true` and a 30 in the list is normal, and this
repository does not use the other types.

```text
server version: "RFB 003.889\n"
apple server:   true
offered security types: 30 (Apple ARD), 33 (Apple (legacy SRP/DH)), 36 (Apple SRP), 31 (unknown), 32 (unknown), 35 (Apple (legacy SRP/DH))
=> type 30 (Apple ARD) is available; retry with --connect <username> --password-stdin
```

If `2 (VNC auth)` also appears in the list, the "VNC viewers may control screen
with password" option is checked, which is the fallback case in step 3.5.

### 3.2 Correct credentials: full ARD connection (the core check)

```bash
export ARD_TEST_HOST='MAC_ADDRESS:5900'
export ARD_TEST_USER='SHORT_ACCOUNT_NAME'
read -rs -p 'macOS password: ' ARD_PASSWORD; printf '\n'
printf '%s\n' "$ARD_PASSWORD" |
  cargo run --manifest-path example/Cargo.toml --bin ard_probe -- \
    "$ARD_TEST_HOST" --connect "$ARD_TEST_USER" --password-stdin
unset ARD_PASSWORD
```

Use the short account name printed by `id -un` on the Mac, and that account's
login password. The Bash prompt above keeps the password out of shell history
and process arguments. Do not paste credentials into logs or issue reports.
Each field must fit in 63 UTF-8 bytes and contain no NUL; invalid fields are
rejected, not truncated. The probe explicitly requests BGRA pixels.

Expected output:

```text
ARD authentication succeeded in ..., desktop name: "..."
resolution: ...
first frame: rect ..., ... bytes
success: ARD login and first frame received in ...
```

Getting a first frame means ARD login succeeded and the pixel channel works,
which is the core objective.

#### Non-invasive encoding matrix

The batch helper builds the probe once and prompts once for the shared account
name and hidden password. It opens a separate session for each encoding on each
host: Raw, CopyRect, Tight, TRLE, ZRLE, Cursor, DesktopSize, LastRect and
ExtendedDesktopSize. RRE and Hextile are not implemented.

Create a **local, untracked** host-list file with one hostname/IP per line
(optionally with a port). Blank lines and lines beginning with `#` are ignored.
Do not commit private hostnames, credentials, or test output. The helper writes
`full-YYYYMMDD-HHMMSS.log` (the complete sanitized transcript) and
`result-YYYYMMDD-HHMMSS.log` (the version and encoding summary) in the calling
directory. A numeric suffix is added if multiple runs begin in the same second.
Hosts are shown as `host-1`, `host-2`, and so on in both logs and on the
console. These log files are ignored by Git.

```bash
bash tests/verify-macos-vnc.sh /path/to/your/hosts.txt
```

Run the helper from the repository root. It requires Bash 4+, Cargo, the example build dependencies,
GNU `timeout` from coreutils, OpenSSH and `sshpass`. Each VNC invocation is bounded
to 45 seconds.
The host-list path is relative to the calling directory, or absolute.

The helper also uses the shared username/password over SSH to collect
the macOS version and build (`sw_vers`) and the CPU architecture (`uname -m`: `arm64` is Apple silicon, `x86_64` is Intel). The password goes to
`sshpass` through stdin, never through arguments, environment variables or files.
Enable Remote Login for the account on each Mac. SSH host-key checking is
disabled for these version lookups because the connection is only used to
collect metadata; VNC coverage continues regardless of SSH failures.
SSH uses the configured port (22 by default), not any VNC port in the host list.
Each lookup is bounded to 15 seconds and one password attempt. Unavailable SSH
or an unexpected `sw_vers` response is reported as an **UNKNOWN** version without
preventing the VNC tests.

The probe requests one encoding at a time, with Raw fallback. It observes wire
encoding IDs through the decoder's structured trace events, **not** through
`RawImage` events (compressed encodings also produce those). Incremental refresh
requests allow naturally occurring activity to arrive; the helper sends no
keyboard/mouse input, clipboard changes, or desktop-resize commands.

- **PASS:** an image was received and the requested wire encoding was processed.
- **NOT OBSERVED:** an image arrived, but the requested encoding was not observed
  within 10 seconds. This is neither a pass nor proof that the server does not
  support it. CopyRect and pseudo-encodings often need desktop activity, and
  servers can always choose Raw instead.
- **FAIL:** authentication, connection, decoding, or first-image timeout failed.
  If the Raw baseline fails, remaining encodings for that host are not run,
  avoiding repeated login attempts with potentially incorrect credentials.

Exit status is `0` for complete success, `1` for failures, or `3` for incomplete
coverage or unknown OS versions without failures. Ctrl-C stops the run with exit
status `130`; the full log retains output captured before interruption. A matching
rectangle is a smoke test, not coverage of every compression sub-mode, a
sustained session, or visual correctness.

To run one case directly, append `--encoding zrle` to the authenticated command
above. `ard_probe --list-encodings` prints every accepted encoding name.

Offline checks (no Mac credentials or network targets needed):

```bash
cargo test --manifest-path example/Cargo.toml --bin ard_probe
bash tests/verify-macos-vnc-tests.sh
```

### 3.3 Wrong password: the failure path

```bash
printf '%s\n' wrongpass |
  cargo run --manifest-path example/Cargo.toml --bin ard_probe -- \
    "$ARD_TEST_HOST" --connect "$ARD_TEST_USER" --password-stdin
```

Expected: `ARD authentication failed: credentials rejected` and a non-zero
exit status. It must not hang, and it must not report success.
The library returns `VncError::WrongPassword` for every non-zero type-30 status,
without waiting for a reason string that some servers omit.

### 3.4 Locked screen / login window

Lock the Mac (Control-Command-Q), or log out down to the login window, then
repeat 3.2.

Expected: still successful. Nobody needs to be logged into the desktop first,
and that is exactly what ARD buys over plain VNC authentication.

### 3.5 (Optional) fallback path

On the Mac, check "VNC viewers may control screen with password" and set a VNC
password (the client never uses this password; it only makes the server advertise
type 2), then:

- repeat 3.1: both `2 (VNC auth)` and `30 (Apple ARD)` should be listed;
- repeat 3.2: it should still prefer 30 and succeed, with the same output as 3.2.

When you are done, clear that checkbox again to leave the Mac as you found it.

## 4. Symptom table

| Symptom | Likely cause | What to do |
| --- | --- | --- |
| 3.1 connection refused / times out | Screen Sharing off, firewall, wrong address, different subnet | Re-check section 2; confirm reachability with `ping <mac-ip>` |
| Version string is not `003.889` | The peer is not the built-in macOS service (possibly a third-party VNC server) | Make sure you are talking to port 5900 on the Mac itself |
| Only `2 (VNC auth)` is offered | "VNC viewers may control screen with password" is checked | Clear the checkbox and repeat 3.1 |
| Message that the server does not offer ARD | Same as above, or the server genuinely does not offer 30 | Record the full 3.1 output and report it |
| 3.2 reports credentials rejected although the password is right | The account is not allowed to use Screen Sharing, or an interoperability problem | Rerun with `-vv` and record the output |
| Initialization fails with `InvalidImageData` on a 5K/6K desktop | The existing framebuffer pixel limit is exceeded | Test a smaller desktop; ARD support does not lift decoder limits |
| Authentication succeeds but no first frame within 10 seconds | Post-authentication initialization or encoding negotiation | Rerun with `-vv` and record the output; also check whether the Mac screen is showing a prompt asking to approve the sharing request |

## 5. If it fails, report these

1. The macOS version (About This Mac).
2. The full output of 3.1.
3. The full output of the failing step with `-vv`, for example (repeat the
   password prompt from 3.2 first; that step unsets `ARD_PASSWORD` afterwards):

   ```bash
   printf '%s\n' "$ARD_PASSWORD" |
     cargo run --manifest-path example/Cargo.toml --bin ard_probe -- \
       "$ARD_TEST_HOST" --connect "$ARD_TEST_USER" --password-stdin -vv
   ```

Note: `-vv` trace logs can contain sensitive data. Redact them before reporting,
and never include the password.

## 6. Results

The results below are historical, from before the current compatibility fixes.
They have not been rerun on this branch. Automated fixtures include a synthetic
4096-bit g=5 non-safe prime with a small-order peer, not parameters captured
from macOS. Live tests across macOS versions, including their generated DH
groups, remain manual and pending.

All identifying details are redacted: no real address, account name, desktop
name or password is recorded here, only the criteria that make the result
reproducible.

- Host: the built-in macOS Screen Sharing service (`<mac-ip>`, non-empty desktop
  name returned by the server, resolution 2880x1800)
- Test machine: Windows 10, same subnet as the host
- Date: 2026-11-11

| Step | Result | Notes |
| --- | --- | --- |
| 3.1 probe | pass | `RFB 003.889`, `apple server: true`; with the VNC password option cleared the server offers only 30/33/36/31/32/35, no type 2 |
| 3.2 correct credentials | pass | authentication 749 ms, first frame at 1.63 s (Raw 64x64 = 16384 bytes), exit 0 |
| 3.3 wrong credentials | pass | returns `ARD authentication failed: Authentication or authorization failure` immediately, exit 1, no hang, no false success |
| 3.4 locked screen | pass | left at the login window with nobody logged in; authenticated in 749 ms and delivered a frame, with no local approval required |
| 3.5 fallback (optional) | pass | with the VNC password option set, type 2 and 30 are both offered, the log still reads `Apple ARD auth done`, authentication 282 ms, first frame at 1.09 s |

Conclusions:

1. The server accepts the DH public key and the AES-encrypted credentials this
   client sends, and answers with a readable application-level reason on failure
   instead of dropping the connection, so the ARD handshake format interoperates
   with a real Mac.
2. On the Windows test machine,
   `cargo build --manifest-path example/Cargo.toml --bin ard_probe` succeeded on
   the first try (including the `minifb` dependency), so the Linux requirement
   in section 1 is not essential.
3. Known harmless noise: after `close()` the decoder task logs one
   `ERROR Error occurs during the decoding General("Channel closed")`. It does
   not affect the exit status or the verdict.
