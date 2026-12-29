#!/bin/sh
cd "$(dirname "$0")/.." || exit 1
folder=$(mktemp -d) || exit 1
trap 'rm -rf "$folder"' EXIT
cat > "$folder/cargo" <<'EOF'
#!/bin/sh
printf "$STAND_IN_OUTPUT"
[ -z "$STAND_IN_CHILD" ] || sleep 20 &
exit "$STAND_IN_CODE"
EOF
chmod +x "$folder/cargo"
failed=0

expect() {
    name=$1 wanted_code=$2 wanted_text=$3
    said=$(PATH="$folder:$PATH" sh scripts/cargo-test.sh --workspace)
    code=$?
    case $said in
        *"$wanted_text"*) [ "$code" -eq "$wanted_code" ] && echo "ok: $name" && return ;;
    esac
    echo "FAILED: $name: code $code, wanted $wanted_code and '$wanted_text' in:"
    echo "$said"
    failed=1
}

one='     Running unittests src\\lib.rs (one.exe)\n'
two='     Running tests\\two.rs (two.exe)\n'
doc='   Doc-tests one\n'
ok='test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s\n\n'
export STAND_IN_OUTPUT STAND_IN_CODE STAND_IN_CHILD

STAND_IN_CODE=0
STAND_IN_OUTPUT="$one$ok$two$ok$doc${ok}all doctests ran in 0.50s; merged doctests compilation took 0.40s\n"
expect 'all programs reach their end' 0 'one.exe'
STAND_IN_OUTPUT="$one${ok}printed by a test\n$ok"
expect 'a test prints a result, and the program reaches its end' 0 'printed by a test'
STAND_IN_CHILD=1
started=$(date +%s)
expect 'a process that a test left does not hold up the gate' 0 'one.exe'
[ $(($(date +%s) - started)) -lt 15 ] || { echo 'FAILED: it waited for the process'; failed=1; }
STAND_IN_CHILD=
STAND_IN_OUTPUT="$one${ok}test b ... "
expect 'a test prints a result, and the program is stopped later' 1 'src\lib.rs (one.exe)
Something stopped them'
STAND_IN_OUTPUT="${one}test result: ok. printed by a test\n"
expect 'a test prints something like a result' 1 'src\lib.rs (one.exe)
Something stopped them'
STAND_IN_OUTPUT="${one}$ok${ok}$two${ok}test b ... $doc$ok"
expect 'one program has more results than one, and another is stopped' 1 'tests\two.rs (two.exe)
Something stopped them'
STAND_IN_OUTPUT="$one$two$ok$doc$ok"
expect 'the first program is stopped' 1 'src\lib.rs (one.exe)
Something stopped them'
STAND_IN_OUTPUT="$one$ok${two}test a ... $doc$ok"
expect 'a program is stopped in the middle of a line' 1 'tests\two.rs (two.exe)
Something stopped them'
STAND_IN_OUTPUT="${one}error: test failed\n$ok"
expect 'a test prints what cargo says of a failure' 0 'error: test failed'
STAND_IN_OUTPUT="$one$ok$two${ok}error: test failed, to rerun pass \`--test two\`\n"
expect 'a program fails after its result with a code that looks like 0' 1 'with an exit code that looks like 0:
  tests\two.rs (two.exe)'
STAND_IN_OUTPUT='    Finished\n'
expect 'no program runs' 1 'ran no test program'

STAND_IN_CODE=101
STAND_IN_OUTPUT="${one}test result: FAILED. 0 passed; 1 failed\n"
expect 'a test fails' 101 'test result: FAILED'

exit "$failed"
