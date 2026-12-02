# Security audit remediation: RAST run-1

- **Audit and triage:** `~/security-audit-skill/RAST/run-1/` (`findings.json`, `TRIAGE.md`; `#` below is the record index used there)
- **Branch:** `security/audit-fixes` in the worktree `/home/lufria/RAST-security-fixes`, based on `ef26a25` (main)
- **Scope of this pass:** code and tests in the worktree, plus the read-only server checks the owner approved on 2026-12-02 (results under [Server checks](#server-checks-2026-12-02)). Nothing was pushed, deployed, restarted, rotated or reconfigured; the developer instance and the network were left as they were.
- **Second round (2026-12-02):** the owner decided B1, B2 and B3 (built, with the owner's conditions), asked for the deferred #30 and #38 (built), and did not accept the triage's rejection of #4: window sessions get the scoped design under [B4](#b4-scoped-window-sessions-as-built), and the deploy waits for it.
- **Third round (2026-12-02):** the owner chose the two B4 options (sensitive apps excluded entirely; consent per calling app and window app). B4 is built in `1616a99`, the schema 31 → 33 upgrade was tested on a copy of the production database including restore ([Migration test](#migration-test-on-a-copy-of-the-production-database)), and every high maps to a commit and a passing test ([Six highs](#six-highs-fingerprint--commit--test)).

## How each fix was checked

Every `fix(security)` commit carries its audit fingerprint in an `Audit:` line and adds a regression test. Each test was run against the code before the fix (fix reverted, test kept) and failed there, then passed with the fix. Where a fix has two layers, a mutation run (one layer put back) confirmed the test pins each layer.

Gates at `1616a99` (B4), re-run 2026-12-02; the record commit after it changes only this file:

| Gate | Result |
| --- | --- |
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --all-targets -- -D warnings` | clean |
| `cargo test --lib` | 617 passed, 4 ignored |
| `cargo test --test api_e2e` / `event_kinds` / `packages_e2e` | 71 / 2 / 9 passed |
| `frontend`: `tsc --noEmit` | clean |
| `frontend`: `npm test` | 154 / 154 passed |
| `frontend`: `RAST_BROWSER_TESTS=1 npm run test:browser` (headless Chrome) | 20 / 20 passed |
| `frontend`: `vite build` | built |

`5daf381 style(apphost)` is a separate `cargo fmt` of `src/apphost/migrate.rs`, drift that was already present at `ef26a25`.

Status legend:
- **fixed:** a code change and a regression test are on the branch.
- **rejected:** current source refutes the finding, or it is already controlled. The evidence is given.
- **needs-deployment:** the source half is settled, and exposure depends on facts about the running server. The exact owner check is given.
- **blocked:** the fix needs a decision from the owner (an API change or a design trade-off).
- **deferred:** a valid low finding in a file this pass did not otherwise change (the pass rule: lows only where they share a file with a higher-priority fix).

## Findings

### High

| # | Fingerprint | Status | Commit(s) | Tests | Residual risk |
| --- | --- | --- | --- | --- | --- |
| 5 | `frontend/src/apps/mail/compose.ts:editor-innerHTML:draft-html-from-shared-address` | fixed | `215a11c` drafts scoped to their author; `f401b6e` inert-HTML allowlist on save (server, `src/mail/safe_html.rs`) and before the editor shows a draft (`sanitize.ts`, DOMParser, no `innerHTML` of stored HTML); `ab126d1` attachments served as `application/octet-stream` | `api_e2e::shared_mailbox_drafts_stay_with_their_author`, `api_e2e::mail_drafts_keep_only_inert_html`, `mail::safe_html::tests::{editor_formatting_stays,active_content_is_refused}`, `frontend/tests/browser/mail-sanitize.browser.ts`, `api_e2e::mail_attachments_are_sent_as_plain_bytes` | The two allowlists (`sanitize.ts`, `safe_html.rs`) must stay in step; each file names the other. Drafts stored before the fix keep their bytes until next saved, and are cleaned whenever the editor opens them. |
| 10 | `packages/sandbox.rs:run-output-reopen-follows-check-symlink` | fixed | `3c06224`: check output is created `O_NOFOLLOW`/`create_new`, unlinked, and read back through RAST's own descriptors | `packages::sandbox::tests::a_check_cannot_swap_its_output_for_a_link`, `…::a_check_cannot_hold_the_job_with_a_fifo` | Third-party checks still run with every Landlock right inside their scratch home, by design. |
| 27 | `src/mail/smtpd.rs:serve:data-buffer-aggregate-exhaustion` | fixed | `e681e81`: at most 4 messages in DATA at once (process-wide), 10-minute DATA deadline, others get `452 4.3.1` before sending; `a47a15d`: a 512 MiB disk reserve, so mail is refused (`452`) or not stored when the disk is short of room | `api_e2e::smtp_messages_arriving_at_once_are_bounded`, `api_e2e::mail_is_not_stored_when_the_disk_is_short_of_room` | Peak inbound heap ≈ 4 × 25 MiB plus parsing. Recipient fan-out stays at the existing `MAX_RCPT = 100`, deduplicated per address. A per-account mail quota is not part of this pass; the disk reserve protects the host as a whole. |
| 28 | `src/packages/shell.rs:root-login-shell-path:unfiltered-packages-bin` | fixed | `7a7d75d`: imported (`github`) package shims live in `packages/imported-bin`. The profile script appends that directory after the system's for non-root users, and root never gets it. Official shims stay in `packages/bin`; the `/usr/local/bin` allowlist is unchanged. `start()` moves existing imported shims over. | `packages::install::tests::imported_commands_never_shadow_the_system_or_reach_root` | Non-root users still run imported commands by name when no system command has that name, which is the intended use. **Deployment:** see owner actions 1 and 2. |
| 35 | `studio-runner-spawn-inherits-service-uid-data-dir-secrets` | fixed (admin-only) | `284dd8c`: `access::app_admin_only("studio")`. A direct or group `allow` rule no longer grants Studio to a non-admin, and Studio left the grantable apps. | `api_e2e::studio_is_for_administrators_whatever_a_rule_says` | An administrator's Studio code still runs as uid `rast` and can read `secret.key` and `rast.db`. Administrators already hold root through the Terminal, so per-project uid, namespace or Landlock confinement is future work. |
| 4 | `apphost/window-session-unbound-user` | fixed (owner decision B4) | `9260810`: the account must be one that may open the calling app, and the cookie signs in only requests from this server; `dc1ca2c` (#3): 12 h from its start; `1616a99`: host API 8 binds the session to one window app, the calling app and the role, with the account's consent; scoped routes and events; checked on every request | `api_e2e::{window_sessions_open_only_with_consent_for_that_app, a_window_session_reaches_only_its_own_app, an_administrators_window_reaches_no_administration, a_window_event_stream_carries_its_own_app_only, window_sessions_end_when_consent_role_access_or_account_change, window_sessions_last_twelve_hours_from_their_start, window_sessions_show_one_window_and_end}`, `auth::window::tests::*`, `auth::session::tests::window_sessions_never_outlive_their_hours` | **Breaking (host API 8):** `{"app"}` is required, so RAST AI 1.17.2 opens no RAST-app windows until its patch is released and each person consents; web page app windows are unchanged. The calling app's server still runs as uid `rast` and can write the database (the triage's trust-boundary point); B4 closes the API path. See [B4](#b4-scoped-window-sessions-as-built). |

### Medium

| # | Fingerprint | Status | Commit | Tests | Residual risk |
| --- | --- | --- | --- | --- | --- |
| 7 | `mail.fetch.recipient-headers-sender-controlled-routing` | fixed | `13a3eaf`: a fetch account without a fixed address delivers to the first address of the **topmost** `Delivered-To`/`X-Original-To`/… header only; without one, the message stays on the provider | `mail::fetch::tests::fetched_mail_goes_where_the_provider_delivered_it` | Behaviour change, documented in `docs/MAIL.md`: a provider that adds no envelope header leaves such mail on the provider (owner action 4). |
| 9 | `mail.thread.read.single-address-check` | fixed | `b2e2ab1`: `store::thread`/`threads` filter rows to the viewer's held addresses before marking seen and before serialising | `api_e2e::conversations_show_only_held_addresses` | None beyond the address-holding model. |
| 12 | `src/api/auth.rs:change-password:unthrottled-current-password-check` | fixed | `04e830e`: password change, recovery-code regeneration and 2FA-off count each current-password check against the account's sign-in limiter (10 per 15 min, then 429); Argon2 verify moved to a blocking thread | `api_e2e::password_change_guesses_are_limited` | The limiter is in memory (a restart clears it) and is shared with sign-in for that username, so ten bad tries from a session also hold off sign-in for 15 minutes. |
| 16 | `src/api/auth.rs:two_factor_regenerate:password-only` | fixed (owner decision B1) | `57fd15e`: `POST /api/auth/2fa/recovery-codes` also takes `code`, a current 6-digit code or an unused recovery code (used up). Without one or with a wrong one: 403 and the codes stay. The old set is deleted in the same transaction, so old codes stop at once. Control Panel → Profile asks for the code. | `api::auth::tests::new_recovery_codes_need_the_second_factor` (no code → 403; TOTP → 200; recovery code → 200; old code → 403 there and 401 at sign-in) | **Breaking:** `code` is a new required field. A wrong *password* still answers 401 as before (the desktop treats any 401 as a lost session; see the note under B2). |
| 17 | `src/api/auth.rs:two_factor_setup:session-only-enrollment` | fixed (owner decision B2) | `ee1c921`: `POST /api/auth/2fa/confirm` also takes the current `password`, checked through the rate-limited path of #12. Missing or wrong: 403, 2FA stays off. Both enrolment dialogs (Control Panel and the policy-required one) ask for it. | `api::auth::tests::enrolling_2fa_needs_the_current_password` (no password → 403, wrong → 403, right → 200 and enabled); the existing 2FA flow tests now send the password | **Breaking:** `password` is a new required field. 403 rather than 401 for a wrong password, because the desktop signs out on any 401. `setup` still starts an enrolment with the session alone; it changes nothing until `confirm`. |
| 18 | `src/api/events.rs:session-revoked-stream-not-closed` | fixed | `66bf3be`: the stream ends right after its `session.revoked` frame (session gone, account deactivated, or role changed) | `api_e2e::the_event_stream_ends_with_its_session` | Up to `SESSION_CHECK_INTERVAL` (20 s) between the change and the stream's end. |
| 20 | `src/api/studio.rs:handle_deployed:owner-deactivation-not-revoked` | fixed | `5c2dc31`: `studio::owner_may_run` (active administrator) gates `/app/{slug}`. `load_owner` refuses other owners for run, deploy, package and static serving. Demoting or deactivating an account stops and undeploys its projects. | `api_e2e::studio_apps_end_with_their_owners_rights` (mutation-checked: each layer is needed) | Projects of a non-admin owner stay in the database, shown as "Owner Not Administrator", with their files untouched. |
| 22 | `src/apphost/host_api.rs:files-bytes-resolved-path-reopen` | fixed | `e916d19`: `files_bytes` reads like File Station's preview: lstat, `O_NOFOLLOW` open, same-inode check, capped read from that descriptor | `api_e2e::host_api_bytes_never_follow_a_swapped_link` (before the fix: 3 of 3000 reads returned the outside file) | A swapped **parent** directory is outside `safe_path`'s last-component guard. That gap is shared with File Station's own readers. |
| 25 | `src/mail/hooks.rs:parse:unbounded-recipient-extraction` | fixed | `0fce83b`: HashSet de-duplication, at most `MAX_RECIPIENTS` (50) per header kind and per posted list | `mail::fetch::tests::recipients_in_headers_are_bounded`, `mail::hooks::tests::posted_recipients_are_bounded` | None noted. |
| 26 | `src/mail/smtpd.rs:check:dmarc-timeout-fail-open` | fixed | `8356868`: more than 8 `DKIM-Signature` fields gets `550 5.7.1` before any lookup; checks that run past 30 s defer the message (`451 4.7.0`) and nothing is stored | `api_e2e::smtp_checks_that_cannot_finish_never_let_mail_in_unchecked`, `mail::smtpd::tests::dkim_signatures_are_counted_in_the_header_section_only` | Senders behind very slow DNS are deferred, and their MTAs retry. |
| 34 | `storage/shares/create-reuses-live-container` | fixed | `ecde4f9`: a new share (or group workspace) whose folder a live share already uses gets `<name>~<8 hex>` | `api_e2e::a_new_share_never_takes_a_live_shares_folder` | Shares aliased **before** the fix stay aliased (owner check C1). |

### Low

| # | Fingerprint | Status | Commit | Tests | Residual risk |
| --- | --- | --- | --- | --- | --- |
| 3 | `apphost/window-session-ttl-not-capped` | fixed | `dc1ca2c`: a window session ends 12 h after it starts, whatever the sliding expiry; `1616a99`: its expiry is never moved by use at all | `auth::session::tests::window_sessions_never_outlive_their_hours`, `api_e2e::window_sessions_last_twelve_hours_from_their_start` | None noted. |
| 13 | `src/api/auth.rs:login:account-wide-lockout` | fixed (owner decision B3) | `5ba27c9`: lockout per name and address (`src/auth/lockout.rs`, migration `0032_login_lockouts`). Only wrong passwords count; a right one from an address that is not locked signs in. Names without an account lock the same way, and a disabled account checks the password first, so answers are the same for every name. The per-account limit (10 tries in 15 minutes, all addresses) is unchanged. A new password ends the account's lockouts. | `api_e2e::failed_sign_ins_lock_only_their_own_address` (5 failures from one address leave the owner free elsewhere; 10 spread failures → 429; same answers for unknown and disabled names), `auth::lockout::tests::*` | Guessing spread over many addresses is held by the per-account limiter, which is in memory (a restart clears it). Schema 31 → 32: back up `rast.db` before deploying. `users.failed_attempts`/`locked_until` stay in the table, unread. |
| 14 | `src/api/auth.rs:login:success-resets-ip-limiter` | fixed | `8d03d7a`: a successful sign-in takes back only its own attempt (`RateLimiter::forget_one`); earlier failures still count | `api_e2e::signing_in_never_forgives_an_addresss_failures` | None noted. |
| 29 | `src/security/autoblock.rs:signed_in-address-failure-budget-reset` | fixed | `8d03d7a`: Auto Block keeps an address's failures after a sign-in (`autoblock::signed_in` removed) | same test (mutation-checked) | None noted. |
| 19 | `src/api/mail.rs:thread:state-changing-get-bypasses-csrf` | fixed | `e04129f`: the read mark is set only for `Sec-Fetch-Site: same-origin`/`none`, or when the header is absent (API clients) | `api_e2e::only_rast_itself_marks_a_conversation_read` | Old browsers that never send `Sec-Fetch-Site` behave as before. |
| 30 | `src/studio/serve.rs:proxy_to_loopback:set-cookie-passthrough` | fixed | `c34d764`: a running project's answer loses `Set-Cookie`, `Set-Cookie2`, `Clear-Site-Data` and `Service-Worker-Allowed` | `studio::serve::tests::a_project_server_never_sets_rasts_cookies` | `/app/{slug}` is still served on RAST's origin, so an administrator's app page runs same-origin script (the audit's complete fix is an opaque origin for Studio apps; future work). |
| 38 | `studio/serve.rs:public_dir_symlink_escape` | fixed | `14a73ec`: the canonical project folder is the anchor (a public folder that resolves outside it → 404), and the `index.html` fallback for app routes is held to the public folder too | `api_e2e::a_studio_public_folder_stays_inside_its_project` (mutation-checked: each check is needed) | Check and read are separate path operations (canonicalise, then read), so a link swapped in between by someone who can write the project folder is outside this check; that is an administrator's own folder. |
| 21 | `src/apphost/host_api.rs:event-and-audit-prefix-shadowing` | rejected | none | none | Triage evidence: the actor is an official app server with RAST's own rights; it can revoke sessions and write audit rows in `rast.db` directly (`host_api.rs:422-444`). |

### Needs-validation leads

Paths below assume the defaults (`/var/lib/rast`, `/etc/rast`); every command only reads. `sqlite3` runs as `rast` (`sudo -u rast sqlite3 /var/lib/rast/rast.db "<query>"`).

| # | Fingerprint | Status | Evidence or exact owner check |
| --- | --- | --- | --- |
| 6 | `mail.auth-results.bottom-most-header-wins` | **fixed** (`b78ae41`, test `mail::store::tests::the_newest_authentication_results_decides`) | The source defect is verified: `mail-parser 0.11.9` `header_raw` is `iter().rev().find`, so both readers took the bottom-most header. The fix reads the topmost header and holds whatever the provider does. Optional check: send yourself a message carrying a hand-written `Authentication-Results: mx.cloudflare.net; dmarc=pass` and see whether the provider's copy keeps it. |
| 8 | `mail.outbox.direct.mx-private-target` | needs-deployment | `SELECT value FROM settings WHERE key = 'mail.send_mode';` A value of `direct` means exposed: outbound delivery then connects to whatever MX a recipient domain names, private addresses included. `relay`, `off` or no row means not exposed. |
| 15 | `src/api/auth.rs:login:unbounded-concurrent-argon2` | needs-deployment (2026-12-02: `MemoryMax=1073741824`, `MemoryHigh=536870912`, so the service is capped at 1 GiB; the proxy concurrency and `trusted_proxies` parts are still to check) | `systemctl show rast -p MemoryMax -p MemoryHigh -p MemorySwapMax`; `systemctl cat rast` (drop-ins); `free -h`; `ps -o rss= -C rast`; `grep -n trusted_proxies /etc/rast/rast.toml`; the reverse proxy's or tunnel's concurrency limit. Exposure grows with the number of client addresses an attacker can present (wide `trusted_proxies`) and shrinks with a low `MemoryMax` plus a proxy concurrency cap. |
| 23 | `src/apphost/proxy.rs:may_open:read-only-grant-ignored` | needs-deployment | `SELECT id, type, source FROM packages WHERE id IN ('applications','backup');` No rows means not exposed. If a row exists, check whether that app's manifest declares a server and how the app gates writes for read-only accounts. |
| 24 | `src/auth/mod.rs:client_ip:cf-connecting-ip-precedence` | needs-deployment | `systemctl is-active cloudflared`; `grep -n -A3 trusted_proxies /etc/rast/rast.toml`; `ss -ltnp 'sport = :8720'`; `grep -rni cf-connecting-ip /etc/nginx /etc/caddy 2>/dev/null`. Exposed when a trusted proxy forwards a client-supplied `CF-Connecting-IP`, or when port 8720 is reachable from a trusted-proxy range by anyone other than the proxy. |
| 31 | `src/studio/serve.rs:serve_static_from_dir:private-static-public-cache` | needs-deployment | Cloudflare dashboard → Caching → Cache Rules: any rule caching `/app/*` regardless of cookies. Signed out, run `curl -sI https://<rast host>/app/<private-slug>/<file>.js` twice and look for `cf-cache-status: HIT` on the second call. |
| 33 | `src/update.rs:run:unauthenticated-release-artifact` | needs-deployment | The updater trusts `SHA256SUMS` from the same GitHub release (`src/update.rs:87-151`), so the boundary is the repository. Check: `gh api repos/Enricko/rast/rulesets` (a tag ruleset covering `v*` that restricts create, update and delete); `gh api repos/Enricko/rast/collaborators --jq '.[]\|[.login,.role_name]'` (who can push tags or edit releases); Settings → General → Releases → release immutability; 2FA on every account with write access. Signed releases or attestations would make this hold without those settings. |
| 37 | `studio-runner:start:root-helper-peer-uid-confused-deputy` | needs-deployment; **checked 2026-12-02: no past non-admin exposure** (see [Server checks](#server-checks-2026-12-02)); non-admin path closed by `284dd8c` | `systemctl is-enabled rast-terminal.service`; `systemctl cat rast-terminal.service` (`User=` or peer drop-ins). Past exposure (decides rotation R1): `SELECT u.username FROM user_app_rules r JOIN users u ON u.id = r.user_id WHERE r.app_id = 'studio' AND r.rule = 'allow' AND u.role != 'admin';`, `SELECT g.name FROM group_app_rules r JOIN groups g ON g.id = r.group_id WHERE r.app_id = 'studio' AND r.rule = 'allow';`, `SELECT p.name, u.username FROM sandbox_projects p JOIN users u ON u.id = p.owner_id WHERE u.role != 'admin';`. |
| 39 | `web-window/postMessage/frame-document-identity` | needs-deployment | In the official web-app release bundles (rast-packages builds), look for code that navigates its own frame to a third-party HTTPS origin (`location.href`/`assign`/`replace`, `window.open(..., "_self")`). None means not exposed; any such app lets that origin's page talk to the bridge (`web-bridge.ts:218` posts with `"*"`). |
| 2 | `apphost/terminal-run-non-admin-root` | rejected (already controlled) | The caller is an official app server running as uid `rast`, and the helper accepts uid `rast` peers on its `0660 root:rast` socket (`src/terminal/helper.rs:1236-1238,1282-1285`), so the host API is not the boundary. Residual: RAST AI's own role check (outside this repo). |
| 32 | `src/terminal/helper.rs:serve:caller-asserted-session-owner` | rejected (already controlled) | Only uid `rast` or root can connect. The one lower-trust route to that uid was Studio, which is now admin-only (`284dd8c`). |
| 36 | `studio-runner:start:inherited-service-environment` | rejected (subsumed by #35) | The same-uid child could already read `/proc/<rast pid>/environ`, `secret.key` and `rast.db`. `env_clear` in `src/studio/runner.rs` remains worthwhile hygiene. |

## Owner decisions

- **B1 (#16):** go, built in `57fd15e`.
- **B2 (#17):** go, built in `ee1c921`.
- **B3 (#13):** go with conditions (failures only; the per-account 10/15 min limit stays; uniform answers that reveal no names), built in `5ba27c9`.
- **#30, #38:** go, built in `c34d764` and `14a73ec`.
- **B4 (#4):** "leave as is" was not accepted. The owner asked for a scoped window session (bound to app + account + grant, reaching only that window's endpoints, 12 h absolute, never a full browser session; one-time consent instead of 2FA per window). Choices, round 3: **sensitive apps excluded entirely** (Control Panel, Terminal, Sandbox Studio, Backup, App Center and Docker are refused at creation, with no per-window approval path), and **consent per calling app and window app** (consent for (RAST AI, X) opens no Y). Built in `1616a99`.

A note for B1/B2 (accepted by the owner): the desktop's API client treats every 401 as a lost session and shows the sign-in page (`frontend/src/core/api.ts:167`). The new step-up checks (B1, B2 and the B4 consent) answer 403 for that reason. The older "current password is incorrect" answers of password change, recovery codes and 2FA-off are still 401, so a typo there signs the desktop out. Making those 403 too is a **separate follow-up**, outside this branch.

## B4: scoped window sessions (as built)

`1616a99`, host API 8 (`src/auth/window.rs`, migration `0033_window_sessions.sql`).

- **Creation** (`POST /v1/users/{id}/window-sessions`, body `{"app": "<id>"}`):
  - no `app` → 400;
  - `app` outside File Station, Mail, Resource Monitor and Activity Logs → 403. Control Panel, Terminal, Sandbox Studio, Backup, App Center and Docker are refused here, whatever the database says;
  - the account may not open `app` now, or may not open the calling app → 403;
  - no consent row for (account, calling app, `app`) → 403 `consent_required`.

  The row records `window_app`, `window_caller` and `window_role`, and `expires_at` = creation + 12 h.
- **Consent** (`/api/auth/window-consents`, Control Panel → Profile → Apps that open windows as you):
  - It is given from the account's own session, with the current password (the rate-limited check of #12) and, when 2FA is on, a 6-digit or recovery code. A wrong or missing answer gets 403, and no consent is stored.
  - Withdrawing it revokes the window sessions it covered.
  - A window session itself cannot reach these routes.
- **Every request** (`require_auth`):
  - RAST checks that the consent still exists, the role is unchanged, the account may still open the app, and the calling app is still installed and open to the account. Otherwise the session is revoked and the answer is 401.
  - Then the route must be the app's own or one of the frame's reads; otherwise 403. Allowed routes:
    - File Station: `/api/files*`.
    - Mail: `/api/mail*` except `/api/mail/admin*`.
    - Resource Monitor: `GET /api/monitor*` and `GET /api/system/components`.
    - Activity Logs: `GET /api/logs*`.
    - All four: `GET /api/auth/me`, `/api/events`, `/api/appearance`, `/api/appearance/wallpapers*` and `/api/appfiles`.
  - CSRF and Origin run after the scope check, unchanged. The CSRF token from `/api/auth/me` therefore works only where the scope allows.
  - Studio `/app/<slug>` pages take no window session.
  - An older window session without a scope is refused, and the migration deletes those rows (2 on production on 2026-12-02).
- **Lifetime:** 12 h from creation. `validate` only stamps `last_seen_at` for window sessions and never moves `expires_at`.
- **Event stream:**
  - A window session receives only events whose `access::event_app` is its app.
  - `session.changed`, `user.changed` and `access.changed` make every stream check its session at once (window sessions also re-run the checks above), instead of at the next 20-second check.
- **Frontend:**
  - `/api/auth/me` gives `windowApp`, and lists the other apps as not allowed.
  - The solo page opens `windowApp` whatever `?window=` says.
  - Control Panel → Profile shows the consents (allow, withdraw) and refreshes live.

**Tests and mutation checks.** The seven `api_e2e` window tests and the unit tests cover every item the owner listed:
- the cookie for X cannot reach Y;
- 403 on `/api/users`, `/api/auth/password`, `/api/auth/2fa*`, `/api/auth/sessions*`, `/api/terminal*`, `/api/system/update`, `/api/packages*`;
- `/api/auth/me` works, and its CSRF token works only on allowed routes;
- the event stream carries only X's events of the account;
- 12 h absolute, with no extension;
- no consent means no session, and a wrong password or 2FA code means no consent;
- consent for (RAST AI, X) opens no Y, and opens nothing for another calling app;
- withdrawal, a role change, an access change or disabling the account ends the session at once (the stream within 5 s);
- an administrator with 2FA reaches no administration;
- sensitive apps are refused at creation even with a consent row;
- CSRF and Origin are still enforced.

These tests do not compile against the code before B4 (the host API took no body). In place of a revert, each control was disabled on its own, and the matching test failed every time:

| Mutation | Failing test(s) |
| --- | --- |
| scope check off | `a_window_session_reaches_only_its_own_app` (`GET /api/mail` 200), `an_administrators_window_reaches_no_administration` (`GET /api/users` 200) |
| consent check off | `window_sessions_open_only_with_consent_for_that_app` |
| sensitive-app refusal off | `window_sessions_open_only_with_consent_for_that_app` (Control Panel window minted), `an_administrators_window_reaches_no_administration` |
| event filter off | `a_window_event_stream_carries_its_own_app_only` |
| per-request recheck off | `window_sessions_end_when_consent_role_access_or_account_change` |
| immediate stream recheck off | `window_sessions_end_when_consent_role_access_or_account_change` (no `session.revoked` within 5 s) |
| window lifetime rule off | `window_sessions_last_twelve_hours_from_their_start` |
| consent password check off | `window_sessions_open_only_with_consent_for_that_app` |
| consent 2FA check off | `an_administrators_window_reaches_no_administration` |

**RAST AI.**
- The ai-agent change is two lines: it sends `{"app": app.id}`, and RAST's `consent_required` message tells the person where to allow it. The patch is prepared, not applied: `ai-agent-window-scope.patch` (session scratchpad).
- An older RAST ignores the body.
- It reaches production only through an ai-agent release, which needs the owner's approval.
- Until then, and until each person consents, RAST AI opens no RAST-app windows. Web page app windows (Craft and the others) are unaffected.

## Six highs (fingerprint → commit → test)

All in the full gate run listed above (pass):

- `frontend/src/apps/mail/compose.ts:editor-innerHTML:draft-html-from-shared-address` → `215a11c`, `f401b6e`, `ab126d1` → `api_e2e::shared_mailbox_drafts_stay_with_their_author`, `api_e2e::mail_drafts_keep_only_inert_html`, `api_e2e::mail_attachments_are_sent_as_plain_bytes`, `mail::safe_html::tests::{editor_formatting_stays,active_content_is_refused}`, `frontend/tests/browser/mail-sanitize.browser.ts`: pass
- `src/packages/shell.rs:root-login-shell-path:unfiltered-packages-bin` → `7a7d75d` → `packages::install::tests::imported_commands_never_shadow_the_system_or_reach_root`: pass
- `studio-runner-spawn-inherits-service-uid-data-dir-secrets` → `284dd8c` → `api_e2e::studio_is_for_administrators_whatever_a_rule_says`: pass
- `packages/sandbox.rs:run-output-reopen-follows-check-symlink` → `3c06224` → `packages::sandbox::tests::{a_check_cannot_swap_its_output_for_a_link,a_check_cannot_hold_the_job_with_a_fifo}`: pass
- `apphost/window-session-unbound-user` → `9260810`, `dc1ca2c`, `1616a99` → the seven `api_e2e` window tests and `auth::window::tests::*`, `auth::session::tests::window_sessions_never_outlive_their_hours`: pass
- `src/mail/smtpd.rs:serve:data-buffer-aggregate-exhaustion` → `e681e81`, `a47a15d` → `api_e2e::smtp_messages_arriving_at_once_are_bounded`, `api_e2e::mail_is_not_stored_when_the_disk_is_short_of_room`: pass

## Migration test on a copy of the production database

2026-12-02, on a copy taken with `VACUUM INTO` from a read-only connection to `/var/lib/rast/rast.db`. Everything ran with temporary configs and data directories in the session scratchpad; nothing touched `/var/lib/rast` or `/etc/rast`.

| Step | Result |
| --- | --- |
| Copy | schema 31/31, integrity ok; 5 users, 10 sessions (2 of them window sessions), 6306 audit rows |
| Backup with the installed binary (`RAST 0.11.0 (edfc7a907dee)`), `--scope db` | `rast-20261202-074702-db.tar.gz` = `db/rast.db` + `manifest.json` |
| Branch binary opens the copy | schema 33/33, integrity ok; `login_lockouts`, `window_consents` and the three `window_*` columns present; the 2 window sessions are deleted; the other 8 sessions and all 5 users are byte-for-byte unchanged; audit, settings and groups counts unchanged |
| Installed binary on the migrated copy | refuses: "migration 32 was previously applied but is missing" |
| Rollback: the installed binary restores the backup over the migrated copy | schema 31/31, integrity ok, counts as before, and the installed binary runs on it |
| Forward: the branch binary restores the same backup, then opens it | 31/31 restored, then 33/33, integrity ok |

**Rollback after the deploy therefore needs the database too.** `deploy-build.sh` puts the previous binary back on a failed health check but not the database, and that binary refuses schema 33. The full rollback is:
1. stop rast;
2. `rast restore --from <the pre-deploy backup> --yes` with the previous binary;
3. put that binary back;
4. start rast.

This loses only what changed after the deploy (lockout rows, consents and new sessions).

## Owner actions after deploying this branch

1. `sudo rast packages path sync`. This rewrites `/etc/profile.d/rast-packages.sh` so non-root shells get `packages/imported-bin` after the system directories. RAST moves existing imported shims on start; root shells never see them.
2. The Terminal sandbox image rebuilds once on its next use (`src/sandbox/Dockerfile` adds `RAST_PACKAGES_IMPORTED_BIN` to `PATH`).
3. Studio is for active administrators only. A non-admin's projects are stopped and shown as "Owner Not Administrator"; an administrator can recreate them if they are still wanted.
4. Mail fetch accounts set to "the address each message was sent to": confirm the provider adds `Delivered-To` or `X-Original-To`. Otherwise give the account a fixed address.
5. SMTP receiving: messages with more than 8 DKIM signatures are refused, sender checks that run past 30 s defer the message, and at most 4 messages are in DATA at once. After deploying, Control Panel → Mail shows the last message each way brought in, with its outcome.
6. App window sessions (B4) are scoped. RAST AI's RAST-app windows open again after the ai-agent patch is released and each person allows it in Control Panel → Profile → Apps that open windows as you (password, plus a 2FA code when 2FA is on). The 2 window sessions open on production end with the upgrade.
7. Schema 31 → 33 (`login_lockouts`, then window scopes and `window_consents`): back up `rast.db`, `secret.key` and `/etc/rast` before deploying. Existing account-wide lockouts end with the upgrade. A rollback needs that backup restored as well as the previous binary (see the migration test).
8. Enabling 2FA now asks for the password, and new recovery codes ask for a 2FA code (Control Panel → Profile, and the policy-required enrolment dialog). Scripts that call those two endpoints need the new fields.
9. Lockout is per address: Control Panel → Security describes it, and someone locked out at one address still signs in from another.

## Server checks (2026-12-02)

Read-only, approved by the owner; the database was opened with `sqlite3 -readonly 'file:/var/lib/rast/rast.db?mode=ro'`.

| Check | Result |
| --- | --- |
| `ls -la /var/lib/rast/packages/bin` | 16 links, all into `../runtimes/{rust,nodejs,go,php,python}/current/bin/` (cargo, cargo-clippy, cargo-fmt, clippy-driver, corepack, go, gofmt, node, npm, npx, php, pip3, python3, python3.14, rustc, rustfmt): official runtimes only, nothing named like a system command |
| `cat /etc/profile.d/rast-packages.sh` | the pre-`7a7d75d` script: prepends `/var/lib/rast/packages/bin` to every login shell's `PATH`, root's included (owner action 1 rewrites it) |
| `systemctl is-enabled` / `is-active rast-terminal.service` | enabled, active; `RAST_TERMINAL_PEER_USER=rast`; `/run/rast-terminal/helper.sock` is `root:rast 0660` |
| `systemctl show rast.service -p MemoryMax -p MemoryHigh` | `MemoryMax=1073741824` (1 GiB), `MemoryHigh=536870912` (512 MiB) |
| #37: non-admin `studio` allow rules (users / groups) | none / none |
| #37: Studio projects of non-admins | none (there are no Studio projects at all) |
| R1: third-party packages (`source = 'github'`) | none |
| C1: shares sharing one folder | none |
| Accounts | 2 active administrators, 3 active users |

These queries show the current state; a rule granted and later removed would not show. `SELECT created_at, username, action, object_id, detail FROM audit_logs WHERE action LIKE 'studio.%' OR object_id = 'studio' OR detail LIKE '%studio%' ORDER BY created_at;` covers the audit retention window if more certainty is wanted.

## Rotate if the checks say so

**Result of the 2026-12-02 checks: R1, R2 and C1 do not apply** (no non-admin Studio access or projects, no third-party packages, only official runtime links, no aliased shares). The conditions stay below for the record.

- **R1, master key and sessions:** if any non-admin ever held an effective `studio` grant or owned a Studio project (queries under #37), or any account other than an administrator installed a third-party (`source = 'github'`) package with checks (`SELECT id, source_repo FROM packages WHERE source = 'github';`), treat uid `rast`'s files as read.
  - Rotate `secret.key` following `docs/OPERATIONS.md` → Secrets and key rotation. This also ends every session.
  - Re-enter app secrets.
  - Rotate the credentials in `/etc/rast/rast.env`, the SMTP relay password, OAuth client secrets and provider API keys.
- **R2, root shells:** if third-party packages were installed before `7a7d75d`, list `ls -l /var/lib/rast/packages/bin` (before deploying). Any imported shim named like a system command (`ls`, `sudo`, `systemctl`, …) may have run as root in a login shell. In that case, assess the host for compromise.
- **C1, aliased shares:** `SELECT container_path, COUNT(*) FROM shares GROUP BY container_path HAVING COUNT(*) > 1;` Every row is a set of shares that read and write the same folder; give each its own folder.

## Re-audit after the fixes

- Mail compose: the allowlist parity between `sanitize.ts` and `safe_html.rs` (mXSS corpus), the draft scoping, and attachment headers.
- SMTP listener under load: the DATA slots, the disk reserve, and the DKIM cap and deferral.
- The package shim split: the profile script for root, sudo, non-root users and services; the sandbox image `PATH`; `separate_imported_shims` on upgrade.
- Window sessions: the proxy/`trusted_proxies` interplay with `from_this_server`.
- Studio: the admin-only enforcement across every route and the owner checks; then #30/#38 and `env_clear` (#36).
- The host API file readers: parent-directory swaps (all of `safe_path`'s callers).
- B1–B3 as built (the step-up answers and the per-address lockout, including the in-memory per-account limiter across restarts).
- B4 as built: the per-app route allowlist (each new route under an allowed prefix joins the window's reach), the consent step-up, the event filter and the immediate recheck.
- The needs-deployment leads still unchecked: #8, #15 (proxy side), #23, #24, #31, #33, #39.
