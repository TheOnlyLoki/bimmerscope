#!/bin/sh
# Tests tools/check-no-bmw-files.sh in a throwaway git repo (never the real repo).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
checker=$here/check-no-bmw-files.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/tools"
cp "$checker" "$tmp/tools/check-no-bmw-files.sh"
printf '# test allowlist\nlegacy/allowed.prg\n' > "$tmp/tools/bmw-files-allow.txt"

cd "$tmp"
git init -q .
mkdir -p src crates/fx INPA legacy tests
printf 'fn main() {}\n' > src/main.rs
printf 'x' > bad.prg
printf 'x' > BAD.EXE
printf '@EDIABAS OBJECT\nrest of file\n' > notes.txt
printf 'x' > INPA/readme.txt
printf 'x' > ecu.dat.txt
mkdir -p ecu
printf 'x' > ecu/readme.txt
printf '; bimmerscope test fixture\nTRACE 1 2 3\n' > crates/fx/fixture.sim
printf 'TRACE 1 2 3\n' > crates/fx/nomark.sim
printf '; bimmerscope test fixture\n' > tests/marked_outside.sim
{ echo '; bimmerscope test fixture'; yes x | head -c 70000; } > crates/fx/huge.sim
printf 'x' > legacy/allowed.prg

pass=0
fails=0
expect() {
    want=$1
    shift
    set +e
    "$tmp/tools/check-no-bmw-files.sh" "$@" > "$tmp/out.txt" 2>&1
    got=$?
    set -e
    if [ "$got" -eq "$want" ]; then
        pass=$((pass + 1))
    else
        fails=$((fails + 1))
        echo "FAIL: want exit $want, got $got for: $*"
        sed 's/^/    /' "$tmp/out.txt"
    fi
}

expect 0 src/main.rs
expect 1 bad.prg
expect 1 BAD.EXE
expect 1 notes.txt
expect 1 INPA/readme.txt
expect 1 ecu/readme.txt
expect 0 ecu.dat.txt
expect 0 crates/fx/fixture.sim
expect 1 crates/fx/nomark.sim
expect 1 tests/marked_outside.sim
expect 1 crates/fx/huge.sim
expect 0 legacy/allowed.prg
expect 0 src/main.rs legacy/allowed.prg
expect 1 src/main.rs bad.prg

# default mode: checks git ls-files
git add src/main.rs
expect_default() {
    want=$1
    set +e
    "$tmp/tools/check-no-bmw-files.sh" > "$tmp/out.txt" 2>&1
    got=$?
    set -e
    if [ "$got" -eq "$want" ]; then
        pass=$((pass + 1))
    else
        fails=$((fails + 1))
        echo "FAIL: default mode want exit $want, got $got"
        sed 's/^/    /' "$tmp/out.txt"
    fi
}
expect_default 0
git add bad.prg
expect_default 1

echo "test-check-no-bmw-files: $pass passed, $fails failed"
[ "$fails" -eq 0 ]
