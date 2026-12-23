#!/bin/bash
# Tries ../secrets.sh with made-up aws and wrangler programs: each secret comes
# where it belongs, and nowhere else. Nothing real is called.
set -euo pipefail
try=$(mktemp -d); trap 'rm -rf "${try:?}"' EXIT
export try
mkdir "$try/bin"
cat >"$try/bin/aws" <<'EOF'
#!/bin/bash
echo "aws $*" >>"$try/calls"
[ ! -e "$try/aws-fails" ] || exit 3
case "$*" in
  *put-parameter*)
    python3 -c 'import json, sys
new = json.load(sys.stdin)
assert new["Type"] == "SecureString" and new["Overwrite"] is True
print(new["Value"], end="", file=open(sys.argv[1] + new["Name"].replace("/", "-"), "w"))' "$try/server" ;;
  *"--name /buwiz/TIN_PUSH_SECRET --with-decryption"*) cat "$try/server-buwiz-TIN_PUSH_SECRET"; echo ;;
esac
EOF
cat >"$try/bin/wrangler" <<'EOF'
#!/bin/bash
echo "wrangler $* ($(ls wrangler.toml))" >>"$try/calls"
[ ! -e "$try/wrangler-fails" ] || exit 4
[ "$1 $2" = "secret put" ] && cat >"$try/receiver-$3" && echo "Success"
EOF
chmod +x "$try"/bin/*
export PATH=$try/bin:$PATH
script=$(cd "$(dirname "$0")/.." && pwd)/secrets.sh
fail() { echo "FAILED: $*" >&2; exit 1; }
runs() { "$script" "$@" >"$try/said" 2>&1 || fail "$* did not run"; }
stops() { if "$script" "$@" >"$try/said" 2>&1; then fail "$* ran"; fi; }
same() { cmp -s "$try/server-buwiz-$1" "$try/receiver-$1" || fail "$1 is not the same on both sides"; }
hidden() { if grep -qF "$(cat "$try/server-buwiz-$1")" "$try/said" "$try/calls"; then fail "$1 was shown"; fi; }

runs new
same TIN_PUSH_SECRET; hidden TIN_PUSH_SECRET
[ "$(wc -c <"$try/receiver-TIN_PUSH_SECRET")" -eq 64 ] || fail "not 64 characters"
first=$(cat "$try/receiver-TIN_PUSH_SECRET")
runs new
same TIN_PUSH_SECRET; hidden TIN_PUSH_SECRET
[ "$first" != "$(cat "$try/receiver-TIN_PUSH_SECRET")" ] || fail "the same secret twice"

rm "$try/receiver-TIN_PUSH_SECRET"
runs again
same TIN_PUSH_SECRET; hidden TIN_PUSH_SECRET

runs tester <<<"some.one+test@mail.example.test"
same TIN_TEST_SENDER; hidden TIN_TEST_SENDER
rm "$try"/*-TIN_TEST_SENDER
for wrong in "" "a" "a@b" "a b@example.test" "A <a@example.test>" "a@b@example.test" "a@.test" "a@example.test." 'a"@example.test' "x@bir.gov.ph" "X@BIR.GOV.PH"; do
  stops tester <<<"$wrong"
  [ -z "$(find "$try" -name '*-TIN_TEST_SENDER')" ] || fail "\"$wrong\" was taken"
done

# What the server did not take does not reach the receiver either.
rm "$try/receiver-TIN_PUSH_SECRET"; touch "$try/aws-fails"
stops new; stops again
[ ! -e "$try/receiver-TIN_PUSH_SECRET" ] || fail "the receiver has a secret that the server has not"
rm "$try/aws-fails"; touch "$try/wrangler-fails"
stops new; hidden TIN_PUSH_SECRET
stops; stops anything
echo "secrets.sh: ok"
