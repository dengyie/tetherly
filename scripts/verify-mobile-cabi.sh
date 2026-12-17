#!/usr/bin/env bash
set -euo pipefail

usage() {
    echo "Usage: $0 <header_path> <staticlib_path> [expected_count=56]" >&2
}

if [[ $# -lt 2 || $# -gt 3 ]]; then
    usage
    exit 1
fi

HEADER_PATH="$1"
LIB_PATH="$2"
EXPECTED_COUNT="${3:-56}"

if [[ ! -f "$HEADER_PATH" ]]; then
    echo "Error: header not found: $HEADER_PATH" >&2
    exit 1
fi

if [[ ! -f "$LIB_PATH" ]]; then
    echo "Error: staticlib not found: $LIB_PATH" >&2
    exit 1
fi

if ! [[ "$EXPECTED_COUNT" =~ ^[1-9][0-9]*$ ]]; then
    echo "Error: expected_count must be a positive integer, got: $EXPECTED_COUNT" >&2
    exit 1
fi

# Strip C block comments (/* ... */) and line comments (// ...) in a
# BSD/GNU-portable way so docblock references to tetherly_*() are ignored,
# while multi-line function declarations remain intact.
STRIPPED_HEADER="$(awk '
BEGIN { in_block = 0 }
{
    line = $0
    out = ""
    while (length(line) > 0) {
        if (in_block) {
            end_idx = index(line, "*/")
            if (end_idx == 0) {
                line = ""
            } else {
                line = substr(line, end_idx + 2)
                in_block = 0
                out = out " "
            }
        } else {
            blk_idx = index(line, "/*")
            sl_idx = index(line, "//")
            if (sl_idx > 0 && (blk_idx == 0 || sl_idx < blk_idx)) {
                out = out substr(line, 1, sl_idx - 1)
                line = ""
            } else if (blk_idx > 0) {
                out = out substr(line, 1, blk_idx - 1)
                line = substr(line, blk_idx + 2)
                in_block = 1
            } else {
                out = out line
                line = ""
            }
        }
    }
    print out
}
' "$HEADER_PATH")"

HEADER_SYMS="$(printf '%s\n' "$STRIPPED_HEADER" | grep -oE '\btetherly_[a-z0-9_]+\(' | tr -d '(' | LC_ALL=C sort -u || true)"

if [[ -z "$HEADER_SYMS" ]]; then
    echo "Error: no tetherly_* declarations found in $HEADER_PATH" >&2
    exit 1
fi

HEADER_COUNT="$(printf '%s\n' "$HEADER_SYMS" | grep -c .)"
if [[ "$HEADER_COUNT" -ne "$EXPECTED_COUNT" ]]; then
    echo "Error: expected $EXPECTED_COUNT unique tetherly_* symbols in $HEADER_PATH, found $HEADER_COUNT" >&2
    exit 1
fi

find_llvm_nm() {
    if command -v rustc >/dev/null 2>&1; then
        local host_triple sysroot candidate
        host_triple="$(rustc -vV | awk '/host:/ {print $2}')"
        sysroot="$(rustc --print sysroot)"
        candidate="$sysroot/lib/rustlib/${host_triple}/bin/llvm-nm"
        if [[ -x "$candidate" ]]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    fi
    if command -v llvm-nm >/dev/null 2>&1; then
        command -v llvm-nm
        return 0
    fi
    return 1
}

collect_exported_syms() {
    local os_name out="" llvm_nm=""
    os_name="$(uname -s)"
    if [[ "$os_name" == "Darwin" ]]; then
        if command -v nm >/dev/null 2>&1 && out="$(nm -gU "$LIB_PATH" 2>/dev/null)" && [[ -n "$out" ]]; then
            printf '%s\n' "$out"
            return 0
        fi
    else
        if command -v nm >/dev/null 2>&1; then
            if out="$(nm -g --defined-only "$LIB_PATH" 2>/dev/null)" && [[ -n "$out" ]]; then
                printf '%s\n' "$out"
                return 0
            elif out="$(nm -g "$LIB_PATH" 2>/dev/null | grep -vE '^[[:space:]]*U[[:space:]]')" && [[ -n "$out" ]]; then
                printf '%s\n' "$out"
                return 0
            fi
        fi
    fi

    if llvm_nm="$(find_llvm_nm)"; then
        "$llvm_nm" --extern-only --defined-only "$LIB_PATH"
        return 0
    fi

    echo "Error: unable to inspect symbols in $LIB_PATH (nm failed and llvm-nm not found)" >&2
    return 1
}

EXPORTED_TMP="$(mktemp)"
cleanup_tmp() {
    rm -f "$EXPORTED_TMP"
}
trap cleanup_tmp EXIT

collect_exported_syms > "$EXPORTED_TMP"

if [[ ! -s "$EXPORTED_TMP" ]]; then
    echo "Error: no exported symbols collected from $LIB_PATH" >&2
    exit 1
fi

MISSING=0
while IFS= read -r sym; do
    [[ -n "$sym" ]] || continue
    if ! grep -qE "(^|[[:space:]])_?${sym}$" "$EXPORTED_TMP"; then
        echo "Missing C-ABI symbol in $LIB_PATH: $sym" >&2
        MISSING=$((MISSING + 1))
    fi
done <<< "$HEADER_SYMS"

if [[ "$MISSING" -ne 0 ]]; then
    echo "Error: $MISSING C-ABI symbol(s) missing from $LIB_PATH" >&2
    exit 1
fi

echo "Verified $HEADER_COUNT unique tetherly_* C-ABI symbols in $HEADER_PATH and $LIB_PATH."
