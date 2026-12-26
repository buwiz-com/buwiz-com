# Plan: count returns refused at the first request

Status: plan only. To be built after eBIRForms 1.0.3 is out.

## What is counted today

A return that reached `submissions` can be counted by form and status. A send
starts one step earlier: `POST /api/tickets` (`filing::tickets::issue`), then
`POST /api/v2/submissions` (`filing::submissions::create_v2`). An answer other
than success there leaves no row, so the number per form is unknown.

## What it will record

One table of daily totals:

```sql
CREATE TABLE refused_requests (
    day       date    NOT NULL,
    step      text    NOT NULL CHECK (step IN ('ticket', 'submission')),
    form_type text    NOT NULL,
    code      text    NOT NULL,
    refused   bigint  NOT NULL CHECK (refused > 0),
    PRIMARY KEY (day, step, form_type, code)
);
```

- `day`: the date in Manila, without a time.
- `form_type`: a name from the table of 43 forms in
  `sender/identity/forms.rs`, or `other`. The text the app sent is never
  stored: it could hold anything.
- `code`: the answer's own `&'static str` code (`bad_return`,
  `tin_not_active`, `quota_exceeded`, ...), never its message.

**No personal data.** No TIN, name, email, period, file name, account, device,
network address or request id, and no hash of one. The log line gets none of
them either.

## How

1. `issue` and `create_v2` keep their checks and become the inner function.
   The outer handler looks at the answer, and on a refusal adds one to the
   row (`INSERT ... ON CONFLICT DO UPDATE SET refused = refused + 1`).
2. On `create_v2` the form comes from the ticket, and only once its signature
   holds; before that it is `other`.
3. Counting never changes an answer. It runs outside the handler's transaction
   (which rolls back on a refusal), with a short time limit; an error is
   logged and the app gets its refusal as before.
4. A `5xx` is not a refusal and is not counted here.
5. The hourly upkeep deletes rows older than 90 days, as for `bir_tries`.
6. A migration with its down file adds the table. No existing row changes.

## What the numbers will not say

- They count requests, not returns: the app may ask again for the same one.
  Telling them apart needs an identifier, which this plan leaves out.
- A request turned away before the handler (signed out, a revoked device, a
  wrong signature, a body that is not valid JSON) has no form yet and is not
  counted.
- `POST /api/submissions`, retired on the public server, is not counted.

## Reading them

A query of totals per form and code for a range of days, written down in
`docs/relay.md`. Running it on the live server needs the owner's approval each
time, like any look at production. No page shows them for now.

## Tests

- Each refusal code of both steps adds one to its own row and leaves the
  answer's status, code and message as they are.
- A success adds nothing; a refusal inside a transaction is still counted.
- A form name outside the table, a very long one and one that holds a TIN are
  stored as `other`.
- With the table missing or locked, the app still gets its refusal in time.
- The table's columns are exactly the five above, so adding one that could
  hold personal data fails.
- Two refusals at the same moment count as two.

## Order

1. Migration, counting and tests in one pull request.
2. The privacy policy is read again: totals without a person in them should
   need no new line, to be confirmed before the deploy.
3. Deploy with the owner's approval; compare the totals after a day.
