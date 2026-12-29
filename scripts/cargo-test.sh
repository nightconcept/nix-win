#!/bin/sh
# Runs `cargo test` with the arguments given, and fails unless every test program reached its end.
#
# cargo passes on the exit code of a test program. When a virus scanner ends one with exit code 0, cargo
# takes that for a pass and goes on. This shell keeps only the last 8 bits of a code, so 256 looks like 0 too.
# So a program passed only if "test result: ok" came after its "Running" line.

{ cargo test "$@" 2>&1; echo "cargo-test-exit $?"; } | {
    code=1 programs=0 unfinished= current=
    while IFS= read -r line || [ -n "$line" ]; do
        case $line in
            "cargo-test-exit "*)
                code=${line#cargo-test-exit }
                continue
                ;;
            # A program that was stopped in the middle of a line has the next one's name behind it.
            *"     Running "*" ("*")"* | *"   Doc-tests "*)
                unfinished="$unfinished$current"
                current="  ${line##*     Running }
"
                programs=$((programs + 1))
                ;;
            "test result: ok."*) current= ;;
        esac
        printf '%s\n' "$line"
    done
    # When a test fails, cargo stops there and has said why.
    if [ "$code" -ne 0 ]; then
        exit "$code"
    fi
    unfinished="$unfinished$current"
    if [ -n "$unfinished" ]; then
        printf '\nerror: cargo reports success, but these test programs ended before their result:\n%s' "$unfinished"
        printf 'Something stopped them, such as a virus scanner. Run this again.\n'
        exit 1
    fi
    if [ "$programs" -eq 0 ]; then
        echo 'error: cargo ran no test program'
        exit 1
    fi
}
