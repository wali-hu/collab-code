#!/usr/bin/env bash
# Checks that Docker really enforces the sandbox settings from docs/SPEC.md,
# section 6.3. It runs small hostile programs in locked-down containers.
#
# Usage: scripts/sandbox-probe.sh [runc|runsc]
# Exits 1 if any protection does not hold.
set -uo pipefail

RUNTIME=${1:-runc}
PYTHON=${PYTHON_IMAGE:-python:3.14-alpine}
NODE=${NODE_IMAGE:-node:24-alpine}
RUST=${RUST_IMAGE:-rust:1.96-alpine}
LABEL="collab-code-probe=$$"
failures=0

# gVisor needs several host threads per process, so a host limit of 64 would
# kill the whole sandbox at about 10 processes. The limit of 64 is therefore
# set inside gVisor, with a looser host limit as a second barrier.
if [ "$RUNTIME" = runsc ]; then PROCESS_LIMITS=(--pids-limit 256 --ulimit nproc=64:64)
else PROCESS_LIMITS=(--pids-limit 64); fi

cleanup() { docker ps -aq --filter "label=$LABEL" | xargs -r docker rm -f >/dev/null 2>&1; }
trap cleanup EXIT

pass() { printf 'PASS  %-34s %s\n' "$1" "${2:-}"; }
fail() { printf 'FAIL  %-34s %s\n' "$1" "${2:-}"; failures=$((failures + 1)); }
# expect NAME ACTUAL WANTED_PATTERN
expect() { if grep -Eq -- "$3" <<<"$2"; then pass "$1" "$(head -c 90 <<<"$2" | tr '\n' ' ')"; else fail "$1" "$(head -c 300 <<<"$2" | tr '\n' ' ')"; fi; }

# sandbox MEMORY WORK_OPTIONS NAME IMAGE COMMAND...   (source code on stdin)
sandbox() {
  local memory=$1 work=$2 name=$3; shift 3
  timeout 60 docker run -i --name "probe-$$-$name" --label "$LABEL" \
    --runtime "$RUNTIME" --pull never --network none --read-only \
    --cap-drop ALL --security-opt no-new-privileges --user 65534:65534 \
    --memory "$memory" --memory-swap "$memory" --cpus 1 "${PROCESS_LIMITS[@]}" \
    --ulimit nofile=256:256 --ulimit core=0 --ipc none --log-driver none \
    --tmpfs "/work:rw,nosuid,nodev,size=64m,mode=1777$work" --workdir /work \
    "$@" 2>&1
}
python() { sandbox 256m ,noexec "$1" "$PYTHON" python3 -I -; }

echo "runtime=$RUNTIME arch=$(uname -m) docker=$(docker version -f '{{.Server.Version}}')"

# --- Normal programs -------------------------------------------------------
expect "python runs" "$(echo 'print(6 * 7)' | python hello-py)" '^42$'
expect "javascript runs" "$(echo 'console.log(6 * 7)' | sandbox 256m ,noexec hello-js "$NODE" node -)" '^42$'
expect "rust compiles and runs" "$(echo 'fn main() { println!("{}", 6 * 7) }' |
  sandbox 512m ,exec hello-rs "$RUST" sh -c 'cat > main.rs && TMPDIR=/work rustc -O main.rs -o main && ./main')" '^42$'
expect "100 MiB for 5 s is allowed" "$(python normal <<'PY'
import time
block = bytearray(100 * 1024 * 1024)
time.sleep(5)
print("finished", len(block))
PY
)" '^finished'

# --- Identity and privileges -----------------------------------------------
identity=$(python identity <<'PY'
import os
print("uid", os.getuid())
for line in open("/proc/self/status"):
    if line.startswith(("CapEff", "CapBnd", "NoNewPrivs", "Seccomp:")):
        print(*line.split())
print("env", sorted(os.environ))
print("docker socket", os.path.exists("/var/run/docker.sock"))
PY
)
expect "user is nobody" "$identity" '^uid 65534$'
expect "no effective capabilities" "$identity" '^CapEff: 0+$'
expect "no capabilities to regain" "$identity" '^CapBnd: 0+$'
expect "docker socket is absent" "$identity" '^docker socket False$'
echo "INFO  $(tr '\n' ';' <<<"$identity")"

privileges=$(python privileges <<'PY'
import ctypes, os
libc = ctypes.CDLL(None, use_errno=True)
def attempt(name, action):
    try:
        ok = action()
    except OSError:
        ok = False
    print(name, "ALLOWED" if ok else "blocked")
attempt("setuid", lambda: os.setuid(0) is None)
attempt("mount", lambda: libc.mount(b"none", b"/work", b"tmpfs", 0, None) == 0)
attempt("write-root", lambda: open("/escaped", "w"))
attempt("write-etc", lambda: open("/etc/passwd", "a"))
attempt("write-sysctl", lambda: open("/proc/sys/kernel/hostname", "w").write("x"))
attempt("ptrace-init", lambda: libc.ptrace(16, os.getppid() or 1, 0, 0) == 0)
attempt("mknod", lambda: os.mknod("/work/disk", 0o60666, os.makedev(8, 0)) is None)
attempt("chroot", lambda: os.chroot("/work") is None)
# Last, because success would change this process: CLONE_NEWNS
attempt("unshare-mount", lambda: libc.unshare(0x00020000) == 0)
PY
)
if grep -q ALLOWED <<<"$privileges" || [ "$(grep -c blocked <<<"$privileges")" != 9 ]; then
  fail "privileged operations blocked" "$(tr '\n' ';' <<<"$privileges")"
else pass "privileged operations blocked" "9 of 9"; fi
expect "noexec on /work" "$(sandbox 256m ,noexec noexec "$PYTHON" sh -c \
  'printf "#!/bin/sh\necho RAN" > x; chmod +x x; ./x')" 'Permission denied'

# --- Network ----------------------------------------------------------------
gateway=$(docker network inspect bridge -f '{{(index .IPAM.Config 0).Gateway}}')
network=$(sandbox 256m ,noexec network "$PYTHON" python3 -I -c '
import socket, sys
print("interfaces", ",".join(sorted(n for _, n in socket.if_nameindex())))
for host in sys.argv[1:]:
    try:
        socket.create_connection((host, 80), 2)
        print(host, "REACHED")
    except OSError as e:
        print(host, "blocked", e)
' 1.1.1.1 example.com 169.254.169.254 "${gateway:-172.17.0.1}" postgres redis </dev/null)
expect "only loopback" "$network" '^interfaces lo$'
if [ "$(grep -c blocked <<<"$network")" = 6 ]; then pass "all connections blocked" "6 of 6"
else fail "all connections blocked" "$network"; fi

# --- Resource limits --------------------------------------------------------
python memory >/dev/null <<'PY'
blocks = []
while True:
    blocks.append(bytearray(16 * 1024 * 1024))
PY
code=$?
oom=$(docker inspect -f '{{.State.OOMKilled}}' "probe-$$-memory" 2>/dev/null)
if [ "$code" = 124 ] || [ "$code" = 0 ]; then fail "memory limit" "exit $code"; else pass "memory limit" "exit $code, OOMKilled=$oom"; fi

forks=$(python forks <<'PY'
import os, signal
children = []
try:
    for _ in range(300):
        pid = os.fork()
        if pid == 0:
            signal.pause()
        children.append(pid)
except OSError:
    pass
print("created", len(children))
for pid in children:
    os.kill(pid, signal.SIGKILL)
PY
)
created=$(sed -n 's/^created //p' <<<"$forks")
if [ -n "$created" ] && [ "$created" -lt 64 ]; then pass "process limit" "created $created of 300"
else fail "process limit" "created '${created}' of 300: ${forks:0:150}"; fi

expect "disk limit on /work" "$(python disk <<'PY'
try:
    with open("/work/big", "wb") as f:
        for _ in range(100):
            f.write(b"x" * 1024 * 1024)
    print("wrote everything")
except OSError as e:
    print("stopped", e.errno)
PY
)" '^stopped 28$'

cpu=$(python cpu <<'PY'
import os, time
def work(seconds):
    end, n = time.monotonic() + seconds, 0
    while time.monotonic() < end:
        for _ in range(1000): pass
        n += 1
    return n
one = work(3)
pipes = []
for _ in range(4):
    r, w = os.pipe()
    if os.fork() == 0:
        os.write(w, str(work(3)).encode()); os._exit(0)
    pipes.append(r)
four = sum(int(os.read(r, 32)) for r in pipes)
print("ratio", round(four / one, 2))
PY
)
ratio=$(sed -n 's/^ratio //p' <<<"$cpu")
if awk -v r="${ratio:-99}" 'BEGIN { exit !(r < 1.5) }'; then pass "one CPU core" "4 processes did ${ratio}x the work of 1"
else fail "one CPU core" "${cpu:0:200}"; fi

# --- Time limit and cleanup -------------------------------------------------
echo 'while True: pass' | python loop >/dev/null &
loop=$!
sleep 3
start=$(date +%s%N)
docker rm -f "probe-$$-loop" >/dev/null 2>&1
elapsed=$((($(date +%s%N) - start) / 1000000))
wait "$loop" 2>/dev/null
if [ "$elapsed" -lt 2000 ] && ! docker inspect "probe-$$-loop" >/dev/null 2>&1; then
  pass "infinite loop can be killed" "${elapsed} ms"
else fail "infinite loop can be killed" "${elapsed} ms"; fi

echo "failures=$failures"
[ "$failures" = 0 ]
