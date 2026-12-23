#!/bin/bash
# Puts the secrets that the server and the receiver share where they belong. It
# shows none of them, and none is ever on a command line. A person runs it who
# is signed in with wrangler and the AWS CLI.
#
#   secrets.sh new      makes a new TIN_PUSH_SECRET for both
#   secrets.sh again    gives the receiver the server's TIN_PUSH_SECRET again
#   secrets.sh tester   asks for the tester's address, TIN_TEST_SENDER, for both
#
# The server reads its settings when it starts. Until it is restarted after
# "new", every letter waits at the receiver.
set -euo pipefail
export LC_ALL=C AWS_PROFILE=${AWS_PROFILE:-buwiz} AWS_REGION=${AWS_REGION:-ap-southeast-1}
cd "$(dirname "$0")"
stop() { echo "Stopped: $*" >&2; exit 1; }
server() { # name value
  printf '{"Name":"/buwiz/%s","Type":"SecureString","Value":"%s","Overwrite":true}' "$1" "$2" \
    | aws ssm put-parameter --cli-input-json file:///dev/stdin >/dev/null || stop "the server did not take $1"
  echo "The server has $1 from its next start."
}
receiver() { # name value
  printf '%s' "$2" | wrangler secret put "$1" >/dev/null || stop "the receiver did not take $1"
  echo "The receiver has $1."
}
case ${1:-} in
  new)
    secret=$(openssl rand -hex 32)
    [ ${#secret} = 64 ] || stop "no secret could be made"
    server TIN_PUSH_SECRET "$secret"
    receiver TIN_PUSH_SECRET "$secret"
    ;;
  again)
    secret=$(aws ssm get-parameter --name /buwiz/TIN_PUSH_SECRET --with-decryption --query Parameter.Value --output text) \
      || stop "the server's TIN_PUSH_SECRET could not be read"
    [ ${#secret} -ge 32 ] || stop "the server's TIN_PUSH_SECRET is too short"
    receiver TIN_PUSH_SECRET "$secret"
    ;;
  tester)
    # The server does not start with an address that breaks this rule
    # (Sender::tester in src/filing/bir_mail.rs).
    read -r -p "The tester's address: " address
    [[ $address =~ ^[A-Za-z0-9._+-]+@[A-Za-z0-9][A-Za-z0-9.-]*\.[A-Za-z0-9-]*[A-Za-z0-9]$ ]] || stop "that is not one plain address"
    [[ $(tr '[:upper:]' '[:lower:]' <<<"$address") != *@bir.gov.ph ]] || stop "the BIR's own address cannot be the tester's"
    server TIN_TEST_SENDER "$address"
    receiver TIN_TEST_SENDER "$address"
    ;;
  *) stop "secrets.sh new, again or tester" ;;
esac
