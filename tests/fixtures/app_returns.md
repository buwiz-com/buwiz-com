# app_returns.jsonl

File names and returns made by eBIRForms itself, one JSON object a line, for
the 43 forms it files: `{"form","name","case","xml"}`. The taxpayer is the
app's test one (123-456-788-00000); nothing in it is a real person's.

- `form` is the form type in the file name, `name` the name the app gives
  the return, `case` what the sample is (`amended`, `quarter=3`,
  `period_end_month=6`, `title=…`).
- `xml` holds only the fields that say whose return it is and for when, and
  a few that could be taken for them (another person's TIN, a due date).

It was exported from eBIRForms b84b82cc3 with a test in
`crates/bir-core/tests/sample_payloads/` that takes every form's
`agent_seeds()`, changes the period, quarter, title or amended box, and
writes `submission_filename()` with `official_payload()`. The whole returns
of such an export are checked with
`APP_RETURNS=export.jsonl cargo test --lib whole_returns -- --ignored`.
