#!/bin/sh
# cargo passes on the exit code of a test program. When a virus scanner ends one with exit code 0, cargo
# takes that for a pass and goes on. This shell keeps only the last 8 bits of a code, so 256 looks like 0 too.
# So a program passed only if the result of the test harness is the last thing it printed: with --nocapture, a
# test can print such a line too.
# Cargo prints "error: ..." for each failure of its own, which is caught below; 256 without such a line would pass.

export CARGO_TERM_COLOR=never
# A process that a test left running keeps the pipe open, so this line is the end and not the closed pipe.
end="cargo-test-exit-$$"
{ cargo test "$@" 2>&1; printf '\n%s %s\n' "$end" "$?"; } | {
    code=1 programs=0 unfinished= current= name= failed=
    while IFS= read -r line || [ -n "$line" ]; do
        case $line in
            "$end "*)
                code=${line#"$end "}
                break
                ;;
            *"     Running "*" ("*")"* | *"   Doc-tests "*)
                case $line in
                    "     Running "* | "   Doc-tests "*) ;;
                    # The program before was stopped in the middle of a line.
                    *) current=$name ;;
                esac
                unfinished="$unfinished$current"
                name="  ${line##*     Running }
"
                current=$name
                programs=$((programs + 1))
                ;;
            "test result: ok. "[0-9]*" passed; "[0-9]*" failed; "[0-9]*" ignored; "[0-9]*" measured; "[0-9]*" filtered out; finished in "[0-9]*s)
                current= failed=
                ;;
            # rustdoc adds the time of all doc tests after their result.
            "" | "all doctests ran in "*) ;;
            "error: test failed"* | "error: doctest failed"*)
                failed=1
                current=$name
                ;;
            *) current=$name ;;
        esac
        printf '%s\n' "$line"
    done
    if [ "$code" -ne 0 ]; then
        exit "$code"
    fi
    if [ -n "$failed" ]; then
        printf '\nerror: a test program failed, with an exit code that looks like 0:\n%s' "$name"
        exit 1
    fi
    unfinished="$unfinished$current"
    if [ -n "$unfinished" ]; then
        printf '\nerror: cargo reports success, but the result was not the last line of these test programs:\n%s' "$unfinished"
        printf 'Something stopped them, such as a virus scanner, or a process that they left still printed. Run this again.\n'
        exit 1
    fi
    if [ "$programs" -eq 0 ]; then
        echo 'error: cargo ran no test program'
        exit 1
    fi
}
