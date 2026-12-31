# forms.buwiz.com: the filing site

The public site of the Buwiz Forms app
([BuwizForms/BuwizForms](https://github.com/BuwizForms/BuwizForms)). It is served
on the host in `FORMS_ORIGIN`.

| Path | What | Code |
|---|---|---|
| `/` | The home page: the app tour, the AI coworker demos and the FAQ | `src/account/pages/home.rs`, `src/sites/home.css`, `src/sites/demo.js`, `src/sites/demo.css` |
| `/download` | Official store badges first, with installer facts (version, size and SHA-256) and secondary installer links where a store is live | `src/account/pages/download.rs` |
| `/privacy` | The privacy policy of Buwiz Forms, the address the app stores list; linked from the footer | `src/account/pages/privacy.rs`, `src/account/pages/privacy_policy.md` |
| `/support` | How to reach support; the support address the app stores list; linked from the footer | `src/account/pages/support.rs` |
| `/delete-account` | How to delete a Buwiz account, what is removed and what is kept; the account-deletion address the app stores list. The deletion itself is on `account.buwiz.com/delete`, signed in | `src/account/pages/support.rs` |
| `/bir-forms`, `/bir-forms/{code}` | The BIR forms the app has, and a page for each: what it is for, when it is due, and whether the app files it | `src/account/pages/bir_forms.rs`, `src/sites/bir_forms.rs` |
| `/bir-deadlines` | When each form is due | the same |
| `/ebirforms-mac-iphone-android` | What the app offers a person who looks for eBIRForms on another device | the same |
| `/download/{platform}` | A counted redirect to the platform's live store, or to a direct installer file in R2 when the store is not live | `src/sites/downloads.rs`, `src/account/web.rs` |
| `/install-linux.sh` | The Linux install script, once a version is released | `src/sites/downloads.rs` |
| `/assets/screens/*`, `/assets/demo/*` | The tour screenshots and the demo assets | `src/assets/` |

The account's pages (`/login`, `/signup`, `/tins`, `/delete`, `/device`,
`/oauth/authorize`, the phone links, `/staff`) answer here with a 301 to the
same address on the account host: their forms are taken there only, and a
sign-in's cookie is that host's. See `is_account_page` in
`src/sites/canonical.rs`; a test asks of every new page which host has it.

The page renders server-side, with no client framework:
- the tour switches screens with radio buttons;
- the FAQ uses `<details>`;
- only the AI coworker demos need JavaScript.

The hero's Download button is picked from `User-Agent` on the server.

## Releases and downloads

The installers are in the R2 bucket served at `DOWNLOADS_URL`. Each app has
its own folder:
- the release automation uploads `{app}/releases/v{version}/{file}`, with that version's `manifest.json`;
- the owner releases a version by copying its manifest to `{app}/latest.json`.

For Buwiz Forms, run the **Publish eBIRForms downloads** workflow for the tag
with `make_latest` off to copy the installers and versioned manifest;
then run it again for the same tag with `make_latest` on, which copies the same
manifest to `ebirforms/latest.json`. Before that copy it requires the macOS
universal DMG, Windows x64 EXE and Linux x64 deb to be present.

After a version's manifest exists, publishing it is add-only: every stored
file entry is carried forward unchanged and its object is checked against the
stored SHA-256. Only `extra_file` may add a file; a newly appearing installer
asset is refused rather than riding along. The extra file may come from a draft
release and is checked only by the size and SHA-256 in the dispatch input. An
extra is never replaced in the version's manifest. To offer another one, run with
`make_latest`, `extra_file` and `replace_in_latest`: only `latest.json` names it in
place of the file with the same platform, kind and arch. A run with `make_latest`
alone offers the version's own manifest again.

While an app has no `{app}/latest.json`, the root `latest.json` is read
instead.

A store in review is not shown. iOS is store-only; Android serves a released
APK directly while Google Play is not live. Once it is live, the Android card
has the store's badge and says how to move there from that APK (a different
app id: Export in the old app for each branch, Import in the new one), and
`?kind=apk` goes to that card. A phone with no file goes back to its card on
`/download` (`/download#ios` or `/download#android`).
macOS and Windows show the live store badge first and the installer as a
secondary desktop link; Linux stays an installer download. Until a version is
released, installer facts say "Coming soon", but live stores still link.
Downloads and store clicks are counted per app in `download_counts`, under the
file's own version label when the manifest carries one; a store
click uses arch `store` and the store name as kind. A store redirect never
waits for `latest.json`: its count uses the release version already in memory
(the last known one), or an empty version when no manifest has been read yet.
The server keeps `latest.json` for a minute after each fetch. A failed
refresh keeps the last good one.

## SEO

`robots.txt` and the sitemap come from `src/sites/seo.rs`. The sitemap lists `/`,
`/privacy`, `/support`, `/delete-account` and the pages about the BIR's forms. `/download` is indexable and
listed once any store link is live or an installer release exists, with the
release date when one is known; only when neither is true is it `noindex`
and out of the sitemap. The account and API hosts send `X-Robots-Tag: noindex`.

## The privacy policy

`/privacy` is the app's `PRIVACY_POLICY.md` (hexuria/buwiz-forms), copied to
`src/account/pages/privacy_policy.md`. The page is written out by hand in
`privacy.rs`, and `tests/filing_site.rs` checks that its words are the copy's,
word for word. When the policy changes, copy the new file over, change the
page until the test passes, and change the sitemap date in `src/sites/seo.rs`.
