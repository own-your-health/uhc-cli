# Changelog

## v0.6.0

On cli-common v0.57.0 and medical-common v0.6.21 (from v0.56.0 and v0.6.19).

Upgrading needs nothing for sessions, and going back to v0.5.0 needs nothing:
the config and the vault are as v0.5.0 left them. Scripts change where they
relied on one of these:

**Breaking**

- **A command that nobody watches no longer waits for ever for the keychain.**
  Without a terminal it ends after 60 seconds with exit 3 (`key_not_read`). Do
  not run it again at once, since each run raises another dialog: answer the
  dialog, or run `uhc auth key` at the screen and choose Always Allow.
  `UHC_KEYCHAIN_WAIT` sets another wait in seconds, `0` for none.
- A missing, unknown or malformed `--profile` has `error.reason`
  `profile_required`, `profile_unknown` or `profile_invalid`. Exit 2, as before.

**Changed**

- `auth-reset/v1` is the family's document: `entries_removed`,
  `ended_at_provider: false` and a `remedy`. `sessions_removed`, the same count,
  is deprecated and goes at the next minor version.
- `records export --ndjson` without `--json` that fails before its stream begins
  prints its error document as stderr's last line, for medrec to read the
  reason.

**New**

- `auth key` reads the vault's key past every cache and says whether macOS asked
  (`auth-key/v1`). It takes neither `--profile` nor `--files`.

## v0.5.0

On cli-common v0.56.0 and medical-common v0.6.19 (from v0.55.0 and v0.6.16).

**Breaking**

- A keychain that did not give the vault's key has `error.reason`
  `key_not_read`: exit 1 for a denied dialog, exit 3 for a refusal or a dialog
  nobody answered within uhc's wait. A lost key is `vault_key_unusable`, a
  keychain out of reach `keychain_unreachable` (exit 5). `credential_unreadable`
  is only a stored session that is damaged.
- `profiles remove` with the keychain out of reach changes nothing (exit 5). It
  deleted the browser profile before it stopped.

**Fixed**

- `auth logout` whose session was deleted while another uhc held the lock, with
  a Chrome open on the browser profile as well, reported only the browser
  profile's error. The removal's error comes first, since it says to run the
  command again, and the browser's is a warning.

## v0.4.1

- A keychain that denies the read, does not answer or is out of reach no longer
  leaves these commands part of the way:
  - `profiles leftovers --remove` deleted the browser profile before it read
    the vault's key, so a second keychain dialog that was denied left the
    session without it. It reads the key first.
  - `auth logout` deleted the browser profile also when the session could not
    be deleted (the keychain out of reach, exit 5). It stops with both in
    place.
  - `auth login` read the key only to store the session, after you had signed
    in, when the profile had no session yet or with `--overwrite`. It reads the
    key before the window opens or stdin is read. With nothing stored for any
    profile it still reads the key only to store the session.
  - `auth login` and `auth status` could take a refused or unanswered read for
    a damaged session. Both now say what happened (exit 3).
  `profiles remove` with the keychain out of reach still deletes the browser
  profile before it stops (exit 5); run it again to finish.
- With the vault's key lost, `profiles leftovers` names `uhc auth reset`, as the
  other commands do.
- `auth reset` says that the member site is not told: the sessions end there
  by themselves.
- `auth reset` says what it covers: every `--config` shares the vault, so the
  sessions of all of them go. The question gives the number of sessions that
  no profile of this config has, when the vault can be listed without a
  keychain dialog. What it removes has not changed.

## v0.4.0

- **Breaking: every command that reads records or uses a sign-in names its
  source on the command line.** `--profile <NAME>` or `--files <DIR>`;
  without one it is exit 2, listing the configured profiles, before the
  keychain is read or a request made.
  - `UHC_PROFILE`, `UHC_FILES` and `UHC_IMPORT_DIR` are no longer read. A
    script that set one passes the flag instead. `--dir` still works for
    `--files`.
  - `import check` needs `--files <DIR>`. `config set import_dir` is exit 2,
    and a folder it stored earlier is not read; `config unset import_dir`
    removes it.
  - `--files` and `--profile` together are always exit 2. A flag used to win
    over the other source's variable.
  - With no source named, the error's message lists the configured profiles
    as well as `--files`, and its wording changed. Its code (`usage`) did
    not.
  - `--files` on a command that reads no records (`config`, `profiles`,
    `auth reset`, `info`, `self-update`, `completions`) is exit 2. It was
    ignored.
- **Breaking: `profiles add` and `profiles remove` print
  `profile-change/v1`** (`action`, `name`), not `profile-add/v1` and
  `profile-remove/v1`. Adding a profile that is configured is exit 2 (it was 0
  with `added: false`), and removing one that is not is exit 2 (it was 4).
  A setup step that may run twice checks `profiles list --json` first, and
  adds only a name that is not in it.
- `profiles rename <FROM> <TO>`: the profile stays signed in and keeps its
  labels and its browser profile. Nothing but the config changes.
- `profiles leftovers` lists the sessions and browser profiles that no profile
  in the config has; `--remove <STORAGE_NAME>` deletes one after asking.
  Another `--config` of yours may still use a listed one.
- A profile added from now on keeps its session and browser profile under a
  storage name of its own (`storage_name` in the config). So a profile removed
  and added again, or a config made anew, starts signed out.
- `auth login` stores nothing when its profile was removed while you signed
  in, and a site read writes no cookie back for one. A read that ends during
  `auth reset` cannot put its session back.
- `config show` says on stderr that a stored `import_dir` is not read.
- Two uhc commands that change the config at once both land (one could undo
  the other). A command that waits 10 seconds for the other is exit 5 and
  has changed nothing.
- cli-common v0.55.0 and medical-common v0.6.16 (were v0.33.5 and v0.6.10).
  Building needs Rust 1.89.

Upgrading: nothing to do for sign-ins. The profiles you have keep their
names, sessions, browser profiles and labels, in the same files and under the
same keychain item. As after any upgrade, macOS may ask once for that item.
Change scripts that relied on a variable or on `import_dir` first: v0.3.6
already takes both flags.

Going back to v0.3.6: it works as it did as long as no profile was added or
renamed since the upgrade. After that v0.3.6 refuses the config (exit 1, "was
written by a newer version") and changes nothing. Before you install it,
remove each profile added since and rename each renamed one back, with this
release; or put back a copy of `~/.config/uhc/config.json` made before the
first such change, and a profile added since then signs in again. v0.3.6 reads
`import_dir` again if it was not unset.

## v0.3.6

- Licensed under AGPL-3.0-only from this release; releases up to and
  including v0.3.5 were published under MIT OR Apache-2.0. Each release
  archive carries `LICENSE` beside the binary.
- A member-site claim's line that the claim's totals leave out is marked.
  The site keeps such a line in the claim with its own amounts, and nothing
  on the line says so.
  - FHIR: the line's `item.adjudication` gains an entry, category
    `https://github.com/own-your-health/uhc-cli/fhir/adjudication` code
    `not-counted`, with no amount.
  - `claims get --json` (`claim/v1`): every line gains `counted`, `false`
    on such a line.
  - The lines are the one set the plan paid nothing on whose charges and
    amounts owed are exactly what the totals are short of all the lines'.
    No line is marked when no set fits, when more than one does, when the
    lines' plan paid differs from the claim's, or when more than 16 lines
    are candidates.
- The discount rule from v0.3.5 now uses the same lines: a left-out line's
  write-off is taken out of the claim's discount. A claim that v0.3.5
  corrected gives the same totals.

## v0.3.5

- Fixed: a member-site claim's allowed amount (FHIR `eligible`, `allowed`
  in `claims get --json`) could be negative. The site's billed total can
  leave out a line whose write-off its discount still counts. When
  the lines' charges exceed the billed total by exactly the charges of the
  lines written off in full, the claim's discount (`saved`) now leaves
  those write-offs out too, and the allowed amount is the counted lines'.
  The lines themselves are unchanged.
- An ExplanationOfBenefit never carries a negative `eligible` amount: where
  the totals still do not add up, the claim or line has no `eligible`
  entry.

## v0.3.4

- The member site's plan balances answer says how the medical plan
  counts its deductible and out-of-pocket limit
  (`benefitsPeriodIndicator`, `CALENDAR_YEAR`), with no dates. uhc read
  that field and dropped it; it now uses it:
  - `accumulators --json` (`accumulator-list/v1`) rows add `period`
    (`{"start": "2026-01-01", "end": "2026-12-31"}`): the calendar year of
    the day read.
  - Changed in `accumulators`: `plan_year`, and so `--year`, is that
    calendar year. It was the year the member's current coverage took
    effect, which is wrong when that coverage began in an earlier year.
  - `records export` from the site gives each claim
    `ExplanationOfBenefit.benefitPeriod`: the calendar year it was served
    in, the same in every export. The site describes only the current
    plan, so uhc assumes it counted the same way in earlier years.
  - The export reads the plan balances once more for this. When that read
    fails, the claims are exported without `benefitPeriod`, and the
    trailer says so in `skipped[]` (code `upstream`). Only a refused
    session stops the export.
  - Without the `CALENDAR_YEAR` mark, balances have no `period`,
    `plan_year` stays the coverage's start year, and claims have no
    `benefitPeriod`.
- `Coverage.period` is unchanged: it is the day the member's current
  coverage took effect, which is not the plan year's start.
- cookie 0.18.3 in the lockfile, for RUSTSEC-2026-0594: in 0.18.2,
  private cookie nonces could repeat in processes that fork. uhc builds
  cookie without its private-cookie feature. No code change.

## v0.3.3

- A procedure code the site sends with one more letter or digit
  (`71046R`) is split from it. The line's FHIR
  `productOrService` codes the CPT or HCPCS code, where it was text
  before, and keeps the site's whole code as a second coding (system
  `https://github.com/own-your-health/uhc-cli/fhir/site-procedure-code`).
  The site does not say what it means, so uhc keeps it as given.
- Changed in `claims get --json` (`claim/v1`): on such a line,
  `procedure.code` is now the first five characters (`71046`), where it
  was the site's whole code (`71046R`). The procedure adds `suffix` (`R`)
  and `site_code` (`71046R`), both only on such lines. Other lines are
  unchanged.
- url 2.5.9 (and form_urlencoded 1.2.3) in the lockfile, for
  RUSTSEC-2026-0592: url 2.5.8 and older could overflow the stack in
  `Url::origin()` on nested `blob:` URLs. No code change.

## v0.3.2

- The repository moved to the own-your-health organization.
  `self-update` reads releases from own-your-health/uhc-cli, and
  medical-common is fetched from own-your-health/medical-common.
  cli-common stays under piekstra.
- The FHIR tag and benefit-type system URIs are unchanged: they are
  identifiers in records already imported, not links.

## v0.3.1

- Pinned cli-common v0.33.5 and medical-common v0.6.10, the pair
  medical-common lists. A `--json` error now carries `remedy`, the next
  step, apart from the message (cli-common v0.33.4).
- The member-lookup and `patients label` errors give their next step as that
  remedy: the `patients list` that lists the members, or the `patients
  label` that labels one. The message text is otherwise unchanged in
  meaning, and still repeats no `--patient` value.

## v0.3.0

Breaking for anyone passing a first name to `--patient`, or reading `label`
as a first name:

- With `--profile`, `--patient` takes a member's id or the label `patients
  label` gave it, not the first name the site shows. Use the id from
  `patients list`, or give the member that name as its label first.
- In `patients list` and the records stream's header, `PatientContext.label`
  keeps its name and changes meaning: it was the site's first name, and is
  now the household's label, absent until one is set. Read `name` for the
  name the source shows.
- On `claims list` and `accumulators` rows, `label` is renamed `first_name`.

The schema ids stay `/v1`: `label` was always medical-common's "the
household's own name, never read from the record" (DESIGN §1.3), and these
rows follow it now.

- `uhc patients label --profile <NAME> --patient <ID or LABEL> (<WHO> | --clear)`
  sets the household's own name for one member of a profile, in that
  member's grant in the profile's settings (medical-common v0.6.7, DESIGN
  §1). A read of the site records a grant for each member it lists. The
  label is unique within the profile and never a member's id; a collision,
  an empty label, or both or neither of `<WHO>` and `--clear` is exit 2; a
  member the profile does not have is exit 4, and the error does not repeat
  `--patient`. It makes no request and reads no secret. `info` lists the
  `patient-labels` capability.
- `PatientContext.label` (in `patients list` and the records stream's
  header) is that label, and absent until one is set. The site's first name
  is no longer the label: `patients list` shows the site's full name as
  `name`, and from `--files` the statement's name.
- `claims list` and `accumulators` rows name the member's first name as
  `first_name`, not `label`; the family's balance rows have none.
- Pinned medical-common v0.6.7.
- README: who uhc is for (any UnitedHealthcare member with a myuhc.com
  sign-in, no app registration), the site's terms on automated access in
  plain words, a quick start from `profiles add` to `medrec import`, which
  steps need a person, and how long a sign-in lasts. docs/api.md no longer
  describes one household's plan or decision.

## v0.2.3

- Error text names no member, by id or by name (medical-common DESIGN §1.3,
  e4ef786: a member id derived from a nine-digit member id is handled as
  that member id). With several members and no `--patient`, a shared first
  name, or no match, the error says how many and points at `patients list`
  instead of listing ids, and a typed `--patient` is not echoed. A
  statement read with issues is named in the stream's `statement_issues`
  skip by its own id and date, not by its `DocumentReference` id, which
  carries the member's. The statement id is that `DocumentReference` id's
  middle part (`doc-<statement>-<member>`), so a consumer can still match
  them.
- docs/fhir.md says the member id is §1.3's form; AGENTS.md says how a
  member id is handled.

## v0.2.2

- Every exported resource carries `meta.lastUpdated`, by medical-common
  v0.6.6's DESIGN §1.4:
  - from statements, a claim and a document carry their own statement's
    date, and the member, plan and payer carry the latest statement's date;
  - from the member site, a claim, the member, plan and payer carry the
    time of the read (the stream's `pulled_at`), and a document carries its
    creation date, so it stays the same resource from one read to the next.

  A date is that day at `00:00:00Z`; a missing or impossible one leaves the
  stamp out. A records store that gets one claim from both sources keeps
  the newer version instead of whichever it imported last, so a statement
  imported after the site no longer replaces the site's procedure codes and
  claim type.
- docs/fhir.md says how the member id meets medical-common's patient id
  rule (DESIGN §1.3) and why its form stays as it is: a new derivation
  would make a store file every member again.
- medical-common v0.6.6. Its store library treats a site re-read that
  changed only `meta.lastUpdated` as the same version, refreshed in place,
  so a store files no new copy. The member, plan and payer built from
  statements come from the whole folder, never from `--since`'s range, as
  its DESIGN §1.4 requires; a test now holds that.

## v0.2.1

The statements and the site now agree on who a member is.

- A member id printed with a letter before its digits (older statements:
  `A` + nine digits) is the site's nine digits. Each member on those
  statements had a second patient id, so a store filed their claims apart
  from the site's.
- A missing or unknown `--patient` names the source's own command
  (`uhc --profile <NAME> patients list` or `uhc --files <DIR> patients
  list`); plain `uhc patients list` names no source and is exit 2.
- docs/fhir.md lists the claims the two sources still file differently,
  and why.

## v0.2.0

The member site as a source. `uhc auth login --browser --profile <NAME>`
signs in to myuhc.com in a Chrome window as the member, and every record
command run with `--profile` reads the site's own data: members, claims with
their service lines, plan balances and documents. The statement files stay
a source, named with `--files`. Each login is its own profile, and the
sessions live in an encrypted vault.

- The member site is a source: every command that reads records reads
  member.uhc.com with `--profile <NAME>` (`patients list`, `claims list`
  and `get`, `accumulators`, `documents list` and `download`,
  `records export --ndjson`), with the files source's schemas and ids, so
  a member or claim is one record to medrec from either. The site adds the
  claim type (professional, institutional, pharmacy, oral), CPT, HCPCS and
  CDT codes, revenue codes, tooth numbers, remark codes as process notes,
  the network status, members' birth dates and plan periods, and every
  document addressed to the member (EOBs, health statements, letters). A
  reprocessed claim is its latest version and a reversed pharmacy claim is
  cancelled; a claim still in process is skipped (`in_process`). From the
  site, `--since D` reads the details of the claims processed since D only.
  Four GraphQL queries and the document download, one request a second,
  queries only; an expired session is exit 3 naming the sign-in, the
  edge's refusal, 429, 5xx and GraphQL errors are exit 5. `records export
  -o` is refused for the site.
- Statements: a pharmacy claim's `ExplanationOfBenefit` is `type`
  `pharmacy`; `claims list` items gain `type`, and a claim's lines their
  site codes. `document` in `claims list` and `accumulators` is left out
  when there is none (the site's balances).
- A command that reads records names its source: `--files <DIR>` or
  `UHC_FILES`, the family's spelling (`--dir` and `UHC_IMPORT_DIR` stay as
  older names; the two variables naming different folders is exit 2) for
  downloaded statements, or
  `--profile <NAME>` (`UHC_PROFILE`) for a member-site sign-in. Without one
  it is exit 2; before, no flag read `config set import_dir`, which is now
  `import check`'s folder only. `import check`, `info`, `config`,
  `self-update` and `completions` take no `--profile`.
- Profiles (cli-common's `pk_cli_config::profile`): `profiles add <NAME>`,
  `profiles list` (`profile-list/v1`) and `profiles remove <NAME>`, kept in
  uhc's config. A command that signs in needs a configured one: missing,
  malformed or unknown is exit 2 listing the configured names, and a lone
  profile is never picked. `profiles remove` removes the profile's session
  and its kept browser profile first; it asks, and without a terminal needs
  `--force` (exit 6).
- The member-site session is per profile: `auth login`, `status` and
  `logout` take `--profile <NAME>`, and `--browser` signs in through that
  profile's own kept Chrome profile, which `auth logout --profile <NAME>`
  removes. Sessions are entries `<profile>/session` in uhc's vault
  (`pk_cli_auth::vault`): encrypted owner-only files under
  `~/.config/uhc/vault/`, all under one keychain item (`vault-key` in
  `piekstra.uhc`), so a new build asks the keychain once for every profile.
  `auth reset` removes every session and the key (asks; `--force` without a
  terminal, exit 6 without).
- `info` lists `records-files` among its capabilities: `records export
  --files <DIR>` streams the statement files with no sign-in (`method:
  "portal"`, no `patient.session`), and a records store passes `--files`
  only to a provider listing it.
- `info` lists `login-profiles` among its capabilities, where a records
  store looks for it (medical-common DESIGN.md §1.1), and `auth.required`
  is true, in `auth status` too: without `--files`, a record command signs
  in, so medrec passes `--profile`. Its profiles stay `health-records/v1`
  and `documents/v1`.
- `uhc --profile <NAME> api GET <PATH>` and `api POST <PATH> --data
  '{"query": ...}'`: one read of the member site, printed as the JSON it
  answers. Read-only: another method or host, a GraphQL document with any
  operation but a query, a persisted query or a sign-out path is exit 2
  before anything is sent.
- A statement's claim block holding several claims, each opening with its
  own "Provider:" line, is read as that many claims (UHC's layout). Before,
  a second claim in a block was folded into the first. A continued page
  heading over the processing codes alone opens no claim.
- A pharmacy benefit's claim on a medical statement ("Provider: Pharmacy")
  is `rx` + the first 17 digits of its pharmacy claim number, which the
  statement prints as the patient account number (`docs/fhir.md`).

- From `--files`, `patients list` lists no `label` (a label belongs to a
  profile, medical-common DESIGN.md §1.1), and `--patient` takes a
  member's id only; a first name is exit 4. `records export` needs no
  `--patient` when there is one member, from either source; with several
  it is exit 2 naming their ids. A member has the same `organization` and
  `patient.id` from either source, and a records store merges the two.
- On medical-common v0.6.2 and cli-common v0.33.2 (earlier in this
  release: medical-common v0.2.0 and cli-common v0.31.1). The config file,
  which holds the profile names, is written owner-only (`0600`) by rename.
  `documents download` writes through `pk_cli_core::private_file`: an
  `--overwrite` replaces a file by rename, so a failed write keeps the old
  one, and never leaves a partial file. `records export -o`
  renames the stream into place only once it is written: a complete one
  replaces `records.ndjson`, an incomplete one goes to
  `records.incomplete.ndjson` and the last complete export stays, and a
  failed write leaves nothing behind.
- A folder whose statements could not be read (exit 5) says so, as
  "the statements could not be read: …", no longer as a network error.
- `auth login --browser [--fresh-profile] [--overwrite]` and `--stdin`
  keep a member-site session; `auth status` reports it (`method: "browser-session"`, its
  capture time, `browser_profile`) and `auth logout` removes it, then the
  kept Chrome profile. One GraphQL read checks a session before it is
  stored (401 JSON when signed out); `--no-verify` stores one unchecked.
  `--stdin` and `--from-env` need `--user-agent`, the browser's: the site's
  edge refuses a request without one.

## v0.1.0

The first release. `uhc` reads the UnitedHealthcare Explanation of Benefits
statement PDFs downloaded from myuhc.com into a folder (`docs/api.md` has
why: UHC's Patient Access API does not serve employer plans).

- `records export --patient <id> --ndjson`: `records-stream/v1` with
  `Patient`, `Organization`, `Coverage`, one `ExplanationOfBenefit` per
  claim and each statement as `DocumentReference` + `Binary`
  (`docs/fhir.md`). `--since D` is what changed since D.
- `patients list`, `claims list`, `claims get`, `accumulators`,
  `documents list`, `documents download [--all]`, `import check`.
- `auth status` reports no sign-in needed; `auth login` is a usage error.
- Built on cli-common v0.31.0 and medical-common v0.1.0: the stream,
  `records-export/v1`, `patient-list/v1` (`PatientContext`) and
  `documents/v1` are the `health-records/v1` profile's. A `documents list`
  id is the export's `DocumentReference` id.
- Read-only: nothing writes to UnitedHealthcare, and nothing is sent
  anywhere. Text comes from the local `pdftotext`.
