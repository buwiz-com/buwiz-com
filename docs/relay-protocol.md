# Submission relay protocol

How a Buwiz app files a return with BIR through buwiz-cloud. BIR's
passphrases and SFTP login stay on the server. The traffic leaves from the
taxpayer's computer, so BIR sees the taxpayer's own connection, as with
eBIRForms.

There are two versions. **v2** (section 5) is what new apps use: the app
signs requests with a device key, gets a signed ticket for one return, and
seals the XML so that only the Sender can read it. **v1** (sections 1 to 3)
is retired on a public deployment — `POST /api/submissions` answers `410`
`v1_retired` there — and works on a lab deployment only. A **public
deployment** is the one switch the server reads everywhere: secure cookies
on — an https `ACCOUNT_ORIGIN` forces it, and `SECURE_COOKIES=true` sets it
over http.

The server is two processes:

- The **Gatekeeper** (`buwiz-cloud`): the public API, accounts, TIN claims,
  devices and tickets. It holds no BIR secret and cannot open a sealed
  return.
- The **Sender** (`buwiz-sender`): holds BIR's passphrases, the SFTP login
  and the HPKE private key. It has no public address; the Gatekeeper
  reaches it on a private network (section 6).

Buwiz Forms `bir-submit` (hexuria/buwiz-forms) is the v2 client. The reference v1 client
(`src/relay/client.rs`, `src/bin/buwiz-relay.rs`) is part of the BIR relay
code.

The BIR relay code itself (`src/bir/`: BIR's dispatcher, the IAF
encryption, the SFTP upload, BIR's host list) is behind the `bir` cargo
feature and kept in private files. BIR's hostnames, ports, dispatcher path,
client version and upload-host fingerprints live there and in that code's
own docs, not here. A build without the feature runs everything else in this
document, and its Sender answers every send with `failed`, `"relay not
built in"` (section 3): nothing reaches BIR, so the send can be retried
against a full build. Production builds use `--features bir`.

## 1. Create the submission

```http
POST /api/submissions
Authorization: Bearer <access token>
Content-Type: application/json

{"filename": "12345678900000-1601Cv2018-062025#you@example.com#.xml",
 "xml": "<plaintext IAF XML>",
 "idempotency_key": "<optional, 1-100 chars, e.g. the local queue id>"}
```

- `filename` follows eBIRForms: `{TIN}-{form}-{period}#{email}#.xml`. The
  TIN is 12 or 14 digits: the 9-digit root, then a 3- or 5-digit branch.
  The email is where BIR sends its confirmation. The period is 1 to 24
  letters, digits or `_`; 1606 and 1706 name the sale as
  `MMDDYYYY_{title number}`, up to 20 letters or digits after the `_`.
- `xml` is the plaintext IAF file, at most 2 MB. The server does the IAF
  encryption.
- The return inside must be the one the file name names: its TIN and
  branch fields, its form (the field prefix, `frm1601c` for `1601Cv2018`)
  and its period must be the name's. The fields are read by their exact
  names, a table with the 43 forms eBIRForms files
  (`src/sender/identity/forms.rs`); another form, or another version of
  one, is refused. The period is put together from the return's month,
  day, year, ticked quarter and title number as the form's file name writes
  them; after it the name may only have the clock (0605, 2200S), `WB` or
  `WF` (0619F) and, when the return is marked amended, `V1` to `V99`. None
  of those fields may come twice with different values, and the markup must
  read the same to an XML reader as to a split on `<div>`: no comments, no
  CDATA, no processing instruction after the prolog, no `<div` with
  attributes or in other case. Otherwise
  `400 {"error":{"code":"return_mismatch","message":"The return does not
  match its file name: …"}}`, and nothing is stored. This is the same check
  the Sender makes on a sealed return against its ticket (section 5), and
  the Sender makes it again on every v1 return before it sends.
- The TIN must be able to send on the signed-in account (an active claim,
  not paused). Otherwise `403` with one of the codes in
  [Refusals](#refusals).
- Sending the same `idempotency_key` again returns the existing submission
  without creating another — on either deployment: the replay comes first
  everywhere, so a return stored before the retirement keeps its answer.

On a public deployment the POST is retired: after the replay it answers
`410 {"error":{"code":"v1_retired","message":"…"}}` and stores nothing. A
lab deployment takes v1 as before.

Answer `201`:

```json
{"id": "…", "status": "ready", "relay_path": "/api/submissions/…/relay", …}
```

A submission for a test TIN ([Test TINs](#test-tins)) also has
`"test_only": true`, here, in an idempotent replay, in
`GET /api/submissions/{id}` and in each item of `GET /api/submissions`.
Any other submission has no such field, and reads as before.

The server keeps the XML, encrypted, until it is sent or 24 hours pass.
On a public deployment the next upkeep drops a leftover v1 row's XML and
fails a row still waiting to send with `(v1_retired)`.

### Refusals

Tickets (`POST /api/tickets`), both submission calls and the relay refuse
a TIN that cannot send with `403 {"error":{"code","message"}}`. The code
says where the caller's **own** row for that TIN stands; another account's
row is never looked at, so "someone else owns it", "never added" and "it
ended" all read `tin_not_active`, word for word alike. These codes are a
closed set: a code an app does not know (such as the `503` holds of
[bir-uptime.md](bir-uptime.md#10-codes)) is not a TIN refusal and is never
read as `tin_not_active`. Nothing was sent, and what an app does next goes
by the status:

- from app 1.0.4, a `4xx` with an unknown code puts the return back to a
  draft with the `message` shown, and is not tried again (`401`, `408`, `425`
  and `429` are tried again);
- a `5xx`, a `503` hold among them, is a failed try, and is tried again;
- older apps try both again.

So a new `4xx` code needs a `message` a person can act on, and a refusal
that passes by itself is a `5xx`, `425` or `429`.

| `code` | When | `message` |
|---|---|---|
| `tin_unverified` | Added without its papers | This TIN is not verified yet. Verify it with its papers on My TINs at account.buwiz.com to send returns. |
| `tin_pending` | Papers waiting for review | This TIN's papers are still being checked, usually within one business day. You can send once it is active. |
| `tin_needs_fix` | Sent back for a fix | `Sent back for a fix: ` and the fixed reason sentences (never the staff's own note), or `Sent back for a fix. See what to change on My TINs at account.buwiz.com.` |
| `tin_paused` | Active, but sending is paused | Sending is paused for this TIN. Write to support@buwiz.com. |
| `tin_not_active` | Anything else | this TIN is not active on your account |
| `tin_view_only` | The TIN is shared with this account for viewing only: the owner has not allowed filing ([section 10](#10-sharing-a-tin-ask-to-file-invites-and-grants)) | You can view this TIN, but the owner did not allow filing for it. |
| `tin_view_only` with `"reason": "form_not_shared"` | The TIN is shared form by form, and the owner has not allowed this form to be filed. The body has `"form"` beside it, the code without the version. Checked at the ticket, when it is spent, and when the relay opens | The owner of this TIN has not allowed you to file this form. |
| `tin_share_ended` | The grant that let this account send ended (revoked, left, or either row ended) and none is live; a TIN never shared reads `tin_not_active` as before | Sharing of this TIN with your account has ended. |
| `account_banned` | The account is banned (every bearer call but `POST /api/auth/logout`; the token refresh still works) | This Buwiz account is banned: it can't send returns. Write to support@buwiz.com. |
| `v1_retired` | Only on a public deployment: `410` on `POST /api/submissions` itself, `(v1_retired)` on a relay `failed` — a leftover v1 row can never be sent there; the upkeep writes the same failure | This server no longer takes returns sent the old way. Send it again from Buwiz Forms, which seals it first |
| `account_practice` | A practice account: one with a fixed sign-in code stored, the kind app-store reviewers use. `practice` on `GET /me` is narrower (it also needs no role and no ban), so the server may refuse an account whose `/me` says `false`. Tickets, both submission calls and the relay refuse it, whatever the TIN (a `POST /api/submissions` retried with the idempotency key of a return already stored gets that return first); its TIN list is as anyone's | This is a practice account: you can prepare returns, but Buwiz never sends them to the BIR. |

The answers come in this order: the idempotent replay first (a stored
return keeps its answer), then `v1_retired`, then the account's codes
before any TIN's — `account_banned`, then `account_practice`, then the
TIN's own. A practice account holding a test TIN is refused
`account_practice`.

A **test TIN** (a reserved root, `000-000-000` or `111-111-114`, any
branch, which staff add to
test-labelled accounts only) answers as any TIN does: an active one is
sendable (a paused one answers `tin_paused`), and its send ends as a dry
run (section 3, [Test TINs](#test-tins)). Servers before the dry run
refused an active test TIN, paused or not, with `tin_test_only` ("This is
a test TIN: you can prepare returns for it, but Buwiz never sends them to
the BIR."); this server never sends that code. An app that still knows it
treats it as the refusal it was: back to a draft, no retry.

None of these is worth retrying — `v1_retired` included: the return goes
back to a draft with the words shown. Nor is `return_mismatch` (a `400` from `POST /api/submissions`,
or in brackets on a relay `failed`, section 3): the return is not the one
its file name or ticket names. Retry only:
- `429 quota_exceeded`, later;
- network errors, and a `5xx` other than the holds below;
- a `503` hold (`bir_offline`, `bir_busy`, `relay_paused`), not before its
  `wait_until` (or `Retry-After`), and `429 try_anyway_limited`, not
  before its `try_anyway.next_at` ([bir-uptime.md](bir-uptime.md#5-holds-on-tickets));
- a relay `failed` without a code in brackets (section 3).

Never resend a relay `unknown` by itself. A failure whose `class` is
`ours` is not counted as one of the return's tries.

### The TIN list

`GET /api/tax-profiles?include=all` (Bearer, any scope; `all` may come in a
comma list, `include=all,pending`) answers
`{"include":"all","profiles":[…]}`: every TIN on the account that has not
ended, each with `status` (`approved`, `paused`, `unverified`,
`pending`, `needs_fix`; older servers also sent `test_only`), `can_send`,
a `message`, and an `action` link to Verify or Fix. A test TIN's row also
has `"test_only": true` (no other row has the field), and an active one's
`message` says its sends are dry runs. `status` is `approved` exactly when `can_send` is true; both come from
the same rule as the refusals above. A `needs_fix` row also carries
`reasons`, `reason_codes` and the staff `note` (at most 200 characters, BIR
app only). Only the BIR app (`app` scope) gets `tin`, filing permissions,
the link and the note. Without `all`, the list means what it always did,
except that a paused TIN is left out; a test TIN that can send is listed,
with `"test_only": true`. `tests/fixtures/tax_profiles_all.json`
is the golden example; [accounts.md](accounts.md#licence-gate) has more.

Beside `profiles` the `app` scope also reads `"takes_person": true` while the server
keeps the details of a personal TIN's person ([section 8.1](#81-read-one-row)),
`CLAIM_PERSON`. An app asks for them only then; without the field it asks
for nothing and sends no `person`. A row that has a `person`, or was sent back for
`person_details_missing`, takes them whatever this says.

Each `include=all` row also has `next`, what the app does with it, from
the same rule as `status`:

| `status` | `can_send` | `next` | `action` |
|---|---|---|---|
| `approved` | true | `send` | null |
| `paused` | false | `wait` | null |
| `pending` | false | `wait` | null |
| `unverified` | false | `fix` | Verify to send (`/tins/claims/<id>/verify`) |
| `needs_fix` | false | `fix` | Fix and send again (`/tins/claims/<id>/fix`) |

For the BIR app's token, `next` is `fix` exactly when the row has an
`action`; other clients get no links, so their `fix` rows have none.
`send` is exactly when `can_send`, for every token. A test
TIN reads the same, with `test_only`. The no-include and `include=pending`
lists have no `next`. A tax profile on the device whose TIN (root and
branch) is not in the list is not activated.

**Sharing fields** (the `app` scope only; [section
10](#10-sharing-a-tin-ask-to-file-invites-and-grants)). Each `include=all`
row also carries:

- `owned_elsewhere`: true when another account holds this TIN and branch
  approved (never who; false on the account's own approved rows). This is
  the one answer that says another account has a TIN, bounded to the
  caller's own rows.
- `access_request`: the row's latest ask to file — `{"state", "asked_at",
  "answered_at"}` with `state` one of `open`, `declined`, `view`, `file`,
  `taken_back`, `expired` (`answered_at` null while open) — or null when
  the row never asked. `view` and `file` are the owner's answers that made
  a grant. `taken_back` is this account withdrawing its own ask; it reads
  as no open ask, and the row may ask again.
- `shared`: `{"role", "since"}` with the grant's role (`view` or `file`)
  and the Unix seconds it was made, or null; with `"grant_id"` where sharing by form
  is offered. A row with a live `file`
  grant whose owner's row is approved and not paused reads `approved` and
  `can_send` true here ("`approved` exactly when `can_send`" still
  holds), whatever its own review state. While the owner's row is paused
  the row reads its own state with `can_send` false (the gate answers
  `tin_paused` for an `unverified` one), and keeps its own step, such as
  `Verify to send` (D31). A `view` row, and a row whose share ended, read
  their own state too. The list and the gate always agree on `can_send`.

**The TIN's Buwiz address** (the `app` scope only; design D42, D47, D48).
Each `include=all` row also carries `confirmation_email` —
`<root>@buwiz.com`, the address the app puts on a return so the BIR's
confirmation comes to Buwiz ([section
12](#12-the-apps-confirmations-feed-s4)) — when the row reads approved on
the standing the list already gives it: its own approved review, paused or
not, or a live `file` grant while the owner's row is approved and not
paused — never through a `view` grant, never after the share ended — and
the row is not a test TIN, and `TIN_MAIL` lets the reading account see it
([section 7](#7-server-settings)), which it never does for a practice
account, and the app is Buwiz Forms 1.0.3 or later (design D57). Every other row has no `confirmation_email`, as
`test_only` reads on non-test rows. The address is read, never stored: it
appears on the row exactly while these hold.

The app's version is read from its `User-Agent`, which begins
`buwiz-forms/<version> (<system>)` with three numbers for the version, as
in `buwiz-forms/1.0.3 (macos)`. An earlier version, any other name and a
request without the header get the row without `confirmation_email` and
without `copy`. The same holds for the row in the answers of `POST
/api/tax-profiles`, `GET /api/tax-profiles/{id}` and `POST
/api/tax-profiles/{id}/send-for-review`. Mail itself ([section
14](#14-mail)) does not look at the version.

**The copy's state** (the `app` scope only; design D49, [section
13](#13-a-copy-of-each-confirmation-s4)). Each `include=all` row that
carries `confirmation_email` also carries `copy`, the state of the copy of
the row's BIR confirmations to an email address of the owner's choice, set
on My TINs — but only where the row is approved on its own review, paused
or not. The copy is the owner's setting: a row shared with the reader
never carries it, even when a live `file` grant gives the row the address.
Where no copy can exist — a grantee's row, a test TIN's, a row `TIN_MAIL`
hides — and for an app that is not given the address, `copy` is omitted,
so the app never offers to turn a copy on where the website would refuse:

- `{"state": "off"}` — no copy is made;
- `{"state": "on", "hint": "r***@example.com"}` — copies go to the
  address the hint masks;
- `{"state": "waiting", "hint": "…", "effective_at": 1796947200,
  "current_hint": "…"}` — a confirmed change waits for `effective_at`
  (Unix seconds); until then copies still go to `current_hint`'s address
  (null when the copy was off). `hint` is the waiting address's.

The row never carries the address itself. Where the app shows the state
it links to My TINs, the only place the copy is set. A grantee never
sees the owner's copy: the field is absent on every shared row.

The no-include and `include=pending` lists are exactly as before: no
sharing fields, no shared TINs added.

**Limit.** 120 calls per sign-in (the app's grant, one per device
sign-in) in 10 minutes, every mode together. Past it: `429` with
`Retry-After: <seconds>` and
`{"error":{"code":"rate_limited","message":"Too many requests. Try again in N minutes."}}`.
The app reads the list at start, on foreground and before Queue, never on
a timer; on a `429` it keeps the last list and tries again after
`Retry-After`.

### Adding a TIN from the app

`POST /api/tax-profiles` (BIR app only, scope `app`) adds a TIN to the
account as not verified, without papers, the same as the account site's
"add papers later". The app calls it **only** from an explicit button
("Activate this TIN to send") on a tax profile that is not on the account,
**never** when a tax profile is created: a profile made on a device stays
on the device until the person asks to activate it.

```json
{ "kind": "personal" | "business",
  "tin": "123-456-789-00000",
  "registered_name": "Dela Cruz Juan",
  "trade_name": "optional, for either kind, may be omitted or empty",
  "person": { "first_name": "Juan", "middle_name": "Reyes", "last_name": "Dela Cruz",
              "name_suffix": "none", "gender": "male", "birth_date": "1990-01-15" } }
```

`person` is optional and for a personal TIN only: the details of
[section 8.1](#81-read-one-row), whole or left out.

`tin` follows the site's rules: 9 digits for the head office (branch
`00000`), 14 with the branch (12, with a 3-digit branch, too); dashes and
spaces allowed. After trimming, `registered_name` must not be empty, and
each name has at most 200 bytes (UTF-8, as on the site: fewer than 200
letters when it has accents like ñ). `trade_name` is taken for a personal
TIN too, as the site takes it. The answer is `201 {"profile": <row>}`, the row
as `include=all` lists it (`status` `unverified`, `can_send` false, `next`
`fix`, `action` Verify to send); its `id` stays the same once the claim is
approved. Each add leaves one audit line (action `created`, source `app`,
reason "added from the app").

| HTTP | `code` | When |
|---|---|---|
| 403 | `insufficient_scope` | Not the BIR app's token |
| 400 | `bad_request` | Not the JSON above, or an unknown `kind` |
| 400 | `bad_tin` | The TIN does not read |
| 400 | `name_missing` | No `registered_name` (empty after trimming) |
| 400 | `name_too_long` | `registered_name` or `trade_name` over 200 bytes after trimming |
| 400 | `test_tin` | A reserved root (`000-000-000`, `111-111-114`): staff add test TINs |
| 400 | `bad_field` | A part of `person` is missing or wrong; the answer has a top-level `field` |
| 400 | `person_not_asked` | `person` on a business TIN |
| 409 | `tin_already_active` | This account already has it active |
| 409 | `tin_already_added` | This account already has it as not verified |
| 409 | `claim_already_pending` | This account already has it in review or sent back |
| 409 | `too_many_unverified` | This account already has 20 TINs not verified |
| 429 | `rate_limited` | Over 10 tries per sign-in in an hour (every try counts), with `Retry-After` |

No answer says whether another account holds the TIN: adding one that
another account holds, active or not, reads exactly like adding a free
one, and a refusal speaks of this account's own row only.

## 2. Open the pipe

Open a WebSocket to `relay_path` on the same server (`wss://`), with the
same `Authorization: Bearer` header. The app then forwards bytes:

| Frame | Direction | Meaning |
|---|---|---|
| text `{"type":"open","stream":N,"host":H,"port":P}` | server → app | Connect to `H:P` for stream `N`. |
| text `{"type":"opened","stream":N}` | app → server | Connected. |
| text `{"type":"refused","stream":N,"reason":"…","kind":K}` | app → server | Not connected. `kind` is optional (newer apps): `dns`, `refused` (also "no route to host"), `timeout`, `unreachable` (the app's own network), `denied` (the app's own system refused), `not_listed` (not on the trust list). |
| binary `[N][bytes…]` | both | Bytes on stream `N`. The first byte is the stream id. |
| text `{"type":"close","stream":N}` | both | The sender will write no more on `N`. Shut down the write side. |
| text `{"type":"result","status":S,"error":E,"receipt":R}` | server → app | Final. The server closes the socket after it. It may carry more fields (section 3). |

Readers ignore fields they do not know, and a text frame whose `type` they
do not know.

The app must:

- **Connect only to BIR's hosts**: BIR's dispatcher (HTTPS and HTTP, on a
  primary and a backup host) and its SFTP upload server. The list is in the
  private BIR relay files. The v1 reference client hard-codes it and
  refuses anything else with `refused`. This keeps the server from using a
  taxpayer's computer as a general proxy. v2 apps take the list from the
  signed relay trust list instead (section 5.4) and name no host in their
  source.
- Forward bytes unchanged. Never terminate TLS or SSH. Everything the app
  sees is TLS or SSH ciphertext, or the dispatcher's wrapped fields.
- Keep the socket open until `result`.

What the server does over the pipe:

1. Asks BIR's dispatcher for the upload server and its login, trying HTTPS
   first, then HTTP, on the primary host, then the backup.
2. Unwraps the upload server and login on the server side.
3. Checks the upload host against its own list.
4. Runs SSH to it, refusing any host key that is not pinned.
5. Logs in and writes `/{form}/{filename}`, encrypted the way
   `Encrypt.exe` does.

## 3. The result

| `status` | Meaning | What the app does |
|---|---|---|
| `sent` | BIR's server accepted the file. `receipt` is a signed receipt. | Mark the return **Sent** and store the receipt. |
| `dry_run` | A dry run: the Sender is in dry-run mode, or the return is for a test TIN. Nothing reached BIR. `receipt` is a signed receipt saying `dry_run`. | Treat as a test: show it as a dry run, never as filed. |
| `failed` | Nothing reached BIR. `error` says why (`relay not built in` from a server built without the `bir` feature; on a public deployment a leftover v1 row fails with `v1_retired`). | Retry later by opening the relay again (same submission, within 24 h), unless `error` ends with a refusal code in brackets (below). |
| `unknown` | The connection broke during the upload. BIR may have the file. | Do **not** resend automatically. Ask the person to check for BIR's confirmation email. |

A send the server finds stuck in `sending` for 10 minutes (it stopped
mid-send) becomes `unknown` with the error "the server stopped while
sending". For a test TIN's send the error is instead "the server stopped
during this test send; it was a dry run, so nothing was sent to the BIR":
a test TIN's send is a dry run and never reaches the BIR. A send whose
Sender ends after opening a stream but without a result is `unknown` with
"the send ended without an outcome; BIR may have received this return". A
test TIN's send never opens a stream: the server stops one at its first
`open`, as not a dry run ([section 6](#6-the-sender)). Should one still end that way, it is
`failed` with the same words as a test send that is not a dry run, never
words that say nothing reached the BIR.

Fields a `result` may carry besides these, each optional
([bir-uptime.md](bir-uptime.md)):

| Field | |
|---|---|
| `class` | On `failed` and `unknown`: whose side it failed on, `bir`, `user_network` or `ours`. An `ours` failure is not one of the return's tries; an unknown value reads as `bir`. Sent from `BIR_UPTIME=public` (absent for a try that got in, and when the Sender's mode is `lab`, `dry_run` or unknown). |
| `bir` | **Planned, not sent yet.** The sign right after this try ([bir-uptime.md](bir-uptime.md#22-the-sign-object)). |
| `hold` | **Planned, not sent yet.** On a v1 send held for the BIR's state: `{"code":"bir_offline","wait_until":"…"}`. |
| `test_only` | `true` on the result of a test TIN's send ([Test TINs](#test-tins)), v1 and v2, after the other fields; absent for any other send. |

The server checks the account and the TIN again when the socket opens,
after the token check. If the account was banned, or the TIN stopped being
able to send (paused, removed, revoked), since the return was stored, the
return is not sent: the answer is `failed` with `error` set to the
refusal's message and its code in brackets, for example
`"Sending is paused for this TIN. Write to support@buwiz.com. (tin_paused)"`
or `"… (account_banned)"`. Nothing reached BIR. Treat it as the same refusal
as that code's row in the table (section 1, Refusals): back to a draft, no
retry.
A v2 return's envelope is dropped with its ticket; a v1 return may be sent
again once the TIN can send — on a lab deployment: on a public one the v1
path itself is retired, so its rows fail with `(v1_retired)` and never go.

The Sender checks the return itself again, against the job (v1) or its
ticket (v2), before it opens anything, with the same rules as
`POST /api/submissions`. For v1 the stored file name must name exactly
the job's TIN, and the XML the job's TIN, form and period. A return that
does not match ends `failed` with
`"The return does not match its ticket: … (return_mismatch)"` (or "its
job", for example "the file name's TIN is not the job's TIN"). Nothing
reached BIR, it is never a dry run, and it is final: back to a draft, no
retry. What the message repeats from the return is cut at 40
characters. A send already under way on another
connection keeps its own outcome.

### Test TINs

A test TIN is a TIN whose root is one of the reserved roots, at any
branch: today `000-000-000` and `111-111-114` (`TEST_ROOTS` in
`src/account/tin.rs`, [accounts.md](accounts.md#bans-and-test-accounts)).
People cannot register one; staff add one to a test account. A return
for one goes the whole production route, ticket or v1 return, relay and Sender, with no new request field.
The Sender makes its send a dry run whatever its `BIR_RELAY_MODE`, deciding
from the TIN in the verified ticket (v2) or in the job, once the file name
and the return were checked against it (v1): it hands the BIR code
settings with no dispatcher, upload host, pinned key or lab server, in
every relay mode, so it encrypts the return and stops, with no
dispatcher login and no upload stream. The `result` is `dry_run` with a
receipt whose `mode` and `status` are both `dry_run`, signed with the usual
receipt key (the one in `/.well-known/jwks.json` and the trust list). The
submission ends `dry_run`, as every dry run does, and
`GET /api/submissions/{id}` shows the receipt as for any send. Such a send
has no uptime record and is never held ([bir-uptime.md](bir-uptime.md)).
An app shows it as a dry run (a test send), never as filed.

Opening the relay again for a submission that is already `sent` returns
the same receipt and does not send again. `GET /api/submissions/{id}` and
`GET /api/submissions` show the status at any time.

## 4. Receipts

A receipt is a compact JWS (`alg: EdDSA`, `typ: buwiz-receipt+jwt`) signed
by the Sender. Verify it with the key in `GET /.well-known/jwks.json`,
matched by `kid`.

| Claim | |
|---|---|
| `sub` | Submission id |
| `account_id`, `tin`, `form_type`, `period`, `filename` | What was filed |
| `xml_sha256` | SHA-256 of the plaintext XML the app sent. Compare it with your own. |
| `payload_sha256` | SHA-256 of the encrypted file as uploaded |
| `remote_path` | Path on BIR's server |
| `mode` | `live`, `lab` or `dry_run` (always `dry_run` for a test TIN) |
| `status` | `sent` or `dry_run` (always `dry_run` for a test TIN) |
| `iat` | Time sent (Unix seconds) |
| `iss` | The server |
| `jti` | v2 only: the ticket the send used |
| `amended` | Whether the return's own "Amended Return" box says yes. Absent for a form without the box (0605) and for a return that leaves it out |

## 5. Version 2: device keys, tickets, sealed returns

### 5.1 Device key

After device-flow sign-in the app makes an Ed25519 key, keeps it in the OS
credential store, and registers its public half:

```http
POST /api/devices
Authorization: Bearer <access token>
buwiz-timestamp: 1767225600
buwiz-nonce: 3q2-7wEAAAAAAAAAAAAAAA
buwiz-signature: <base64url Ed25519 signature, made with the new key>

{"public_key": "<base64url, 32 bytes>", "name": "Juana's laptop",
 "install_id": "<optional, 16 to 64 of A-Z a-z 0-9 - _>", "platform": "macos",
 "model": "Mac14,2", "os_version": "15.1", "computer_name": "Juana's MacBook Air"}
```

Answer `201 {"id","name","created_at"}`. The device belongs to this
sign-in (OAuth grant). A sign-in that carries an install id registers
one device (else `409 device_registered`); one without may register again,
each time another row, as before. The optional fields are trimmed and refused with
control characters: `platform` is one of `ios`, `ipados`, `android`,
`macos`, `windows`, `linux` (anything else is kept as nothing), `model` at
most 80 characters (`bad_model`), `os_version` 40 (`bad_os_version`),
`computer_name` 80 (`bad_computer_name`).

The sign-in before it may be the in-app one (`/auth/email/start`,
`/resend`, `/verify` on api.buwiz.com; [accounts.md](accounts.md#the-api)
has the whole contract). What a client must handle there besides the
answers it already knows: start and resend allow 200 tries an hour per
network (`429 too_many_requests`, `retry_after` in the body and
`Retry-After`); verify allows 300 tries at a code an hour per network
(the same `429 too_many_requests`) and can answer `503 busy`
(`Retry-After: 5`) as start does; and verify takes
`{"request_id", "secret", "code"}`, so a body without `code` is `400
invalid_request`.

With `install_id` ([accounts.md](accounts.md#devices)) an install has one
row per account: a registration from an install that has one updates it
in place (new key, new sign-in, the fields above, `signed_in_at`, not
removed) and answers its same `id` and `created_at`; the sign-in it had
is ended (`device_replaced`). A sign-in that carries an install id (from
`/auth/email/start`, `/oauth/device/code` or `/oauth/authorize`) must register with the same
one (`400 install_mismatch`, also when it is left out); one without gets
the request's, unless that install's live device belongs to another live
sign-in of the account (`409 install_in_use`, nothing changed).
`bad_install_id` for a malformed one. Whenever a sign-in ends, its live
device is removed with it. Without `install_id`
registration is as before.

Replacing an install's row is by design: a sign-in that named the install
when it began and was completed is proof of the account, so it takes the
row whatever sign-in held it. When the sign-in it ends was still live
(not ended, with a refresh token that works), the account is mailed "New
sign-in to Buwiz Forms on <platform>" (after the registration commits; a
failed mail never fails it), except a test account with a fixed code.

Every v2 request then carries a signature, DPoP-style:

| Header | |
|---|---|
| `buwiz-device` | The device id (absent only when registering) |
| `buwiz-timestamp` | Unix seconds. Refused when more than 60 s off (`clock_skew`). |
| `buwiz-nonce` | 16 to 64 characters of `[A-Za-z0-9_-]`. A nonce the key used before is refused (`nonce_reused`). |
| `buwiz-signature` | base64url Ed25519 signature over the signing input |

The signing input, joined with `\n`:

```text
buwiz-request-v1
<METHOD>
<path and query, e.g. /api/tickets>
<lowercase hex SHA-256 of the body; of the empty string for a GET>
<timestamp>
<nonce>
```

Errors: `401 signature_required`, `bad_signature`, `bad_nonce`,
`clock_skew`, `nonce_reused`, `unknown_device`; `403 device_revoked`.

`GET /api/devices` lists the account's devices, and in `pending` its BIR
app sign-ins that have not registered one yet (the app's "Add this iPhone
to your Buwiz account?" was not tapped):

```json
{"devices": [{"id": "<uuid>", "name": "Juana's phone", "client_id": "buwiz-desktop",
              "current": true, "platform": "ios", "model": "iPhone16,1",
              "model_name": "iPhone 15 Pro", "os_version": "18.1", "computer_name": null,
              "created_at": "…", "signed_in_at": "…", "last_used_at": "…", "revoked_at": null,
              "state": "live"}],
 "pending": [{"grant_id": "<uuid>", "client_id": "buwiz-desktop", "platform": "android",
              "signed_in_at": "…", "current": false}]}
```

`current` marks the caller's own sign-in. `state` is `live` (its sign-in
has a refresh token that works), `expired` (its sign-in's tokens all ran
out, though nobody removed it: shown as "Signed out (expired)") or
`removed`. `model_name` is the name an
Apple model code is sold under (`src/filing/apple_models.rs`); an Apple
code not listed there is the platform's word with the code ("iPhone
(iPhone18,1)", "iPad (iPad15,3)", "Mac (Mac16,12)"); any other model is as
sent. `model` is always the raw value. Devices removed more than 30 days ago are left out.
`POST /api/devices/{id}/revoke` revokes one device (`{"revoked": true}`;
one already signed out is marked removed the same way, and one already
removed is `404`); `POST
/api/sign-ins/{grant_id}/sign-out` ends one of the account's BIR app
sign-ins (its device too, if it has one), this app's own included,
answering `{"signed_out": true}` or `404` for another account's or an
unknown one. Both work for a banned account, as signing out does. The
account site lists the same two lists under **My devices**, with
**Remove** and **Log out**. A revoked device is refused everywhere: its signatures
fail, its sign-in is ended (tokens stop working), and a submission it
sealed can no longer be relayed.

### 5.2 Ticket

```http
POST /api/tickets            (signed)

{"tin": "000-123-453-00000", "form": "1701Qv2018", "period": "2026Q1",
 "payload_sha256": "<hex SHA-256 of the plaintext XML>",
 "email": "juana@example.com", "idempotency_key": "<1-100 chars>"}
```

`form`, `period` and `email` are the parts of the eBIRForms file name
`{TIN}-{form}-{period}#{email}#.xml`; the email is where BIR sends its
confirmation (the person's choice). Checks: the TIN can send on the
account (`403` with a code from section 1's Refusals), the device is live,
quotas (30 tickets an
hour per account and per device, 50 a day per TIN: `429 quota_exceeded`),
and idempotency:

- the same key for a different return (another TIN, form, period, email or
  content): `409 idempotency_mismatch`. A TIN removed and added again is the
  same TIN: the lines below apply, and an unused ticket from before stops
  working;
- the same key while its ticket is live and unused: the same ticket again;
- the same key after a send that may have reached BIR (`sending`, `sent`,
  `dry_run`, `unknown`): `409 already_submitted`;
- after a send that `failed` or `expired`, or one the filing record set
  aside (its unused ticket was taken over, see below, or the person marked it
  as not arrived, section 5.5): a new ticket.

**The filing record.** The optional field `"amended": true|false` says
whether the return is marked amended. The server keeps, for each TIN and
branch, which returns were filed: the form without its version, the period,
original or amended, and how the send stands, never an amount, a file name
or an email. A second return for the same form and period is found whichever
device or account of the TIN sent the first. `FILING_RECORD`
([section 7](#7-server-settings)) decides what then happens:

- `off`: nothing is recorded and `amended` is ignored.
- `warn`: the ticket is given, with
  `"warning": {"code","message","filing"}` beside it. The app shows it and
  asks before it sends.
- `refuse`: `409 {"error":{"code","message"},"filing":{…}}` and no ticket,
  but only for a second original of a form filed once for its period, where
  the app said `"amended": false` and the return on record is known to be an
  original too. Everything else is given with the warning, so an app that
  sends no `amended` is never refused.

| `code` | When |
|---|---|
| `already_filed` | It was sent, or the BIR's confirmation arrived |
| `maybe_filed` | A send of it broke off: the BIR may have it |
| `being_filed` | It has another ticket that still works, this device's own too, or is being sent now |
| `other_form_filed` | Another yearly income tax form was filed for that year, or is being filed: `filing.state` says which. A warning only |

`filing` is `{"form","period","amended","state","by","filed_at"}`: `state`
is `being_filed`, `maybe_filed`, `filed` or `confirmed`; `amended` is
`null` when not known; `by` is `you`, `owner` or `another_account`, never
who; `filed_at` is Unix seconds or `null`. The codes are not worth a retry
by the app itself, but for `being_filed`, after a few minutes. The same
ticket given again for its key carries no warning.

An amended return is never held back; once it was sent, a later original of
the same return is warned about, never refused. A ticket counts while it
works: not past its five minutes, and not when its device was removed. A send
that nothing ended for 10 minutes is `maybe_filed`. A device that asks again, with a
corrected file, takes over its own waiting ticket, and the owner takes over
one of an account the TIN is shared with: with `refuse` the ticket taken
over, and the sealed return waiting under it, can no longer be sent; with
`warn` both tickets work until they expire, so the app sends with the newest
alone. A return that is being sent is never taken over, nor is another form's. Test TINs, dry runs and lab
sends are never on record.

**Planned, not built yet**
([bir-uptime.md](bir-uptime.md#6-turns-queue-reports-and-scouts)): two
optional request fields, `"bir_turn": "t_…"` to spend a turn the server
gave in a queue report and `"bir_try_anyway": true` for a person's own Try
anyway (never an agent's); `"admission"` in the answer; and, under
`BIR_UPTIME=enforce`, tickets held with `503 bir_offline`, `bir_busy` or
`relay_paused`, or refused with `429 try_anyway_limited`. Today the server
ignores both fields, answers no `admission` and holds no ticket at any
`BIR_UPTIME` level.

Answer `201 {"ticket","jti","expires_at"}`. The ticket is a compact JWS,
`alg: EdDSA`, `typ: buwiz-ticket+jwt`, signed by the Gatekeeper and valid
for five minutes:

| Claim | |
|---|---|
| `iss`, `aud` | The Gatekeeper; `buwiz-sender` |
| `sub`, `account_id` | The account |
| `device_id` | The device that asked |
| `tin` | 14 digits |
| `form`, `period`, `email` | As asked |
| `payload_sha256` | As asked |
| `jti` | The ticket's id |
| `iat`, `exp` | Issued, expires (Unix seconds) |

### 5.3 Seal and submit

`GET /.well-known/buwiz-hpke.json` publishes the Sender's key:

```json
{"keys": [{"kid": "…", "kem": "DHKEM(X25519, HKDF-SHA256)", "kdf": "HKDF-SHA256",
           "aead": "ChaCha20Poly1305", "public_key": "<base64url, 32 bytes>"}]}
```

The app seals the plaintext XML with HPKE (RFC 9180) base mode, that suite,
`info = "buwiz-submission-v1:" + jti` and empty `aad`, and posts:

```http
POST /api/v2/submissions     (signed)

{"ticket": "<ticket>",
 "envelope": {"kid": "…", "enc": "<base64url encapsulated key>", "ct": "<base64url ciphertext>"}}
```

The Gatekeeper checks the ticket's signature and expiry, that it was
issued to this account and device, and spends it: a second use is
`409 ticket_used`, an expired one `403 ticket_expired`, a forged one
`403 ticket_invalid`, another device's `403 ticket_mismatch`. If the TIN
stopped being able to send since the ticket (paused, ended), it answers
with that refusal (section 1) and the ticket is not spent. It stores the
envelope as it came and answers `201` with the submission (`relay_path`
included).

### 5.4 Relay

Before it asks for a ticket, a v2 app fetches the **relay trust list**,
`GET /.well-known/buwiz-trust.json`: a compact JWS (`alg: EdDSA`,
`typ: buwiz-trust+jwt`, `kid`) over

```json
{"hosts": ["host:port", …],
 "sealing_keys": [<entries of /.well-known/buwiz-hpke.json "keys">],
 "receipt_keys": [<Ed25519 JWKs of the Sender's receipt keys>],
 "iat": 1767225600, "exp": 1798761600}
```

It is signed **offline** with the trust key (`buwiz-trust-sign`, see
[deploy.md](deploy.md)); this server never holds that key and only serves
the blob in `TRUST_LIST_JWS` (`503 trust_list_missing` without one). The
app pins the trust public key and checks signature, `typ` and `exp`; no
valid list means no send. Then:

- the pipe may open exactly the listed `host:port` pairs; anything else is
  `refused`;
- the app seals only to the sealing key `/.well-known/buwiz-hpke.json`
  names as current **if** the list carries that `kid` with the same key;
  otherwise it seals nothing and asks for no ticket;
- receipts are verified only against the listed receipt keys.

So a compromised Gatekeeper can't widen where an app connects, can't make
it seal to a key of its own (and read the return), and can't forge "Sent".
`/.well-known/buwiz-hpke.json` and `/.well-known/jwks.json` stay, unsigned,
for v1 clients and to name the current key; v2 apps trust neither alone.

Then it opens `relay_path` as in section 2, with the bearer token **and** a
device signature over `GET` and the path. The frames are those of section 2.

For a v2 submission the Sender, before anything reaches the network:

1. verifies the ticket (Gatekeeper's key, `typ`, `aud`, expiry) and that
   it has not used it before;
2. opens the envelope with `info` bound to the ticket's `jti`;
3. checks SHA-256 of the XML against the ticket;
4. checks the XML's own TIN, form and year (and quarter, when ticked)
   against the ticket;
5. sends it under the file name built from the ticket.

Any failure ends in `result` `failed` with the reason. A v2 submission gets
one attempt: after `failed`, ask for a new ticket and send again. `unknown`
and `sent` mean as in section 3. The receipt carries the ticket's `jti`.

### 5.5 The filing record

What the server keeps of filed returns ([section 5.2](#52-ticket)), read by
the app (scope `app` only), so that every device of an account shows the
same. While `FILING_RECORD` is `off` the lists are empty. Test TINs are
never on it. 120 calls in 10 minutes per sign-in, then `429 rate_limited`.

```json
GET /api/filings?since=<next of the last read>

{"filings": [{"id": "…", "ticket": "…", "tax_profile_id": "…", "form": "1701Q", "period": "2026Q1",
              "amended": false, "state": "filed", "by": "you",
              "until": null, "filed_at": 1777777777, "changed_at": 1777777777}],
 "next": "…", "more": false, "from_start": true}
```

- Oldest change first, 100 a page. With `more` true read again at once with
  `next`; else keep `next` (it may be `null` while the record is off) for
  the next read. A filing may come twice: keep the newest by `id`.
- `from_start` true: this page begins the list, and what the app holds is
  replaced by it and the pages that follow. So it is without `since`, and
  when what the account may read changed since that `since` was given (a TIN
  added, active or gone, a share begun or ended, the firms' setting): the
  server then starts over by itself. `next` is opaque.
- `form` is without its version, `period` as a ticket writes it, without the
  clock of 0605 and 2200S and without `V1` to `V99`.
- `ticket` is the `jti` of the ticket it was sent with, for a filing of this
  account's own; `null` for another account's, and where none is known. By it
  the app finds its own return.
- `amended` is `null` when not known. `by` is `you`, `owner` or
  `another_account`.
- `state` is `being_filed`, `filed`, `confirmed` (the BIR's email arrived),
  `maybe_filed` (the send broke off) or `not_filed`. `being_filed` with an
  `until` in the past counts as `not_filed`: a ticket nothing came of. An app
  shows a state it does not know as "check with the BIR", never as not filed.
- The owner reads all of an active TIN's filings, also what a firm filed for it
  as for a client before the TIN was active ([section 10](#10-sharing-a-tin-ask-to-file-invites-and-grants)):
  they are there from the first read, with `by` `another_account`, whatever the
  owner answers about the firm. The firm goes on reading those it sent. From then on a
  ticket of the owner and of a firm that waits for the answer is held against
  all of them. After `not_hired` those of that firm read `"not_hired": true` for
  the owner; the field is there only then. A firm that deletes its account leaves
  them with the owner; before there is one they go with the account. An account the TIN is shared
  with, to view or to file, reads what it sent itself and those of the forms the
  share allows it, on a `managed` share all. A share of the whole TIN names no
  forms: there it reads the others' only with `FILING_RECORD_FIRMS=on`. When
  the share ends it reads none. At a ticket it is also told of another yearly
  form filed in place of the one it asks for.
  A share counts while both accounts have the TIN live and the owner's
  account is not banned. The filings of a TIN that left the owner's account are kept unseen until the account is
  deleted, and count again when the TIN is added again.

`GET /api/tax-profiles/{id}/filings?form=1701Qv2018&period=2026Q1`, with the
`form` and `period` of a ticket request, answers `{"filings":[…]}` with
those that count for this return now, a yearly income tax form that replaces
it too, newest first. `404` for another account's row, `400 bad_return` for
texts no form writes.

`POST /api/filings/{id}/not-arrived` (no body): the person says that a
`maybe_filed` send never reached the BIR. It becomes `not_filed` and the
return can be filed again, also with the same `idempotency_key`:
`{"filing":{…}}`. A send the server lost counts as `maybe_filed` after 10
minutes. Only the owner of the TIN and
the account that sent it; `404` for anyone else, `409 not_maybe_filed` for
another state. The app asks first whether the BIR's email came, and never
calls it by itself. A letter of the BIR's that arrives later still makes the
filing `confirmed`.

### 5.6 Returns kept online

The app's own saved returns, drafts and filed ones, so that every device
signed in to an account has them (scope `app` only). `RETURNS_ONLINE`
([section 7](#7-server-settings)) says for whom; for anyone else every call
but the deletes answers `403 returns_off`, and the app keeps its returns on
the device as before.

**Turning it on.** `PUT /api/returns` with `{"on":true}`, once the person
turned it on in the app, answers `{"on":true}`; it holds for the account, on
every device. Before that, and after the person stopped, every save answers
`403 returns_not_on`: a device that gets it shows the switch as off and does
not turn it on by itself. `GET /api/returns` has `"on"` beside the list.
Where the list also has `"facts"`, true or false, the tax facts of each year
([section 9](#the-facts-of-a-year)) can be kept too: an app that names them beside the
question sends `{"on":true,"facts":true}`, and an app that finds `"on": true` and
`"facts": false` may ask once for them alone. Left out, `facts` changes nothing; stopping
takes it back. Taken back, the facts are deleted at once, and the list of forms of each
tax profile too where sharing by form is not offered to the account.
`{"on":false}` stops and leaves what is stored, to be read and deleted;
`DELETE /api/returns` stops and deletes all of it here, and nothing on a
device: its marks say `"stopped": true`, and an app that reads one keeps its
own copy, forgets that it was online and, once returns are on again, saves it
on the mark's version. Both work at any time, without a limit. With `RETURNS_ONLINE_START=on` an account whose person has
not chosen yet counts as turned on: `"on"` is then `true` from the start, and
who stopped stays stopped.

**Its cover.** Where `RETURNS_ONLINE` is `on`, an account is covered from its
sign-up, or from the day it was turned on for one that was there before. No
cover ends unless `COVERS_END` is `on`. For an account whose cover ended, while
returns with content are stored: `GET /api/returns` answers `200` with `"on":
false` and `"can_start": false`, each return can be read, and the drafts others
keep for it too; deleting works, and so does `{"on":false}`; a save and
`{"on":true}` answer `403 returns_off`. With nothing stored, marks aside, the
list answers `403 returns_off` too. `can_start` left out means true: with false
the app does not ask the person and does not offer to turn it on. What the
person chose is kept, and holds again with a new cover.

```json
PUT /api/returns/{id}

{"tax_profile_id": "…", "form": "1701Qv2018", "period": "2026Q1", "state": "draft",
 "version": 0, "content": {"record": { … }, "form": { … }}}
```

- `id` is a UUID the app makes once for a return and keeps on every device.
  It is unique in its account alone.
- `content` is 512 KB at most (`413 return_too_large` with `limit`, for a body
  of any size) and
  holds `record` and `form`, once the return is filed also `filed`, and
  nothing else. `form` is the form's own boxes, which the server does not
  read. The other two hold only the names in `filing/returns.rs`: when it was
  made and changed and what the profile filled in; when it was sent and
  confirmed, the file that was sent, and `paid` (below). What belongs to one device, such as
  its queue, its tickets and receipts, the way a send stands or a path, has no
  place in any of them. Any other name, even an empty one, is
  `400 device_field` with `field` (`"form.relay_pending"`), and so is
  `filed` in another `state`.
- `filed.paid`, `{"paid":true|false,"changed_at":"<time>"}`, is the person's own
  mark that the tax was paid, and may be left out. It proves no payment.
  Another shape is `400 bad_paid`. Changing it alone is a new version like any
  other. A payment receipt's path stays on its device.
- `state` is `draft`, `queued` or `filed`, for the lists of other devices.
  Nothing is ever sent because of it, here or on another device.
- `version` is the version this one was made from, `0` for a new return. The
  answer is `200 {"return":{…},"same_return":[…]}` with the new version.
  On another version than the stored one it is `409 version_conflict` with
  the stored return, content too, as `current`: the app merges or asks, then
  saves again on that version. `current` with `"deleted": true` means that
  the return was deleted on another device; with `"stopped": true` too, that
  only its online copy went (below).
- `409 not_stored` for a `version` above `0` of a return that is not online
  any more, mark and all: long deleted, or its TIN was off the account for 30
  days. The device may hold the only copy: the app keeps it and asks, and
  saves it as new, with version `0`, if the person wants it.
- `same_return` names other saved returns of the same TIN, form and period,
  made on another device before the two met. Both stay; the app asks.
- `404` for a TIN that is not on the account, and `403 tin_not_verified` for
  one that is neither verified on it nor shared with it by a live share: its
  returns stay on the device until then.
- A saved return keeps its TIN and form (`409 another_return`): one for
  another TIN or form is a new return with an id of its own.
- `409 too_many_returns` past 2,000 for one TIN, or 6,000 with the marks of
  deleted ones; `409 storage_full` past 256 MB for the account.

`GET /api/returns?since=` answers `{"returns":[…],"next","more","on"}`, read as
the filings of [section 5.5](#55-the-filing-record), 200 a page, without the
content: `{"id","deleted":false,"tax_profile_id","form","period","state",
"version","size","handed_over","changed_at"}`, or for a deleted one `{"id","deleted":true,
"stopped","version","changed_at"}`: with `stopped` false the return was deleted
and goes from every device, with `stopped` true the devices keep it. The list
starts over by itself when the account's TINs changed; there is no
`from_start`, as only a mark takes a return away, never its absence.
`GET /api/returns/{id}` answers one with its `content`.

`DELETE /api/returns/{id}?version=` drops the content at once and leaves the
mark for 90 days; a deleted one is deleted already, one marked `stopped`
becomes a deleted one, and another version is
`409 version_conflict`. A deleted id stays that TIN's and form's while its
mark is kept.

3,000 reads in 10 minutes per sign-in, 2,000 saves an hour per account and as
many deletes of one return beside them, then `429 rate_limited` with
`Retry-After`. The changes of an account take turns: one that waited five
seconds answers `503 busy`, to be tried again a few seconds later. So an app
sends its first upload one return after the other.

A return is sealed at rest with AES-256-GCM, with a key of its own made from
the document key; the account, the id and the version are the associated
data, so it cannot stand in for another. Readable beside it are the TIN, form,
period, state, size and times. A return belongs to the account that saved it: an
account a TIN is shared with keeps its own, which the owner does not read.
What it filed for the owner it hands over, and it views the owner's as far as
the owner chose, both below. The returns of a TIN that left the account are not listed, and are
deleted 30 days later unless it was added again; an account's go with it at
once.

**A return filed for the owner.** An account that files for a TIN shared with
it hands the owner the whole return, once it went to the BIR:

```json
PUT /api/filings/{id}/return

{"content": {"record": { … }, "filed": {"submitted_payload": "…"}, "form": { … }}}
```

- `id` is the filing's in [section 5.5](#55-the-filing-record). The answer is
  `200 {"handed_over":true}`, also when it was handed over before: what the
  owner changed or deleted since stays as it is.
- The return is then the owner's own, as if the owner had saved it: `filed`,
  with the filing's id as its id, version 1 and `"handed_over": true` in the
  owner's list, where every other return has `false`. It counts against the
  owner's space and stays when the share ends. The account that filed it reads
  it there only as far as the owner shows returns; its own copy is its own
  affair.
- `content` is as in a save. `filed.submitted_payload` must be the very file
  that was sent (`409 not_what_was_sent`). The server sets the form, the
  period and `filed.submission_filename` from the send and drops every other
  field of `filed`: the times are the filing's, and whether the tax was paid is
  the owner's to mark.
- **`form` and `record` are the filing account's word.** The server cannot
  hold them against the file, so the owner's app does, each time it takes such
  a return: it writes the BIR file from `form` with its own writer, for the
  TIN, form and period of the return itself, and compares it with
  `submitted_payload` byte for byte. The same: what the file holds is proved,
  and the return opens as any other. Different: the app shows the fields of
  the file alone, read only, and says that the rest does not match. What the
  file does not hold is marked as the filing account's word in both cases.
- The owner may have a draft of the same return: both stay, and the owner's app
  looks for that itself, by form and period.
- `409 not_filed` for a filing that is
  neither `filed` nor `confirmed`.
- It lands only while the **owner** keeps returns online:
  `403 owner_takes_none` otherwise, and the owner has the filing record alone.
  It is the same answer when the owner has no room for a return of the largest
  size, and the list below then leaves the owner's filings out too: the two
  cases cannot be told apart. That the owner keeps returns online, with room,
  the filing account can tell; how many, which and when it cannot. What the filing
  account chose for its own returns does not matter.
- **Only after the filing person's yes.** `PUT /api/tax-profiles/{id}/gives-owner`
  `{"on": true}` on the account's own row, one that is shared with it for filing or was a
  client's whose owner answered, answers `200 {"gives_owner": true}`. The app asks when a person accepts such a
  share and beside Queue, in words like "The owner of this TIN also gets a copy of this
  return if they keep returns online." Before it, and after `{"on": false}`, the list below
  is empty for the TIN and a hand-over is `404`. The yes is for the TIN's owner of that time: a new owner is a new
  question. It covers what was filed before it; a no is always taken, and what was given
  stays. The row in `include=all` has
  `"gives_owner": true` or `false` where `HAND_OVER` offers this and the row files, or
  filed as for a client, for an owner who is there; without the field the app asks nothing. `403 hand_over_off`, and nothing
  listed or taken, where it is not offered.
- Each hand-over is in the share's record (`return_given`).
- **A client's returns.** What a firm filed for a TIN as for a client is handed over
  too, once its owner answered `manage`, `forms` or `end`: every form, with or
  without a share. Never before the answer, nor after `not_hired`. The firm's
  app reads the list below from the start when its row stops being `managed`.
- `404` for a filing that this account did not send, that is not for another
  owner, or whose share ended or no longer lets it file.

`GET /api/filings/to-hand-over?since=` lists the filings that wait for this,
as `GET /api/filings` does: those of owners who keep returns online now. The
app reads it from the start, without `since`, when it starts and after a send,
and hands over those it still has, found by `ticket`. A dry run and a send of
a test TIN are never among them: they are not on record. So a return filed before the owner turned
returns on follows later, while the share lives, also when the owner removed
the TIN and added it again since. It has the limit of the filings; handing
over counts as a save.

**What another account of a share may view.** The forms the owner allowed it,
at any level, and all of them on a `managed` share
([section 10](#grants)). A share of the whole TIN shows none, whatever its role:
its owner was never asked about viewing. While the owner keeps no returns
online nothing is shown; what the share allows holds again after a new start.

The other account reads on its **own** row:
`GET /api/tax-profiles/{id}/owner-returns?since=` lists them as `GET
/api/returns` does, and `…/owner-returns/{return_id}` answers one with its
content. Drafts of a shown form are among them. There is no call that changes
or deletes them. `404` when nothing is shown, the share ended, or the form is
not shown: a return that is not shown reads as one that does not exist. When
`access` on its row changes or goes, the app drops the copies it no longer
may view. The list starts over by itself when what is shown changed. A mark
in it, `stopped` or not, takes the copy away here. A `404` ends the place in the list too: the app
drops the copies and its `since`, and reads from the start when the list is
there again.

**A draft for the owner.** For a form at `prepare` or `file`, and any on a
`managed` share, the other account can keep its draft in the owner's account
while the owner keeps returns online, on its own row:

```json
PUT /api/tax-profiles/{id}/owner-drafts/{draft_id}

{"version": 0, "form": "1701Qv2018", "period": "2026Q1", "content": {"record": { … }, "form": { … }}}
```

- `draft_id` is a UUID of the app's own for the return; `version` and
  `content` are as in a save of one's own draft, and so are the refusals of
  both, `409 version_conflict` with `current`, `409 not_stored` and `409
  another_return`. The answer is `{"draft":{"id","deleted":false,
  "tax_profile_id","form","period","version","size","changed_at"}}`.
- `GET` answers it with its `content`, for another device of that account.
  `DELETE …?version=` takes back the version the app knows, `409
  version_conflict` with `current` for another; both sides then read `{"id","deleted":true,
  "version","changed_at"}`.
- `"takes_drafts"` in `shared` on the row says whether the owner takes one
  now; it is there where the share lets a form be prepared. `403
  owner_takes_none` when the owner keeps no returns online or has no room: the
  two cannot be told apart. One that is kept already can change while the room
  lasts. Drafts of others have room of their own, 500 for one
  TIN and 64 MB for the account, and never use up the owner's.
- `403 form_not_shared` with `form` for a form it may not prepare; `404` where
  the share ended, and for reading or taking back a draft whose form went lower.
- `410 owner_removed` once the owner deleted it: the app sends it no more.
- When its return was filed and handed over, the draft goes by itself, where
  exactly one of that account's drafts has its form and its whole `period`. The
  app takes any other back itself.

The owner reads them with `GET /api/returns/from-firms?since=`, paged as `GET
/api/returns`, and `…/from-firms/{draft_id}` with the `content`. Each has `"by":
{"grant_id","email"}`, `email` null once that account is gone, and `"ended"`:
true once the share ended or no longer lets the form be prepared, with
`grant_id` null. Such a draft stays, and nobody changes it. The list starts
over by itself when that changes. The owner cannot change one; `DELETE
…/from-firms/{draft_id}` deletes it for good, also while returns are off, and
`DELETE /api/returns` deletes them with the owner's own. They are never among
the owner's returns, and no other account of a share sees them.

## 6. The Sender

The Gatekeeper reaches the Sender at `SENDER_URL` and presents
`Authorization: Bearer $SENDER_SECRET`:

- `GET /internal/public`: `{"receipt_keys":[JWK],"hpke":{…}}` (also what
  `buwiz-sender public` prints, for `buwiz-trust-sign`), which the
  Gatekeeper serves as `/.well-known/jwks.json` and
  `/.well-known/buwiz-hpke.json`.
- `GET /internal/relay` (WebSocket): the Gatekeeper sends one job as a text
  frame, `{"kind":"v1",…}` with the XML it kept or `{"kind":"v2",…}` with the
  ticket and envelope, then forwards the app's frames both ways until the
  Sender's `result`, which it records. If the app goes away, the Gatekeeper
  closes the Sender's streams and waits up to 60 s for its outcome.
- The Sender's first text frame on that socket is
  `{"type":"sender","mode":"live"}` (`live`, `lab` or `dry_run`: the mode
  it sends this job in, its `BIR_RELAY_MODE`, or `dry_run` for a test
  TIN's job), before any `open`. The Gatekeeper reads the mode for
  its record of the try ([bir-uptime.md](bir-uptime.md#14-the-per-try-record))
  and never forwards this frame to the app, whatever its other fields
  hold. The two processes ship from one build and restart together; a try
  without the frame is recorded with mode `unknown`, like a lab try: no
  class, never counted, nothing told to the app.
- `GET /internal/relay/reserved` (WebSocket): the same, for a test TIN's
  job (its root is reserved, `TEST_ROOTS`) and only for that. The
  Gatekeeper sends a test TIN's job only here. A Sender from before
  reserved roots has no such route, so the Gatekeeper cannot connect, the
  job never leaves it, and the try ends "the sending service is not
  reachable; try again later". The Sender refuses a test TIN's job on
  `/internal/relay`, and any other job here: after its `sender` frame it
  ends with a `failed` result and sends nothing. On either route the
  `sender` frame says `dry_run` only for a job that reads as a test TIN's.
  That includes a v2 job whose ticket does not check but names a test TIN
  (read unverified, for the frame only), so such a job ends with the
  ticket's own reason. Any other job's frame says the Sender's mode.
- For a test TIN's job the Gatekeeper also checks the Sender, by an
  allow-list. Its first text frame must be the `sender` frame saying
  `dry_run`; the only frame after it must be the `result`, `dry_run` or
  `failed`. A `dry_run` result must carry a receipt whose `mode` and
  `status` both say `dry_run`; a receipt on a `failed` one must say mode
  `dry_run`. The app hears that
  result as the Gatekeeper writes it, not as it came. Any other frame (an
  `open`, binary, any other type, a frame with two `type` keys) ends it:
  the Gatekeeper closes the Sender's socket, forwards nothing of it to the
  app, and ends the try `failed`
  with "the sending service would not make this test send a dry run; try
  again later" (v1), or "...; ask for a new ticket and send again later"
  (v2, whose ticket is spent). An older Sender that knows fewer reserved
  roots is stopped this way too.

Without `SENDER_URL`, a development server runs a Sender in its own
process. A public deployment (`https://` `ACCOUNT_ORIGIN`) refuses to start
without `SENDER_URL`.

## 7. Server settings

Gatekeeper (`buwiz-cloud`):

| Variable | |
|---|---|
| `TICKET_SIGNING_KEY` | Base64 32-byte Ed25519 seed that signs tickets. Required on public deployments. |
| `SENDER_URL` | `http(s)://host:port` of the Sender on the private network. Required on public deployments. |
| `SENDER_SECRET` | Shared with the Sender, 32+ characters |
| `TRUST_LIST_JWS` | The offline-signed relay trust list served at `/.well-known/buwiz-trust.json` |
| `BIR_UPTIME`, `BIR_UPTIME_UPLOAD_PORTS` | The BIR uptime record and sign: [bir-uptime.md](bir-uptime.md#13-server-settings) |
| `TIN_PUSH_SECRET` | HMAC key of the mail server's pushes, 32+ characters ([section 11](#11-bir-confirmations-from-the-mail-server-s4)). Unset, the push answers `503 not_ready` |
| `TIN_MAIL` | Who has Mail, the TIN's Buwiz address and copies (design D47, [section 14](#14-mail)): `off` (default), nobody; `test`, practice accounts have Mail with their test TIN's box, and nobody's TIN list has an address (`confirmation_email`) or a copy; `staff`, also accounts with a staff role, `ADMIN_EMAILS` included, with their address and copies; `on`, everybody. In all three a practice account has its test TIN's box alone, which names that TIN's address, and its TIN list has none. Another value stops the start. Receiving never depends on it |
| `FILING_RECORD` | What a return that is on record already does to a ticket ([section 5.2](#52-ticket)): `off` (default), `warn` or `refuse`. Another value stops the start |
| `FILING_RECORD_FIRMS` | `on`: an account a whole TIN is shared with is told of the owner's and others' filings too. `off` (default): only of its own. A share by form tells of its forms in either |
| `YEAR_FACTS` | Whose app keeps the tax facts of each year on the account ([section 9](#the-facts-of-a-year)): `off` (default), nobody's but for a share by form with the owner's yes; `test`, accounts with the test label but for practice accounts; `on`, everybody's but theirs; in both only once the person said yes to them with returns kept online (`RETURNS_ONLINE_START` does not count). Another value stops the start |
| `CLAIM_PERSON` | `on`: a personal TIN's claim takes the details of its person ([section 8.1](#81-read-one-row)), and staff check claims with the BIR. `off` (default): the site does not ask for them, a `person` an app sends is checked and not kept, and `verification.person` stays null; a claim that has them, or was sent back for them, from while it was on still takes them. Another value stops the start |
| `SHARING_WORDS` | Whether a suggestion may carry a note and an account may name itself for owners ([section 10](#10-sharing-a-tin-ask-to-file-invites-and-grants)): `off` (default), none is taken and an owner reads the email address alone, or `on`. Those taken before it went off again stay as they are. Another value stops the start |
| `HAND_OVER` | Whether returns filed for a TIN's owner are given to the owner whole, once who filed them agreed ([section 5.6](#56-returns-kept-online)): `off` (default), nobody's; `test`, between accounts with the test label but for practice accounts; `on`, everybody's but theirs. Another value stops the start |
| `CHANGES_MAIL` | Which owners get the daily mail about changes on a managed share ([section 10](#10-sharing-a-tin-ask-to-file-invites-and-grants)): `off` (default), nobody; `test`, accounts with the test label but for practice accounts; `on`, everybody but them; in each only where `SHARING_FORMS` is on for the account. Another value stops the start |
| `RETURNS_ONLINE` | Whose returns are kept online ([section 5.6](#56-returns-kept-online)): `off` (default), nobody's; `test`, accounts with the test label but for practice accounts; `on`, everybody's. Another value stops the start |
| `RETURNS_ONLINE_START` | `on`: an account keeps returns online until its person stops it. `off` (default): only once its person turned it on |
| `COVERS_END` | `on`: an account whose cover ended keeps no new returns online ([section 5.6](#56-returns-kept-online)). `off` (default): no cover ends |
| `SHARING_FORMS` | Who may ask, answer, invite and share form by form, and is told what a share allows ([section 10](#10-sharing-a-tin-ask-to-file-invites-and-grants)): `off` (default), `test` (accounts with the test label) or `on`; never a practice account. What a share allows holds in every setting. Another value stops the start |
| `MANAGED_TINS` | Who may file for clients whose TIN no account has proven ([section 10](#clients-of-a-firm)): `off` (default), `test` (accounts with the test label) or `on`; never a practice account. The server does not start with it on for more accounts than `SHARING_FORMS`, by which an owner answers. Off also stops the sends for the clients there are. Another value stops the start |
| `TIN_TEST_SENDER` | The one address whose mail to a test TIN is kept, as a test letter (design D53, [section 11.2](#112-the-answers)): one plain address, never one at `bir.gov.ph`; another value stops the start. Unset, a test TIN takes no mail. The mail server has the same value |

Sender (`buwiz-sender`):

| Variable | |
|---|---|
| `SENDER_HOST`, `SENDER_PORT` | Where it listens (`127.0.0.1:3009`) |
| `SENDER_SECRET` | As above |
| `TICKET_PUBLIC_KEYS` | Comma-separated base64url Ed25519 public keys of the Gatekeeper's ticket keys |
| `SENDER_HPKE_KEY` | Base64 32-byte X25519 private key returns are sealed to (lab, live) |
| `RECEIPT_SIGNING_KEY` | Base64 32-byte Ed25519 seed that signs receipts (lab, live) |
| `RECEIPT_ISSUER` | `iss` of receipts (default `ACCOUNT_ORIGIN`) |
| `BIR_RELAY_MODE` | `dry_run` (default), `lab` or `live` |
| `BIR_IAF_PASSPHRASE` | IAF encryption passphrase (lab, live) |
| `BIR_DISPATCHER_PASSPHRASE` | Unwraps dispatcher answers (live) |
| `BIR_SSH_HOST_KEYS` | Comma-separated `SHA256:…` fingerprints accepted for upload servers (lab, live) |
| `BIR_SFTP_HOSTS` | Comma-separated upload hosts the dispatcher may name. No default; required in live, where the Sender refuses to start without it. |
| `BIR_LAB_SFTP` | `user:password@host:port` of a test SFTP server (lab) |

The ticket public key is the Ed25519 public half of `TICKET_SIGNING_KEY`,
base64url without padding.

On EC2 each process reads its own file: the Sender's holds what it reads,
the Gatekeeper's every other setting, and both have `SENDER_SECRET`,
`ACCOUNT_ORIGIN` and `RUST_LOG`. The Sender runs as its own user ([deploy.md](deploy.md#its-own-user-and-settings-file)).

The `BIR_*` settings other than `BIR_RELAY_MODE` take effect only in a
build with the `bir` feature. The values for live (the upload hosts) are
in the BIR relay's private docs.

Upload-server host keys come only from real sends; nothing in Buwiz scans
or probes the BIR's servers for one (no `ssh-keyscan`). The SSH server
offers its key in the handshake, before encryption starts, so the
Gatekeeper reads it from the bytes it bridges and records it in
`bir_host_keys` ([bir-uptime.md](bir-uptime.md#143-the-table)), with the
day keys of the account and network that saw it, their key period, and
whether the Sender went on to complete the key exchange in that try. When
BIR rotates its key, uploads stop with "host key is not pinned" (the
Sender's log shows the fingerprint too) and the new key shows up there.

**A sighting is information only, never grounds to pin a key.** The bytes
it is read from are relayed by the user's own app, so any app can forge
one, and the day keys of different key periods cannot be compared, so
sightings are counted only within one key period. To pin a new key an
Admin needs a second source the owner trusts that does not pass through
the relay: for example the key the official eBIRForms client ships, or a
BIR notice. A key is never obtained by connecting to the BIR from a Buwiz
machine.

## 8. Papers from the app (S1)

How a Buwiz app verifies a TIN without the website: the papers of one of
the account's own tax profiles, uploaded kind by kind, sent for review,
and read back until staff decide — plus the one-time phone link that lets
a desktop's owner photograph the papers with a phone. The binding design
is `docs/design/1.0.1-account-profiles.md`; where this section disagrees
with it, this section changes. One `tin_claims` row is one tax profile;
its `id` is the one the TIN list already gives (`GET
/api/tax-profiles?include=all`), and it is always the caller's own row:
every other id is `404 not_found`, the same body as an id that does not
exist. A row is still created by `POST /api/tax-profiles` (section 8.6);
there is no second create endpoint.

Every endpoint here is the BIR app's alone (`Bearer::require_app`): a
token of any other scope gets `403 insufficient_scope`. Errors have the
shape `{"error":{"code":"…","message":"…"}}` with a code from the closed
list of section 8.7. Times are integers, Unix seconds. Types are judged
from the file's bytes, never the headers: `selfie` takes an image only
(JPEG, PNG, WebP, HEIC); every other kind an image or a PDF. At most 10 MB
a file. The kinds are the stored ones: `tin_id`, `selfie`, `national_id`,
`form_2303`, `government_id`, `authority`; `supporting` stays on the
website. One paper per kind: uploading a kind that has one replaces it.
No endpoint returns a paper's bytes.

A practice account (a store reviewer's, signing in with a fixed code) can
read everything here, but every write — papers, send-for-review, hand-off —
is `403 account_practice`: Buwiz never reviews or shares for a practice
account, and the app pretends, as it does for sends. A test TIN takes no
papers and no hand-off: `400 test_tin`.

### 8.1 Read one row

```http
GET /api/tax-profiles/{id}
```

Answer `200 {"profile": …}`: the row exactly as `include=all` lists it
(the same builder, so the list, this read and the gate never disagree),
plus a `verification` object:

```json
{"profile": {
  "id": "…", "tin": "123-456-789-00000", "status": "needs_fix",
  "registered_name": "SANTOS, ANA MARIE", "verification": {
    "required": ["tin_id", "selfie"],
    "required_if_company": ["authority"],
    "documents": [
      {"kind": "tin_id", "filename": "id.png", "content_type": "image/png",
       "size_bytes": 81234, "sha256": "<hex>"}
    ],
    "fix": {"reasons": [{"code": "blurry", "label": "Blurry photo",
                         "message": "A photo is too blurry to read."}],
            "note": "Retake it in daylight."},
    "person": {"first_name": "Ana Marie", "middle_name": "Reyes",
               "no_middle_name": false, "last_name": "Santos",
               "name_suffix": "none", "gender": "female",
               "birth_date": "1990-01-15"}
  }
}}
```

- `required` is the claim kind's rule: `["tin_id", "selfie"]` personal,
  `["form_2303", "government_id"]` business. `required_if_company` is
  `["authority"]` on a business row (proof of authority for a 2303 in a
  company's name — the server cannot tell, so the app asks it when the
  taxpayer type is not individual, and staff send the claim back with
  `authority_missing` as today) and `[]` on a personal one.
- `documents` lists the papers present, one shape everywhere (the same
  object 8.2's answer returns); a kind missing from it has no file.
  `supporting` papers attached on the website are listed too — the app
  sees them, though it cannot add one.
- `fix` is null unless the row is `needs_fix`; then the reason codes are
  `blurry`, `name_mismatch`, `wrong_document`, `tin_mismatch`,
  `authority_missing`, `person_details_missing`, each with the label and message staff picked, and
  `note` their own words (may be empty).
- `person` is what the claim carries about the person behind a personal
  TIN, or null: none was sent, it is a business TIN, or the claim was
  decided (the details go with the papers).
  - `first_name`, `last_name`: up to 200 bytes each. `middle_name` the
    same, or `no_middle_name` `true`: one of the two, never both.
  - `name_suffix`: `none`, `jr`, `sr`, `i`, `ii` or `iii`.
  - `gender`: `male` or `female`. `birth_date`: `YYYY-MM-DD`.
  - It is apart from the synced details of section 9: sending one never
    changes the other.
- A row that ended answers too, as `rejected`, `withdrawn`, `removed` or
  `revoked` (`can_send` false, `next` `wait`).
- Reads count toward the TIN list's limit per sign-in: 120 in 10 minutes.

### 8.2 Add or replace a paper

```http
PUT /api/tax-profiles/{id}/documents/{kind}
Content-Type: image/png

<file bytes>
```

- `kind` unknown is `404 not_found`; a kind the row's kind of TIN does not
  take is `400 wrong_documents`, and so is `supporting` — those papers
  stay on the website.
- The row must be open — `unverified`, `pending` or `needs_fix`; anything
  else is `409 files_locked`. Every write audits: `file_added`,
  `file_replaced` or `file_removed` from source `app` (`handoff` for the
  phone).
- Papers on an `unverified` row are **drafts**: they never reach the staff
  queue until the row is sent for review, and the hourly upkeep deletes
  them, row and object, 30 days after upload. The privacy policy says so.
- Refusals: `413 file_too_big` over 10 MB; `400 file_type` when the bytes
  are no scan or photo, or a PDF selfie (a selfie is never a PDF).
- A kind that already has a paper is replaced and the old file is deleted
  at once, row and object. Answer `200`:

```json
{"document": {"kind": "tin_id", "filename": "id.png",
              "content_type": "image/png", "size_bytes": 81234,
              "sha256": "<hex>"}}
```

- The optional `?filename=id.png` names the file (the kind's name
  otherwise), through the same cleaning the website's names get. The
  stored type is always the sniffed one, never a header's. Writes are
  limited per sign-in: 60 in an hour, removals included.

### 8.3 Remove a paper

```http
DELETE /api/tax-profiles/{id}/documents/{kind}
```

Same ownership, openness and kind rules. On a `pending` or `needs_fix`
row a required kind is never removed (`409 file_required`); replace it
instead. On an `unverified` row any draft may be removed. Answer
`200 {"removed": true}`; a kind with no paper answers the same.

### 8.4 Send for review

```http
POST /api/tax-profiles/{id}/send-for-review
Content-Type: application/json

{"registered_name": "SANTOS, ANA MARIE", "trade_name": null}
```

Papers are never "submitted" — a submission is a return. The body is
optional; either name may be sent alone or both omitted, and they are the
only way a name changes once the row is not `unverified` (staff sent it
back for `name_mismatch` or `tin_mismatch`).

- On an `unverified` row: every required paper must be present, then the
  row becomes `pending` and OCR reads it. Missing papers answer `409`
  `need_tin_id`, `need_selfie`, `need_2303` or `need_id`.
- On a `needs_fix` row: the same, and something must have changed — a
  paper added, replaced or removed, or a name in the body. Nothing
  changed: `409 fix_needs_change`. Sent back for `blurry` or
  `wrong_document`, a paper must have been added or replaced since: a
  name alone answers `409 fix_needs_change` too, with its own message.
- `person` in the body replaces the claim's (section 8.1), whole or left
  out; a different one counts as a change on a `needs_fix` row. Sent back
  for `person_details_missing`, a row that has none answers `409
  person_details_missing` until one is sent.
- Names: a name left out of the body is unchanged; `trade_name` null or
  empty means none (the same rule S2's details keep).
- On a `pending` row: `409 claim_already_pending`; on any other status
  `409 files_locked`. At most 10 sends a sign-in in an hour.
- Answer `200 {"profile": …}` (section 8.1).

### 8.5 The phone hand-off

A desktop has no camera; the phone does. The app asks for a one-time
link and shows it as a QR of the full link — there is no short URL — and
the owner opens it on the phone —
no sign-in there — photographs the missing papers into the row and taps
Done. The app polls `GET …/handoff` below alone: its `received` tells of
each paper as it lands.

```http
POST /api/tax-profiles/{id}/handoff
```

The body is optional: `{"kinds": ["tin_id", "selfie"]}` limits what the
phone may add or retake — each a kind the row's kind of TIN takes, else
`400 wrong_documents` — by default the row's missing required kinds, or
all the required ones when none is missing. A link takes at most 20
uploads; a file the checks refuse costs no slot.
Answer `201`:

```json
{"handoff": {"url": "https://account.buwiz.com/handoff/bwh_…",
             "expires_at": 1765400600}}
```

- The row must be the account's own and open, as for a paper write. At
  most 5 links per sign-in in an hour (`429 rate_limited`,
  `Retry-After`). Each creation writes a `handoff_created` audit line
  from source `app`; each phone upload a `file_added` line from source
  `handoff`.
- The token is 32 random bytes; only its SHA-256 is stored, and its shape
  is checked before the database. No log line carries it.
- The link works 10 minutes from when it is made, whatever happens. There
  is **one live link per row**: making one ends the one before.
- **One phone.** `GET /handoff/{token}` shows only a "Continue on this
  phone" button — no TIN, no kinds — so a chat app's previewer or a
  security scanner neither uses the link up nor learns anything. The
  button's same-origin POST is the one phone-page post that carries the
  token, with no cookie: it binds the link to that browser — a second
  secret in an `HttpOnly; Secure; SameSite=Lax; Path=/handoff` cookie —
  and answers 303 to `/handoff`, an address without the token. The bind
  counts as an open in the per-network limit. Any other browser, and
  every request after Done or expiry, gets one page, same status, same
  body: "This link no longer works. Make a new one on your computer."
  Unknown, used, expired and other-browser cannot be told apart.
- The phone sees the masked TIN and the kinds the link was made for —
  never a name, never a stored paper. It can add or retake those kinds
  only; it cannot remove or download anything. Its pages carry
  `Referrer-Policy: strict-origin` (a post names its origin, and no
  referrer holds the token), `Cache-Control: no-store` and
  `X-Robots-Tag: noindex`; every post checks the same origin. Per-network
  limits on `/handoff/` stand besides the per-sign-in one: 30 opens and
  60 posts in 10 minutes, and past them the same dead-link page answers —
  the limit itself tells nothing either.
- `GET /api/tax-profiles/{id}/handoff` lets the computer show where the
  link stands: `200 {"handoff": {"state": "waiting"|"opened"|"done"|"expired",
  "expires_at": …, "received": ["tin_id"]}}` for the row's latest link,
  `404` when it never had one. `waiting` is unopened, `opened` bound to a
  phone, `done` used up, `expired` out of time. `received` is the kinds
  the phone has added through it so far, so the app can poll this one
  call alone; it has its own rate limit, 300 in 10 minutes per sign-in.
- The last phone page says "Done, you can go back to your computer".

### 8.6 Creating the row

`POST /api/tax-profiles` is unchanged: `{"kind", "tin",
"registered_name", "trade_name?"}`, `201 {"profile": …}`, the row saved
as not verified. Its rule "only from the Activate button" relaxes in
1.0.1: the app adds the TIN when the profile is created, behind a
confirm. Test TINs (`400 test_tin`), the name checks (`400 bad_request`,
`bad_tin`, `name_missing`, `name_too_long`) and the conflicts (`409
tin_already_active`, `tin_already_added`, `claim_already_pending`,
`too_many_unverified`) are as before, and every endpoint of section 8
works on the row it makes.

### 8.7 The error codes

`400`: `bad_request`, `bad_tin`, `name_missing`, `name_too_long`,
`test_tin`, `wrong_documents`, `file_type`, `bad_field`,
`person_not_asked`. `403`: `insufficient_scope`,
`account_practice`, `account_banned`. `404`: `not_found` (any id or kind
not the caller's own). `409`: `tin_already_active`, `tin_already_added`,
`claim_already_pending`, `too_many_unverified`, `files_locked`,
`file_required`, `fix_needs_change`, `person_details_missing`, `need_tin_id`, `need_selfie`,
`need_2303`, `need_id`, `claim_not_deletable`. `413`: `file_too_big`
(in the same shape, never plain text). `429`: `rate_limited` with
`Retry-After`, per sign-in: creates 10/hour, writes 60/hour, sends
10/hour, hand-offs 5/hour, reads 120/10 minutes, the hand-off's own
read 300/10 minutes.

### 8.8 Deleting the row

```http
DELETE /api/tax-profiles/{id}
```

The way out of a wrong start: a person who switches employee ↔ business,
or typed the wrong TIN, deletes the row and adds it again. The rule is My
TINs' own — a row `unverified`, `pending`, `needs_fix`, `rejected` or
`withdrawn` goes; any other status answers `409 claim_not_deletable` (a
row that was ever active stays with the returns sent for it; the website
removes the TIN instead). An id that is not the caller's own answers
`404` as everywhere in this section, and a practice account may delete as
it may add. A row with a ticket or a return of its own (a grantee's,
sent through a `file` grant, section 10) stays with them: `409
claim_not_deletable` there too. The row's papers (row and object), phone
links and asks go with it; its live grants write `ended` first, in the
same transaction (section 10). Answer `204`, no body.

## 9. Tax profile details

A tax profile's details sync between the account owner's devices. They are
keyed by account, TIN root and branch code, and are reached through the
account's own live tax profile row. The server keeps only this explicit
list of fields:

| field | rule |
|---|---|
| `taxpayer_type` | one of `individual`, `corporation`, `partnership`, `cooperative`, `estate`, `trust` |
| `registered_name` | non-empty after trimming, at most 200 bytes |
| `trade_name` | at most 200 bytes; an empty string means none |
| `registered_address` | at most 500 bytes |
| `zip_code` | exactly 4 digits |
| `rdo_code` | a code in the official RDO list; split offices end in a letter |
| `phone` | a Philippine mobile or landline number, at most 32 characters as written |
| `email` | `name@host.domain` shape, at most 254 bytes |
| `line_of_business` | at most 200 bytes |
| `birth_date` | `YYYY-MM-DD`, a real date not in the future; only for `individual` |
| `first_name`, `middle_name`, `last_name` | at most 200 bytes each; only for `individual` |
| `no_middle_name` | `true`, never beside `middle_name`; `false` is the same as `null`; only for `individual` |
| `name_suffix` | one of `none`, `jr`, `sr`, `i`, `ii`, `iii`; absent means not answered; only for `individual` |
| `gender` | `male` or `female`; only for `individual`; not in an owner's details as shared with others |

Any other field is refused, including PINs, authenticator secrets, keys,
mail passwords and OAuth tokens: those never leave the device. Text is
trimmed before storage. On a branch (any branch code but `00000`), an
empty string for `registered_address`, `zip_code`, `rdo_code`, `phone`
or `email` — the facts a branch can take from its head office — is a
deliberate blank: it is stored and answered as `""`, distinct from an
absent key, and no format check applies to it. Every other empty
optional text field, and every empty field on the head office, is
stored as absent. Outside the two names, `null` is the same as omitting
the field, on a branch too.

`registered_name` and `trade_name` have one home: the tax profile row.
Details answers include them read-only; a trade name of none is absent,
not an empty string. A `PUT` may change them only while the row is
`unverified`; they are written to the row in the same transaction. A name
left out is unchanged, even though every other details field is replaced.
`trade_name` as `null` or an empty string means none; `registered_name`
is never cleared, so null or empty is `bad_field`. Both names pass
through the same validator as `POST /api/tax-profiles` before
comparison, so surrounding spaces alone are no change. Once the row is no
longer `unverified`, a different name in `PUT` answers `409 name_locked`.
After that a name changes only through send-for-review on a `needs_fix`
row.

`GET /api/tax-profiles/{id}/details` (BIR app only, scope `app`) answers:

```json
{
  "version": 3,
  "updated_at": 1767225600,
  "details": {
    "taxpayer_type": "individual",
    "registered_name": "Dela Cruz Juan",
    "trade_name": "Juan's Services",
    "registered_address": "1 Example Street, Pasig",
    "zip_code": "1600",
    "rdo_code": "040",
    "phone": "09170000000",
    "email": "juan@example.test",
    "line_of_business": "Consulting",
    "birth_date": "1990-01-15"
  }
}
```

`{id}` is the row id the TIN list returns, not a TIN. `version` starts at
0 before the first write; `updated_at` is then null and `details` carries
the row's registered name, and its trade name when there is one. An id
that is not one of the caller's own live rows answers `404 not_found`;
the answer never says whether another account has that row or TIN.

`PUT /api/tax-profiles/{id}/details` replaces the whole details object. It
sends exactly one version carrier, the body:

```json
{
  "version": 3,
  "details": { "registered_address": "2 Example Street, Pasig" }
}
```

`version` is the version last read, or 0 when there is none. Because the
write is a replacement, a field omitted from `details` is removed. A
matching write answers `200` in the GET shape with the version raised by
one. The six person fields (`first_name`, `middle_name`,
`no_middle_name`, `last_name`, `name_suffix`, `gender`) differ: one left
out keeps its value, and `null` or an empty string clears it, so an app
that does not know them never removes them. A middle name sent ends a kept
`no_middle_name`, and the other way round. When `taxpayer_type` is not
`individual`, the kept ones are dropped. A stale version answers `409` with `current` carrying the stored
details and version:

```json
{
  "error": {
    "code": "version_conflict",
    "message": "The profile details changed on another device. Read them again before writing."
  },
  "current": {
    "version": 4,
    "updated_at": 1767225900,
    "details": { "registered_name": "Dela Cruz Juan" }
  }
}
```

The writer must merge against `current` instead of overwriting blindly.

`GET /api/tax-profiles?include=all,details` (BIR app scope) adds each
row's `details`, `details_version` and `details_updated_at` in the same
call, so a new device syncs in one read. It counts toward the TIN list's
limit of 120 reads per sign-in in 10 minutes. Other scopes read the list
as before, without the details fields. Details writes are limited to 60
per sign-in an hour. A row that another account shares with this one also
has `owner_details`, in the shape and by the rules of
`GET …/owner-details` ([section 10](#10-sharing-a-tin-ask-to-file-invites-and-grants)):
read only, never written back as the row's own.

The details JSON is encrypted at rest with the same AES-256-GCM document
key and random nonce construction as claim documents. Its own label,
`tax-profile-details`, then the account id, TIN root and branch code, are
the associated data, so neither a details ciphertext nor a paper's can
stand in for the other, and a ciphertext cannot be moved to another
profile. The database stores only that key tuple, version, timestamps,
the writing sign-in's id, nonce and ciphertext. It
does not write a claim audit line. Deleting the account deletes the row by
cascade; the hourly upkeep deletes it once the account has no live row for
that TIN and branch.

| HTTP | `code` | When |
|---|---|---|
| 401 | `invalid_token` | Missing, expired or revoked token |
| 403 | `insufficient_scope` | Not the BIR app's token |
| 404 | `not_found` | No live row with this id on this account |
| 400 | `bad_request` | Not the JSON shape asked for |
| 400 | `unknown_field` | A field outside the explicit list; the answer has a top-level `field` |
| 400 | `bad_field` | A field's value fails its rule, including a bad version; the answer has a top-level `field` |
| 409 | `name_locked` | A name would change after the row stopped being `unverified` |
| 409 | `version_conflict` | The body's version is not the stored version; the answer has a top-level `current` |
| 429 | `rate_limited` | Over 60 details writes per sign-in an hour, or the list limit, with `Retry-After` |

### The forms of a tax profile

```
GET /api/tax-profiles/{id}/forms
PUT /api/tax-profiles/{id}/forms   {"version": 1, "years": [ {"year": 2026, "forms": ["1701Q", "2551Q"]} ]}
```

The forms the owner files, year by year, for accounts whose rows have
`"sharing": 2` ([section 10](#10-sharing-a-tin-ask-to-file-invites-and-grants)) or
`"year_facts": true` (below), so that each of its devices knows the years:
an owner allows another account only forms that are among them. BIR app scope,
the account's own live row, no practice account and no test TIN. Both answer
`{"version", "updated_at", "years"}`, years and forms in order; `version` 0
before the first write. The PUT replaces the whole list at the version it read,
as the details' does. A form is its code without the version. At most 30 years;
a year with an empty list has no forms, a year left out says nothing. Kept by
account, TIN and branch as the details are, and gone with them. Reads and writes
count to the limits of the details.

| HTTP | `code` | When |
|---|---|---|
| 400 | `bad_form` | Not a form's code without the version, or twice in a year |
| 400 | `bad_field` | A year outside 1990 to 2100 or named twice, over 30 years, a bad version; with `field` |
| 400 | `test_tin` | A test TIN takes no sharing |
| 403 | `account_practice` | A practice account |
| 403 | `sharing_forms_off` | Not offered to the account |
| 404 | `not_found` | No live row with this id on this account |
| 409 | `version_conflict` | The version is not the stored one; the answer has a top-level `current` |

### The facts of a year

```
GET /api/tax-profiles/{id}/year-facts
PUT /api/tax-profiles/{id}/year-facts   {"version": 1, "years": [ {"year": 2026, "facts": {"eopt_tier": "small"}} ]}
```

The tax facts of each year, so that each of the account's devices has them. For
rows with `"year_facts": true`, which takes the person's yes: for every row where
`YEAR_FACTS` is on for the account and the person said yes to them with returns kept
online ([section 5.6](#56-returns-kept-online)), and for a row that is shared by form or
managed with `"year_facts": true` on the share, with the head office of a shared branch;
else `403 year_facts_off`. Within about an hour after neither says yes any more they are
deleted here with the changes a firm made to them, and the version moves on: after a new
yes the answer, and the `current` of a conflict, has `"stopped": true` with no years until
the next write. That is not another device's taking out: the app keeps its own and writes
them again, an empty list too if it has none. Until then another account's write or
suggestion of a fact is `409 facts_waiting`. The list of forms goes by the same yes,
with the same mark and the same `409`, where sharing by form is not offered to the account.
Both lists also have `"began"`, in the answers and in `current`: the version of the last such
deletion, `0` where there was none. It stays with later writes. What a device last read at or
below it is from before the new yes, so the app keeps its own and sends them. The other rules,
limits and refusals are those of the forms above. Both answer `{"version", "updated_at",
"years"}`; the PUT replaces them all. A fact that is absent, `null` or empty is
not set, and a year without one is left out. One version stands for all the years,
and each write raises it: a fact that is absent at a newer version than the app
last read was taken out on another device. Another account reads them only through
a share ([section 10](#10-sharing-a-tin-ask-to-file-invites-and-grants)). Sealed as the details are, and gone
with them.

| fact | value |
|---|---|
| `tax_classification` | `purely_compensation`, `self_employed`, `mixed_income`, `corporation`, `cooperative_exempt`, `cooperative_taxable`, `cooperative_mixed`, `estate_or_trust` |
| `income_tax_election` | `eight_percent`, `graduated`, `graduated_osd`, `graduated_itemized` |
| `eopt_tier` | `micro`, `small`, `medium`, `large` |
| `business_start_date` | `YYYY-MM-DD`, from 1900 |
| `line_of_business` | text, at most 200 bytes |
| `government_withholding` | `true` or `false` |
| `atc_codes` | tax codes such as `WI010`, at most 100, none twice; answered in order |

The first three are set on the head office and count for its branches: `400
head_office_fact` on a branch's row. `400 unknown_field` for another fact, `400
bad_field` for a bad value, both with `field`. The server compares
`line_of_business` with nothing: the app writes that of the newest year into the
details too.

## 10. Sharing a TIN: Ask to file, invites and grants

The owner of a verified TIN can let another Buwiz account view it or file
for it. There are two ways to a grant, both ending in the same grant on
the other account's own row: **Ask to file**, answered by the owner; or
an **invite** by email the owner makes. The roles:

| `role` | The grantee may |
|---|---|
| `view` | See the TIN in its list and prepare returns for it, never send them (`403 tin_view_only` if it tries) |
| `file` | Prepare and file returns for it, while the owner's row is approved and not paused |

A grant joins the owner's approved row to the grantee's **own** row (the
same TIN root and branch), per row: no grant covers a whole root or a
branch the owner does not hold. It ends when the owner revokes it, the
grantee leaves, or either row ends. Sends go through the sender's own
row: a grantee's ticket and return keep `claim_id` of its own row, the
gate is grant-aware, and either side can delete its account at any time.
Rows with a live grant do not count toward the 20 TINs not verified.

Sharing endpoints are `app` scope only (`403 insufficient_scope`); Books
and AI agents never see grants, requests or invites. A practice account
cannot ask, answer, invite, accept or let anyone read a TIN's mail (`403
account_practice`). A test TIN takes no sharing (`400 test_tin`). Every
`{id}` is the caller's own row; any other id, grant, request or invite is
`404 not_found`, as one that does not exist. Asking, answering and
invite-making are `403` for a practice account and `404` for rows that are
not the caller's.

### Ask to file

```
POST   /api/tax-profiles/{id}/access-request
DELETE /api/tax-profiles/{id}/access-request
GET    /api/access-requests                    → {"requests": […]}
POST   /api/access-requests/{request_id}/answer  {"answer": "decline"|"allow"|"view"|"file"}
```

The account asks on its **own live row that is not approved** (`{id}`),
when an approved row of another account holds the same TIN and branch.
`201 {"request": …}` in state `open`. One open
request per row (`409 request_already_open`), at most 20 open per asking
account (`409 too_many_requests`), at most 50 open per owner row; a
request expires 30 days after it was made. After a decline the row may
ask again after 7 days (`409 request_too_soon` before that). Asking is
rate-limited: 5 tries per sign-in an hour (`429 rate_limited` with
`Retry-After`). The owner sees the asker's account email — never a
device, never anything else — in `GET /api/access-requests` (the open
asks to the caller's own approved rows); the asker never learns who the
owner is, in any answer. `DELETE` takes the asker's own open request
back.

A request as the owner reads it in `GET /api/access-requests`:
`{"id", "requester_email", "tax_profile_id", "tin_masked", "state",
"asked_at", "answered_at"}`, where `tax_profile_id` is the asker's own
row the ask is on and `tin_masked` its masked TIN; times are Unix
seconds, `answered_at` null while open. The asker reads its own asks on
the row's `access_request` (above); no answer ever names the owner.

The owner answers once: `decline`, or `view` / `file` for the two allows.
An allow makes the grant on the two rows in the same step and the row's
`access_request` reads the role; a second answer is `409
request_already_answered`. An open request ends when either row ends,
and answering it then is `404 not_found`: no grant is ever made on an
ended row. When the owner's row already has 50 open asks, the answer is
`429 rate_limited` with `Retry-After` of one day: it never tells the
asker that others asked.

**Asking for forms.** Where the row has `"sharing": 2` (`SHARING_FORMS` is on
for the account), the POST takes a body:

```json
{ "forms": [ {"form": "1701Q", "level": "file"} ], "profile": true }
```

or `{"managed": true}`; without one it asks for the whole TIN, as an app does
that does not know forms. The request then carries `asked`, and once it is
answered `allowed`, both in the shape of `access` ([Grants](#grants)), on the
row's `access_request` too. The owner's list has `more` beside `asked`.

- With a live share the ask is for more: only what is above `access` is kept,
  and `409 already_allowed` when nothing is. A share of the whole TIN
  (`legacy`) can be asked for `managed` alone, else `409 share_exists`: its
  owner chooses the forms with `PUT …/access`. What the owner refused in the
  last 7 days waits (`409 request_too_soon`), the rest does not.
- The owner answers `{"answer": "allow", "forms": […], "profile": true}`: what
  was asked, or less. An ask of the whole TIN takes any forms, and `managed`
  is allowed only when it was asked, with `{"answer": "allow", "managed":
  true}`. With a live share the answer adds to it and never lowers it.
- `view` and `file` stay for apps that do not know forms. On an ask by form
  `file` allows what was asked and `view` the same forms to view. On one for
  `managed`, `view` shares the whole TIN to view, and `file` is `400`.
- Once the owner's app sent the forms of the tax profile
  ([section 9](#the-forms-of-a-tax-profile)), a form of `asked` that is not
  among them has `"in_profile": false` in the owner's list, never in what the
  asker reads. Allowing it is `400 form_not_in_profile` with `form`, here, in
  an invite and in `PUT …/access`, where one that is shared may stay at its
  level or go lower. `view` and `file` are `400` on an ask with such a form:
  one word never leaves something out unsaid. An open invite keeps the forms it
  was made with, until the owner takes it back.
- Where the whole TIN is shared already, an ask for `managed` is allowed as
  such or declined; any other answer is `409 share_exists`, and the ask stays
  open. An accepted invite answers an open ask, and nothing of it waits.

| HTTP | `code` | When |
|---|---|---|
| 400 | `bad_form` | Not a form's code without the version, or named twice |
| 400 | `bad_level` | Not `view`, `prepare` or `file` |
| 400 | `nothing_asked`, `nothing_allowed` | Neither a form nor the tax profile |
| 400 | `above_what_was_asked` | The answer allows more than the ask |
| 403 | `sharing_forms_off` | A call that names forms, where it is not offered |
| 409 | `already_allowed` | The live share allows all of it |
| 400 | `test_tin` | A test TIN takes no sharing |
| 403 | `account_practice` | A practice account never asks or answers |
| 403 | `insufficient_scope` | Not the BIR app's token |
| 404 | `not_found` | No such row of this account, or no such request to one of its rows |
| 404 | `tin_not_owned_elsewhere` | No other account holds this TIN and branch approved |
| 409 | `request_already_open` | An open ask on this row exists |
| 409 | `request_too_soon` | Declined less than 7 days ago |
| 409 | `too_many_requests` | 20 open asks on this account already |
| 429 | `rate_limited` | Over 5 asks per sign-in in an hour, or the owner's row already has 50 open asks (`Retry-After` one day) |
| 409 | `request_already_answered` | The owner already answered |
| 409 | `share_exists` | A live grant already joins these rows |

### Invites

```
POST   /api/tax-profiles/{id}/invites          {"email": "…", "role": "view"|"file"}
GET    /api/tax-profiles/{id}/invites          → {"invites": […]}
DELETE /api/tax-profiles/{id}/invites/{invite_id}
GET    /api/invites                            → {"invites": […]}
POST   /api/invites/{invite_id}/accept
POST   /api/invites/{invite_id}/decline
```

The owner invites an address on its own **approved** row. `201 {"invite":
…}` in state `open`, the same status and body whether or not the address
has an account — a banned, practice or already-sharing one included:
making an invite never reads the accounts table, and nothing is mailed in
1.0.1. The address is normalised as sign-in normalises it, then
HMAC-SHA-256 with a key derived from the document key; the server never
stores the address itself, and the owner's list shows only a hint
(`r***@example.com`). An invite expires 14 days after it is made. Caps:
20 open per owner row, 10 made per sign-in an hour, 30 per owner account
a day (`429 rate_limited`). The owner revokes an open invite (`DELETE`),
or once accepted, the grant. The owner sees `open`, `accepted`,
`declined` or `expired`: only the invitee's own act, or time, changes the
state.

Where the row has `"sharing": 2`, the invite can name what it offers in place
of `role`: `{"email", "forms", "profile"}` or `{"email", "managed": true}`, as
an ask does (`400 nothing_offered` when that is nothing). It then has `offered`,
in the shape of `access`, beside `role` in both lists, and accepting it makes
a share that allows just that.

An invite in the owner's list is `{"id", "email_hint", "role", "state",
"created_at", "expires_at", "answered_at"}`; in `GET /api/invites` it is
`{"id", "tin_masked", "registered_name", "role", "inviter_email",
"created_at", "expires_at"}` — the masked TIN and registered name of the
owner's row and the inviting account's email, as the owner chose that
address. Times are Unix seconds. A second invite to the same address on
the same row answers the open invite again (`201`, the same id, its
expiry unchanged), which offers from now on what the second one says.

Only an account whose address is proven (it signed in with a code mailed
there) and hashes to the invite's sees it in `GET /api/invites` and can
accept or decline it — never a practice account, never the owner's own
account. Accepting uses the account's own live row for that TIN and
branch, or makes one (not verified, with the owner's kind and registered
name), then makes the grant with the invite's role; when a live grant
already joins the two rows, the answer is `409 share_exists`. An open
invite ends when the owner's row ends, and accepting or declining it then
is `404 not_found`, which covers unknown, expired, other-account and
already-answered invites alike on the accept and decline paths.

| HTTP | `code` | When |
|---|---|---|
| 400 | `test_tin` | A test TIN takes no sharing |
| 403 | `account_practice` | A practice account never invites, accepts or lists |
| 403 | `insufficient_scope` | Not the BIR app's token |
| 404 | `not_found` | No such row of this account, or no such invite for this address |
| 409 | `too_many_invites` | 20 open invites on this row already |
| 409 | `too_many_shares` | The owner row's 20 live grants are all taken |
| 429 | `rate_limited` | Over 10 invites per sign-in in an hour, or 30 in a day (`Retry-After`) |

While the owner's account is banned, a share does nothing: a grant
neither sends nor reads in the lists, and the owner's invites answer
`404` as on an ended row. The ban is read when the share is used, so
lifting it brings the share back. Whatever ends a row that has a live
grant — withdraw, staff, the owner ending it, account deletion — writes
the grant audit's `ended` line in the same transaction, and an open ask
on the row ends with it.

### Grants

```
GET    /api/tax-profiles/{id}/grants           → {"grants": […]}
PUT    /api/tax-profiles/{id}/grants/{grant_id}   {"role": "view"|"file"}
PUT    /api/tax-profiles/{id}/grants/{grant_id}/access   {"kind": "forms", "profile": …, "forms": […]}
PUT    /api/tax-profiles/{id}/grants/{grant_id}/mail   {"can_read_mail": true|false}
DELETE /api/tax-profiles/{id}/grants/{grant_id}
DELETE /api/tax-profiles/{id}/grant
```

The owner's side of a row's grants: list, change the role, let the other
account read the TIN's mail or no longer ([section
14.6](#146-the-switch-can-read-mail)), revoke — at most 20 live grants per
row. A grant reads `{"id", "role", "since", "grantee_email",
"grantee_tax_profile_id", "tin_masked", "can_read_mail"}`, `since` in Unix
seconds and `can_read_mail` only while the owner has Mail. The grantee
stops using a share with `DELETE /api/tax-profiles/{id}/grant` on **its
own** row. Every change writes the grant audit.

**A name beside the email.** An account can name itself for the owners it asks
or shares a TIN with, where it is offered sharing by form: `PUT
/api/account/firm-name` `{"name": "…"}`, 2 to 80 letters, digits and simple marks
without an address in it (`400 bad_name`; `403 words_off` where the rows have no
`"sharing_words": true`, and then the app offers neither a name nor a note), null to take it away, which always
works; the answer is `{"firm_name"}`, and
the app reads `firm_name` in `GET /me` where one is set. The owner reads it as
`requester_name` on an ask, `grantee_name` on a grant and `name` in the `by` of
a draft, each only where one is set. Buwiz does not check it: show it only
together with the email, never in its place.

**What a share allows.** `access` says it: on each grant of the owner's list,
and in `shared` on the other account's row. It is there with `SHARING_FORMS`
on for the account that reads ([section 7](#7-server-settings)), and always on
a share that is not `legacy`.

```json
{ "kind": "forms", "profile": true,
  "forms": [ {"form": "1701Q", "level": "file"}, {"form": "2550Q", "level": "view"} ] }
```

| `kind` | What it allows |
|---|---|
| `legacy` | The whole TIN at `role`, and the tax profile, as every share starts |
| `forms` | The forms listed, each at its `level`: `view`, `prepare` or `file`, each with the ones before. The tax profile only with `"profile": true` |
| `managed` | Every form at `file`, one that comes later too, and the tax profile |

`forms` is there for the kind `forms` alone, sorted, no form twice. A form is
its code without the version; tickets and returns name it with the version,
and the server compares without it. An app reads a kind or a level it does not
know as nothing allowed. `role` stays beside it, `file` while one form is at
`file`. Changing the role of a share that is not `legacy` is `409
share_has_forms`: one word cannot say what it allows.

**The tax facts of the years take a yes of their own.** The page where the owner shares the
tax profile says that the forms and tax facts of each year are kept online for it, and the
app then sends `"year_facts": true` beside what it allows: in an answer to an ask, an
invite, `PUT …/access` and an answer about a firm. An app that sends none shares the tax
profile without them, and changes nothing on a share that has it. An answer to an ask only adds; `PUT …/access` with
false takes the yes away, and the share's suggestions about facts go with it. On an open
invite a new offer needs its own yes. A grant reads
`"year_facts"` beside `access`; without the tax profile it is false.

`PUT …/access` says all of what a share allows, as `access` is read, without
`legacy`: `{"kind": "managed"}`, or `forms` with at least one form or the tax
profile (`400 nothing_allowed`). What it leaves out ends. It is the way to
lower a form, and to turn a share of the whole TIN into one by form. A form
taken away is refused at the next ticket, and at the send of a ticket already
given. `200 {"grant": …}`; `403 sharing_forms_off` where it is not offered,
but a change that only takes something away works in every setting.

```
GET /api/tax-profiles/{id}/owner-details
```

On the grantee's own row, while a live `view` or `file` grant joins the
rows: the owner's details, read-only, in the shape of `GET
/api/tax-profiles/{id}/details` (section 9, S2), which the app needs to
prepare the owner's returns. Any other row — no grant, a grant that
ended, a row of another standing, or an owner whose account is banned — is
`404 not_found`. Each try spends the shared reads limiter of the TIN list
and `GET …/details`. The limiter is checked before the grant lookup on
purpose, so probing whether a live grant exists spends the same budget;
past the limit it answers `429 rate_limited`. An owner who never
saved details answers `200` with empty details (`version` 0, `updated_at`
null), exactly as `GET …/details` does on the owner's own row: `404`
already means there is no live grant, and the app must tell an ended share
apart from details not filled in yet. A share by form without the tax
profile is `403 profile_not_shared`, and the row has no `owner_details`.
On a share by form or a managed one, never on one from before, `owner_forms` beside
the details is the owner's list of forms, as `GET …/forms` answers it, absent while
the owner's app sent none, and where the share has the
owner's yes to the facts `owner_year_facts` is what `GET
…/year-facts` answers the owner, and on a branch `head_office_facts` is
`{"years"}` with the head office's facts that count for it. A stored row that cannot be read is
`500 internal`; none of it is shown.

### Suggestions for the tax profile

An account whose share shows the tax profile (`profile`, or `managed`) can
suggest changes of it. Nothing is in effect until the owner approves it, one by
one. Offered where `SHARING_FORMS` is on.

```json
POST /api/tax-profiles/{id}/suggestions

{"details_version": 4, "forms_version": 2, "note": "As printed on the COR",
 "items": [{"field": "rdo_code", "value": "044"},
           {"form": "2550Q", "year": 2026, "on": true}]}
```

- On the caller's own row. `201` with `{"suggestions":[{"id"}, …]}` in the order
  of the items; one bad item refuses them all. `details_version` is needed with a
  field, `forms_version` with a form and `facts_version` with a fact, as read in `owner-details`; `409
  version_conflict` for another. `note` is one line of at most 200 characters, and
  `403 words_off` without `"sharing_words": true`.
- The fields and their rules are those of [section 9](#9-tax-profile-details),
  `null` or `""` clears one. `400 name_locked` for `registered_name` and
  `trade_name`, which are locked for the owner too, `400 unknown_field` for
  `gender`, `400 no_change` for what the profile says already. `409
  no_forms_list` for a form while the owner's app has sent no list.
- A fact of a year is `{"fact": "eopt_tier", "year": 2026, "value": "small"}`, by
  the rules of [section 9](#9-tax-profile-details), `null` clears it. A first one can be
  suggested at `facts_version` 0. It reads as `fact`, `year` and `value`, and
  approving it answers `facts`. The owner's app looks first whether a filed return
  fixes the fact, and then answers `{"answer":"decline","reason":"locked"}`; the other account reads
  `reason`. My TINs only declines one.
- A new one for the same field, or the same form or fact and year, takes the place of
  the share's open one. `409 too_many_suggestions` over 50 open ones.
- `GET` reads `{"suggestions":[{"id","state","at","answered_at","now","note"}]}`,
  each with `field` and `value` or with `form`, `year` and `on`; `now` is what the
  profile says today, and `also_clears` names the other details that go with an
  approval, such as the birth date and the name in parts of a taxpayer that is no
  longer an individual: show them before the owner approves. On the owner's row: the open ones of every share, with
  `"by": {"grant_id","email","name"}`. On a shared row: the caller's own, the
  open ones first, then the newest, 200 in all; answered ones for 90 days. `state` is `open`, `stale` (open, and the
  value changed since to something else), `approved` or `declined`.
- `DELETE …/suggestions/{suggestion_id}` takes an open one back: `204`.
- `POST …/suggestions/{suggestion_id}/answer` `{"answer":"approve"}` or
  `"decline"`, the owner alone. Approving writes the profile as the owner's own
  write does; the answer is `{"suggestion", "details"}` or `{"suggestion",
  "forms"}` with the new version. `409 suggestion_stale` with `suggestion` where
  the value changed since: it stays, to be declined. One that the profile says
  already is approved without a new version. `409 already_answered` for
  the second answer. `400 bad_field` where the value does not fit the profile
  without another suggestion, such as a first name before the taxpayer type.
- `403 profile_not_shared` where the share does not show the profile. When the
  share ends, or no longer shows it, its suggestions are `404` for both.

### Writing on a managed share

On a `managed` share the other account writes the tax profile without asking,
where `SHARING_FORMS` is on, and the owner is told of every change.

- `PUT /api/tax-profiles/{id}/owner-details` and `…/owner-forms` on the caller's
  own row, with the bodies, rules and answers of the owner's own writes
  ([section 9](#9-tax-profile-details)); the details without `gender`, which is
  `400 unknown_field` here and stays as it is: `409 owner_must_approve` for a
  write that would clear it, such as another taxpayer type, which can be
  suggested. The names stay: `409 name_locked`.
  A write that changes nothing makes no new version. `403 not_managed` on any
  other share, `404` without one, `403 sharing_forms_off` where the owner is not
  offered this.
- `PUT …/owner-year-facts` is the same for the facts of the years, and `403
  facts_not_shared` without the owner's yes to them, as a suggestion for a fact is. A fact that a
  filed return fixes is put back by the owner's app.
- `GET /api/tax-profiles/{id}/changes` on the owner's row: `{"changes":[{"id",
  "by":{"grant_id","email","name"},"at","was","now","read"}],"more"}`, the newest
  first, each with `field`, with `fact` and `year`, or with `form` and `year` and true or false in `was`
  and `now`; `year` alone is a year that is listed without a form. At most 200;
  `?before=` the last `id` for the older ones. `grant_id` is null once that share
  is gone, `email` once that account is.
- Changes of one account about the same thing that the owner has not read are one:
  `was` from before the first, `now` from the last, under a new `id`; none is
  left once the value is back. Where someone else changed the value since, `was` is
  what this change replaced.
- `POST …/changes/read` `{"until": id}`: that change and all before it are read;
  `204`. One goes 90 days after it was read, and after a year in any case.
- By `CHANGES_MAIL` the owner is also mailed, once a day in Manila's daytime, how many
  new changes of each TIN are not read and which account made them, never what changed.
- The owner's row in the list of TINs has `"open_suggestions"` and
  `"unread_changes"`, how many wait.
- Ending or lowering the share stops the writing at once and undoes nothing. To
  put a value back, the owner writes `was` again.

### Certificates of registration

An owner's active row of the list has `"cor": true` where the server keeps them: a
store of its own is set and `SHARING_FORMS` offers this section. No other row has
any; the papers are sealed, and go with the TIN.

- `GET /api/tax-profiles/{id}/cor`: `{"certificates":[{"id","added_at",
  "pages":[{"page","content_type","size"}]}],"years":[{"year","certificate"}]}`.
- `POST …/cor`, multipart: `year`, and each page in order as a file named
  `page`. A new certificate, used for that year; the answer is the list with its
  id as `certificate`. `201`, or `200` for pages that are kept already, so a
  repeat is safe.
- `PUT …/cor/years/{year}` `{"certificate": id}`: that year uses this one too;
  `null`, none; it is always named.
- `DELETE …/cor/{certificate_id}`: `204`, or `409 cor_in_use` with `years` while a
  year uses it.
- `GET …/cor/{certificate_id}/pages/{page}`: the paper.

PDF, JPEG, PNG, WebP or HEIC, judged by the file itself. At most 10 MB a page, 10
pages and 40 MB a certificate, 30 certificates a TIN: `400 bad_file`,
`413 file_too_large`, `409 too_many_certificates`. `403 cor_off` where they are
not kept; an account that is no longer offered this still reads and deletes what
it has.

**On a share** that shows the tax profile, by form or managed, never on one from
before (`shared.cor` is true in the list; else `403 profile_not_shared`):

- `GET /api/tax-profiles/{id}/owner-cor` and `…/owner-cor/{certificate_id}/pages/{page}`
  on the caller's own row: what the owner keeps.
- `POST …/owner-cor`, as the owner's `POST`: `201`. By form it is a suggestion,
  `{"suggestions":[{"id"}],"certificate"}`: the owner finds it among the others
  with `"field": "cor"`, its `year`, the certificate's id as `value`, the one the
  year uses now as `now`, and its `pages`, which it reads under `…/cor/`. Approving
  it answers the owner's list as `cor`. It waits 30 days, and at most five of a
  share wait (`409 too_many_suggestions`). The paper goes when it is declined,
  taken back or left.
- On a managed share it is kept at once: the answer is the owner's list with
  `certificate`, `200` for a repeat, and the owner finds a change with `"field": "cor"`, its `year` and
  the ids before and after.

### The rules, and blocking an account

Offered where `SHARING_FORMS` or `HAND_OVER` is on for the account, else `403 rules_off`.

- `GET /api/rules`: `{"version", "url", "accepted": {"version", "at"} or null}`. The app shows
  the page's rules and has the person accept them, once for each version.
  `PUT /api/rules` `{"version": 1}` keeps that yes; `409 rules_changed` for a version that is
  not today's.
- `403 rules_not_accepted` before it, for every call that gives another account something by
  form: an ask, an invite or an answer that names forms, the profile or managed, `PUT …/access`
  that gives more, a firm question answered with `manage` or `forms`, a suggestion, a
  certificate for an owner, a write on a managed share, a draft for an owner, and the yes to
  `gives-owner`. A no, an end and a smaller share need none, and calls with `role` alone
  go on as before.
- `POST /api/blocks` with one of `access_request`, `invite`, `grant`, `firm_question` or
  `filing` and its id: blocks the other account of it, also when it ended. `201
  {"block": {"id", "email", "name", "created_at"}, "ended": {"requests", "invites",
  "shares"}}`, the same block when there was one. `email` and `name` are null for an account
  that the caller was not shown: one known by a filing alone, and the owner of a TIN that
  the caller asked for. `ended` is null then too, and when the same account is later blocked
  by something that names it, that is a second block with its own id. `404` for an id that is
  gone or not the caller's. Shares end in both directions, and `gives-owner` between the two
  is taken back.
- `GET /api/blocks`: `{"blocks": […]}`. `DELETE /api/blocks/{id}`: `204`; what the block
  ended does not come back. An account blocked twice, with its address and without, stays blocked
  until both are lifted: the app says so where the list has one without an address. With one
  of these the caller's own open invitations stay in its list, and open for nobody.
- The blocked account is not told: its ask is answered as by a full queue (`429`), and its
  invitation is made and not shown. Who blocked invites it again only after lifting the block
  (`409 you_blocked`), and an ask for a TIN of an account that the caller blocked gets that
  same `429`, which does not say whose the TIN is.
- A firm that files for a TIN whose owner it blocked, or that blocked it, asks the owner
  nothing when the TIN becomes active, and its sending for it waits as for a late answer.

### Reporting an account

`POST /api/reports` with one thing of the other account and its id, as in `POST /api/blocks`,
and `"why"`: `201 {"report": {"id"}}`. It takes no words of the person. The things are those of a block and `suggestion`, `change` (of
`GET …/changes`), `certificate` (the owner's, read on a share) and `draft` (one kept for the
caller), so that a certificate or a draft is reported as such. A block takes these too.

`why`: `unknown` (does not know the account), `pretends` (to be somebody else), `no_consent`
(works on their taxes without it), `false_data`, `abuse`, `spam`, `other`.

At most 10 a day for an account, then `429`. `404` for an id that is gone or not the caller's,
`403 rules_off` as above. The other account is not told. Staff read it on the site, with how
many accounts blocked the account. It is kept for 12 months, or until
the reported account is deleted.

### Sending through a grant

The gate (`own`, `of_claim`, every user of the sendable rule) is
grant-aware. A row is sendable when it is itself approved and not paused,
as before, or when a live `file` grant joins it to an owner's row that is
approved and not paused:

- a row whose papers this person sent — `pending` or `needs_fix` —
  keeps its own standing: the refusal is the row's own, so the list and
  the send never disagree;
- on an `unverified` row — no papers of its own yet, so there is no
  standing of its own worth keeping — the grant's refusal wins: the
  owner's row paused answers `403 tin_paused` (the pause reads first, for
  a `view` grant too), a live `view` grant answers `403 tin_view_only`,
  and the grant ended (revoked, left, or either row ended) with none live
  answers `403 tin_share_ended`. These are the send's refusals: the TIN
  list keeps such a row's own state and its `Verify to send` step, and
  agrees with the gate on `can_send` (D31).
  Verifying stays open to the row itself: it is a true owner's way to
  contest, and the review answers `tin_owned_elsewhere` until staff end
  the owner's ownership;
- never shared at all reads `tin_not_active`, as before.

A ticket made under a `file` grant is checked again when it is spent (the
spend path asks the gate about the claim): a grant revoked or changed to
`view` between the ticket and the send refuses the send, before the
ticket is spent.

A grantee's send is audited as every step is: S3's own audit table, with
no foreign keys and no emails, holding account and row ids only — asked,
answered, taken back, invited, invite accepted, declined, revoked or
expired, an ask expired (the lazy 30-day one, or the row's own end), role
changed, reading the mail turned on or off, grant revoked, left, ended,
and each ticket or v1 return made under a grant (sender, owner, grant,
both rows, ticket or return).

### Clients of a firm

A firm can file for a client whose TIN no account has proven, with its own
row of that TIN. The row stays `unverified`; what lets it send is a line of
its own (`managed_tins`), which counts as neither the client's claim nor a
share. Where `MANAGED_TINS` offers it, the row sends every form while all of
this holds, asked anew at the ticket, at the spend and at the relay:

- the firm's own business TIN, the one the client stands on, is active and not
  paused;
- Buwiz has not paused sending for the firm's clients (this holds for a TIN shared
  with the firm too: `403 tin_paused` with the `reason` `frozen`);
- the client did not say that the firm is not theirs, or Buwiz lifted that;
- the client is open: the firm's first ones are at once, the rest after Buwiz
  looked at the firm;
- the client's certificate of registration is kept, or not due yet;
- the TIN is active on no other account, or its owner still has time to answer
  the firm: 30 days from the day the TIN became active.

What the owner decides ends the client: a share takes its place and is read as
above, also once it is revoked, and an ask the owner declines leaves nothing. A
row in review or sent back keeps its own refusal, and one the firm proved itself
stands on its own. Otherwise a client that does not
send is refused with the codes every app knows and a top-level `reason`:

| HTTP | `code` | `reason` |
|---|---|---|
| 403 | `tin_pending` | `waits_for_look` |
| 403 | `tin_paused` | `firm_not_active`, `frozen`, `reported` (the client said that the firm is not theirs), `cor_late`, `tin_paused` (the owner's row is paused), `answer_late` or `off` |
| 403 | `tin_share_ended` | none: the owner ended it, or said the firm is not theirs |

The row in `include=all` has `managed`, only while the line lives and no share
takes its place:

```json
"managed": { "since": 1790000000, "state": "ok", "taxpayer": "person",
             "cor": "missing", "cor_due_at": 1791000000, "answer_due_at": null }
```

`state` is `ok`, `owner_asked` (it sends; the owner has until
`answer_due_at`) or one of the reasons above. `taxpayer` is `person` or
`company`; `cor` is `missing` or `kept`. The row's
`status` is `managed`, or its own while it is in review or sent back and does
not send; `can_send`, `next` and `message` agree with the gate. Such a row has no `confirmation_email`, and does
not count towards the 20 TINs not verified. Its returns are kept online as
those of an active TIN are, and the firm reads the filings it sent for it.
A test TIN is never a client.

**The owner's question.** Once a TIN is active, its owner decides about each firm
that files for it as for a client. The owner's row in `include=all` has
`"firm_questions": 1`, how many wait, and no such field when none does; before the
TIN is active nothing there tells of a firm. The owner files meanwhile as always.

`GET /api/tax-profiles/{id}/firm-questions`:

```json
{ "questions": [ { "id": "…", "firm_name": "Santos and Co", "registered_name": "SANTOS AND CO", "email": "…",
                   "since": 1790000000, "filed": [ { "form": "1601C", "count": 9 } ],
                   "answer_due_at": 1792592000 } ] }
```

`firm_name` is the firm's own word or null; `registered_name` is that of its
business TIN, which Buwiz checked, or null while that is not active. `filed` is
from the filing record.

`POST /api/tax-profiles/{id}/firm-questions/{question}/answer` with one of:

- `{"answer": "manage"}`: a managed share;
- `{"answer": "forms", "forms": [{"form": "1601C", "level": "file"}], "profile": true}`:
  a share by form, with the rules of a share. The forms the firm filed may be
  chosen beside those of the owner's profile;
- `{"answer": "end"}`: the firm files for this TIN no more;
- `{"answer": "not_hired"}`: the same, and Buwiz stops the firm's sending for all
  its clients until a person looked at it.

`200` with `{"grant": …}`, the share or null. The line ends and the share starts
together, and what the firm asked this owner for is answered with it. `403
sharing_forms_off` for `manage` and `forms` where `SHARING_FORMS` is not on for the
owner, whose row then has no `sharing`: the app offers the other two. `409 already_answered` with `answer`, what was said before; `409
too_many_shares`; `404` for a question that is not there. My TINs asks and answers the
same for an owner without the app.

**Adding clients.** All of these are for the BIR app (scope `app`), and the
first two together take 60 calls in 10 minutes.

`POST /api/clients/check` says what adding would do, and adds nothing:

```json
{ "rows": [ { "ref": "a1", "tin": "123-456-789", "branch": "00000" } ] }
```

`200 {"rows": [{"ref": "a1", "state": "ready"}]}`, a line for each row in order:

| `state` | |
|---|---|
| `ready` | Can be added and filed for at once |
| `waits` | Can be added; it is open after Buwiz looked at the firm. The first 20 are open at once |
| `yours` | This account has the TIN already: active, in review, shared with it or a client. A TIN it only added without papers is `ready`, and that row becomes the client's |
| `owner_uses_buwiz` | The TIN is active on another account: ask its owner ([Ask to file](#ask-to-file)) |
| `bad_tin` | The TIN does not read, or is reserved for tests |
| `twice` | An earlier row has the same TIN |

An app reads any other state as "cannot be added". Nothing says who an owner is,
that papers of somebody wait, that another firm has the TIN as a client or that
the name is wrong.

`POST /api/clients` adds:

```json
{ "word": { "version": 1, "given": true },
  "rows": [ { "ref": "a1", "tin": "123-456-789", "branch": "00000", "name": "Juana Santos",
              "taxpayer": "person", "email": "juana@example.test" } ] }
```

`taxpayer` is `person` or `company`; `email` may be left out. `200` with a line
for each row: `state` is `added` or `waits` with `tax_profile_id`, or one of the
states above, `bad_name` or `bad_email`. A row that cannot be added never stops
the others. The same `ref` with the same TIN again answers the same and adds
nothing, so a call whose answer was lost can be sent again whole.

`word` is the firm's declaration for each of these clients, kept with the
version of its text, the account and the time. `GET /api/clients/word` answers
`{"version", "text"}`: the app shows the text and sends its version.

**The mail to the client.** A client added with an `email` gets one mail, within the
hour after it is open: the firm's name as Buwiz checked it, the firm's address
and the TIN's last three digits, and that nothing is needed. An address gets it
once for a TIN, whichever firm adds it, and Buwiz deletes the address once it is
mailed, after the twentieth try that failed, nine days on, once the TIN has an owner,
and in any case after 90 days. Its links are to claim the TIN, which gives no right of its own, and to a page
where the reader can say that the firm is not theirs. Opening a link changes
nothing; that page's button holds the sending for this one client
(`state` `reported`), also when the firm adds it anew, until Buwiz looked at it.

`DELETE /api/clients/{tax_profile_id}` stops working for a client: `204`, or
`404` where the row has none. The row stays not verified, with what was filed;
`DELETE /api/tax-profiles/{id}` takes away one nothing was sent for.

**The firm's news.** `GET /api/clients/news?since=` lists what happened to the
firm's clients, oldest first, 100 a page:

```json
{ "news": [ { "id": "…", "at": 1790000000, "tax_profile_id": "…", "name": "Juana Santos",
              "what": "claimed", "until": 1792592000 } ],
  "next": "…", "more": false }
```

| `what` | |
|---|---|
| `claimed` | The TIN is active on its owner's account; the firm files until `until` and the owner decides |
| `answer_late` | The owner did not decide in time; sending waits |
| `allowed_all`, `allowed_forms` | The owner shares everything, or chosen forms |
| `ended` | The firm files for the TIN no more |
| `cor_late` | The client's paper is not there; sending waits |
| `frozen`, `lifted` | Buwiz stopped the sending for all clients, or lifted that; `tax_profile_id` and `name` are null |

An app passes over any other `what`. `until` is null but for `claimed`. Read on with `next`
as in [the filings](#55-the-filing-record); an entry can come twice, so keep them
by `id`. Each is kept for 120 days, and is there within the hour, an answer and a decision of
Buwiz at once. The firm is mailed the same, once each, and a week before a paper
or an answer is due; the owner is mailed that a firm waits for an answer, and
again a week before it is due. A mail names the TIN by its last digits. What
the client's row says holds, whatever the news said.

**A client's paper.** Its certificate of registration or, for a person without
one, the TIN ID. It is due 30 days after the client was added; until then the
client is filed for, and after that sending waits until the paper is there.

- `POST /api/clients/{tax_profile_id}/cor`, `multipart/form-data`: `paper`
  (`cor` or `tin_id`) and each page in order as a file named `page`, within the
  limits of [a certificate](#certificates-of-registration); `400 cor_needed` for a
  `tin_id` of a company. `201` with what the
  `GET` answers; it takes the place of the one before.
- `GET /api/clients/{tax_profile_id}/cor`:
  `{"paper": {"id", "paper", "added_at", "pages": [{"page", "content_type", "size"}]}}`,
  or `{"paper": null}`.
- `GET /api/clients/{tax_profile_id}/cor/pages/{page}`: the paper itself.

`404` where the row is no client of the caller, `403 cor_off` on a server that
keeps none. The paper is kept under the firm's row: whoever proves the TIN later
does not read it. It is deleted 30 days after the firm stopped working for the
client.

| HTTP | `code` | When |
|---|---|---|
| 403 | `clients_off` | `MANAGED_TINS` does not offer it to this account |
| 403 | `firm_not_checked` | The account has no business TIN that is active, not paused and proven with its certificate |
| 403 | `firm_frozen` | Buwiz paused sending for the firm's clients and for TINs shared with it |
| 400 | `too_many_rows` | Over 200 rows |
| 400 | `no_word` | The declaration is missing or not given |
| 409 | `word_changed` | The text is a newer one; top-level `version` and `text` |
| 400 | `bad_request` | Not the JSON above, or a `ref` that is empty, over 64 bytes or there twice |
| 429 | `rate_limited` | Too many calls, or over 40 different TINs looked at in a day (Manila; 500 once Buwiz opened the firm for more), with `Retry-After` |

## 11. BIR confirmations from the mail server (S4)

The mail server that receives `<root>@buwiz.com` is the receiver in
[`bir-mail/`](../bir-mail/README.md). It hands the Gatekeeper each
mail it accepted, one request per mail and address, and does what the
answer says. The rules behind it are D42 to D54 of the
[1.0.1 design note](design/1.0.1-account-profiles.md). This section is the
contract the mail server builds against; the Gatekeeper serves it from the
change that adds migration 30. The mail server takes mail for nine-digit
addresses only once this path is live. Before that the path answers a
`404` without one of the codes below, which the mail server retries
(section 11.3).

### 11.1 The request

`POST https://api.buwiz.com/hooks/bir-confirmations`, on the API host only,
over HTTPS.

| Header | |
|---|---|
| `Content-Type` | `application/json` |
| `Buwiz-Timestamp` | When the mail server signed this attempt, Unix seconds |
| `Buwiz-Signature` | `sha256=` and the lowercase hex HMAC-SHA-256, keyed with `TIN_PUSH_SECRET`, of the timestamp as sent, a `.`, and the body's exact bytes |

Every attempt, a retry included, is signed when it is sent, with its own
timestamp, so a retry long after the first attempt is accepted like the
first.

`TIN_PUSH_SECRET` is 32 or more characters (`openssl rand -base64 32`), the
same on both sides; the HMAC key is its text as bytes. It signs this push
and nothing else. A shorter one stops the Gatekeeper at start-up, as a
short `SENDER_SECRET` does.

The body is at most 262,144 bytes (256 KiB). The mail server accepts no mail
for a nine-digit address over 131,072 bytes (128 KiB) (design D43), so every
body it sends fits:

```json
{"delivery_id": "…", "envelope_to": "<root>@buwiz.com", "received_at": 1796947200, "raw": "…"}
```

- `delivery_id`: the mail server's own random id for this mail at this
  address, the same on every retry, holding no part of the address; 1 to
  128 characters from `A-Z`, `a-z`, `0-9`, `.`, `_`, `:` and `-`.
- `envelope_to`: the one nine-digit address this push is for, its domain
  in lowercase. A mail for several such addresses is pushed once for each,
  each with its own `delivery_id`; D44 lets at most one of them count.
- `received_at`: when the mail server accepted the mail, Unix seconds.
- `raw`: the mail as the BIR's server sent it, after SMTP's dot-unstuffing,
  with its CRLF line ends, in standard base64 with `=` padding, on one line.

### 11.2 The answers

The Gatekeeper checks in this order and answers at the first that applies.
Errors are in D10's shape, `{"error":{"code":"…","message":"…"}}`, from the
push's own closed list below; no message names the TIN, the address or
the file name.

| Answer | When |
|---|---|
| `503 not_ready` | `TIN_PUSH_SECRET` is not set |
| `413 file_too_big` | The body is over 262,144 bytes |
| `401 bad_signature` | The signature is missing or wrong, or the timestamp is more than 300 seconds from the Gatekeeper's clock |
| `400 bad_request` | The body is not this JSON, or `raw` is not one line of standard base64 |
| `200` `{"confirmation":{"id":"…"}}` | The same `delivery_id` with the same mail, or the same mail under another `delivery_id`, is already stored |
| `422 delivery_conflict` | The same `delivery_id` with a different mail is already stored |
| `422 not_bir` | Not the BIR's mail (D44); at a test TIN, not the tester's (D53) |
| `422 not_confirmation` | No `File name:` line (D44) |
| `422 file_tin_mismatch` | The file name reads (D44) and its TIN is not the address's root |
| `404 no_address` | No approved row holds the root (D45) |
| `404 no_owner` | No approved row holds the file name's branch or the head office (D54) or, for a name that gives no branch, no row can take it (D45) |
| `201` `{"confirmation":{"id":"…"}}` | Stored, past 1,000 confirmations on the row too (D45) |
| `503 try_later` | At any step: the BIR's signing key could not be fetched for now (D44), a return the mail may confirm has been `sending` for less than 10 minutes (D45), or the database failed |

"The same mail" means a signature D44 accepts whose bytes (the `b=` value
decoded) are stored: every signature D44 accepts on a mail it stores is
kept, so a mail signed twice is the same mail by either, even when it
comes back with only one. A mail D44 refuses at this push, as after a
change of the BIR's key, is also the same mail when its `delivery_id` is
stored with the bytes of one of its `d=bir.gov.ph` signatures: that needs
no key, and a key that cannot be fetched still answers `503 try_later`. A
different mail under a stored `delivery_id` is `422 delivery_conflict`.
Two pushes of one mail at the same time end as one `201` and one `200`. A
`2xx` goes out only after the commit. The push's signature is compared in
constant time, and the body is read only up to the limit.

**A branch that is on no account** (design D54). The letter is stored on
the row of the TIN's head office, `201` as any other. It keeps the branch
of its file name and names no return. A branch that is on an account, but
was approved only after the mail came, is not one of these: `404 no_owner`.

**A test TIN** (design D53). Its address takes the mail of
`TIN_TEST_SENDER` and no other: the BIR's own mail is `422 not_bir`
there, and so is every mail while the setting is unset. At any other TIN
the tester's mail is `422 not_bir`, as anybody's is. The tester's mail
passes the list of D44 with the tester's address and domain in the BIR's
place, except that its signature need not cover the two content headers.
It needs no `File name:` line and is never `not_confirmation` or
`file_tin_mismatch`. What is stored is a mail the server writes itself, of
the tester's words alone, with the sender's address nowhere in it.

### 11.3 What the mail server does with the answer

| Answer | The mail server |
|---|---|
| `200`, `201` | Deletes its copy |
| `404 no_address` or `no_owner`; `422 not_confirmation`, `file_tin_mismatch` or `delivery_conflict`; `413 file_too_big` | Deletes its copy; the mail goes nowhere else |
| Anything else: `400`, `401`, `422 not_bir`, `503`, another status or code, no answer | Keeps the mail and tries again with growing gaps, each try signed anew, for 28 days; then deletes it, within the 30 days of D46 |

`422 not_bir` ends nothing, because the mail server accepted the mail by the
same rule (D44): one of the two sides has to be put right, and the mail waits
for it.

Each of these is an error in the mail server's log: a `413` or a `422` (the
two sides disagree about a mail the mail server accepted); a `400` or a
`401` (a fault, different secrets, or clocks more than 300 seconds apart);
and a mail deleted after 28 days. The line carries the `delivery_id`, the
answer and the time, nothing of the mail (D50). A change of secret loses
nothing as long as both sides match again within those 28 days.

### 11.4 What the Gatekeeper keeps and logs

It stores the mail as D45 says and keeps it as D46 says; a row past 1,000
confirmations raises a staff alert (D45). Its log lines name the
confirmation id and the `delivery_id`, never the root, the address, the
file name or the mail (D50).

## 12. The app's confirmations feed (S4)

Once the BIR's confirmations arrive at `<root>@buwiz.com` ([section
11](#11-bir-confirmations-from-the-mail-server-s4)), the app reads them
here. The rules are D42 to D48 and D52 to D57 of the [1.0.1 design
note](design/1.0.1-account-profiles.md): one feed for the whole account,
read by cursor, the items not signed. An app that has Mail asks with
`mail=1` and gets lent letters and test letters too ([section
14.2](#142-the-feed-with-mail1)); this section says what holds for both,
and what the feed is without it.

`TIN_MAIL` decides who may read ([section 7](#7-server-settings)): for an
account it holds back, the feed answers `200` with an empty page
(`{"confirmations": [], "next_cursor": null}`), and the single item and
the raw mail answer `404 not_found`. Nothing the setting holds back is
ever listed. All three paths are `app` scope only (`403
insufficient_scope` for any other token) and follow the account rules of
the TIN list (`403 account_banned` for a banned account). A practice
account reads its test TIN's letters and no others (D55), so without
`mail=1` its feed is empty.

### 12.1 The feed

`GET /api/bir-confirmations` answers the account's confirmations, newest
stored first:

```json
{
  "confirmations": [
    {
      "id": "…",
      "profile_id": "…",
      "tin": "…",
      "file_name": "…",
      "form_type": "…",
      "period": "…",
      "bir_received_at": 1796947200,
      "received_at": 1796947200,
      "stored_at": 1796947200,
      "size_bytes": 4200,
      "ticket": "…",
      "sent_through_share": false
    }
  ],
  "next_cursor": "…"
}
```

- The feed does not look at the app's version, so a row without
  `confirmation_email` can have letters in it. Whether an account has Mail
  is `on` in `GET /api/mail/boxes` ([section
  14.1](#141-the-boxes-is-mail-on-and-for-which-tins)).
- One object per stored confirmation, ordered by when Buwiz stored it
  (`stored_at`, Unix seconds), newest first. `received_at` — when the mail
  server accepted the mail — can be days earlier, since a push retried
  across a `503 try_later` is stored late; a late-stored confirmation
  still reads at the top of the feed. `id` is the confirmation's own id;
  `profile_id` the id of the account's row as the TIN list carries it;
  `tin` the TIN in full with the branch the file name gives, which is not
  the row's when that branch is on no account (D54), and the row's branch
  when the file name gives none. `file_name` is the BIR's `File name:`
  line as it read; `form_type`, `period` and `bir_received_at` (the BIR's
  receipt minute, Unix seconds) are null when the mail does not give them.
  `size_bytes` is the mail's size as pushed.
- `ticket` is the confirmed ticket's `jti`, exactly as the app got it
  with the ticket, when the ticket was issued to the reading account. It
  is null when the confirmation names no ticket — the app shows such a
  confirmation as one it could not match to a return — and when the
  ticket was issued to another account. `sent_through_share` is true only
  on a letter to the account's own row whose ticket another account got,
  so the app can say the return was sent by someone this TIN is shared
  with. On a lent letter it is always false.
- Only rows that are `approved` now (paused included) feed the list: the
  query joins the row with `account_id` of the caller and the approved
  state in the same statement (D9), and items that arrived more than
  400 days ago are left out on the upkeep's own bound, so the bound of
  D46 holds exactly even before the hourly upkeep has run. A confirmation
  of a return sent through a grant is the owner's; a grantee reads it only
  with `mail=1`, and only while the owner lets it (D55). A paused row's
  confirmations are listed as the others are.
- `?profile_id=<id>` gives the letters of that one row, with or without
  `mail=1`, paged the same way. A row that is not the account's gives an
  empty page; a value that is no UUID is `400 bad_request`.
- A page is 50 items at most. With more to come, `next_cursor` is the
  position of the page's last item — its stored time to the microsecond
  (two confirmations can share a second) and its `id`, joined by `:`, in
  standard base64 with padding — and the app asks for
  the next page with `?cursor=<the value as it came>`. At the end of the
  feed `next_cursor` is null. The app treats a cursor as opaque. A
  cursor that does not parse to a time and an id is `400 bad_request`,
  with the same body as any other bad query.
- On each check the app reads the first page and pages further only
  until it reaches an item stored more than 10 minutes before the newest
  `stored_at` it held after its previous check; the margin covers two
  pushes whose transactions commit out of order. On a `429` it keeps its
  cursor and goes on after `Retry-After`. It fetches the raw mail only
  when a person opens one confirmation.
- `GET /api/bir-confirmations/{id}` answers `{"confirmation": {…}}`, one
  item in the feed's shape with the three fields of `mail=1` ([section
  14.3](#143-one-letter)), for own, lent and test letters; or `404
  not_found` — the same body as an id that does not exist — for a
  confirmation the account may not read, for an id of a row no longer
  approved, and for an id that is no UUID at all.

### 12.2 The raw mail

`GET /api/bir-confirmations/{id}/raw` answers the confirmation's mail as
the BIR's server sent it — the exact bytes the mail server pushed,
unsealed, at most 131,072 bytes — with `Content-Type: message/rfc822` and
no JSON envelope. The app keeps it as the taxpayer's own record. A test
letter's is the plain-text mail the server wrote (D53). `404 not_found` is
as in 12.1, a malformed id included.

### 12.3 Errors and the limit

Errors are in the one shape, `{"error":{"code":"…","message":"…"}}`, and
reuse the closed list's codes: `insufficient_scope`, `account_banned`,
`bad_request` (a cursor or a `profile_id` that does not parse),
`not_found`, `rate_limited`. No feed error is named beyond these. All
three answers carry `Cache-Control: no-store`, as the tax-profiles answers
do. The limit is per sign-in, in memory, as the TIN list's: 120 reads in
10 minutes across 12.1 and 12.2 together; past it `429` with `Retry-After`
and `rate_limited`. At 120 reads in 10 minutes a first full read covers
6,000 items, which a firm with many branches could pass in 400 days, so
the cursor is built to survive a `429` in the middle of a walk.

### 12.4 The cap

A row's confirmations are kept 400 days at most and end with the row
(design D46), so the feed never grows without end: paging it in full
walks at most the 400 days the account's approved rows cover.


## 13. A copy of each confirmation (S4)

Optional and per row, set only on the website's My TINs behind the web
session, never from the app; the app reads the state in [the TIN
list](#the-tin-list) and links there. The rules are D49 to D51 of the
[1.0.1 design note](design/1.0.1-account-profiles.md). This section is
the contract the states, times and mails follow.

Where copies come from, said once each:

- The copy exists only where `TIN_MAIL` lets the account see
  confirmations (section 12). While `TIN_MAIL` holds copies back, or
  for a practice account, nothing is queued. `TIN_MAIL` is read again
  at send time, and a queued copy it now holds back is dropped, not
  kept (D47).
- A banned account's copy is queued as usual and goes when the ban
  ends.
- A paused row still gets copies; only the row ending stops them.
- A test letter is never copied (D53).

### 13.1 The states

A row's copy is in one of three states, as the TIN list shows it:

- **off**: nothing is stored but the audit;
- **on**: one address is in force, sealed with the document key, shown
  everywhere as its hint (`r***@example.com`), never in full;
- **waiting**: a confirmed change holds a new address, sealed the same
  way, taking effect 24 hours after it was confirmed; until then the
  address in force, if any, still gets the copies.

The 24 hours take effect lazily: one conditional `UPDATE`
(`effective_at <= now()`) promotes the waiting address when the list is
read, when a confirmation is stored and when a copy is sent, so the TIN
list, the queueing and the sender never disagree. The hourly upkeep
runs the same update as tidying. No copy reaches back to confirmations
stored while the copy was off — and while a change from off is waiting,
nothing is queued at all.

Turning the copy on or changing its address is the same path: the
address, then its code. Turning it off takes effect at once and drops a
change still waiting: no attempt starts after it — the worker checks
the copy is still on under its lease right before the send — and a copy
already pinned at a failed first try sends nothing more. Turning off
stops every attempt not yet counted: the worker counts its attempt in
one `UPDATE` that checks the copy is still on, and sends only when the
count succeeded. An attempt already counted is a send under way and may
still arrive once: the window is one HTTP call. Turning off deletes the
queued rows without waiting for any lock, except a row under a live
lease — a send that may be under way, left to its worker, which marks
it sent when the send returns; if the send failed, a later run drops
the row once its lease ends, and nothing is sent. The row ending —
removed, revoked, the account deleted — ends the copy at once. Ending
is an `UPDATE` of the row's status, so no cascade fires: the
transactions that end a row delete its settings row and its unsent
sends (a row under a live lease is left to its worker, as for turning
off), and the worker's claim query and its count join the row with
`status = 'approved'` (paused included), so a copy queued before the
end and not yet counted is never sent.

### 13.2 Turning on or changing, in order

Every POST is same-origin. Then, in order:

1. The web session: none, or one that signed in more than 10 minutes ago
   (`web_sessions.created_at`), signs in first and comes back.
2. The row is the caller's own and approved, or the answer is as for a
   row that does not exist. A test TIN's row has no copy (D8); a
   practice account's neither (D7).
3. The address: an `@buwiz.com` address is refused. The answer is the
   same whether or not an account holds it (D27), so the form never
   tells.
4. A code is mailed to the new address: always random, of its own purpose,
   counted towards the address's five an hour with `CODE_TTL` and
   `CODE_ATTEMPTS` as a sign-in code. The form has limits of its own, which
   count every address alike, so that no answer tells which address has an
   account. Of codes nobody typed in: 5 an hour and 10 a day for one
   account, and 20 an hour and 60 a day for all accounts together. Of all its codes, typed in
   or not: 60 a day for one account. Over a limit, no code goes and the
   page says so. The sign-in form's mail to new addresses
   (`NewAddressBudget`) does not count these codes, nor do they count its.
   While the code is open the address sits in the code's row in clear, as a
   sign-in address does. Code rows stay 30 days after they were made — the
   per-address limits read them — so the address sits in clear for 30 days,
   as a sign-in address does. The new purpose is one the sign-in and
   deletion paths refuse, as `Purpose` keeps them apart.
5. Confirming the code needs the same web session that asked for it, so
   My TINs has the code's field in that session only, on the row it was
   asked for, while the code can still be typed in. The code confirmed, the address is sealed into the settings and the
   24 hours start. Another change in that time starts them again, for
   the newest address.

### 13.3 The notices

The confirmation mails a notice naming the new address's hint and where
on My TINs the copy is turned off, to the account's own address and to
the copy address in force, if any. Neither subject nor fixed words name
the TIN (D50).

### 13.4 One copy, once

Each confirmation stored while a copy is on is copied once, through the
sender of sign-in codes, with the BIR's mail attached as it arrived
(`message/rfc822`), so its signature can still be checked. The copy's
subject and fixed words name no TIN, though the attached mail does
(D51).

One row of `tin_copy_sends` per confirmation keys the copy: it is
queued in the transaction that stores the confirmation, so storing
never loses or doubles it. The send itself is an HTTP call no
transaction can cover, so once-only rests on the mail service's
idempotency, or on a mark set before the send where the service has none:

- A worker claims a queued copy (`FOR UPDATE SKIP LOCKED`) and records
  the attempt. At the first attempt it pins the recipient on the send
  row — the address in force then: "the address in force when the copy
  is sent" means when it is first tried, and a retry goes to the pinned
  address, so the body under the key never changes.
- Before every attempt, not only the first, the worker checks the copy
  is still on for the row, the row is approved, and `TIN_MAIL` lets the
  account see confirmations; the `UPDATE` that counts the attempt
  checks the copy and the row again, and that the account is not
  banned. Fail any but the ban, and the copy is dropped, not kept —
  turning the copy off takes effect at once even for a copy pinned at a
  failed first try. On an attempt, a worker drops only a copy under its
  own lease, never one another worker re-claimed after that lease ran
  out. A ban defers each attempt, even a ban that lands mid-batch: the
  copy waits and goes when the ban ends — unless its 23-hour window
  runs out during the ban; then it is given up and staff are told, as
  for any copy past its window.
- A copy that a turn-off or an ending left under a live lease (§13.1)
  and whose send failed is dropped once its lease ends, before the
  23-hour give-up, so it never raises a staff alert.
- Through Resend the worker sends with `Idempotency-Key` set to the
  confirmation's id, then marks the copy sent. A retry reuses the same
  key and the same body, so Resend drops a second copy of a send it
  already took.
- Amazon SES has no such key. There the worker marks the copy sent, then
  sends it. When SES says that it did not take the mail (a `4xx`, `500` or
  `503` answer), or there is no connection at all, the mark is taken back
  and the copy is retried; it comes twice only if SES took it all the
  same. Without SES's own answer the mail may have gone, so the copy
  counts as sent, and staff get an alert naming ids only. A server that
  stops between the mark and the answer leaves the copy marked too,
  without an alert. In these two cases the copy may not arrive; the
  confirmation is in the account all the same.
- Resend's keys do not live forever: its
  [documentation](https://resend.com/docs/api-reference/emails/send-email),
  read 2026-12-12, keeps a key for 24 hours. A copy still unsent 23
  hours after its `first_attempted_at` stops being retried and raises a
  staff alert naming ids only, rather than risking a second mail — the
  hour of margin covers an upkeep running late. A copy that waits out a
  ban has no attempt yet, so its window has not started. The 23 hours
  hold with Amazon SES too.

The push handler tries each copy once after its commit; the hourly
upkeep retries what is still queued — the failed sends and the copies
that waited out a ban. Nothing is copied for a confirmation stored
while the copy was off, and turning the copy back on does not copy what
came while it was off.

## 14. Mail

The app and the website show the letters of section 11 as Mail: one box
per TIN, its branches a filter inside the box. The rules are D47 and D52
to D57 of the [1.0.1 design note](design/1.0.1-account-profiles.md).
Nothing is sent from a box and nobody deletes a letter; a letter leaves by
itself 400 days after it arrived, or with its row (D46).

Every call here is the app's, with its own sign-in (`app` scope), times
are Unix seconds, and every answer carries `Cache-Control: no-store`. The
app reads each field added here as optional. The website's Mail is a page
of its own at `/mail` on the account host and follows the same rules.

### 14.1 The boxes: is Mail on, and for which TINs

`GET /api/mail/boxes` answers:

```json
{
  "on": true,
  "boxes": [
    {
      "tin": "000-123-453",
      "name": "Santos Bakery",
      "address": "000123453@buwiz.com",
      "test": false,
      "branches": [
        {"profile_id": "7f3a91c2-0000-4000-8000-000000000001", "code": "00000",
         "name": "Santos Bakery", "label": "Head office", "access": "own"},
        {"profile_id": "7f3a91c2-0000-4000-8000-000000000002", "code": "00003",
         "name": "Santos Bakery Cebu", "label": "Santos Bakery Cebu", "access": "own"}
      ]
    },
    {
      "tin": "000-222-111",
      "name": "Reyes Hardware",
      "address": "000222111@buwiz.com",
      "test": false,
      "branches": [
        {"profile_id": "7f3a91c2-0000-4000-8000-000000000003", "code": "00000",
         "name": "Reyes Hardware", "label": "Head office", "access": "lent"}
      ]
    }
  ],
  "unread": ["c0a80001-0000-4000-8000-000000000001", "c0a80001-0000-4000-8000-000000000004"],
  "newest_stored_at": 1796900101
}
```

- `on` says whether this account has Mail (`TIN_MAIL`, [section
  7](#7-server-settings)). Without it the answer is `200` with
  `{"on": false, "boxes": [], "unread": [], "newest_stored_at": null}`,
  and the app shows no Mail anywhere.
- A box is there while the account reads it, with or without letters: its
  own approved rows, paused or not, and rows whose owner lets it read the
  mail ([section 14.6](#146-the-switch-can-read-mail)). A practice account
  has its test TIN's box and no other. A TIN that is not in `boxes` has no
  box for this account.
- `name` is the registered name of the head office's row, or of the first
  branch in the list when the head office is not in it. `test` marks a
  test TIN's box, which takes test letters only.
- `profile_id` is the reader's own row for that TIN and branch, the id of
  the TIN list. `name` of a branch is its trade name, or its registered
  name without one. `label` is "Head office" for `00000`; for another
  branch its name, or "Branch 00003" when that is also the name of the box
  or of its head office, in capitals or not.
- `access` is `own` or `lent`. One box can hold both.
- Order: boxes with an own branch first, then the lent ones; in both by
  name, then by TIN. Branches by code.
- `unread`: the ids of the letters this account has not read, newest
  stored first, 1,000 at most; older ones past that count as read. In a
  lent box only letters stored since the owner turned the reading on are
  new.
- `newest_stored_at`: when the newest letter of these boxes was stored,
  read or not; null without one. The app reads the feed when it is newer
  than what it has, or when a `profile_id` is new.

### 14.2 The feed with `mail=1`

`GET /api/bir-confirmations?mail=1` is the feed of [section
12.1](#121-the-feed) with lent letters and test letters in it, and three
more fields on each item. `cursor` and `profile_id` work as there. Only
the value `1` asks for it; without it the feed has the BIR's letters to
the account's own rows, and none of the three fields.

```json
{
  "confirmations": [
    {
      "id": "c0a80001-0000-4000-8000-000000000001",
      "profile_id": "7f3a91c2-0000-4000-8000-000000000001",
      "tin": "000-123-453-00000",
      "file_name": "00012345300000-1601Cv2018-112026.xml",
      "form_type": "1601Cv2018",
      "period": "112026",
      "bir_received_at": 1796900040,
      "received_at": 1796900100,
      "stored_at": 1796900101,
      "size_bytes": 4211,
      "ticket": "5b1e0001-0000-4000-8000-000000000001",
      "sent_through_share": false,
      "access": "own",
      "test": false,
      "new": true
    },
    {
      "id": "c0a80001-0000-4000-8000-000000000004",
      "profile_id": "7f3a91c2-0000-4000-8000-000000000003",
      "tin": "000-222-111-00000",
      "file_name": "00022211100000-2550Qv2024-122026Q3.xml",
      "form_type": "2550Qv2024",
      "period": "122026Q3",
      "bir_received_at": 1796800000,
      "received_at": 1796800060,
      "stored_at": 1796800061,
      "size_bytes": 4198,
      "ticket": null,
      "sent_through_share": false,
      "access": "lent",
      "test": false,
      "new": true
    },
    {
      "id": "c0a80001-0000-4000-8000-000000000009",
      "profile_id": "7f3a91c2-0000-4000-8000-000000000008",
      "tin": "000-000-000-00000",
      "file_name": "",
      "form_type": null,
      "period": null,
      "bir_received_at": null,
      "received_at": 1796700000,
      "stored_at": 1796700001,
      "size_bytes": 512,
      "ticket": null,
      "sent_through_share": false,
      "access": "own",
      "test": true,
      "new": true
    }
  ],
  "next_cursor": null
}
```

- `access`: `own` or `lent`, as on the letter's branch in 14.1.
- `test`: a test letter (design D53). Its `ticket` is always null and it
  never confirms a return. The three the server writes have a file name,
  a form, a period and a BIR time; one the tester sent has `file_name`
  `""` and null for the other three.
- `new`: this account has not read it, by the rule of `unread` without its
  limit of 1,000.
- A lent letter carries `ticket` when the reader sent the return, and then
  confirms it as an own letter does. For a return the owner sent, or
  another account the owner shares the TIN with, `ticket` is null.
  `sent_through_share` is false on every lent letter: who else files for
  the TIN is the owner's to know.

### 14.3 One letter

- `GET /api/bir-confirmations/{id}`: `{"confirmation": {…}}`, one item as
  in 14.2, with its three fields.
- `GET /api/bir-confirmations/{id}/raw`: the mail itself ([section
  12.2](#122-the-raw-mail)).

Both answer for own, lent and test letters, and neither marks the letter
read. A test letter's mail carries no sender.

### 14.4 Read marks

`POST /api/mail/read`

```json
{"ids": ["c0a80001-0000-4000-8000-000000000001"]}
```

1 to 100 ids; `204` without a body. Ids the account may not read are
passed over without a word, and all of them while it has no Mail. Marks
are per account: two accounts that read one box each have their own (design
D56). There is no "mark as unread".

### 14.5 Errors and limits

Errors are in the one shape, `{"error":{"code":"…","message":"…"}}`.

| Answer | When |
|---|---|
| `401 invalid_token` | Missing, expired or revoked token |
| `403 insufficient_scope` | Not the BIR app's token |
| `403 account_banned` | The account is banned |
| `400 bad_request` | A `cursor` or `profile_id` that does not parse, or a body that is not the one asked for |
| `404 not_found` | One letter: another's, one no longer lent, one over 400 days old, or the account has no Mail |
| `429 rate_limited` | Over a limit below, with `Retry-After` |

The limits are per sign-in, in 10 minutes: 60 calls of `GET
/api/mail/boxes` and `POST /api/mail/read` together, and 120 reads of the
feed, single letters and raw mails together (section 12.3).

### 14.6 The switch "Can read mail"

The owner of a TIN decides for each account it shares the TIN with. The
switch is off until the owner turns it on, and apart from the role:
neither `view` nor `file` includes it, and a change of role leaves it as it
is. While it is on, the other account reads every letter of that row,
older ones too. It ends when the owner turns it off, and with the grant.

`PUT /api/tax-profiles/{id}/grants/{grant_id}/mail`

```json
{"can_read_mail": true}
```

`{id}` is the owner's own row. The answer is `200 {"grant": {…}}`, the
grant as [section 10](#grants) lists it. A second yes changes nothing.
Each change writes one line to the grant audit.

`can_read_mail` is on a grant only while the owner has Mail; without the
field the app shows no switch. The website has the switch on My TINs.

| Answer | When |
|---|---|
| `400 bad_request` | The body is not this JSON |
| `403 account_practice` | A practice account turns it on; it may turn it off |
| `403 insufficient_scope` | Not the BIR app's token |
| `404 not_found` | No such live grant on this account's row, a test TIN's, or the owner has no Mail |
