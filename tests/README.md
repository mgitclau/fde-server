# FDE Server tests

Everything here talks to a **running** server over HTTPS (self-signed). Nothing mocks the server.

## 1. Build the simulated client

```bash
export PATH=/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH   # macOS dev box
cd tools/fde-sim && cargo test --release && cargo build --release
# -> tools/fde-sim/target/release/fde-sim   (override with env FDE_SIM)
```

`fde-sim` pins the server certificate by the `fp=` in the connection code (SHA-256 of the leaf DER, first 16
bytes, base32). Mismatch: prints `指紋不符`, exit 20, and nothing is sent. Other exit codes: 11 key_bound_elsewhere,
12 key_revoked, 13 key_not_found, 14 unauthorized (401, reason printed), 15 rate limited, 16 company_disabled,
21 sha256_mismatch (422 on complete). Subcommands: `parse`, `enroll`, `heartbeat`, `command-result`,
`upload`, `run` (see `fde-sim --help`). The simulated client reports app_version 0.0.7 by default (`--app-version`).
v0.0.7 file backup: `heartbeat --file-state <state>` adds `file_state`, `last_ok.file` and `count_1h.file_saves` /
`file_versions` (`--file-saves N`, `--file-versions N`, defaults 5 / 3); `--file-error CODE[=N]` (repeatable) adds an
error code to `errors_1h`. Without `--file-state` the heartbeat has no file fields, like a v0.0.6 client. Quick manual run:

```bash
fde-sim run --code 'fde://203.0.113.10:443/k/AQ7M-9K2D-X5FM-7Q2K?fp=…' --machine my-test-pc
```

## 2. End-to-end test (plan items 3, 4, 5, 7 + bad input)

```bash
tests/e2e.sh [--new-password PW] [--with-lost] [--slow] [--rate-limit-test] <host> <port> <platform-admin-user> <password>
tests/e2e.sh 192.168.64.5 443 m 'one-time-password' --new-password 'My-new-pass-1'   # first run on a fresh server
```

* Needs bash, curl, openssl, python3 and `fde-sim`. Prints `PASS <check>` / `FAIL <check> -- <reason>`, then a
  summary; exit 1 if anything failed.
* The platform admin comes from `sudo -u fde-server fde-server admin create --username m` (one-time password).
  If it still has `must_change_password` the script stops unless `--new-password` is given; with it, the script
  changes the password first. Afterwards use the new password in later runs.
* The connection codes are rewritten to `<host>:<port>` you pass (the fingerprint is kept), so it also works
  through port forwards. The code's own prefix is checked against `GET /api/admin/server`.
* Re-runnable: every company / key / device name carries a timestamp. There is no delete API in v0.0.1, so each
  run leaves 3 test companies (`E2E-A-…`, `E2E-B-…`, `E2E-C-…`) with their keys and devices behind.
* Rate limits: enroll allows 10 requests/min and 30 failures/hour per source IP. One run makes ~25 enrolls
  (fde-sim sleeps and retries on 429) and ~8 failing ones, so do not run it more than ~3 times an hour.
* `--slow` sets company A's `silent` threshold to 5 min, keeps sending a red screenshot light for up to ~7 min and checks
  the `silent` alert opens and later closes (the default run only checks the light). Upload success events are
  written once per company per clock hour, so uploads are verified through `recent_uploads` instead.
* Section 8 (v0.0.6) checks upload retention and the server disk alert: the retention setting (platform only, 400 on
  bad values, `setting` event), 410 `expired` for a day past retention, the disk alert line and that company admins see
  none of it. Running the cleanup now and faking the free disk space needs the server started with **`FDE_TEST_HOOKS=1`**
  (test servers only). Without it those checks print one `SKIP` line and the summary says how many were skipped.
  Local: `FDE_TEST_HOOKS=1 FDE_PUBLIC_IP=127.0.0.1 FDE_PORT=28443 FDE_DATA_DIR=/tmp/fde-data target/debug/fde-server serve`.
  VM (method A), turn on for the test run and off again afterwards:
  ```bash
  sudo mkdir -p /etc/systemd/system/fde-server.service.d
  printf '[Service]\nEnvironment=FDE_TEST_HOOKS=1\n' | sudo tee /etc/systemd/system/fde-server.service.d/test-hooks.conf
  sudo systemctl daemon-reload && sudo systemctl restart fde-server
  # … run tests/e2e.sh …
  sudo rm /etc/systemd/system/fde-server.service.d/test-hooks.conf && sudo systemctl daemon-reload && sudo systemctl restart fde-server
  ```
  The run sets retention back to what it was and resets the fake disk numbers.
* Section 9 (v0.0.7) checks file backup: the four settings keys (defaults in `all` and in the enroll config, every kind of
  bad value → 400 with nothing saved, 100 / 101 items, `[]`, company-admin and device layers, keys equal to the parent
  dropped, merged config in the heartbeat, readable `setting` event), the heartbeat file fields stored as received, and
  every branch of the sixth light `file` (setting off, old client without `file_state`, each `file_state`, unknown state,
  `file_*` errors, device off) with `needs_attention`, the 「文件異常」 event and no alert. It cleans up its layers.
* `--with-lost` waits ~200 s to see a silent device turn `lost`. `--rate-limit-test` sends 14 rapid bad enrolls
  to see a 429 (burns the failure budget; run it last / rarely).
* Covered: connection code format and fingerprint vs the live certificate; enroll, heartbeat, config/commands round
  trip, settings layers and `config_version`, chunked upload cut mid-chunk and resumed, package list/download
  (single zip and day bundle, byte-identical); key states (409, revoke 401/403, enable, unbind, new device,
  regenerate, token rotation); company disable; wrong fingerprint refused; state logic (shutdown, idle, no-shots,
  perm-off alert, password_quit alert, auto-close); upload edge cases (offset 409, too_much_data, incomplete,
  package_conflict, too_large, sha 422); CSRF header, login errors; company isolation: every list endpoint and every
  B-specific endpoint as the company-A admin, plus a check that nothing of B changed; (v0.0.6) retention cleanup
  (expired / edge / kept dates, 永久, event, 410), disk alert open → update → 507 still refused → 標為已處理 suppression →
  recovery → reopen → auto-close, all invisible to company admins; (v0.0.7) file backup settings keys and the `file`
  light.

## 3. VM resilience (plan item 6)

```bash
tests/vm-resilience.sh ubuntu@192.168.64.5 ~/.ssh/fde_vm 192.168.64.5 443
```

`sudo reboot` the VM -> waits for a new boot id, service active, HTTPS answers, certificate unchanged;
then `sudo kill -9 <MainPID>` three times -> systemd must restart it (new PID, HTTPS answers) within 10 s each.
Needs passwordless `sudo` for the ssh user. Env: `FDE_SERVICE`, `SSH_OPTS`, `BOOT_TIMEOUT`, `KILL_LIMIT`.
Docker install: set `FDE_DOCKER_CONTAINER=<container name>` (needs `sudo docker` for the ssh user). The same checks run
against the container: reboot -> docker restarts it (`restart: unless-stopped`); `kill -9` of the container's
process -> docker restarts it. (`docker kill` is deliberately not used: current Docker treats it as a manual stop
and then does not apply the restart policy.)
