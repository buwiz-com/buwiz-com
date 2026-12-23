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
| Any other mail to nine digits, and any mail to another name | refused: `Unknown or unconfigured recipient` |

A letter that is taken goes to the server at once, signed with the shared
secret. The sending server hears the same whether the TIN has a mail box or
not (D43). Only when the server gives no final answer is the letter kept, in
the bucket `LETTERS`. A run every five minutes tries again: after 1, 5 and 15
minutes, after 1, 3, 6 and 12 hours, then once a day. After 30 days the letter
is deleted. "Not the BIR's mail" is no final answer: the letter passed the same
rule here, so one of the two sides has to be put right.

A letter is written to the bucket once, and the bucket's own rule deletes
everything 31 days after it was written. So no letter outlives its days, even
if this program should stop running.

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

While none of the first three is set, the receiver is off: it refuses
everything. When only some of them are there, or one cannot work, every
nine-digit address answers "try again later" and the log names the setting, so
a slip loses no letter.

None of them stands in `wrangler.toml`, and a deploy leaves them as they are.

## Tests

```sh
cargo test                                # the rules, with made-up letters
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
   them down. "Email preview" must be off: it keeps every message for a week.
   One letter that the BIR sent and somebody saved must pass `src/check.rs`,
   with the address and about the time it was sent. It stays out of this
   repository.
2. **Store.** Make the bucket `buwiz-bir-mail-letters` with a rule that deletes
   everything after 31 days.
3. **Program.** `wrangler deploy`, then the settings above. Nothing leads here
   yet.
4. **One test address.** A rule for `000000000@buwiz.com` to this program. Check:
   - The tester's letter arrives, and a mail from anybody else comes back.
   - **With one setting missing, a letter comes later and is not returned.**
     Take `TIN_PUSH_SECRET` away, send a letter, put the secret back, and wait
     until the letter arrives. See "Try again later" below.
   - A letter waits here while the server is down.
   - The processor time of a letter. The free plan gives 10 ms.
   - One whole record of the log as Cloudflare keeps it. No address may stand
     anywhere in it, not only in its text.
5. **One real TIN.** A rule for the address of one TIN whose owner agreed. The
   BIR's letter about their next return arrives.
6. **Everybody.** The catch-all of the domain to this program. Then at once: a
   mail to an unknown name comes back, and `support@` still gets its mail.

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

Way back: the old catch-all. Letters that the server has are safe there.

## Open

- No real letter of the BIR has passed `src/check.rs` yet (step 1).
- Whether a letter fits into the free plan's processor time is measured in
  step 4.
- Errors stand in the log only. Nobody is sent a mail about them.
