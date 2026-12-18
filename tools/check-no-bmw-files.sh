#!/bin/sh
# Fails when files look BMW-owned: EDIABAS/SGBD objects, BMW install files,
# BMW data folders, .sim traces. BMW files can not be published.
# usage: tools/check-no-bmw-files.sh [file ...]   (default: git ls-files)
# Run from the repo root (paths are relative to it).
set -eu

dir=$(cd "$(dirname "$0")" && pwd)
allow=$dir/bmw-files-allow.txt

if [ $# -eq 0 ]; then
    files=$(git ls-files) || { echo "check-no-bmw-files: git ls-files failed" >&2; exit 2; }
    IFS='
'
    set -f
    set -- $files
    set +f
    unset IFS
fi

lower() {
    printf '%s' "$1" | tr '[:upper:]' '[:lower:]'
}

bad=0
n=0
for f in "$@"; do
    if [ -f "$allow" ] && grep -Fxq -- "$f" "$allow"; then
        continue
    fi
    n=$((n + 1))

    base=${f##*/}
    ext=
    case $base in
        *.*) ext=$(lower "${base##*.}") ;;
    esac

    # a) BMW/EDIABAS file types
    case $ext in
        prg|grp|ipo|ips|prt|eng|ger|dll|exe|chm)
            echo "BMW file: $f: file type .$ext" >&2
            bad=$((bad + 1)) ;;
    esac

    # b) EDIABAS SGBD magic, checked by content
    if [ -f "$f" ] && [ "$(head -c 15 "$f" 2>/dev/null | tr -d '\000')" = '@EDIABAS OBJECT' ]; then
        echo "BMW file: $f: EDIABAS SGBD content (@EDIABAS OBJECT)" >&2
        bad=$((bad + 1))
    fi

    # c) BMW data folders, any level, case-insensitive
    d=$(lower "/$(dirname "$f")/")
    case $d in
        */ecu/*|*/ediabas/*|*/inpa/*|*/ncsexper/*|*/ec-apps/*|*/sgdat/*|*/cfgdat/*)
            echo "BMW file: $f: inside a BMW data folder" >&2
            bad=$((bad + 1)) ;;
    esac

    # d) .sim traces: only small handmade fixtures under crates/
    if [ "$ext" = sim ]; then
        ok=0
        case $f in
            crates/*)
                if [ -f "$f" ] && [ "$(wc -c < "$f" | tr -d ' ')" -lt 65536 ] &&
                   grep -Fxq -- '; bimmerscope test fixture' "$f"; then
                    ok=1
                fi ;;
        esac
        if [ "$ok" -eq 0 ]; then
            echo "BMW file: $f: .sim trace (only crates/ fixtures < 64 KiB with '; bimmerscope test fixture' line)" >&2
            bad=$((bad + 1))
        fi
    fi
done

if [ "$bad" -gt 0 ]; then
    echo "check-no-bmw-files: $bad offending file(s)" >&2
    exit 1
fi
echo "ok: $n files checked"
