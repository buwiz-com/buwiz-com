#!/bin/bash
# Makes Amazon SES ready to carry the server's mails. A person starts it who is
# signed in with the AWS CLI (aws login --profile buwiz):
#
#   bash deploy/ec2/ses-setup.sh [mail address for the alarm]
#
# 1. The key. A user of its own that may only send from buwiz.com, and its key
#    in the server's settings (/buwiz/SES_ACCESS_KEY_ID and
#    /buwiz/SES_SECRET_ACCESS_KEY). The key is not shown, and it is never on a
#    command line.
# 2. The alarm. Amazon writes to the address when 2 of 100 mails cannot be
#    delivered or 1 of 1,000 is reported as spam: it can stop all our mail over
#    that. Without an address the script asks for one.
# 3. The address check. Amazon looks at every address before it delivers, and
#    holds back a mail to one that does not exist.
#
# Start it again at any time: what is there stays, what is missing is done. The
# server's mails go as before until SES_REGION is set (docs/deploy.md, "Amazon
# SES").
set -uo pipefail
export LC_ALL=C AWS_PAGER='' AWS_PROFILE=${AWS_PROFILE:-buwiz} AWS_REGION=${AWS_REGION:-ap-southeast-1}
address=${1:-}
user=buwiz-server-mail
work=$(mktemp -d) || exit
trap 'rm -rf "${work:?}"' EXIT
account=$(aws sts get-caller-identity --query Account --output text) || {
  echo "Nothing is done: you are not signed in. First: aws login --profile $AWS_PROFILE" >&2
  exit 1
}

store() { # name value
  # Of the AWS CLI's ways to read a pipe, this one reads it once.
  printf '%s' "$2" | aws ssm put-parameter --name "/buwiz/$1" --type SecureString --overwrite --value file:///dev/stdin >/dev/null
}

key() {
  local from stored='' keys id there='' made
  aws iam get-user --user-name $user >/dev/null 2>&1 || aws iam create-user --user-name $user >/dev/null || return 1
  aws iam wait user-exists --user-name $user || return 1
  # The domain, and an address of it if one is ever verified by itself.
  from="arn:aws:ses:$AWS_REGION:$account:identity"
  aws iam put-user-policy --user-name $user --policy-name send-from-buwiz.com --policy-document "{\"Version\":\"2012-10-17\",
    \"Statement\":[{\"Effect\":\"Allow\",\"Action\":[\"ses:SendEmail\",\"ses:SendRawEmail\"],
    \"Resource\":[\"$from/buwiz.com\",\"$from/*@buwiz.com\"]}]}" || return 1
  # Only an answer counts here: a key in use must not go because of a bad line.
  id=$(aws ssm get-parameters --names /buwiz/SES_ACCESS_KEY_ID /buwiz/SES_SECRET_ACCESS_KEY \
    --query 'length(Parameters)' --output text) || return 1
  if [ "$id" = 2 ]; then
    stored=$(aws ssm get-parameter --name /buwiz/SES_ACCESS_KEY_ID --with-decryption --query Parameter.Value --output text) || return 1
  fi
  keys=$(aws iam list-access-keys --user-name $user --query 'AccessKeyMetadata[].AccessKeyId' --output text) || return 1
  for id in $keys; do
    if [ "$id" = "$stored" ]; then
      there=yes
    else # the settings do not hold it, so it is of no use to anyone
      aws iam delete-access-key --user-name $user --access-key-id "$id" || return 1
    fi
  done
  if [ -n "$there" ]; then
    echo "1. The key: it is there already."
    return 0
  fi
  made=$(aws iam create-access-key --user-name $user --query 'AccessKey.[AccessKeyId,SecretAccessKey]' --output text) || return 1
  id=${made%%$'\t'*}
  if ! { store SES_SECRET_ACCESS_KEY "${made#*$'\t'}" && store SES_ACCESS_KEY_ID "$id"; }; then
    aws iam delete-access-key --user-name $user --access-key-id "$id"
    return 1
  fi
  echo "1. The key: made, and stored for the server."
}

alarm() {
  local topic confirmed
  topic=$(aws sns create-topic --name buwiz-mail-alarm --query TopicArn --output text) || return 1
  watch_rate buwiz-mail-not-delivered Reputation.BounceRate 0.02 "$topic" \
    "2 of 100 of our mails cannot be delivered. Amazon can stop all our mail over this. First look which addresses: docs/deploy.md, Amazon SES." || return 1
  watch_rate buwiz-mail-reported-as-spam Reputation.ComplaintRate 0.001 "$topic" \
    "1 of 1,000 of our mails is reported as spam. Amazon can stop all our mail over this. First look which addresses: docs/deploy.md, Amazon SES." || return 1
  confirmed=$'\t'$(aws sns list-subscriptions-by-topic --topic-arn "$topic" --output text \
    --query "Subscriptions[?starts_with(SubscriptionArn, 'arn:')].Endpoint")$'\t' || return 1
  if [[ $confirmed == *@* && ( -z $address || $confirmed == *$'\t'"$address"$'\t'* ) ]]; then
    echo "2. The alarm: it is set, and its address is confirmed."
    return 0
  fi
  if [ -z "$address" ] && [ -t 0 ]; then
    read -r -p "Which mail address should the alarm write to? Best one outside buwiz.com: " address
  fi
  if [[ $address != ?*@?*.?* || $address == *[[:space:]]* ]]; then
    echo "The alarm has no mail address yet. Put it behind the script's name." >&2
    return 1
  fi
  aws sns subscribe --topic-arn "$topic" --protocol email --notification-endpoint "$address" >/dev/null || return 1
  echo "2. The alarm: set. Amazon has just written to that address (\"AWS Notifications\"):"
  echo "   click \"Confirm subscription\" in that mail. Until then the alarm reaches nobody."
}

watch_rate() { # name metric threshold topic words
  aws cloudwatch put-metric-alarm --alarm-name "$1" --namespace AWS/SES --metric-name "$2" --statistic Maximum \
    --period 3600 --evaluation-periods 1 --comparison-operator GreaterThanOrEqualToThreshold --threshold "$3" \
    --treat-missing-data ignore --alarm-actions "$4" --alarm-description "$5"
}

check() {
  local wanted=$'BOUNCE\tCOMPLAINT\tENABLED\tMANAGED' found
  # AWS CLI 2.32 does not know this setting, so it is described here. Our own
  # list of refused addresses (the two reasons) is part of the same call.
  mkdir -p "$work/buwiz-ses/2019-09-27" && cat >"$work/buwiz-ses/2019-09-27/service-2.json" <<'EOF' || return 1
{
  "version": "2.0",
  "metadata": {
    "apiVersion": "2019-09-27", "endpointPrefix": "email", "protocol": "rest-json", "serviceId": "SESv2",
    "serviceFullName": "Amazon Simple Email Service", "signatureVersion": "v4", "signingName": "ses"
  },
  "operations": {
    "PutAccountSuppressionAttributes": {
      "name": "PutAccountSuppressionAttributes", "input": {"shape": "Suppression"}, "output": {"shape": "Nothing"},
      "http": {"method": "PUT", "requestUri": "/v2/email/account/suppression"}
    },
    "GetAccount": {
      "name": "GetAccount", "input": {"shape": "Nothing"}, "output": {"shape": "Account"},
      "http": {"method": "GET", "requestUri": "/v2/email/account"}
    }
  },
  "shapes": {
    "Nothing": {"type": "structure", "members": {}},
    "Account": {"type": "structure", "members": {"SuppressionAttributes": {"shape": "Suppression"}}},
    "Suppression": {
      "type": "structure",
      "members": {"SuppressedReasons": {"shape": "Texts"}, "ValidationAttributes": {"shape": "Validation"}}
    },
    "Validation": {"type": "structure", "members": {"ConditionThreshold": {"shape": "Condition"}}},
    "Condition": {
      "type": "structure",
      "members": {"ConditionThresholdEnabled": {"shape": "Text"}, "OverallConfidenceThreshold": {"shape": "Overall"}}
    },
    "Overall": {"type": "structure", "members": {"ConfidenceVerdictThreshold": {"shape": "Text"}}},
    "Texts": {"type": "list", "member": {"shape": "Text"}},
    "Text": {"type": "string"}
  }
}
EOF
  found=$(address_check) || return 1
  if [ "$found" = "$wanted" ]; then
    echo "3. The address check: it is on already."
    return 0
  fi
  AWS_DATA_PATH=$work aws buwiz-ses put-account-suppression-attributes --suppressed-reasons BOUNCE COMPLAINT \
    --validation-attributes 'ConditionThreshold={ConditionThresholdEnabled=ENABLED,OverallConfidenceThreshold={ConfidenceVerdictThreshold=MANAGED}}' || return 1
  found=$(address_check) || return 1
  if [ "$found" != "$wanted" ]; then
    echo "Amazon took the address check and still says: ${found//$'\t'/ }" >&2
    return 1
  fi
  echo "3. The address check: on."
}

# What the account has now: the reasons of our own list, then the check.
address_check() {
  AWS_DATA_PATH=$work aws buwiz-ses get-account --output text --query "SuppressionAttributes.[sort(SuppressedReasons || \`[]\`), \
    ValidationAttributes.ConditionThreshold.[ConditionThresholdEnabled, OverallConfidenceThreshold.ConfidenceVerdictThreshold]][][]"
}

missing=''
key || { missing="$missing the key,"; echo "1. The key: NOT done. The line above says why." >&2; }
alarm || { missing="$missing the alarm,"; echo "2. The alarm: NOT done. The line above says why." >&2; }
check || { missing="$missing the address check,"; echo "3. The address check: NOT done. The line above says why." >&2; }
if [ -n "$missing" ]; then
  echo "Still missing:${missing%,}. Start the same line again when the reason is gone." >&2
  exit 1
fi
echo "Amazon SES is ready. The server's mails go as before until SES_REGION is set."
