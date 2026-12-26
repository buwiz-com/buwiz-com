# The receiver of the TINs' mail boxes

Every verified TIN has the address `[its nine digits]@buwiz.com`. This small
program answers the mail for those addresses. It runs on Cloudflare Workers,
takes the BIR's confirmation letters, and hands them to the Buwiz server
([relay-protocol.md, section 11](../docs/relay-protocol.md#11-bir-confirmations-from-the-mail-server-s4)).
It has no address on the web, no users and no database.

## What happens to a mail

| The mail | The sending server is told |
|---|---|
| The BIR's own letter, whole and signed by the BIR (design D44) | taken |
| The BIR's letter while its signing key cannot be fetched, or while it can be neither handed over nor kept | try again later |
| Any other letter to nine digits whose `From` names an address at `bir.gov.ph`, whatever is wrong with it: no signature that counts, too big, too old, sent while the receiver is off | try again later; it is not taken, and nothing of it is kept |
| Any other mail to nine digits, and any mail to another name | refused: `Unknown or unconfigured recipient` |

A refusal is for good. The BIR's mail service could note the address as a dead
one and never write to it again, not even once its TIN is verified. So a letter
in the BIR's name never gets a refusal here. Anybody can write such a letter,
and it stays outside like any other: only its sender tries it again.

A letter that is taken goes to the server at once, signed with the shared
secret. The sending server hears the same whether the TIN has a mail box or
not (D43). Only when the server gives no final answer is the letter kept, in
the bucket `LETTERS`. A run every five minutes tries again: after 1, 5 and 15
minutes, after 1, 3, 6 and 12 hours, then once a day. After 28 days the letter
is deleted. "Not the BIR's mail" is no final answer: the letter passed the same
rule here, so one of the two sides has to be put right.

A letter is written to the bucket once. The bucket's own rule ends everything
29 days after it was written, and Cloudflare may take a day to carry that out.
So no letter lies here for more than the 30 days that the privacy policy
promises, even if this program should stop running.

The two test TINs, 000-000-000 and 111-111-114, take the mail of one tester
and nobody else's, not the BIR's either. The tester's address opens no other
box.

The log holds a letter's own number, the reason and the server's answer, never
an address, a header or a word of a letter.

## Settings

| Name | |
|---|---|
| `BIR_MAIL_DOMAIN` | `buwiz.com` |
| `BIR_MAIL_PUSH_URL` | The server's address for the letters, https only |
| `TIN_PUSH_SECRET` (secret) | The same 32 or more characters as on the server |
| `TIN_TEST_SENDER` (secret) | The one tester's address. While it is not set, the test TINs take nothing |

While none of the first three is set, the receiver is off: it takes nothing.
With only some of them there:

- **The address or the secret is missing, or cannot work.** Letters are checked
  and taken as ever, and wait here until the setting is right.
- **The domain is missing.** Nothing can be checked, so every nine-digit address
  answers "try again later", and the letters wait at their senders. Put it right
  the same day: a sender gives up after some days.

The log names the setting every five minutes. A secret that is not the server's
shows there too: `401 bad_signature` for every letter, and the letters wait.
Look at the log after every change of a setting.

None of them stands in `wrangler.toml`, and a deploy leaves them as they are.

The two secrets are the server's as well. `./secrets.sh new` makes the shared
one and gives it to both, `./secrets.sh again` gives this program the server's
once more, and `./secrets.sh tester` asks for the tester's address. It shows
none of them. The server reads its settings when it starts. If it stops half
way, the same command again puts both sides right. A sign-in with more than one
Cloudflare account needs `CLOUDFLARE_ACCOUNT_ID` to name the one.

## Tests

```sh
cargo test                                # the rules, with made-up letters
tests/secrets.sh                          # the secrets, with the AWS CLI and nothing real behind it
worker-build --release -- --locked        # the program for Cloudflare
node tests/worker/calls.mjs               # no call that stops it there
npm ci --prefix tests/worker
node tests/worker/letter.mjs              # letters through Cloudflare's simulator
```

No test reaches a network. `src/check.rs` and the server's
`src/filing/bir_mail.rs` hold the same rule: change both together.

## Going live

Each step is done by hand, once, and has its own yes from the owner.

1. **Look.** Read the domain's Email Routing rules and its catch-all, and write
   them down. "Email preview" must be off: it keeps every message for a week. If
   the catch-all delivers anywhere today, make a rule of its own for every name
   that is in use through it, before step 6.

   One letter that the BIR sent and somebody saved must pass `src/check.rs`,
   with the address it came to and a time near its `Date`. It stays out of this
   repository. Write down what it says to these four, because each of them alone
   would keep out every letter of the BIR:
   - The signing key has 2048 bits or more.
   - The signature's `d=` is exactly `bir.gov.ph`.
   - Its `h=` covers `To`, `Date`, `Content-Type` and
     `Content-Transfer-Encoding`.
   - It has no `x=`, or one 37 days or more after its `t=`.
2. **Store.** Make the bucket `buwiz-bir-mail-letters` with a rule that deletes
   everything after 29 days.
3. **Program.** `wrangler deploy`, then the settings above. Nothing leads here
   yet.
4. **One test address.** The server's `TIN_MAIL` at `test`, and a rule for
   `000000000@buwiz.com` to this program. Check:
   - The tester's letter arrives, and a mail from anybody else comes back.
   - **Without `TIN_PUSH_SECRET` a letter waits here.** Take the secret away
     (`wrangler secret delete`), send a letter, and put the secret back
     (`./secrets.sh again`): the letter arrives within some minutes.
   - **Without `BIR_MAIL_DOMAIN` a letter is not returned.** Take the domain
     away, send a letter, put the domain back, and wait until the letter arrives.
     See "Try again later" below. A mistyped domain does the same.
   - A letter waits here while the server is down.
   - The processor time of a letter. The free plan gives 10 ms.
   - One whole record of the log as Cloudflare keeps it. No address may stand
     anywhere in it, not only in its text.
5. **One real TIN.** The server's `TIN_MAIL` at `staff`, and a rule for the
   address of one TIN whose owner is staff and agreed. The BIR's letter about
   their next return arrives.
6. **Everybody.** The catch-all of the domain to this program. Then at once: a
   mail to an unknown name comes back, and `support@` still gets its mail. Only
   when both are so, the server's `TIN_MAIL` goes to `on`: from then on every
   new return carries its TIN's address.

A named rule wins over the catch-all, so `support@` and every other address
with a rule of its own keeps working.

**"Try again later"** is an error that leaves the program. Cloudflare says that
it answers the sending server with a temporary refusal (4xx) then, and that the
server sends the mail again
([Email handler, Error handling](https://developers.cloudflare.com/email-service/api/route-emails/email-handler/#error-handling)).
Older reports of users tell of a final refusal, and a final one would lose
letters at the sender. So step 4 proves it before any real letter comes. If the
letter is returned there, this program has to change first: what it cannot
decide now, it must then take and keep.

**From step 6 on, nobody may give the domain's mail to anything else.** Setting
up receiving for buwiz.com in another mail program, or making a catch-all
mailbox in one, takes the letters away from here without a word. So does a
deploy with a list of `addresses`.

**Way back.** First the server's `TIN_MAIL` goes to `off`, so that no new return
carries an address. Leave the catch-all here: letters for the returns sent
before still come. Only if this program itself has to go, put the old catch-all
back once they have come; a letter after that does not reach its box. Letters
that the server has are safe there.

## Open

- Whether a letter fits into the free plan's processor time is measured in
  step 4.
- Errors stand in the log only. Nobody is sent a mail about them.
