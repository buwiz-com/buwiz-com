#!/bin/bash
# Tries ../secrets.sh: each secret comes where it belongs, and nowhere else. The
# AWS CLI is the real one, because it has its own ways to read a pipe. Behind it
# stands a small server on this machine, and wrangler is a made-up program.
set -euo pipefail
fail() { echo "FAILED: $*" >&2; exit 1; }
real_aws=$(command -v aws) || fail "the AWS CLI is not here"
try=$(mktemp -d)
trap '{ kill "${settings:-}" && wait "$settings"; } 2>/dev/null || true; rm -rf "${try:?}"' EXIT
export real_aws try HOME=$try
mkdir "$try/bin"
cat >"$try/settings.py" <<'EOF'
import http.server, json, os
folder = os.environ["try"]

class Settings(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        what, asked = self.headers["X-Amz-Target"], json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        place = folder + "/server" + asked["Name"].replace("/", "-")
        status, answer = 400, {"__type": "ValidationException"}
        if what == "AmazonSSM.PutParameter" and asked["Type"] == "SecureString" and asked["Overwrite"] is True:
            with open(place, "w") as file:
                file.write(asked["Value"])
            status, answer = 200, {"Version": 1}
        elif what == "AmazonSSM.GetParameter" and asked["WithDecryption"] is True:
            with open(place) as file:
                status, answer = 200, {"Parameter": {"Name": asked["Name"], "Value": file.read()}}
        body = json.dumps(answer).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass

server = http.server.HTTPServer(("127.0.0.1", 0), Settings)
with open(folder + "/port", "w") as file:
    file.write(str(server.server_port))
server.serve_forever()
EOF
python3 "$try/settings.py" & settings=$!
for _ in {1..100}; do [ ! -s "$try/port" ] || break; sleep 0.1; done
unset AWS_PROFILE AWS_REGION AWS_DEFAULT_REGION AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_SESSION_TOKEN
AWS_ENDPOINT_URL=http://127.0.0.1:$(cat "$try/port") || fail "the made-up settings did not start"
export AWS_ENDPOINT_URL AWS_ENDPOINT_URL_SSM=$AWS_ENDPOINT_URL AWS_IGNORE_CONFIGURED_ENDPOINT_URLS=false
export AWS_CONFIG_FILE=$try/config AWS_SHARED_CREDENTIALS_FILE=$try/none
printf '[profile buwiz]\naws_access_key_id = made-up\naws_secret_access_key = made-up\n' >"$AWS_CONFIG_FILE"
cat >"$try/bin/aws" <<'EOF'
#!/bin/bash
echo "aws $*" >>"$try/calls"
[ ! -e "$try/aws-fails" ] || exit 3
exec "$real_aws" "$@"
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
runs() { "$script" "$@" >"$try/said" 2>&1 || fail "$* did not run: $(cat "$try/said")"; }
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
rm "$try/aws-fails"; runs new; touch "$try/wrangler-fails"
stops new; hidden TIN_PUSH_SECRET
# Stopped half way, the same command again puts both sides right.
if (same TIN_PUSH_SECRET) 2>/dev/null; then fail "the receiver took a secret it refused"; fi
rm "$try/wrangler-fails"; runs new; same TIN_PUSH_SECRET; hidden TIN_PUSH_SECRET
stops; stops anything
echo "secrets.sh: ok"
