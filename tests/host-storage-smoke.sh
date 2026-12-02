#!/usr/bin/env bash
# Live smoke test for the host-storage feature (Tahap 0-2).
# Run from the repo root after `cargo build` and `npm run build` in frontend/.
set -u
BASE="http://127.0.0.1:8877"
WORK="/home/hatch/tmp/rast-smoke"
BIN="$PWD/target/debug/rast"
PASS=0; FAIL=0
declare -a FAILURES=()

pass() { PASS=$((PASS+1)); printf '  PASS %s\n' "$*"; }
fail() { FAIL=$((FAIL+1)); FAILURES+=("$*"); printf '  FAIL %s\n' "$*"; }

# usage: check <label> <expected-status> <actual-status> [needle] [body-file]
check() {
  local label="$1" want="$2" got="$3" needle="${4:-}" body="${5:-}"
  if [ "$got" != "$want" ]; then fail "$label (want $want, got $got)"; return; fi
  if [ -n "$needle" ] && [ -n "$body" ] && ! grep -qF "$needle" "$body"; then
    fail "$label (status ok, missing '$needle')"; return
  fi
  pass "$label"
}

rm -rf "$WORK"; mkdir -p "$WORK/data" "$WORK/storage" "$WORK/hostdata/sub"
printf 'hello-host\n' > "$WORK/hostdata/hello.txt"
printf 'nested\n' > "$WORK/hostdata/sub/nested.txt"
ln -s /etc "$WORK/hostdata/escape"
ln -s /etc/passwd "$WORK/hostdata/passwd-link"

export RAST_DATA_DIR="$WORK/data" RAST_STORAGE_DIR="$WORK/storage"
export RAST_BIND="127.0.0.1:8877" RAST_PUBLIC_URL="http://127.0.0.1:8877"
export RAST_SETUP_TOKEN_REQUIRED=false

"$BIN" serve > "$WORK/server.log" 2>&1 &
SRVPID=$!
trap 'kill $SRVPID 2>/dev/null; wait $SRVPID 2>/dev/null' EXIT

for _ in $(seq 1 30); do
  curl -fsS "$BASE/healthz" >/dev/null 2>&1 && break
  sleep 1
done
curl -fsS "$BASE/healthz" >/dev/null || { fail "server did not start"; tail -20 "$WORK/server.log"; exit 1; }
pass "server started"

# Admin via CLI, then login for session + CSRF.
printf '%s' 'Smoke-Admin-123!' | "$BIN" user create-admin admin --password-stdin >/dev/null 2>&1
ADMIN_JAR="$WORK/admin.jar"; rm -f "$ADMIN_JAR"
curl -sS -c "$ADMIN_JAR" -X POST "$BASE/api/auth/login" \
  -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"Smoke-Admin-123!"}' > "$WORK/login.json"
CSRF=$(python3 -c "import json;print(json.load(open('$WORK/login.json')).get('csrfToken',''))")
[ -n "$CSRF" ] && pass "admin login (csrf issued)" || fail "admin login (no csrf)"

api() { # api <jar> <method> <path> [json] [csrf] -> status, body in $WORK/body
  local jar="$1" method="$2" path="$3" body="${4:-}" csrf="${5:-}"
  local args=(-sS -o "$WORK/body" -w "%{http_code}" -b "$jar" -c "$jar")
  [ -n "$body" ] && args+=(-H 'Content-Type: application/json' -d "$body")
  [ -n "$csrf" ] && args+=(-H "X-CSRF-Token: $csrf")
  curl "${args[@]}" -X "$method" "$BASE$path"
}

# --- Tahap 0: inventory + mounts -------------------------------------------
S=$(api "$ADMIN_JAR" GET /api/admin/storage/inventory)
check "GET inventory" 200 "$S" '"devices"' "$WORK/body"
python3 -c "import json;d=json.load(open('$WORK/body'));print('  mounts:',len(d['mounts']),'devices:',len(d['devices']),'rast:',d['rast']['storage_dir'])" || fail "inventory json"
S=$(api "$ADMIN_JAR" GET /api/admin/storage/mounts)
check "GET mounts" 200 "$S" '"observed"' "$WORK/body"

# --- Tahap 1: roots + entries ----------------------------------------------
S=$(api "$ADMIN_JAR" GET /api/admin/files/roots)
check "GET roots" 200 "$S" '"host"' "$WORK/body"
S=$(api "$ADMIN_JAR" GET "/api/admin/files/entries?rootId=host&path=%2Fhome%2Fhatch%2Ftmp%2Frast-smoke%2Fhostdata")
check "GET entries hostdata" 200 "$S" 'hello.txt' "$WORK/body"
S=$(api "$ADMIN_JAR" GET "/api/admin/files/entries?rootId=host&path=%2F..%2Fetc")
check "traversal rejected" 400 "$S"
S=$(api "$ADMIN_JAR" GET "/api/admin/files/entries?rootId=host&path=%2Fhome%2Fhatch%2Ftmp%2Frast-smoke%2Fhostdata%2Fescape")
check "symlink dir rejected" 400 "$S"
S=$(api "$ADMIN_JAR" GET "/api/admin/files/download?rootId=host&path=%2Fhome%2Fhatch%2Ftmp%2Frast-smoke%2Fhostdata%2Fhello.txt" "")
# download returns the file, not JSON
if [ "$S" = "200" ] && grep -q "hello-host" "$WORK/body"; then pass "download host file"; else fail "download host file (got $S)"; fi
S=$(api "$ADMIN_JAR" GET "/api/admin/files/download?rootId=host&path=%2Fhome%2Fhatch%2Ftmp%2Frast-smoke%2Fhostdata%2Fpasswd-link")
check "symlink download rejected" 400 "$S"

# --- Root registration guards ----------------------------------------------
S=$(api "$ADMIN_JAR" POST /api/admin/files/roots '{"label":"proc","path":"/proc","mode":"read-only"}' "$CSRF")
check "register /proc rejected" 400 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/files/roots '{"label":"etc-rw","path":"/etc","mode":"read-write"}' "$CSRF")
check "register /etc read-write rejected" 400 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/files/roots "{\"label\":\"smoke data\",\"path\":\"$WORK/hostdata\",\"mode\":\"read-write\"}" "$CSRF")
check "register hostdata read-write" 200 "$S" '"ok":true' "$WORK/body"
ROOT_ID=$(python3 -c "import json;print(json.load(open('$WORK/body'))['id'])")
S=$(api "$ADMIN_JAR" POST /api/admin/files/roots "{\"label\":\"dup\",\"path\":\"$WORK/hostdata\",\"mode\":\"read-only\"}" "$CSRF")
check "duplicate root rejected" 409 "$S"

# --- Tahap 2: writes on the approved root ----------------------------------
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"mkdir\",\"rootId\":\"$ROOT_ID\",\"path\":\"/\",\"name\":\"newdir\"}" "$CSRF")
check "mkdir on rw root" 200 "$S"
[ -d "$WORK/hostdata/newdir" ] && pass "mkdir landed on disk" || fail "mkdir landed on disk"
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"delete\",\"rootId\":\"$ROOT_ID\",\"path\":\"/newdir\"}" "$CSRF")
check "delete without confirm rejected" 400 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"delete\",\"rootId\":\"$ROOT_ID\",\"path\":\"/newdir\",\"confirm\":true}" "$CSRF")
check "delete with confirm" 200 "$S"
[ ! -e "$WORK/hostdata/newdir" ] && pass "delete landed on disk" || fail "delete landed on disk"

# Upload via raw body.
curl -sS -o "$WORK/body" -w "%{http_code}" -b "$ADMIN_JAR" -c "$ADMIN_JAR" \
  -H "X-CSRF-Token: $CSRF" -X POST \
  "$BASE/api/admin/files/upload?rootId=$ROOT_ID&path=%2F&name=uploaded.txt" \
  --data-binary "uploaded-body" > "$WORK/status"
S=$(cat "$WORK/status")
check "upload to rw root" 200 "$S" '"ok":true' "$WORK/body"
[ "$(cat "$WORK/hostdata/uploaded.txt")" = "uploaded-body" ] && pass "upload landed on disk" || fail "upload landed on disk"
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"rename\",\"rootId\":\"$ROOT_ID\",\"path\":\"/uploaded.txt\",\"name\":\"renamed.txt\"}" "$CSRF")
check "rename on rw root" 200 "$S"
[ -f "$WORK/hostdata/renamed.txt" ] && pass "rename landed on disk" || fail "rename landed on disk"

# Writes on a read-only root must fail.
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions '{"action":"mkdir","rootId":"host","path":"/tmp","name":"nope"}' "$CSRF")
check "mkdir on read-only root rejected" 403 "$S"

# --- Non-admin isolation ----------------------------------------------------
S=$(api "$ADMIN_JAR" POST /api/users '{"username":"alice","password":"Alice-Password-123!","role":"user"}' "$CSRF")
if [ "$S" = "200" ] || [ "$S" = "201" ]; then pass "create user alice"; else fail "create user alice (got $S)"; fi
ALICE_JAR="$WORK/alice.jar"; rm -f "$ALICE_JAR"
curl -sS -c "$ALICE_JAR" -X POST "$BASE/api/auth/login" \
  -H 'Content-Type: application/json' \
  -d '{"username":"alice","password":"Alice-Password-123!"}' > "$WORK/alice-login.json"
ALICE_CSRF=$(python3 -c "import json;print(json.load(open('$WORK/alice-login.json')).get('csrfToken',''))")
S=$(api "$ALICE_JAR" GET /api/admin/storage/inventory)
check "non-admin inventory rejected" 403 "$S"
S=$(api "$ALICE_JAR" GET /api/admin/files/roots)
check "non-admin roots rejected" 403 "$S"

# --- Degraded root fails closed --------------------------------------------
rm -rf "$WORK/hostdata"
S=$(api "$ADMIN_JAR" GET /api/admin/files/roots)
check "root degraded after its dir is gone" 200 "$S" '"degraded"' "$WORK/body"
S=$(api "$ADMIN_JAR" GET "/api/admin/files/entries?rootId=$ROOT_ID&path=%2F")
check "degraded root refuses entries" 503 "$S"
S=$(api "$ADMIN_JAR" DELETE "/api/admin/files/roots/$ROOT_ID" "" "$CSRF")
check "unregister root" 200 "$S" '"ok":true' "$WORK/body"

# --- Frontend serves the new apps -------------------------------------------
curl -sS "$BASE/" -o "$WORK/index.html"
JS=$(grep -o 'src="[^"]*\.js"' "$WORK/index.html" | head -1 | sed 's/src="//;s/"$//')
curl -sS "$BASE$JS" -o "$WORK/app.js"
grep -q "Host Files" "$WORK/app.js" && pass "frontend bundle contains Host Files" || fail "frontend bundle contains Host Files"
grep -q "Storage Manager" "$WORK/app.js" && pass "frontend bundle contains Storage Manager" || fail "frontend bundle contains Storage Manager"

echo "----"
echo "PASS=$PASS FAIL=$FAIL"
[ ${#FAILURES[@]} -gt 0 ] && printf 'failures:\n%s\n' "${FAILURES[@]}"
exit $((FAIL > 0 ? 1 : 0))
