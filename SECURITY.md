# Security

Report a vulnerability privately through GitHub's "Report a vulnerability"
(Security tab), not in an issue.

## What uhc touches

- Reads the PDFs in the folder given with `--files` (one level of
  subfolders, symlinks not followed, 32 MiB per file) and runs the local `pdftotext` on
  each (60-second limit, 20 MB of text). No shell is involved.
- Writes only where asked: `documents download` (owner-only 0600 files,
  never replacing one without `--overwrite`) and `records export -o`
  (statement files only; the member site streams to stdout).
- Contacts no server except GitHub, for `self-update`, and
  `https://member.uhc.com`: for `auth login`, a Chrome window the owner signs
  in through and one GraphQL read that checks the session before it is
  stored; for a command run with `--profile`, the member's own reads. Every
  request is a GraphQL query or a `GET` (uhc sends no mutation), one at a
  time and at least a second apart, with a 30-second limit and no redirect
  followed. Every URL is built from that fixed origin; a document's PDF is
  asked for by its id and class, never by a link from an answer. `uhc api`
  is held to the same: a path on that origin, `GET` or a GraphQL document of
  queries only (no mutation, subscription or persisted query), checked
  before anything is sent.
- A cookie the site changes is written back to the profile's session once
  the command has succeeded, unless a newer sign-in replaced the stored
  session meanwhile. A failed write-back is a warning on stderr, not an
  error.
- Reads a member's records only from the source named on the command line:
  `--profile <NAME>` or `--files <DIR>`. No variable, setting or default
  stands in for either, and without one a command stops before it reads the
  keychain or makes a request.
- Stores one credential per profile, its member-site session: the
  `Cookie` header, the browser's user agent and the capture time, as the
  vault entry `<storage name>/session`. The vault (`pk_cli_auth::vault`) is
  encrypted owner-only files under `~/.config/uhc/vault/`, with one key in
  the keychain (service `piekstra.uhc`, account `vault-key`). A session never
  goes on a command line or into a log.
- Keeps one Chrome profile per uhc profile for `auth login --browser`, so
  the site remembers the device:
  `~/Library/Application Support/piekstra.uhc/browser-profile-<storage name>`
  (under `$XDG_DATA_HOME` on Linux), owner-only (`0700`, a launch is refused
  otherwise). It holds the site's cookies, which Chrome encrypts, and its
  site storage and the window's history, which only the mode protects.
  `--fresh-profile` signs in without it.
- `auth logout --profile <NAME>` removes the profile's session, then its
  Chrome profile. With Chrome open on that profile the session is gone and
  the Chrome profile stays, and the command says so. With the keychain out of
  reach both stay. uhc does not sign out of the member site: the session ends
  there by itself.
- `profiles remove <NAME>` asks whether the keychain can be reached, then
  removes the Chrome profile, then the session, then the profile from the
  config. With Chrome open on it, or the keychain out of reach (exit 5), it
  refuses and removes nothing.
- `auth reset` removes every session and the vault key, and no Chrome
  profile. Every `--config` shares the vault, so this covers the profiles of
  all of them.
- A profile's storage name is the name it was added with, followed by 16
  random hex digits if a release after v0.3.6 added it. `profiles rename`
  does not change it, so both stay where they are. `profiles leftovers` lists
  what is kept under a storage name that no profile in the config has, and
  `--remove` deletes it after asking. With the vault's key lost it stops with
  an error, and `auth reset` is the way out; `auth logout` and `profiles
  remove` need no key.
- The config file (`~/.config/uhc/config.json`, owner-only) holds the profile
  names and, for each, its members' ids and the labels you gave them.
  `config.json.lock` and `token-refresh.lock` beside it are empty. The first
  storage name written to it leaves a copy of the file as it was beside it,
  `config.json.before-storage-names` (owner-only), for going back to a release
  before.
- A keychain dialog nobody answers: at a terminal the command waits for it;
  without one, it ends after 60 seconds with exit 3 (`key_not_read`), and
  `UHC_KEYCHAIN_WAIT` sets another wait.

## What uhc never does

- Writes to UnitedHealthcare.
- Prints names, amounts or ids in `import check`, which exists to be shared.
- Sends a statement or its contents anywhere: the output goes to stdout or a
  file you name.
