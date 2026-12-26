#!/bin/bash
# Tries ses-setup.sh: what it makes at Amazon, that it can be started again,
# that a part which fails is named, and that the key is shown nowhere. The AWS
# CLI is the real one, because it signs, asks and reads a pipe in its own way.
# Behind it stands a small server on this machine with made-up accounts; only
# CloudWatch is answered before that. Nothing leaves this machine.
# Usage: deploy/ec2/test-ses-setup.sh
set -euo pipefail
fail() { echo "FAILED: $*" >&2; [ ! -s "${try:-}/said" ] || cat "$try/said" >&2; exit 1; }
real_aws=$(command -v aws) || fail "the AWS CLI is not here"
try=$(mktemp -d)
trap '{ kill "${amazon:-}" && wait "$amazon"; } 2>/dev/null || true; rm -rf "${try:?}"' EXIT
export real_aws try HOME=$try
mkdir "$try/bin" "$try/iam" "$try/ssm" "$try/sns"
cat >"$try/amazon.py" <<'EOF'
import http.server, json, os, pathlib, secrets, urllib.parse
at = pathlib.Path(os.environ["try"])

class Amazon(http.server.BaseHTTPRequestHandler):
    def say(self, status, body, kind="text/xml"):
        body = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def xml(self, action, result):
        self.say(200, f"<{action}Response><{action}Result>{result}</{action}Result><ResponseMetadata><RequestId>1</RequestId></ResponseMetadata></{action}Response>")

    def no(self, status, code):
        self.say(status, f"<ErrorResponse><Error><Type>Sender</Type><Code>{code}</Code><Message>made up</Message></Error><RequestId>1</RequestId></ErrorResponse>")

    def body(self):
        return self.rfile.read(int(self.headers.get("Content-Length") or 0)).decode()

    def do_POST(self):
        body, target = self.body(), self.headers.get("X-Amz-Target")
        if target:
            return self.settings(target, json.loads(body))
        asked = dict(urllib.parse.parse_qsl(body))
        action = asked["Action"]
        if (at / "refuses" / action).exists():
            return self.no(403, "AccessDenied")
        user, topic = at / "iam/user", "arn:aws:sns:ap-southeast-1:123456789012:" + asked.get("Name", "")
        if action == "GetCallerIdentity":
            self.xml(action, "<Arn>arn:aws:iam::123456789012:user/owner</Arn><UserId>1</UserId><Account>123456789012</Account>")
        elif action in ("GetUser", "CreateUser"):
            if action == "CreateUser":
                user.write_text(asked["UserName"])
            if not user.exists():
                return self.no(404, "NoSuchEntity")
            self.xml(action, f"<User><Path>/</Path><UserName>{user.read_text()}</UserName><UserId>1</UserId><Arn>arn</Arn><CreateDate>2026-12-24T00:00:00Z</CreateDate></User>")
        elif action == "PutUserPolicy":
            (at / "iam/policy").write_text(asked["PolicyDocument"])
            self.xml(action, "")
        elif action == "ListAccessKeys":
            keys = "".join(f"<member><UserName>u</UserName><AccessKeyId>{key.name[4:]}</AccessKeyId><Status>Active</Status></member>" for key in (at / "iam").glob("key-*"))
            self.xml(action, f"<AccessKeyMetadata>{keys}</AccessKeyMetadata><IsTruncated>false</IsTruncated>")
        elif action == "CreateAccessKey":
            if len(list((at / "iam").glob("key-*"))) == 2:
                return self.no(409, "LimitExceeded")
            key, secret = "AKIA" + secrets.token_hex(8).upper(), secrets.token_urlsafe(24) + "/+" + secrets.token_urlsafe(6)
            (at / "iam" / ("key-" + key)).write_text(secret)
            self.xml(action, f"<AccessKey><UserName>u</UserName><AccessKeyId>{key}</AccessKeyId><Status>Active</Status><SecretAccessKey>{secret}</SecretAccessKey></AccessKey>")
        elif action == "DeleteAccessKey":
            (at / "iam" / ("key-" + asked["AccessKeyId"])).unlink()
            self.xml(action, "")
        elif action == "CreateTopic":
            self.xml(action, f"<TopicArn>{topic}</TopicArn>")
        elif action == "Subscribe":
            (at / "sns" / asked["Endpoint"]).write_text("PendingConfirmation")
            self.xml(action, "<SubscriptionArn>pending confirmation</SubscriptionArn>")
        elif action == "ListSubscriptionsByTopic":
            all = "".join(f"<member><TopicArn>{asked['TopicArn']}</TopicArn><Protocol>email</Protocol><SubscriptionArn>{one.read_text()}</SubscriptionArn><Owner>1</Owner><Endpoint>{one.name}</Endpoint></member>" for one in (at / "sns").iterdir())
            self.xml(action, f"<Subscriptions>{all}</Subscriptions>")
        else:
            self.no(400, "InvalidAction")

    def settings(self, target, asked):
        if target == "AmazonSSM.GetParameters" and not (at / "refuses" / "GetParameters").exists():
            there = [{"Name": name, "Value": "sealed"} for name in asked["Names"] if (at / "ssm" / name.replace("/buwiz/", "")).exists()]
            return self.say(200, json.dumps({"Parameters": there}), "application/x-amz-json-1.1")
        place = at / "ssm" / asked.get("Name", "none").replace("/buwiz/", "")
        if target == "AmazonSSM.PutParameter" and not (at / "refuses" / place.name).exists():
            assert asked["Type"] == "SecureString" and asked["Overwrite"] is True
            place.write_text(asked["Value"])
            self.say(200, '{"Version": 1}', "application/x-amz-json-1.1")
        elif target == "AmazonSSM.GetParameter" and place.exists():
            value = place.read_text() if asked.get("WithDecryption") else "sealed"
            self.say(200, json.dumps({"Parameter": {"Name": asked["Name"], "Value": value}}), "application/x-amz-json-1.1")
        else:
            self.say(400, '{"__type": "ThrottlingException"}', "application/x-amz-json-1.1")

    # The address check, as SES keeps it.
    def do_GET(self):
        assert self.path == "/v2/email/account", self.path
        self.say(200, json.dumps({"SuppressionAttributes": json.loads((at / "suppression").read_text())}), "application/json")

    def do_PUT(self):
        assert self.path == "/v2/email/account/suppression", self.path
        body = self.body()
        with open(at / "calls", "a") as calls:
            calls.write("PUT " + body + "\n")
        if not (at / "refuses" / "quietly").exists():
            (at / "suppression").write_text(body)
        self.say(200, "", "application/json")

    def log_message(self, *_):
        pass

server = http.server.HTTPServer(("127.0.0.1", 0), Amazon)
(at / "port").write_text(str(server.server_port))
server.serve_forever()
EOF
mkdir "$try/refuses"
echo '{"SuppressedReasons": ["COMPLAINT", "BOUNCE"]}' >"$try/suppression"
python3 "$try/amazon.py" 2>"$try/amazon.log" & amazon=$!
for _ in {1..100}; do [ ! -s "$try/port" ] || break; sleep 0.1; done
unset AWS_PROFILE AWS_REGION AWS_DEFAULT_REGION AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_SESSION_TOKEN
AWS_ENDPOINT_URL=http://127.0.0.1:$(cat "$try/port") || fail "the made-up Amazon did not start"
export AWS_ENDPOINT_URL AWS_IGNORE_CONFIGURED_ENDPOINT_URLS=false AWS_MAX_ATTEMPTS=1
export AWS_CONFIG_FILE=$try/config AWS_SHARED_CREDENTIALS_FILE=$try/none
printf '[profile buwiz]\naws_access_key_id = made-up\naws_secret_access_key = made-up\n' >"$AWS_CONFIG_FILE"
cat >"$try/bin/aws" <<'EOF'
#!/bin/bash
echo "aws $*" >>"$try/calls"
[ "$1" != cloudwatch ] || exit 0
exec "$real_aws" "$@"
EOF
chmod +x "$try/bin/aws"
export PATH=$try/bin:$PATH
script=$(cd "$(dirname "$0")" && pwd)/ses-setup.sh
run() { : >"$try/calls"; "$script" "$@" >"$try/said" 2>&1 </dev/null; } # nobody to ask
said() { grep -qF -- "$1" "$try/said" || fail "it did not say: $1"; }
called() { grep -qF -- "$1" "$try/calls" || fail "it did not call: $1"; }
one_key() { # the settings hold the only key there is, and it was shown nowhere
  local id; id=$(cat "$try/ssm/SES_ACCESS_KEY_ID")
  [ "$(find "$try/iam" -name 'key-*' | wc -l)" -eq 1 ] || fail "not one key: $(ls "$try/iam")"
  cmp -s "$try/iam/key-$id" "$try/ssm/SES_SECRET_ACCESS_KEY" || fail "the stored key is not the one at Amazon"
  if grep -qF -- "$(cat "$try/ssm/SES_SECRET_ACCESS_KEY")" "$try/said" "$try/calls"; then fail "the key was shown"; fi
}

# The first time: all three.
run ana@example.test || fail "the first start"
one_key
said "1. The key: made"; said "2. The alarm: set."; said "3. The address check: on."; said "go as before until SES_REGION is set"
python3 - "$try/iam/policy" <<'EOF' || fail "the key may do something else"
import json, sys
[right] = json.load(open(sys.argv[1]))["Statement"]
at = "arn:aws:ses:ap-southeast-1:123456789012:identity/"
assert right == {"Effect": "Allow", "Action": ["ses:SendEmail", "ses:SendRawEmail"], "Resource": [at + "buwiz.com", at + "*@buwiz.com"]}
EOF
for rate in "Reputation.BounceRate --statistic Maximum --period 3600 --evaluation-periods 1 --comparison-operator GreaterThanOrEqualToThreshold --threshold 0.02" \
  "Reputation.ComplaintRate --statistic Maximum --period 3600 --evaluation-periods 1 --comparison-operator GreaterThanOrEqualToThreshold --threshold 0.001"; do
  called "$rate --treat-missing-data ignore --alarm-actions arn:aws:sns:ap-southeast-1:123456789012:buwiz-mail-alarm"
done
[ -e "$try/sns/ana@example.test" ] || fail "nobody gets the alarm"
called 'PUT {"SuppressedReasons": ["BOUNCE", "COMPLAINT"], "ValidationAttributes": {"ConditionThreshold": {"ConditionThresholdEnabled": "ENABLED", "OverallConfidenceThreshold": {"ConfidenceVerdictThreshold": "MANAGED"}}}}'

# Again, the link in Amazon's mail clicked: nothing new. A key beside the
# server's own goes.
echo arn:aws:sns:confirmed >"$try/sns/ana@example.test"
echo lost >"$try/iam/key-AKIALOST00000001"
before=$(cat "$try/ssm/SES_ACCESS_KEY_ID")
run || fail "the second start"
one_key
[ "$before" = "$(cat "$try/ssm/SES_ACCESS_KEY_ID")" ] || fail "a second key"
said "1. The key: it is there already."; said "2. The alarm: it is set, and its address is confirmed."; said "3. The address check: it is on already."
if grep -q "create-access-key\|sns subscribe\|^PUT" "$try/calls"; then fail "something was done twice"; fi

# The settings cannot be read: the key in use stays. The alarm gets another
# address beside the first.
touch "$try/refuses/GetParameters"
if run ben@example.test; then fail "without the settings"; fi
one_key; said "1. The key: NOT done."; said "2. The alarm: set."
[ "$before" = "$(cat "$try/ssm/SES_ACCESS_KEY_ID")" ] && [ -e "$try/sns/ben@example.test" ] || fail "the key or the address"
rm "$try/refuses/GetParameters" "$try/sns/ben@example.test"

# The alarm without an address and with nobody to ask: only that is missing.
rm "$try/sns/ana@example.test"
if run; then fail "an alarm without an address"; fi
said "2. The alarm: NOT done."; said "Still missing: the alarm. Start"
if run "ana example.test"; then fail "that is no address"; fi
run ana@example.test || fail "the address given later"

# A key that is gone at Amazon, or one nobody has: one good key again.
rm "$try/iam/key-$before"; echo lost >"$try/iam/key-AKIALOST00000001"; echo lost >"$try/iam/key-AKIALOST00000002"
run ana@example.test || fail "a new key"
one_key; said "1. The key: made"

# The settings do not take it: no key stays behind, the rest is done.
for name in SES_SECRET_ACCESS_KEY SES_ACCESS_KEY_ID; do
  rm -f "$try"/ssm/* "$try"/iam/key-*; touch "$try/refuses/$name"
  if run ana@example.test; then fail "$name was not stored"; fi
  said "1. The key: NOT done."; said "2. The alarm: set."; said "3. The address check: it is on already."; said "Still missing: the key. Start"
  [ -z "$(find "$try/iam" -name 'key-*')" ] || fail "a key stayed behind"
  rm "$try/refuses/$name"
done
run ana@example.test || fail "after that"
one_key

# Amazon says yes to the address check and keeps it off.
echo '{"SuppressedReasons": ["BOUNCE", "COMPLAINT"]}' >"$try/suppression"; touch "$try/refuses/quietly"
if run ana@example.test; then fail "the check is off"; fi
said "3. The address check: NOT done."; said "Still missing: the address check. Start"
rm "$try/refuses/quietly"; run ana@example.test || fail "the check later"; said "3. The address check: on."

# A person without the right to make users, and one who is not signed in.
touch "$try/refuses/PutUserPolicy"
if run ana@example.test; then fail "without the right"; fi
said "AccessDenied"; said "Still missing: the key. Start"
touch "$try/refuses/GetCallerIdentity"
if run ana@example.test; then fail "not signed in"; fi
said "First: aws login --profile buwiz"
[ "$(wc -l <"$try/calls")" -eq 1 ] || fail "something was called without a sign-in"
[ ! -s "$try/amazon.log" ] || { cat "$try/amazon.log" >&2; fail "the made-up Amazon stumbled"; }
echo "ses-setup.sh: ok"
