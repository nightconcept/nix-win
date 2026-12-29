#!/bin/sh
# Tests scripts/cargo-test.sh with a stand-in for cargo, which prints what is given and ends with a code.
cd "$(dirname "$0")/.." || exit 1
folder=$(mktemp -d) || exit 1
trap 'rm -rf "$folder"' EXIT
cat > "$folder/cargo" <<'EOF'
#!/bin/sh
printf "$STAND_IN_OUTPUT"
exit "$STAND_IN_CODE"
EOF
chmod +x "$folder/cargo"
failed=0

# expect NAME CODE TEXT: the code that cargo-test.sh has to end with, and a text it has to print.
expect() {
    said=$(PATH="$folder:$PATH" sh scripts/cargo-test.sh --workspace)
    code=$?
    case $said in
        *"$3"*) [ "$code" -eq "$2" ] && echo "ok: $1" && return ;;
    esac
    echo "FAILED: $1: code $code, wanted $2 and '$3' in:"
    echo "$said"
    failed=1
}

one='     Running unittests src\\lib.rs (one.exe)\n'
two='     Running tests\\two.rs (two.exe)\n'
doc='   Doc-tests one\n'
ok='test result: ok. 1 passed; 0 failed\n\n'
export STAND_IN_OUTPUT STAND_IN_CODE

STAND_IN_CODE=0
STAND_IN_OUTPUT="$one$ok$two$ok$doc$ok"
expect 'all programs reach their end' 0 'one.exe'
STAND_IN_OUTPUT="$one$two$ok$doc$ok"
expect 'the first program is stopped' 1 'src\lib.rs (one.exe)
Something stopped them'
STAND_IN_OUTPUT="$one$ok${two}test a ... $doc$ok"
expect 'a program is stopped in the middle of a line' 1 'tests\two.rs (two.exe)
Something stopped them'
STAND_IN_OUTPUT="$one$ok${two}error: test failed\n"
expect 'the last program ends with a code that looks like 0' 1 'tests\two.rs (two.exe)
Something stopped them'
STAND_IN_OUTPUT='    Finished\n'
expect 'no program runs' 1 'ran no test program'

STAND_IN_CODE=101
STAND_IN_OUTPUT="${one}test result: FAILED. 0 passed; 1 failed\n"
expect 'a test fails' 101 'test result: FAILED'

exit "$failed"
