#!/usr/bin/env bash
# Live smoke test for the host-storage feature (Tahap 0-3).
# Run from the repo root after `cargo build` and `npm run build` in frontend/.
set -u

# Run mounts in a private namespace when possible, so a test mount never
# leaks into the host's mount table (and vanishes when the script exits).
if [ -z "${RAST_SMOKE_NS:-}" ] && [ "$(id -u)" = 0 ] && unshare -m true 2>/dev/null; then
  exec env RAST_SMOKE_NS=1 unshare --mount --propagation private bash "$0" "$@"
fi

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
# The helper runs as root in this test, so the peer account is root too.
export RAST_STORAGE_HELPER_SOCKET="$WORK/helper.sock" RAST_STORAGE_HELPER_PEER_USER=root

SRVPID=""; HELPERPID=""; LOOPDEV=""; LOOP2DEV=""; TEST_MOUNT=""
cleanup() {
  [ -n "$HELPERPID" ] && kill "$HELPERPID" 2>/dev/null
  [ -n "$SRVPID" ] && kill "$SRVPID" 2>/dev/null
  wait "$SRVPID" 2>/dev/null
  if [ -n "$TEST_MOUNT" ] && grep -q " $TEST_MOUNT " /proc/self/mountinfo 2>/dev/null; then
    umount "$TEST_MOUNT" 2>/dev/null
  fi
  [ -n "$TEST_MOUNT" ] && rmdir "$TEST_MOUNT" 2>/dev/null
  [ -n "$LOOPDEV" ] && losetup -d "$LOOPDEV" 2>/dev/null
  [ -n "$LOOP2DEV" ] && losetup -d "$LOOP2DEV" 2>/dev/null
}
trap cleanup EXIT

"$BIN" serve > "$WORK/server.log" 2>&1 &
SRVPID=$!

# Storage helper (Tahap 3): the privileged sidecar the server calls for
# mount/unmount. Started here directly; on a real host it is a service
# (`sudo rast storage enable`).
"$BIN" storage helper > "$WORK/helper.log" 2>&1 &
HELPERPID=$!

for _ in $(seq 1 30); do
  curl -fsS "$BASE/healthz" >/dev/null 2>&1 && break
  sleep 1
done
curl -fsS "$BASE/healthz" >/dev/null || { fail "server did not start"; tail -20 "$WORK/server.log"; exit 1; }
pass "server started"
for _ in $(seq 1 50); do
  "$BIN" storage status >/dev/null 2>&1 && break
  sleep 0.2
done
"$BIN" storage status >/dev/null 2>&1 && pass "storage helper started" || { fail "storage helper did not start"; tail -20 "$WORK/helper.log"; exit 1; }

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

# wait_op <id> [timeout-secs] -> final state in $WORK/opstate
wait_op() {
  local id="$1" timeout="${2:-30}"
  for _ in $(seq 1 "$timeout"); do
    api "$ADMIN_JAR" GET "/api/admin/storage/operations/$id" >/dev/null
    local state
    state=$(python3 -c "import json;print(json.load(open('$WORK/body')).get('state',''))" 2>/dev/null)
    if [ "$state" = "succeeded" ] || [ "$state" = "failed" ] || [ "$state" = "cancelled" ]; then
      printf '%s' "$state" > "$WORK/opstate"
      return 0
    fi
    sleep 1
  done
  printf 'timeout' > "$WORK/opstate"
  return 1
}

# --- Tahap 0: inventory + mounts -------------------------------------------
S=$(api "$ADMIN_JAR" GET /api/admin/storage/inventory)
check "GET inventory" 200 "$S" '"devices"' "$WORK/body"
python3 -c "import json;d=json.load(open('$WORK/body'));print('  mounts:',len(d['mounts']),'devices:',len(d['devices']),'rast:',d['rast']['storageDir'])" || fail "inventory json"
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

# --- Host trash (proposal §7) ----------------------------------------------
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"trash\",\"rootId\":\"$ROOT_ID\",\"path\":\"/renamed.txt\",\"confirm\":true}" "$CSRF")
check "trash file" 200 "$S" '"trashId"' "$WORK/body"
[ ! -e "$WORK/hostdata/renamed.txt" ] && pass "trash removed file from place" || fail "trash removed file from place"
TRASH_ID=$(python3 -c "import json;print(json.load(open('$WORK/body'))['trashId'])")
S=$(api "$ADMIN_JAR" GET "/api/admin/files/entries?rootId=$ROOT_ID&path=%2F")
check "list root after trash" 200 "$S"
grep -q "rast-trash" "$WORK/body" && fail "trash dir hidden from listing (leaked)" || pass "trash dir hidden from listing"
S=$(api "$ADMIN_JAR" GET "/api/admin/files/trash?rootId=$ROOT_ID")
check "list trash" 200 "$S" '"renamed.txt"' "$WORK/body"
S=$(api "$ADMIN_JAR" POST "/api/admin/files/trash/$TRASH_ID/restore" '{}' "$CSRF")
check "restore trashed file" 200 "$S" '"/renamed.txt"' "$WORK/body"
[ -f "$WORK/hostdata/renamed.txt" ] && pass "restore landed on disk" || fail "restore landed on disk"
# Restore conflict: trash again, plant a new file at the original path.
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"trash\",\"rootId\":\"$ROOT_ID\",\"path\":\"/renamed.txt\",\"confirm\":true}" "$CSRF")
TRASH_ID=$(python3 -c "import json;print(json.load(open('$WORK/body'))['trashId'])")
printf 'blocker\n' > "$WORK/hostdata/renamed.txt"
S=$(api "$ADMIN_JAR" POST "/api/admin/files/trash/$TRASH_ID/restore" '{}' "$CSRF")
check "restore conflict rejected" 409 "$S"
rm "$WORK/hostdata/renamed.txt"
S=$(api "$ADMIN_JAR" POST "/api/admin/files/trash/$TRASH_ID/delete" '{"confirm":true}' "$CSRF")
check "permanent delete of trash item" 200 "$S"
S=$(api "$ADMIN_JAR" GET "/api/admin/files/trash?rootId=$ROOT_ID")
check "trash empty after delete" 200 "$S"
python3 -c "import json;assert json.load(open('$WORK/body'))==[]" && pass "trash list is empty" || fail "trash list is empty"
# Empty trash with two items (a file and a directory).
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"trash\",\"rootId\":\"$ROOT_ID\",\"path\":\"/hello.txt\",\"confirm\":true}" "$CSRF")
check "trash hello.txt" 200 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"trash\",\"rootId\":\"$ROOT_ID\",\"path\":\"/sub\",\"confirm\":true}" "$CSRF")
check "trash sub dir" 200 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/files/trash/empty "{\"rootId\":\"$ROOT_ID\",\"confirm\":true}" "$CSRF")
check "empty trash" 200 "$S" '"purged":2' "$WORK/body"
[ ! -e "$WORK/hostdata/.rast-trash" ] && pass "trash dir removed after empty" || fail "trash dir removed after empty"
# Trash internals are not ordinary paths.
S=$(api "$ADMIN_JAR" GET "/api/admin/files/entries?rootId=$ROOT_ID&path=%2F.rast-trash")
check "trash dir not browsable" 400 "$S"

# --- Host extract (proposal §7) --------------------------------------------
python3 - <<EOF
import zipfile, tarfile, io
work = "$WORK"
with zipfile.ZipFile(f"{work}/hostdata/good.zip", "w") as z:
    z.writestr("sub/hello.txt", "hello-extract\n")
    z.writestr("top.txt", "top-extract\n")
with zipfile.ZipFile(f"{work}/hostdata/evil.zip", "w") as z:
    z.writestr("../evil.txt", "evil\n")
with tarfile.open(f"{work}/hostdata/link.tar.gz", "w:gz") as t:
    info = tarfile.TarInfo("link")
    info.type = tarfile.SYMTYPE
    info.linkname = "/etc/passwd"
    t.addfile(info)
with tarfile.open(f"{work}/hostdata/plain.tar", "w") as t:
    data = b"plain-tar\n"
    info = tarfile.TarInfo("plain.txt")
    info.size = len(data)
    t.addfile(info, io.BytesIO(data))
EOF
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"extract\",\"rootId\":\"$ROOT_ID\",\"path\":\"/good.zip\"}" "$CSRF")
check "extract good.zip" 200 "$S" '"/good"' "$WORK/body"
[ "$(cat "$WORK/hostdata/good/sub/hello.txt")" = "hello-extract" ] && pass "extract landed on disk" || fail "extract landed on disk"
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"extract\",\"rootId\":\"$ROOT_ID\",\"path\":\"/good.zip\"}" "$CSRF")
check "extract dest-exists rejected" 409 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"extract\",\"rootId\":\"$ROOT_ID\",\"path\":\"/evil.zip\"}" "$CSRF")
check "zip-slip extract rejected" 400 "$S"
[ ! -e "$WORK/evil.txt" ] && pass "zip-slip wrote nothing outside" || fail "zip-slip wrote nothing outside"
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"extract\",\"rootId\":\"$ROOT_ID\",\"path\":\"/link.tar.gz\"}" "$CSRF")
check "symlink tar.gz extract rejected" 400 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"extract\",\"rootId\":\"$ROOT_ID\",\"path\":\"/plain.tar\"}" "$CSRF")
check "extract plain.tar" 200 "$S" '"/plain"' "$WORK/body"
[ "$(cat "$WORK/hostdata/plain/plain.txt")" = "plain-tar" ] && pass "plain tar landed on disk" || fail "plain tar landed on disk"
S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"extract\",\"rootId\":\"$ROOT_ID\",\"path\":\"/good/top.txt\"}" "$CSRF")
check "extract non-archive rejected" 400 "$S"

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
S=$(api "$ALICE_JAR" POST /api/admin/files/actions "{\"action\":\"extract\",\"rootId\":\"$ROOT_ID\",\"path\":\"/good.zip\"}" "$ALICE_CSRF")
check "non-admin extract rejected" 403 "$S"

# --- Share subfolder binding (proposal §7) ----------------------------------
# Bind a share to the hostdata root's `good` subfolder, then check the user
# file API serves the host subfolder instead of the container.
S=$(api "$ADMIN_JAR" POST /api/shares '{"name":"smoke-host","description":"host-bound share"}' "$CSRF")
check "create share smoke-host" 200 "$S" '"smoke-host"' "$WORK/body"
SHARE_ID=$(python3 -c "import json;print(json.load(open('$WORK/body'))['id'])")
S=$(api "$ADMIN_JAR" POST /api/admin/files/share-locations "{\"shareId\":\"$SHARE_ID\",\"rootId\":\"$ROOT_ID\",\"relativePath\":\"good\"}" "$CSRF")
check "bind share to host subfolder" 200 "$S" '"good"' "$WORK/body"
S=$(api "$ADMIN_JAR" GET /api/admin/files/share-locations)
check "list share locations" 200 "$S" '"smoke-host"' "$WORK/body"
# Admin bypasses the ACL, so the share lists the host subfolder's files.
# (`good` holds `top.txt` plus `sub/`; `hello.txt` lives one level down,
# in `good/sub/`.)
S=$(api "$ADMIN_JAR" GET "/api/files?path=%2Fshared%2Fsmoke-host")
check "bound share lists host subfolder (admin)" 200 "$S" 'top.txt' "$WORK/body"
# Non-members still get 404: the binding leaks nothing about the host path.
S=$(api "$ALICE_JAR" GET "/api/files?path=%2Fshared%2Fsmoke-host")
check "non-member bound share hidden" 404 "$S"
# Rebind to a deeper subfolder: the served content changes with it.
# (`hostdata/sub` is gone by now — the trash section emptied it — so
# rebind into `good/sub` instead.)
S=$(api "$ADMIN_JAR" POST /api/admin/files/share-locations "{\"shareId\":\"$SHARE_ID\",\"rootId\":\"$ROOT_ID\",\"relativePath\":\"good/sub\"}" "$CSRF")
check "rebind share to another subfolder" 200 "$S" '"good/sub"' "$WORK/body"
S=$(api "$ADMIN_JAR" GET "/api/files?path=%2Fshared%2Fsmoke-host")
check "rebound share lists new subfolder (admin)" 200 "$S" 'hello.txt' "$WORK/body"
# Traversal, unknown roots and unknown shares are refused at bind time.
S=$(api "$ADMIN_JAR" POST /api/admin/files/share-locations "{\"shareId\":\"$SHARE_ID\",\"rootId\":\"$ROOT_ID\",\"relativePath\":\"../etc\"}" "$CSRF")
check "bind traversal rejected" 400 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/files/share-locations "{\"shareId\":\"$SHARE_ID\",\"rootId\":\"nope\",\"relativePath\":\"good\"}" "$CSRF")
check "bind unknown root rejected" 404 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/files/share-locations "{\"shareId\":\"nope\",\"rootId\":\"$ROOT_ID\",\"relativePath\":\"good\"}" "$CSRF")
check "bind unknown share rejected" 404 "$S"
# Unbind: the share serves its (empty) container again, no host files leak.
S=$(api "$ADMIN_JAR" DELETE "/api/admin/files/share-locations/$SHARE_ID" "" "$CSRF")
check "unbind share" 200 "$S" '"ok":true' "$WORK/body"
S=$(api "$ADMIN_JAR" GET "/api/files?path=%2Fshared%2Fsmoke-host")
check "unbound share serves container" 200 "$S"
python3 -c "import json;d=json.load(open('$WORK/body'));assert 'top.txt' not in json.dumps(d), 'container leaked host files'" && pass "unbound share shows no host files" || fail "unbound share shows no host files"
# Rebind so the degraded-root section below can prove unregistering the root
# drops its binding (FK cascade).
S=$(api "$ADMIN_JAR" POST /api/admin/files/share-locations "{\"shareId\":\"$SHARE_ID\",\"rootId\":\"$ROOT_ID\",\"relativePath\":\"good\"}" "$CSRF")
check "rebind share before root unregister" 200 "$S"

# --- Degraded root fails closed --------------------------------------------
rm -rf "$WORK/hostdata"
S=$(api "$ADMIN_JAR" GET /api/admin/files/roots)
check "root degraded after its dir is gone" 200 "$S" '"degraded"' "$WORK/body"
S=$(api "$ADMIN_JAR" GET "/api/admin/files/entries?rootId=$ROOT_ID&path=%2F")
check "degraded root refuses entries" 503 "$S"
S=$(api "$ADMIN_JAR" DELETE "/api/admin/files/roots/$ROOT_ID" "" "$CSRF")
check "unregister root" 200 "$S" '"ok":true' "$WORK/body"
# Unregistering the root drops the share binding with it (FK cascade).
S=$(api "$ADMIN_JAR" GET /api/admin/files/share-locations)
check "bindings gone after root unregister" 200 "$S"
python3 -c "import json;assert json.load(open('$WORK/body'))==[]" && pass "share locations list is empty" || fail "share locations list is empty"

# --- Tahap 3: mount/unmount jobs -------------------------------------------
S=$(api "$ADMIN_JAR" GET /api/admin/storage/mounts)
check "GET mounts helper available" 200 "$S" '"available":true' "$WORK/body"
"$BIN" storage status > "$WORK/status-out" 2>&1
if grep -q "storage helper: on" "$WORK/status-out"; then pass "storage status CLI"; else fail "storage status CLI"; fi

# Mountpoint outside the policy is rejected before any job exists.
S=$(api "$ADMIN_JAR" POST /api/admin/storage/mounts '{"filesystemUuid":"a1b2c3d4-e5f6-4789-abcd-ef0123456789","mountPoint":"/tmp/escape","readOnly":true,"options":[]}' "$CSRF")
check "mount outside /mnt rejected" 400 "$S"

# Unknown UUID: accepted as a job, then fails in preflight.
S=$(api "$ADMIN_JAR" POST /api/admin/storage/mounts '{"filesystemUuid":"a1b2c3d4-e5f6-4789-abcd-ef0123456789","mountPoint":"/mnt/smoke-ghost","readOnly":true,"options":[]}' "$CSRF")
check "mount unknown UUID accepted as job" 202 "$S" '"state":"queued"' "$WORK/body"
OP_ID=$(python3 -c "import json;print(json.load(open('$WORK/body'))['operation']['id'])")
wait_op "$OP_ID" 15
check "mount unknown UUID failed" "failed" "$(cat "$WORK/opstate")"
S=$(api "$ADMIN_JAR" GET "/api/admin/storage/operations/$OP_ID")
check "operation reports identity conflict" 200 "$S" 'identity_conflict' "$WORK/body"

# Non-admin cannot mount.
S=$(api "$ALICE_JAR" POST /api/admin/storage/mounts '{"filesystemUuid":"a1b2c3d4-e5f6-4789-abcd-ef0123456789","mountPoint":"/mnt/smoke-no","readOnly":true,"options":[]}' "$ALICE_CSRF")
check "non-admin mount rejected" 403 "$S"

# --- Tahap 4: format / partition (negative cases, no spare disk) ------------
# The rootfs partition is the refusal target: system disk, mounted, never a
# Tahap 4 candidate. A non-system unmounted partition, if one exists, is
# used only up to the confirm/cancel machinery — never confirmed, so no
# disk is written here. The live format/partition cycle runs below, only
# with a loop device and sfdisk.
S=$(api "$ADMIN_JAR" GET /api/admin/storage/inventory)
python3 - "$WORK/body" "$WORK/t4" <<'PYEOF'
import json, sys
inv = json.load(open(sys.argv[1]))
out = sys.argv[2]
root = None
candidate = None
for dev in inv["devices"]:
    for part in dev["partitions"]:
        if part.get("mountPoint") == "/":
            root = (dev, part)
for dev in inv["devices"]:
    if root and dev["path"] == root[0]["path"]:
        continue
    for part in dev["partitions"]:
        if not part.get("mountPoint") and candidate is None:
            candidate = (dev, part)

def num(dev_path, part_path):
    rest = part_path[len(dev_path):]
    if dev_path[-1].isdigit():
        rest = rest[1:] if rest.startswith("p") else rest
    return int(rest)

def target(dev, part, path):
    json.dump({
        "devicePath": dev["path"],
        "partitionNumber": num(dev["path"], part["path"]),
        "sizeBytes": part["sizeBytes"],
        "partUuid": part.get("partUuid"),
        "filesystemUuid": part.get("uuid"),
        "deviceSerial": dev.get("serial"),
    }, open(path, "w"))

with open(out + ".env", "w") as f:
    f.write(f"ROOT_DEV={root[0]['path']}\n" if root else "ROOT_DEV=\n")
    f.write(f"CAND_PART={candidate[1]['path']}\n" if candidate else "CAND_PART=\n")
if root:
    dev, part = root
    target(dev, part, out + "-target-root.json")
    tgt = json.load(open(out + "-target-root.json"))
    json.dump({"operation": "format", "target": tgt,
               "filesystem": "ext4", "label": None}, open(out + "-format-root.json", "w"))
    json.dump({"operation": "partition-delete", "target": tgt},
              open(out + "-delete-root.json", "w"))
    json.dump({"operation": "partition-create", "devicePath": dev["path"],
               "deviceSizeBytes": dev["sizeBytes"], "deviceSerial": dev.get("serial"),
               "sizeBytes": 1048576}, open(out + "-create-system.json", "w"))
    json.dump({"operation": "format", "target": tgt,
               "filesystem": "ntfs", "label": None}, open(out + "-format-ntfs.json", "w"))
if candidate:
    dev, part = candidate
    target(dev, part, out + "-target-cand.json")
    json.dump({"operation": "format", "target": json.load(open(out + "-target-cand.json")),
               "filesystem": "ext4", "label": None}, open(out + "-format-cand.json", "w"))
PYEOF
set -a; . "$WORK/t4.env"; set +a
if [ -n "$ROOT_DEV" ]; then
  S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations "$(cat "$WORK/t4-format-root.json")" "$CSRF")
  check "format system partition refused" 400 "$S"
  S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations "$(cat "$WORK/t4-delete-root.json")" "$CSRF")
  check "delete system partition refused" 400 "$S"
  S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations "$(cat "$WORK/t4-create-system.json")" "$CSRF")
  check "partition system disk refused" 400 "$S"
  S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations "$(cat "$WORK/t4-format-ntfs.json")" "$CSRF")
  check "format unsupported filesystem refused" 400 "$S"
else
  echo "  SKIP Tahap 4 system-disk refusals (no rootfs partition in inventory)"
fi
S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations '{"operation":"format","target":{"devicePath":"/dev/sdb","partitionNumber":1,"sizeBytes":1073741824,"partUuid":null,"filesystemUuid":null,"deviceSerial":null},"filesystem":"ext4","label":null}' "$CSRF")
check "format unknown partition refused" 400 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations '{"operation":"nope"}' "$CSRF")
check "unknown destructive operation refused" 400 "$S"
S=$(api "$ALICE_JAR" POST /api/admin/storage/operations '{"operation":"format","target":{"devicePath":"/dev/sdb","partitionNumber":1,"sizeBytes":1073741824},"filesystem":"ext4"}' "$ALICE_CSRF")
check "non-admin destructive operation rejected" 403 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations/does-not-exist/confirm '{"confirmation":"x","password":"Smoke-Admin-123!"}' "$CSRF")
check "confirm unknown operation rejected" 404 "$S"
if [ -n "$CAND_PART" ]; then
  S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations "$(cat "$WORK/t4-format-cand.json")" "$CSRF")
  check "format unmounted partition created awaiting confirmation" 201 "$S" '"state":"awaiting_confirmation"' "$WORK/body"
  CAND_OP=$(python3 -c "import json;d=json.load(open('$WORK/body'));print(d['operation']['id'])")
  CAND_TOKEN=$(python3 -c "import json;print(json.load(open('$WORK/body')).get('confirmation',''))")
  [ -n "$CAND_TOKEN" ] && pass "confirmation token issued once" || fail "confirmation token issued once"
  S=$(api "$ADMIN_JAR" POST "/api/admin/storage/operations/$CAND_OP/confirm" '{"confirmation":"wrong","password":"Smoke-Admin-123!"}' "$CSRF")
  check "confirm with wrong token rejected" 400 "$S"
  S=$(api "$ADMIN_JAR" POST "/api/admin/storage/operations/$CAND_OP/confirm" "{\"confirmation\":\"$CAND_TOKEN\",\"password\":\"wrong\"}" "$CSRF")
  check "confirm with wrong password rejected" 400 "$S"
  S=$(api "$ADMIN_JAR" POST "/api/admin/storage/operations/$CAND_OP/cancel" '{}' "$CSRF")
  check "cancel awaiting confirmation" 200 "$S" '"state":"cancelled"' "$WORK/body"
  S=$(api "$ADMIN_JAR" POST "/api/admin/storage/operations/$CAND_OP/confirm" "{\"confirmation\":\"$CAND_TOKEN\",\"password\":\"Smoke-Admin-123!\"}" "$CSRF")
  check "confirm after cancel rejected" 400 "$S"
  # Five wrong confirmations lock the operation instead of allowing a
  # brute-force of the token or the step-up.
  S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations "$(cat "$WORK/t4-format-cand.json")" "$CSRF")
  LOCK_OP=$(python3 -c "import json;print(json.load(open('$WORK/body'))['operation']['id'])")
  for _ in 1 2 3 4; do
    api "$ADMIN_JAR" POST "/api/admin/storage/operations/$LOCK_OP/confirm" '{"confirmation":"wrong","password":"Smoke-Admin-123!"}' "$CSRF" >/dev/null
  done
  S=$(api "$ADMIN_JAR" POST "/api/admin/storage/operations/$LOCK_OP/confirm" '{"confirmation":"wrong","password":"Smoke-Admin-123!"}' "$CSRF")
  check "fifth wrong confirmation locks the operation" 400 "$S" 'too many failed' "$WORK/body"
  S=$(api "$ADMIN_JAR" GET "/api/admin/storage/operations/$LOCK_OP")
  check "locked operation reports confirmation_locked" 200 "$S" 'confirmation_locked' "$WORK/body"
else
  echo "  SKIP confirm/cancel flow (no unmounted non-system partition in this VM)"
fi

# --- Tahap 3 live mount (only where a loop device exists) -------------------
# This VM has no /dev/loop* nodes and mknod is refused, so the live mount
# runs on a host that has them (the user's Ubuntu server). Everything above
# already proves the helper protocol, the job journal and the preflight.
truncate -s 64M "$WORK/disk.img"
mkfs.ext4 -q -F "$WORK/disk.img"
TEST_UUID=$(blkid -o value -s UUID "$WORK/disk.img")
if LOOPDEV=$(losetup -f --show "$WORK/disk.img" 2>/dev/null); then
  TEST_MOUNT=/mnt/rast-smoke-test
  S=$(api "$ADMIN_JAR" POST /api/admin/storage/mounts "{\"filesystemUuid\":\"$TEST_UUID\",\"mountPoint\":\"$TEST_MOUNT\",\"readOnly\":true,\"options\":[]}" "$CSRF")
  check "mount loop ext4 accepted" 202 "$S" '"state":"queued"' "$WORK/body"
  OP_ID=$(python3 -c "import json;print(json.load(open('$WORK/body'))['operation']['id'])")
  wait_op "$OP_ID" 30
  check "mount loop ext4 succeeded" "succeeded" "$(cat "$WORK/opstate")"
  if grep -q " $TEST_MOUNT " /proc/self/mountinfo; then pass "mount visible in mountinfo"; else fail "mount visible in mountinfo"; fi
  S=$(api "$ADMIN_JAR" GET /api/admin/files/roots)
  check "auto root for mount" 200 "$S" "$TEST_MOUNT" "$WORK/body"
  AUTO_ROOT=$(python3 -c "import json;print([r['id'] for r in json.load(open('$WORK/body')) if r.get('path')=='$TEST_MOUNT'][0])")
  S=$(api "$ADMIN_JAR" POST /api/admin/files/actions "{\"action\":\"mkdir\",\"rootId\":\"$AUTO_ROOT\",\"path\":\"/\",\"name\":\"nope\"}" "$CSRF")
  check "write to read-only mount rejected" 403 "$S"
  # Unmount via the managed mount id.
  S=$(api "$ADMIN_JAR" GET /api/admin/storage/mounts)
  MOUNT_ID=$(python3 -c "import json;print([m['id'] for m in json.load(open('$WORK/body'))['desired'] if m['mountPoint']=='$TEST_MOUNT'][0])")
  S=$(api "$ADMIN_JAR" POST "/api/admin/storage/mounts/$MOUNT_ID/unmount" "{}" "$CSRF")
  check "unmount accepted" 202 "$S" '"state":"queued"' "$WORK/body"
  OP_ID=$(python3 -c "import json;print(json.load(open('$WORK/body'))['operation']['id'])")
  wait_op "$OP_ID" 30
  check "unmount succeeded" "succeeded" "$(cat "$WORK/opstate")"
  if grep -q " $TEST_MOUNT " /proc/self/mountinfo; then fail "mount gone from mountinfo"; else pass "mount gone from mountinfo"; fi
  S=$(api "$ADMIN_JAR" GET /api/admin/files/roots)
  if grep -q "$TEST_MOUNT" "$WORK/body"; then fail "auto root removed on unmount"; else pass "auto root removed on unmount"; fi
else
  echo "  SKIP live mount (no loop device in this VM)"
fi

# --- Tahap 4 live format/partition (only with a loop device + sfdisk) -------
# A sacrificial loop disk: GPT table with one 64M partition, format it to
# ext4 through the confirmed job flow, delete the partition the same way,
# then create a fresh 32M partition. In this VM both are missing (no loop
# devices, no sfdisk), so this runs on the user's Ubuntu server.
truncate -s 128M "$WORK/disk2.img"
if command -v sfdisk >/dev/null 2>&1 && LOOP2DEV=$(losetup -f --show "$WORK/disk2.img" 2>/dev/null); then
  printf 'label: gpt\n, 64M, 0FC63DAF-8483-4772-8E79-3D69D8477DE4\n' | sfdisk "$LOOP2DEV" >/dev/null 2>&1
  sleep 1
  S=$(api "$ADMIN_JAR" GET /api/admin/storage/inventory)
  python3 - "$WORK/body" "$WORK/t4live" "$LOOP2DEV" <<'PYEOF'
import json, sys
inv = json.load(open(sys.argv[1]))
out = sys.argv[2]
loop_dev = sys.argv[3]
loop = None
for dev in inv["devices"]:
    if dev["path"] == loop_dev and dev["partitions"]:
        loop = (dev, dev["partitions"][0])
if loop:
    dev, part = loop
    rest = part["path"][len(dev["path"]):]
    if dev["path"][-1].isdigit():
        rest = rest[1:] if rest.startswith("p") else rest
    json.dump({"devicePath": dev["path"], "partitionNumber": int(rest),
               "sizeBytes": part["sizeBytes"], "partUuid": part.get("partUuid"),
               "filesystemUuid": part.get("uuid"), "deviceSerial": dev.get("serial")},
              open(out + "-target.json", "w"))
    json.dump({"devicePath": dev["path"], "deviceSizeBytes": dev["sizeBytes"],
               "deviceSerial": dev.get("serial")}, open(out + "-device.json", "w"))
    with open(out + ".env", "w") as f:
        f.write(f"LOOP2_PART={part['path']}\nLOOP2_DEV={dev['path']}\n")
else:
    open(out + ".env", "w").write("LOOP2_PART=\nLOOP2_DEV=\n")
PYEOF
  set -a; . "$WORK/t4live.env"; set +a
  if [ -n "$LOOP2_PART" ]; then
    python3 - "$WORK/t4live-target.json" <<'PYEOF'
import json, sys
tgt = json.load(open(sys.argv[1]))
json.dump({"operation": "format", "target": tgt, "filesystem": "ext4", "label": "smoke"},
          open("/home/hatch/tmp/rast-smoke/t4live-format.json", "w"))
json.dump({"operation": "partition-delete", "target": tgt},
          open("/home/hatch/tmp/rast-smoke/t4live-delete.json", "w"))
PYEOF
    S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations "$(cat "$WORK/t4live-format.json")" "$CSRF")
    check "live format created awaiting confirmation" 201 "$S" '"state":"awaiting_confirmation"' "$WORK/body"
    FMT_OP=$(python3 -c "import json;print(json.load(open('$WORK/body'))['operation']['id'])")
    FMT_TOKEN=$(python3 -c "import json;print(json.load(open('$WORK/body')).get('confirmation',''))")
    S=$(api "$ADMIN_JAR" POST "/api/admin/storage/operations/$FMT_OP/confirm" "{\"confirmation\":\"$FMT_TOKEN\",\"password\":\"Smoke-Admin-123!\"}" "$CSRF")
    check "live format confirmed" 200 "$S" '"state":"queued"' "$WORK/body"
    wait_op "$FMT_OP" 60
    check "live format succeeded" "succeeded" "$(cat "$WORK/opstate")"
    S=$(api "$ADMIN_JAR" GET /api/admin/storage/inventory)
    if python3 -c "import json,sys;inv=json.load(open('$WORK/body'));sys.exit(0 if any(p.get('path')=='$LOOP2_PART' and p.get('filesystem')=='ext4' for d in inv['devices'] for p in d['partitions']) else 1)"; then pass "formatted partition is ext4 in inventory"; else fail "formatted partition is ext4 in inventory"; fi
    S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations "$(cat "$WORK/t4live-delete.json")" "$CSRF")
    check "live partition delete created" 201 "$S" '"state":"awaiting_confirmation"' "$WORK/body"
    DEL_OP=$(python3 -c "import json;print(json.load(open('$WORK/body'))['operation']['id'])")
    DEL_TOKEN=$(python3 -c "import json;print(json.load(open('$WORK/body')).get('confirmation',''))")
    S=$(api "$ADMIN_JAR" POST "/api/admin/storage/operations/$DEL_OP/confirm" "{\"confirmation\":\"$DEL_TOKEN\",\"password\":\"Smoke-Admin-123!\"}" "$CSRF")
    check "live partition delete confirmed" 200 "$S" '"state":"queued"' "$WORK/body"
    wait_op "$DEL_OP" 60
    check "live partition delete succeeded" "succeeded" "$(cat "$WORK/opstate")"
    S=$(api "$ADMIN_JAR" GET /api/admin/storage/inventory)
    if python3 -c "import json,sys;inv=json.load(open('$WORK/body'));sys.exit(0 if not any(p.get('path')=='$LOOP2_PART' for d in inv['devices'] for p in d['partitions']) else 1)"; then pass "deleted partition gone from inventory"; else fail "deleted partition gone from inventory"; fi
    python3 - "$WORK/t4live-device.json" <<'PYEOF'
import json, sys
dev = json.load(open(sys.argv[1]))
json.dump({"operation": "partition-create", "devicePath": dev["devicePath"],
           "deviceSizeBytes": dev["deviceSizeBytes"], "deviceSerial": dev.get("deviceSerial"),
           "sizeBytes": 33554432}, open("/home/hatch/tmp/rast-smoke/t4live-create.json", "w"))
PYEOF
    S=$(api "$ADMIN_JAR" POST /api/admin/storage/operations "$(cat "$WORK/t4live-create.json")" "$CSRF")
    check "live partition create created" 201 "$S" '"state":"awaiting_confirmation"' "$WORK/body"
    CRT_OP=$(python3 -c "import json;print(json.load(open('$WORK/body'))['operation']['id'])")
    CRT_TOKEN=$(python3 -c "import json;print(json.load(open('$WORK/body')).get('confirmation',''))")
    S=$(api "$ADMIN_JAR" POST "/api/admin/storage/operations/$CRT_OP/confirm" "{\"confirmation\":\"$CRT_TOKEN\",\"password\":\"Smoke-Admin-123!\"}" "$CSRF")
    check "live partition create confirmed" 200 "$S" '"state":"queued"' "$WORK/body"
    wait_op "$CRT_OP" 60
    check "live partition create succeeded" "succeeded" "$(cat "$WORK/opstate")"
    S=$(api "$ADMIN_JAR" GET /api/admin/storage/inventory)
    if python3 -c "import json,sys;inv=json.load(open('$WORK/body'));sys.exit(0 if any(d.get('path')=='$LOOP2_DEV' and len(d['partitions'])==1 and d['partitions'][0]['sizeBytes']==33554432 for d in inv['devices']) else 1)"; then pass "created 32M partition in inventory"; else fail "created 32M partition in inventory"; fi
  else
    echo "  SKIP live format/partition (loop partition not in inventory)"
  fi
  losetup -d "$LOOP2DEV" 2>/dev/null; LOOP2DEV=""
else
  echo "  SKIP live format/partition (needs a loop device and sfdisk)"
fi

# --- Tahap 5: CasaOS report (read-only) --------------------------------------
# No CasaOS on this VM: the report must still answer 200 with detected=false
# and an empty app list, and the Docker worker being off must not fail it.
S=$(api "$ADMIN_JAR" GET /api/admin/storage/casaos)
check "GET casaos report" 200 "$S" '"detected":false' "$WORK/body"
python3 -c "import json;d=json.load(open('$WORK/body'));assert d['apps']==[] and d['dockerAvailable']==False, d" && pass "casaos report empty without CasaOS" || fail "casaos report empty without CasaOS"
S=$(api "$ALICE_JAR" GET /api/admin/storage/casaos)
check "non-admin casaos report rejected" 403 "$S"
S=$(api "$ADMIN_JAR" GET /api/admin/storage/casaos/apps/does-not-exist)
check "casaos preview unknown app rejected" 404 "$S"
S=$(api "$ADMIN_JAR" GET "/api/admin/storage/casaos/apps/..%2F..%2Fetc")
check "casaos preview traversal rejected" 400 "$S"

# --- Tahap 5 step 2: ownership transition, staged and gated -----------------
# No CasaOS on this VM, so only the negative/gating paths are reachable:
# adoption, import and handover refuse, and removal stays refused.
S=$(api "$ADMIN_JAR" GET /api/admin/storage/casaos/imports)
check "list casaos imports empty" 200 "$S"
python3 -c "import json;assert json.load(open('$WORK/body'))==[]" && pass "casaos imports list is empty" || fail "casaos imports list is empty"
S=$(api "$ADMIN_JAR" GET /api/admin/storage/casaos/removal-readiness)
check "casaos removal readiness" 200 "$S" '"ready":false' "$WORK/body"
python3 -c "import json;d=json.load(open('$WORK/body'));assert [g['id'] for g in d['gates']]==['backup-verified','rollback-available','mounts-adopted','apps-handed-over','data-preserved','explicit-confirmation'], d" && pass "removal readiness lists all gates" || fail "removal readiness lists all gates"
# Adopting the root mount is refused: it is not CasaOS-owned.
S=$(api "$ADMIN_JAR" POST /api/admin/storage/casaos/mounts/adopt '{"mountPoint":"/"}' "$CSRF")
check "adopt system mount refused" 400 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/storage/casaos/mounts/adopt '{"mountPoint":"/nonexistent"}' "$CSRF")
check "adopt unobserved mount refused" 404 "$S"
# Import refuses unknown apps and traversal.
S=$(api "$ADMIN_JAR" POST /api/admin/storage/casaos/apps/does-not-exist/import "" "$CSRF")
check "casaos import unknown app rejected" 404 "$S"
S=$(api "$ADMIN_JAR" POST "/api/admin/storage/casaos/apps/..%2F..%2Fetc/import" "" "$CSRF")
check "casaos import traversal rejected" 400 "$S"
# Handover/revert/delete refuse unknown imports.
S=$(api "$ADMIN_JAR" POST /api/admin/storage/casaos/imports/nope/handover-autostart '{"confirm":true}' "$CSRF")
check "handover unknown import rejected" 404 "$S"
S=$(api "$ADMIN_JAR" POST /api/admin/storage/casaos/imports/nope/revert-autostart '{"confirm":true}' "$CSRF")
check "revert unknown import rejected" 404 "$S"
S=$(api "$ADMIN_JAR" DELETE /api/admin/storage/casaos/imports/nope "" "$CSRF")
check "delete unknown import rejected" 404 "$S"
# Removal is refused with the unmet gates, even with full confirmation.
S=$(api "$ADMIN_JAR" POST /api/admin/storage/casaos/remove '{"confirm":true,"typed":"casaos"}' "$CSRF")
check "casaos removal refused" 409 "$S" 'backup-verified' "$WORK/body"
# Non-admin is rejected on every step-2 route.
S=$(api "$ALICE_JAR" POST /api/admin/storage/casaos/mounts/adopt '{"mountPoint":"/"}' "$ALICE_CSRF")
check "non-admin adopt rejected" 403 "$S"
S=$(api "$ALICE_JAR" GET /api/admin/storage/casaos/removal-readiness)
check "non-admin readiness rejected" 403 "$S"
S=$(api "$ALICE_JAR" POST /api/admin/storage/casaos/remove '{"confirm":true,"typed":"casaos"}' "$ALICE_CSRF")
check "non-admin remove rejected" 403 "$S"

# --- Frontend serves the new apps -------------------------------------------
curl -sS "$BASE/" -o "$WORK/index.html"
JS=$(grep -o 'src="[^"]*\.js"' "$WORK/index.html" | head -1 | sed 's/src="//;s/"$//')
curl -sS "$BASE$JS" -o "$WORK/app.js"
grep -q "Host Files" "$WORK/app.js" && pass "frontend bundle contains Host Files" || fail "frontend bundle contains Host Files"
grep -q "Storage Manager" "$WORK/app.js" && pass "frontend bundle contains Storage Manager" || fail "frontend bundle contains Storage Manager"
grep -q "CasaOS Migration" "$WORK/app.js" && pass "frontend bundle contains CasaOS Migration" || fail "frontend bundle contains CasaOS Migration"

echo "----"
echo "PASS=$PASS FAIL=$FAIL"
[ ${#FAILURES[@]} -gt 0 ] && printf 'failures:\n%s\n' "${FAILURES[@]}"
exit $((FAIL > 0 ? 1 : 0))
