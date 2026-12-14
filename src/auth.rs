//! `auth login`, `auth status`, `auth logout` and `auth reset`, and what
//! `profiles remove` removes: a member-site session per profile (DESIGN.md
//! §1.7, §2.2, §2.5), kept through [`SessionStore`], which alone knows where.
//!
//! A `--browser` sign-in runs Chrome in the profile's own kept browser
//! profile (`Launch::profile_name`), so the site remembers each account's
//! device apart and one account's window never opens signed in as another;
//! `auth logout --profile <NAME>` removes the session, then that browser
//! profile. While `UHC_KEYCHAIN_SERVICE` points the store elsewhere
//! ([`session::hermetic`]), nothing touches the real browser profiles:
//! `auth status` does not report them, `auth logout` leaves them in place,
//! and `auth login --browser` signs in through a fresh one.

use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::vault::KEY_UNUSABLE;
use pk_cli_auth::{AuthLogin, AuthMethod, AuthStatus};
use pk_cli_browser::{BrowserError, Confirm, Launch};
use pk_cli_core::{output, CliError};
use pk_cli_secrets::Secret;
use reqwest::header::HeaderValue;
use serde_json::{json, Value};
use std::cell::Cell;

use crate::cli::{LoginCmd, BIN};
use crate::session::{self, Held, Session, SessionStore, KEYCHAIN_SERVICE_ENV};
use crate::site;
use pk_cli_auth::profile::{browser_signin, remove_with_browser, store_signin};
use pk_cli_config::profile::command::DropEntry;
use pk_cli_config::profile::leftovers::{Leftover, Leftovers, LeftoversArgs};
use pk_cli_config::profile::{ProfileName, Profiles, StorageName, StoredProfile};

// ----------------------------------------------------------------- login

/// `load` reads the profiles as they are now: a sign-in whose profile was
/// removed meanwhile stores nothing.
pub fn login(
    cmd: &LoginCmd,
    signed_in: &StoredProfile,
    json: bool,
    quiet: bool,
    load: impl Fn() -> Result<Profiles, CliError>,
) -> Result<(), CliError> {
    check_login_flags(cmd)?;
    login_in(&SessionStore::open()?, cmd, signed_in, json, quiet, load)
}

/// A refused combination reaches neither the keychain nor the site.
fn check_login_flags(cmd: &LoginCmd) -> Result<(), CliError> {
    let LoginCmd {
        login,
        browser,
        user_agent,
    } = cmd;
    let manual = login.source.stdin || login.source.from_env.is_some();
    if browser.browser && manual {
        return Err(CliError::Usage(
            "--browser takes the session from the browser; drop --stdin and --from-env".into(),
        ));
    }
    if login.source.stdin && login.source.from_env.is_some() {
        return Err(CliError::Usage("pass one of --stdin and --from-env".into()));
    }
    if user_agent.is_some() && !manual {
        return Err(CliError::Usage(
            "--user-agent goes with --stdin or --from-env; --browser reads the browser's own".into(),
        ));
    }
    if manual && user_agent.is_none() {
        return Err(CliError::Usage(
            "--stdin and --from-env need --user-agent: the User-Agent of the browser the Cookie header was \
             copied from, from the same DevTools request. The site's edge refuses a request without a \
             browser's, so a session without one can never be used"
                .into(),
        ));
    }
    if !browser.browser && !manual {
        return Err(CliError::Usage(
            "pass --browser to sign in through a Chrome window, or --stdin with the Cookie header of a \
             member.uhc.com request copied from the browser's DevTools"
                .into(),
        ));
    }
    Ok(())
}

/// [`login`] with its flags checked, into `store`.
pub(crate) fn login_in(
    store: &SessionStore,
    cmd: &LoginCmd,
    signed_in: &StoredProfile,
    json: bool,
    quiet: bool,
    load: impl Fn() -> Result<Profiles, CliError>,
) -> Result<(), CliError> {
    let profile = signed_in.name();
    let LoginCmd {
        login,
        browser,
        user_agent,
    } = cmd;
    let verify = !login.no_verify;
    // Before Chrome opens or stdin is read, so no sign-in is spent on a
    // session that would not be stored.
    // The key is read whoever's entry is there: without it nothing can be
    // stored, for a profile that has no session yet either. Not with an empty
    // vault, though its keychain item can still be there (`auth logout` leaves
    // it): then the first read of the key is the one that stores.
    store.check_key()?;
    let stored = match store.held(signed_in)? {
        Held::Nothing => false,
        Held::Session(_) => true,
        Held::Lost(_) => true,
    };
    if stored && !login.overwrite {
        return Err(CliError::Usage(format!(
            "a member-site session is already stored for profile `{profile}`; pass --overwrite to replace it \
             (`{BIN} auth logout --profile {profile}` removes it)"
        )));
    }
    match user_agent.as_deref() {
        None => browser_signin(
            &store.lock,
            load,
            signed_in,
            || browser_session(signed_in, browser.fresh_profile, verify, quiet),
            |_, session| store.put(signed_in, &session),
            forget_browser,
        )?,
        Some(agent) => {
            store.lock.before_signin()?;
            let session = manual_session(&login.source.read(None)?, agent, verify, profile, site::confirm_session)?;
            store_signin(&store.lock, load, signed_in, |_| store.put(signed_in, &session))?
        }
    }
    if verify {
        if !quiet {
            eprintln!("member-site session stored for profile `{profile}`");
        }
    } else {
        // Even under -q: the session is stored with nothing to show it works.
        eprintln!(
            "warning: the session was stored unverified (--no-verify): no member-site read checked it. \
             `{BIN} auth login --browser --profile {profile} --overwrite` replaces it"
        );
    }
    if json {
        output::json(&AuthLogin::stored(verify).to_json());
    }
    Ok(())
}

/// The session from a Chrome window: the owner signs in on the site's own
/// page, and the capture hands over the `uhc.com` jar once a signed-in page
/// is open and, with `verify`, [`site::confirm_candidate`] accepts it.
fn browser_session(signed_in: &StoredProfile, fresh: bool, verify: bool, quiet: bool) -> Result<Session, CliError> {
    let profile = signed_in.name();
    let scratch = fresh || session::hermetic();
    if scratch && !fresh && !quiet {
        eprintln!(
            "{KEYCHAIN_SERVICE_ENV} is set, so this sign-in uses a fresh browser profile and leaves the kept one alone"
        );
    }
    let launch = Launch::new(BIN)
        .url(site::START_URL)
        .profile_name(signed_in.storage())
        .fresh_profile(scratch)
        .login_hint(format!("{BIN} auth login --browser --profile {profile}"))
        .quiet(quiet);
    let captured = pk_cli_browser::capture(launch, &site::capture(verify)?, pk_cli_browser::DEFAULT_TIMEOUT).map_err(
        |e| match e {
            e @ BrowserError::ChromeNotFound(_) => CliError::from(e).with_remedy(format!(
                "without Chrome, copy the Cookie header of a member.uhc.com request from a signed-in browser's \
                 DevTools and pipe it to `{BIN} auth login --stdin --user-agent <UA> --profile {profile}`"
            )),
            e => e.into(),
        },
    )?;
    let cookie_header = captured
        .cookie_header()
        .ok_or_else(|| CliError::Other("the sign-in handed over no uhc.com cookie jar".into()))?;
    Ok(Session::new(cookie_header, captured.user_agent().map(str::to_string)))
}

/// A `--stdin` (or `--from-env`) import, checked with `confirm` unless
/// `verify` is off. Unlike a browser capture, any answer short of `Ready`
/// stores nothing, because the value can be piped again.
fn manual_session(
    raw: &Secret,
    user_agent: &str,
    verify: bool,
    profile: &ProfileName,
    confirm: impl FnOnce(&str, Option<&str>) -> Confirm,
) -> Result<Session, CliError> {
    let cookie_header = cookie_header_from(raw)?;
    if verify {
        match confirm(cookie_header.expose(), Some(user_agent)) {
            Confirm::Ready => {}
            Confirm::NotYet(reason) => {
                return Err(CliError::Auth(format!(
                    "the member site did not accept the session ({reason}); nothing was stored"
                ))
                .with_remedy(format!(
                    "sign in with `{BIN} auth login --browser --profile {profile}`; --no-verify stores the header \
                     unchecked"
                )))
            }
            Confirm::Undecided { reason, .. } => {
                return Err(CliError::Upstream(format!(
                    "the member site's answer did not show whether the session works ({reason}); nothing was stored"
                ))
                .with_remedy("pipe it again in a few minutes"))
            }
            Confirm::Fail(e) => return Err(e),
            _ => {
                return Err(CliError::Other(
                    "the session check answered in a way this uhc does not know; nothing was stored".into(),
                ))
            }
        }
    }
    Ok(Session::new(cookie_header, Some(user_agent.to_string())))
}

/// The `Cookie` header value a `--stdin` import read: trimmed, a leading
/// `Cookie:` dropped, one line of `name=value` pairs. The errors never quote
/// it.
fn cookie_header_from(raw: &Secret) -> Result<Secret, CliError> {
    let text = raw.expose().trim();
    let text = match text.get(..7) {
        Some(name) if name.eq_ignore_ascii_case("cookie:") => text[7..].trim_start(),
        _ => text,
    };
    if text.is_empty() {
        return Err(CliError::Usage("the Cookie header read is empty".into()));
    }
    if !text.contains('=') || HeaderValue::from_str(text).is_err() {
        return Err(CliError::Usage(
            "what was read is not one Cookie header value (`name=value; name=value`, on one line); copy the \
             value of a member.uhc.com request's Cookie header from DevTools"
                .into(),
        ));
    }
    Ok(Secret::new(text))
}

// ---------------------------------------------------------------- status

/// `auth status`: local facts only, no request. `required` is true, as in
/// `info`: without --files, every record command signs in.
pub fn status(profile: &StoredProfile, json: bool, quiet: bool) -> Result<(), CliError> {
    let store = SessionStore::open()?;
    let (stored, session) = match store.held(profile)? {
        Held::Nothing => (false, None),
        Held::Session(session) => (true, Some(*session)),
        Held::Lost(e) if e.reason() == Some(KEY_UNUSABLE) => return Err(e),
        Held::Lost(e) => {
            eprintln!("warning: {}", e.message());
            (true, None)
        }
    };
    let mut status = AuthStatus::new(true, session.is_some(), AuthMethod::BrowserSession);
    status.account = Some(profile.name().to_string());
    status.credential_in_keychain = Some(stored);
    let (kept, line) = browser_profile_status(session::hermetic(), || {
        pk_cli_browser::named_profile_exists(BIN, profile.storage())
    });
    status.browser_profile = kept;
    if let (Some(line), false) = (line, quiet) {
        eprintln!("{line}");
    }
    let captured_at = session.as_ref().map(|s| s.captured_at.clone());
    if json {
        let mut v = status.to_json();
        if let Some(at) = &captured_at {
            v["captured_at"] = json!(at);
        }
        output::json(&v);
    } else {
        status.render();
        if let Some(at) = &captured_at {
            println!("Captured:      {at}");
        }
    }
    Ok(())
}

/// `auth status`'s browser field: whether a `--browser` sign-in keeps a
/// profile here, not whether it is signed in, and any line for stderr. A
/// profile that needs repair is a warning and leaves the field out, and so
/// does [`KEYCHAIN_SERVICE_ENV`], under which nothing reads the real profile.
/// The check is passed in: the binary binds it to `profile_exists(BIN)`, the
/// tests to `profile_exists_in` under a temp dir.
fn browser_profile_status(
    overridden: bool,
    exists: impl FnOnce() -> Result<bool, BrowserError>,
) -> (Option<bool>, Option<String>) {
    if overridden {
        return (
            None,
            Some(format!(
                "{KEYCHAIN_SERVICE_ENV} is set, so the kept browser profile is not reported"
            )),
        );
    }
    match exists() {
        Ok(kept) => (Some(kept), None),
        Err(e) => (None, Some(format!("warning: {e}"))),
    }
}

// ---------------------------------------------------------------- logout

pub fn logout(profile: &StoredProfile, json: bool, quiet: bool) -> Result<(), CliError> {
    let done = forget_login(profile)?;
    if json {
        output::json(&done.to_json());
    } else if !quiet {
        eprintln!("{}", done.line());
    }
    Ok(())
}

/// What a login keeps, removed: the profile's session, then the browser
/// profile its `--browser` sign-in keeps (`forget_named_profile`), which
/// [`session::hermetic`] leaves alone. `auth logout` and `profiles remove`.
pub fn forget_login(profile: &StoredProfile) -> Result<LoggedOut, CliError> {
    let store = SessionStore::open()?;
    let forget = (!session::hermetic()).then_some(|| pk_cli_browser::forget_named_profile(BIN, profile.storage()));
    run_logout(&store.lock, || store.delete(profile), forget, profile.name())
}

/// [`forget_login`] for `profiles remove`: refused while Chrome is open, and
/// `drop_entry` takes the profile out of the config under the lock.
pub fn remove_login(gone: &StoredProfile, drop_entry: DropEntry<'_>) -> Result<(), CliError> {
    remove_from(&SessionStore::open()?, gone, forget_browser, drop_entry)
}

/// [`remove_login`] over `store`. It reads no keychain item.
pub(crate) fn remove_from(
    store: &SessionStore,
    gone: &StoredProfile,
    forget_browser: impl Fn(&StorageName) -> Result<bool, BrowserError>,
    drop_entry: DropEntry<'_>,
) -> Result<(), CliError> {
    remove_with_browser(
        &store.lock,
        gone,
        || store.reachable(),
        forget_browser,
        || store.delete(gone),
        drop_entry,
    )
    .map(drop)
}

/// What `profiles leftovers` looks at: the vault, and the browser profiles
/// unless [`session::hermetic`].
pub fn leftovers(args: &LeftoversArgs, found: &mut Leftovers) -> Result<(), CliError> {
    SessionStore::open()?.leftovers(args, found)?;
    if !session::hermetic() {
        for storage in pk_cli_browser::named_profiles(BIN)? {
            found.browser_profile(storage);
        }
    }
    Ok(())
}

/// The steps that can refuse come first, with everything then left in place:
/// the keychain, then the browser profile (a Chrome still open on it).
pub fn remove_leftover(left: &Leftover) -> Result<(), CliError> {
    remove_leftover_from(&SessionStore::open()?, left, forget_browser)
}

/// [`remove_leftover`] over `store`.
fn remove_leftover_from(
    store: &SessionStore,
    left: &Leftover,
    forget_browser: impl Fn(&StorageName) -> Result<bool, BrowserError>,
) -> Result<(), CliError> {
    if left.entries > 0 {
        store.check_key()?;
    }
    forget_browser(&left.storage_name)?;
    store.remove_leftover(left)
}

/// The kept browser profile, which [`session::hermetic`] leaves alone.
fn forget_browser(storage: &StorageName) -> Result<bool, BrowserError> {
    if session::hermetic() {
        return Ok(false);
    }
    pk_cli_browser::forget_named_profile(BIN, storage)
}

/// What `auth logout` removed (`auth-logout/v1`).
#[derive(Debug, PartialEq, Eq)]
pub struct LoggedOut {
    pub session_removed: bool,
    /// `None` when the profile was left alone ([`KEYCHAIN_SERVICE_ENV`]).
    pub browser_profile_removed: Option<bool>,
}

impl LoggedOut {
    fn to_json(&self) -> Value {
        let mut v = json!({ "schema": "auth-logout/v1", "session_removed": self.session_removed });
        if let Some(removed) = self.browser_profile_removed {
            v["browser_profile_removed"] = removed.into();
        }
        v
    }

    fn line(&self) -> String {
        format!(
            "logged out: {}; {}",
            session_said(self.session_removed),
            profile_said(self.browser_profile_removed)
        )
    }
}

fn session_said(removed: bool) -> &'static str {
    if removed {
        "the session was removed from the vault"
    } else {
        "no session was stored"
    }
}

fn profile_said(removed: Option<bool>) -> String {
    match removed {
        Some(true) => "the browser profile was removed".into(),
        Some(false) => "no browser profile was kept".into(),
        None => format!("{KEYCHAIN_SERVICE_ENV} is set, so the kept browser profile was left alone"),
    }
}

/// `auth logout`'s two removals: the session first, under `lock`, then the
/// browser profile (`None` leaves it alone). A session that could not be
/// deleted stops it, with the browser profile left too. One that was deleted
/// while another process kept the lock does not: the browser profile goes as
/// well, and the error then says what to do about a renewal in flight. The
/// removals are passed in, so a test never removes the owner's session or
/// profile.
fn run_logout(
    lock: &RefreshLock,
    delete_session: impl Fn() -> Result<bool, CliError>,
    forget_profile: Option<impl FnOnce() -> Result<bool, BrowserError>>,
    who: &ProfileName,
) -> Result<LoggedOut, CliError> {
    let again = format!("run `{BIN} auth logout --profile {who}` again");
    // Whether there was a session, once a delete has gone through.
    let deleted = Cell::new(None);
    let settled = lock.forget(|| {
        let found = delete_session()?;
        deleted.set(Some(deleted.get().unwrap_or(false) || found));
        Ok(())
    });
    let Some(session_removed) = deleted.get() else {
        return Err(match settled {
            Err(e) if e.remedy().is_none() => e.with_remedy(format!("the browser profile was left in place; {again}")),
            Err(e) => e,
            Ok(()) => CliError::Other("the session was not deleted".into()),
        });
    };
    let browser = forget_profile.map(|forget| forget()).transpose();
    // The removal's error comes first: it says to run the command again. The
    // browser profile's is then a warning.
    if let (Err(_), Err(e)) = (&settled, &browser) {
        eprintln!("warning: {e}");
    }
    let browser_profile_removed = match (&settled, browser) {
        (Err(_), Err(_)) => None,
        (_, browser) => browser.map_err(|e| {
            CliError::from(e).with_remedy(format!(
                "{}; the browser profile is all that is left: {again}",
                session_said(session_removed)
            ))
        })?,
    };
    settled.map_err(|e| match e.remedy() {
        None => e.with_remedy(format!("{}; {again}", profile_said(browser_profile_removed))),
        Some(_) => e,
    })?;
    Ok(LoggedOut {
        session_removed,
        browser_profile_removed,
    })
}

// ----------------------------------------------------------------- reset

/// What `auth reset` asks. One vault serves every `--config`, so it names
/// how many sessions no profile of this one has, when the vault can be
/// listed without a keychain dialog; its key is often why one resets it.
fn reset_question(store: &SessionStore, load: impl FnOnce() -> Result<Profiles, CliError>) -> String {
    let quietly = LeftoversArgs {
        no_dialog: true,
        ..Default::default()
    };
    let others = load().and_then(|profiles| {
        let mut found = Leftovers::new(BIN, &profiles)?;
        store.leftovers(&quietly, &mut found)?;
        Ok(found.list().leftovers.iter().map(|l| l.entries).sum::<usize>())
    });
    let others = match others {
        Ok(0) | Err(_) => String::new(),
        Ok(1) => ", 1 of them of no profile in this config".into(),
        Ok(n) => format!(", {n} of them of no profile in this config"),
    };
    format!(
        "Remove every member-site session in uhc's vault{others}, and the vault's key? The member site is not told. Every --config \
         shares the vault. Each profile signs in again after"
    )
}

/// `auth reset`: every session in the vault and its key, whichever `--config`
/// they are of, removed under the refresh lock and the vault's key lock
/// (`SessionStore::clear`). For a key that is lost or damaged, when no
/// session reads; the profiles and the kept browser profiles stay.
/// Destructive, so it asks on a terminal and needs `--force` otherwise
/// (exit 6), decided before the vault is opened.
pub fn reset(
    force: bool,
    interactive: bool,
    json: bool,
    quiet: bool,
    load: impl FnOnce() -> Result<Profiles, CliError>,
) -> Result<(), CliError> {
    let what = "remove every --config's member-site sessions and the vault's key";
    pk_cli_core::confirm::require_confirmable(force, interactive, what)?;
    let store = SessionStore::open()?;
    if !force {
        pk_cli_core::confirm::confirm(force, &reset_question(&store, load))?;
    }
    let v = reset_done(&store)?;
    if json {
        output::json(&v);
    } else if !quiet {
        eprintln!("{}", reset_text(&v));
    }
    Ok(())
}

/// The reset itself, once asked, and its `auth-reset/v1` document: the
/// family's (cli-common DESIGN §2.5), `entries_removed` and
/// `ended_at_provider`. `sessions_removed` is the earlier name for the count,
/// deprecated, and goes at the next minor.
pub fn reset_done(store: &SessionStore) -> Result<Value, CliError> {
    let removed = store.clear()?;
    Ok(json!({
        "schema": "auth-reset/v1",
        "entries_removed": removed,
        "sessions_removed": removed,
        "ended_at_provider": false,
        "remedy": format!("sign in again: `{BIN} auth login --browser --profile <NAME>`"),
    }))
}

/// What `auth reset` says on stderr without `--json`.
pub fn reset_text(v: &Value) -> String {
    format!(
        "reset: {} stored session(s) and the vault's key removed, and the member site was not told; {}",
        v["entries_removed"],
        v["remedy"].as_str().unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adult1() -> ProfileName {
        ProfileName::parse("adult1").unwrap()
    }

    /// A refresh lock of the caller's own: tests run at once, and one that
    /// finds its lock held deletes twice.
    fn own_lock() -> RefreshLock {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("uhc-auth-lock-{}-{n}", std::process::id());
        RefreshLock::at(std::env::temp_dir().join(name).join("token-refresh.lock"))
    }

    #[test]
    fn a_cookie_header_is_one_line_of_pairs() {
        let read = |s: &str| cookie_header_from(&Secret::new(s));
        assert_eq!(
            read("  dummy_a=1; dummy_b=2\n").unwrap().expose(),
            "dummy_a=1; dummy_b=2"
        );
        assert_eq!(read("Cookie: dummy_a=1").unwrap().expose(), "dummy_a=1");
        assert_eq!(read("cookie:dummy_a=1").unwrap().expose(), "dummy_a=1");
        for bad in [
            "",
            "  \n",
            "Cookie:",
            "not a header",
            "dummy_a=1\ndummy_b=2",
            "dummy_a=1\u{7}",
        ] {
            let e = read(bad).err().unwrap();
            assert_eq!(e.exit_code(), 2, "{bad:?}");
            assert!(!e.message().contains("dummy"), "{}", e.message());
        }
    }

    /// A `--stdin` import stores only what the read accepted, unless
    /// --no-verify skips the read.
    #[test]
    fn a_manual_import_stores_only_an_accepted_session() {
        let raw = Secret::new("dummy_a=1");
        let agent = "Mozilla/5.0 (test)";
        let ok = manual_session(&raw, agent, true, &adult1(), |h, a| {
            assert_eq!(h, "dummy_a=1");
            assert_eq!(a, Some("Mozilla/5.0 (test)"));
            Confirm::Ready
        })
        .unwrap();
        assert_eq!(ok.cookie_header.expose(), "dummy_a=1");
        assert_eq!(ok.user_agent.as_deref(), Some("Mozilla/5.0 (test)"));

        let not_signed_in = "POST /x answered HTTP 401: not signed in";
        let refused = manual_session(&raw, agent, true, &adult1(), |_, _| {
            Confirm::NotYet(not_signed_in.into())
        })
        .err()
        .unwrap();
        assert_eq!(refused.exit_code(), 3);
        assert!(refused.message().contains(not_signed_in), "{}", refused.message());
        assert!(refused.to_string().contains("--no-verify"));

        let undecided = manual_session(&raw, agent, true, &adult1(), |_, _| {
            Confirm::undecided("POST /x answered HTTP 503")
        })
        .err()
        .unwrap();
        assert_eq!(undecided.exit_code(), 5);

        let failed = manual_session(&raw, agent, true, &adult1(), |_, _| {
            Confirm::Fail(CliError::Other("x".into()))
        })
        .err()
        .unwrap();
        assert_eq!(failed.exit_code(), 1);

        let unchecked = manual_session(&raw, agent, false, &adult1(), |_, _| {
            panic!("--no-verify makes no read")
        })
        .unwrap();
        assert_eq!(unchecked.cookie_header.expose(), "dummy_a=1");
        assert_eq!(unchecked.user_agent.as_deref(), Some(agent));

        // The header is checked before any read.
        let bad = manual_session(&Secret::new("nonsense"), agent, true, &adult1(), |_, _| {
            panic!("no read for a bad header")
        });
        assert_eq!(bad.err().unwrap().exit_code(), 2);
    }

    fn temp_root(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("uhc-auth-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let profile = root.join(format!("piekstra.{BIN}")).join("browser-profile");
        (root, profile)
    }

    /// The status's browser field on a temp dir through `profile_exists_in`,
    /// so the test never reads the owner's real data dir.
    #[test]
    fn auth_status_reports_the_kept_browser_profile() {
        let (root, _) = temp_root("status");
        let profile = root.join(format!("piekstra.{BIN}")).join("browser-profile-adult1");
        let exists = || pk_cli_browser::named_profile_exists_in(&root, BIN, &StorageName::parse("adult1").unwrap());
        assert_eq!(browser_profile_status(false, exists), (Some(false), None));
        assert!(!root.exists(), "asking creates nothing");

        std::fs::create_dir_all(&profile).unwrap();
        assert_eq!(browser_profile_status(false, exists), (Some(true), None));
        let mut status = AuthStatus::new(false, false, AuthMethod::BrowserSession);
        status.browser_profile = browser_profile_status(false, exists).0;
        assert_eq!(status.to_json()["browser_profile"], true);
        assert_eq!(status.to_json()["method"], "browser-session");

        // Under the test service the real profile is never asked about.
        let (field, line) = browser_profile_status(true, || panic!("the real profile was read"));
        assert_eq!(field, None);
        assert!(line.unwrap().contains(KEYCHAIN_SERVICE_ENV));

        // A profile that needs repair leaves the field out with a warning.
        std::fs::remove_dir(&profile).unwrap();
        std::fs::write(&profile, "x").unwrap();
        let (field, line) = browser_profile_status(false, exists);
        assert_eq!(field, None);
        assert!(line.unwrap().starts_with("warning: "));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The logout's removals on fakes and a temp dir through
    /// `forget_profile_in`: the keychain item first, then the profile, both
    /// reported.
    #[test]
    fn logout_removes_the_session_then_the_kept_profile() {
        let (root, _) = temp_root("logout");
        let profile = root.join(format!("piekstra.{BIN}")).join("browser-profile-adult1");
        std::fs::create_dir_all(profile.join("Default")).unwrap();
        let order = std::cell::RefCell::new(Vec::new());
        let done = run_logout(
            &own_lock(),
            || {
                order.borrow_mut().push("keychain");
                Ok(true)
            },
            Some(|| {
                order.borrow_mut().push("profile");
                pk_cli_browser::forget_named_profile_in(&root, BIN, &StorageName::parse("adult1").unwrap())
            }),
            &adult1(),
        )
        .unwrap();
        assert_eq!(*order.borrow(), ["keychain", "profile"]);
        assert_eq!(
            done,
            LoggedOut {
                session_removed: true,
                browser_profile_removed: Some(true)
            }
        );
        assert!(!profile.exists());
        assert_eq!(
            done.to_json(),
            json!({ "schema": "auth-logout/v1", "session_removed": true, "browser_profile_removed": true })
        );
        assert_eq!(
            done.line(),
            "logged out: the session was removed from the vault; the browser profile was removed"
        );

        let nothing = run_logout(
            &own_lock(),
            || Ok(false),
            Some(|| pk_cli_browser::forget_named_profile_in(&root, BIN, &StorageName::parse("adult1").unwrap())),
            &adult1(),
        )
        .unwrap();
        assert_eq!(
            nothing.line(),
            "logged out: no session was stored; no browser profile was kept"
        );

        let left = run_logout(
            &own_lock(),
            || Ok(false),
            None::<fn() -> Result<bool, BrowserError>>,
            &adult1(),
        )
        .unwrap();
        assert!(left.to_json().get("browser_profile_removed").is_none());
        assert!(left.line().contains("left alone"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A session that stays keeps the browser profile; a browser profile that
    /// stays is named, with the command that finishes it.
    #[test]
    fn a_logout_that_fails_halfway_says_what_was_done() {
        let e = run_logout(
            &own_lock(),
            || Ok(true),
            Some(|| Err(BrowserError::ProfileInUse("a Chrome has it".into()))),
            &adult1(),
        )
        .err()
        .unwrap();
        assert_eq!(e.exit_code(), 1);
        assert!(e.to_string().contains("the session was removed"), "{e}");

        let browser = || -> Result<bool, BrowserError> { panic!("the browser profile was touched") };
        let e = run_logout(
            &own_lock(),
            || Err(CliError::Keychain("denied".into())),
            Some(browser),
            &adult1(),
        )
        .unwrap_err();
        assert_eq!(e.exit_code(), 1);
    }

    /// One vault serves every `--config`: the question says so, with how many
    /// sessions are of no profile here. With the key lost it cannot tell.
    #[test]
    fn a_reset_says_what_it_takes_from_other_configs() {
        use pk_cli_auth::vault::{MemoryKeys, Vault};
        use std::sync::Arc;
        let dir = std::env::temp_dir().join(format!("uhc-auth-reset-{}", std::process::id()));
        let keys = Arc::new(MemoryKeys::new());
        let open = || SessionStore::with_vault(Vault::new(keys.clone(), dir.join("vault")));
        let profiles = |names: &str| -> Profiles { serde_json::from_str(names).unwrap() };
        let both = profiles(r#"{"adult1":{},"adult2":{}}"#);
        for name in ["adult1", "adult2"] {
            let profile = both.stored(&ProfileName::parse(name).unwrap()).unwrap();
            let session = Session::new(Secret::new("dummy_a=1"), None);
            open().put(&profile, &session).unwrap();
        }
        let asked = reset_question(&open(), || Ok(both.clone()));
        assert!(!asked.contains("of them"), "{asked}");
        let one = profiles(r#"{"adult1":{}}"#);
        let asked = reset_question(&open(), || Ok(one.clone()));
        assert!(asked.contains("vault, 1 of them of no profile"), "{asked}");
        keys.forget();
        let asked = reset_question(&open(), || Ok(one.clone()));
        assert!(!asked.contains("of them"), "{asked}");
        assert!(asked.contains("Every --config shares the vault"), "{asked}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `auth reset` takes every session, and its document is the family's
    /// `auth-reset/v1`: `entries_removed`, with `sessions_removed` kept for this
    /// version (deprecated), `ended_at_provider`, and the command to sign in
    /// again, which its text says too.
    #[test]
    fn a_reset_takes_every_session_and_says_the_shared_fields() {
        use pk_cli_auth::vault::{MemoryKeys, Vault};
        use std::sync::Arc;
        let dir = std::env::temp_dir().join(format!("uhc-auth-reset-done-{}", std::process::id()));
        let keys = Arc::new(MemoryKeys::new());
        let open = || SessionStore::with_vault(Vault::new(keys.clone(), dir.join("vault")));
        let both: Profiles = serde_json::from_str(r#"{"adult1":{},"adult2":{}}"#).unwrap();
        for name in ["adult1", "adult2"] {
            let profile = both.stored(&ProfileName::parse(name).unwrap()).unwrap();
            let session = Session::new(Secret::new("dummy_a=1"), None);
            open().put(&profile, &session).unwrap();
        }
        let v = reset_done(&open()).unwrap();
        assert_eq!(v["schema"], "auth-reset/v1", "{v}");
        assert_eq!(v["entries_removed"], 2, "{v}");
        assert_eq!(v["sessions_removed"], v["entries_removed"], "{v}");
        assert_eq!(v["ended_at_provider"], false, "{v}");
        let remedy = "sign in again: `uhc auth login --browser --profile <NAME>`";
        assert_eq!(v["remedy"], remedy, "{v}");
        assert!(open().vault().names().unwrap().is_empty());
        assert_eq!(
            reset_text(&v),
            format!(
                "reset: 2 stored session(s) and the vault's key removed, and the member site was not \
                 told; {remedy}"
            )
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Counting the other configs' sessions asks the person nothing: with a
    /// keychain that would show a dialog, the question leaves the number out.
    #[test]
    fn a_resets_question_raises_no_keychain_dialog() {
        use pk_cli_auth::vault::{KeyStore, MemoryKeys, Vault};
        use pk_cli_secrets::QuietRead;
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        use std::sync::Arc;

        /// A keychain whose item opens only through a dialog, as after an
        /// upgrade: each `get` is one.
        struct Asks(MemoryKeys, AtomicUsize);
        impl KeyStore for Asks {
            fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
                self.1.fetch_add(1, SeqCst);
                self.0.get(account)
            }
            fn set(&self, account: &str, value: &Secret) -> Result<(), CliError> {
                self.0.set(account, value)
            }
            fn delete(&self, account: &str) -> Result<bool, CliError> {
                self.0.delete(account)
            }
            fn get_quiet(&self, _: &str) -> Result<QuietRead, CliError> {
                Ok(QuietRead::NeedsPerson)
            }
        }

        let dir = std::env::temp_dir().join(format!("uhc-auth-quiet-{}", std::process::id()));
        let keys = Arc::new(Asks(MemoryKeys::new(), AtomicUsize::new(0)));
        let open = || SessionStore::with_vault(Vault::new(keys.clone(), dir.join("vault")));
        let profiles: Profiles = serde_json::from_str(r#"{"adult1":{}}"#).unwrap();
        let session = Session::new(Secret::new("dummy_a=1"), None);
        open().put(&profiles.stored(&adult1()).unwrap(), &session).unwrap();

        keys.1.store(0, SeqCst);
        let asked = reset_question(&open(), || Ok(Profiles::default()));
        assert!(!asked.contains("of them"), "{asked}");
        assert_eq!(keys.1.load(SeqCst), 0, "a dialog");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A keychain that denies the read, refuses it, does not answer or is out
    /// of reach has lost nothing: a new sign-in and the removal of a leftover
    /// stop before the browser or stdin is touched, with every file as it was,
    /// also for a profile with no session beside another's. `auth logout` reads
    /// no key, and stops only where nothing can be deleted.
    #[test]
    fn a_keychain_that_refuses_stops_with_nothing_changed() {
        use pk_cli_auth::vault::{KeyStore, MemoryKeys, Refusal, Vault};
        use pk_cli_core::Reason;
        use pk_cli_secrets::Secret;
        use std::sync::Arc;
        use std::time::Duration;
        const WAIT: Duration = Duration::from_millis(300);
        /// A dialog that nobody answers within uhc's wait.
        struct Unanswered(Arc<MemoryKeys>);
        impl KeyStore for Unanswered {
            fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
                std::thread::sleep(WAIT * 3);
                self.0.get(account)
            }
            fn set(&self, account: &str, value: &Secret) -> Result<(), CliError> {
                self.0.set(account, value)
            }
            fn delete(&self, account: &str) -> Result<bool, CliError> {
                self.0.delete(account)
            }
        }
        let dir = std::env::temp_dir().join(format!("uhc-auth-refused-{}", std::process::id()));
        let keys = Arc::new(MemoryKeys::new());
        let open = |keys: Arc<dyn KeyStore>| {
            SessionStore::with_vault(Vault::new(keys, dir.join("vault")).bound_key_reads(WAIT))
        };
        let profiles: Profiles = serde_json::from_str(r#"{"adult1":{},"adult3":{}}"#).unwrap();
        let stored = |name: &str| profiles.stored(&ProfileName::parse(name).unwrap()).unwrap();
        let (held, new) = (stored("adult1"), stored("adult3"));
        // Reaching the input would be exit 2: the variable is not set.
        let words = [
            "uhc",
            "auth",
            "login",
            "--from-env",
            "UHC_TEST_NOT_SET",
            "--user-agent",
            "x",
            "--overwrite",
        ];
        let cmd = {
            use clap::Parser;
            match crate::cli::Cli::try_parse_from(words).unwrap().command {
                crate::cli::Command::Auth(crate::cli::AuthCmd::Login(cmd)) => cmd,
                _ => panic!("not auth login"),
            }
        };
        let sign_in = |store: &SessionStore, who: &StoredProfile| {
            login_in(store, &cmd, who, false, true, || Ok(profiles.clone()))
        };
        for entry in ["adult1/session", "adult2/session"] {
            let vault = Vault::new(keys.clone(), dir.join("vault"));
            vault.put(entry, &Secret::new("{}")).unwrap();
        }
        let left = Leftover {
            storage_name: StorageName::parse("adult2").unwrap(),
            entries: 1,
            browser_profile: true,
            files: 0,
        };
        let files = || {
            let all = std::fs::read_dir(dir.join("vault")).unwrap();
            let mut all: Vec<_> = all.map(|f| f.unwrap().path()).collect();
            all.sort();
            let read = |f: std::path::PathBuf| (f.clone(), std::fs::read(f).unwrap());
            all.into_iter().map(read).collect::<Vec<_>>()
        };
        let before = files();
        // As cli-common's own stand-in refuses (`MemoryKeys::refuse`): denied
        // (exit 1) and refused by macOS (exit 3), both `key_not_read`; then a
        // dialog nobody answers (exit 3) and a keychain out of reach (exit 5).
        let refusals: [(i32, Option<Refusal>, Arc<dyn KeyStore>); 4] = [
            (1, Some(Refusal::Denied), keys.clone()),
            (3, Some(Refusal::Refused), keys.clone()),
            (3, None, Arc::new(Unanswered(keys.clone()))),
            (5, None, keys.clone()),
        ];
        let touched = |_: &StorageName| -> Result<bool, BrowserError> { panic!("the browser profile was touched") };
        for (code, refusal, refusing) in refusals {
            if let Some(how) = refusal {
                keys.refuse(how);
            }
            if code == 5 {
                keys.cut_off();
                let forget = Some(|| touched(held.storage()));
                let store = open(refusing.clone());
                let e = run_logout(&store.lock, || store.delete(&held), forget, held.name()).unwrap_err();
                assert_eq!((e.exit_code(), files()), (code, before.clone()));
            } else {
                // No key is read, so it goes through.
                let store = open(refusing.clone());
                let forget = Some(|| Ok(true));
                let done = run_logout(&store.lock, || store.delete(&held), forget, held.name()).unwrap();
                assert!(done.session_removed && done.browser_profile_removed == Some(true));
                assert_eq!(files().len(), before.len() - 1);
                for (path, bytes) in &before {
                    std::fs::write(path, bytes).unwrap();
                }
            }
            // With a session to replace, and beside another profile's.
            for who in [&held, &new] {
                let e = sign_in(&open(refusing.clone()), who).unwrap_err();
                assert_eq!((e.exit_code(), files()), (code, before.clone()), "{e}");
            }
            // What `auth status` goes by: refused is not damaged.
            let e = open(refusing.clone()).held(&held).err().unwrap();
            assert_eq!((e.exit_code(), files()), (code, before.clone()), "{e}");
            if code < 5 {
                assert_eq!(e.reason(), Some(Reason::KeyNotRead), "{e}");
            }
            let e = remove_leftover_from(&open(refusing), &left, touched).unwrap_err();
            assert_eq!((e.exit_code(), files()), (code, before.clone()));
            keys.reconnect();
        }
        remove_leftover_from(&open(keys.clone()), &left, |_| Ok(true)).unwrap();
        assert_eq!(files().len(), before.len() - 1);
        // An entry that does not parse is lost, not refused: damaged.
        match open(keys.clone()).held(&held) {
            Ok(Held::Lost(e)) => {
                assert_eq!(e.reason(), Some(Reason::CredentialUnreadable), "{e}")
            }
            _ => panic!("a damaged entry did not read as lost"),
        }
        // With the key lost nothing could be stored: each names the way out.
        keys.forget();
        let before = files();
        let mut found = Leftovers::new(BIN, &profiles).unwrap();
        let listed = open(keys.clone()).leftovers(&LeftoversArgs::default(), &mut found);
        let lost = [
            sign_in(&open(keys.clone()), &held),
            sign_in(&open(keys.clone()), &new),
            remove_leftover_from(&open(keys.clone()), &left, touched),
            listed,
        ];
        for e in lost.map(Result::unwrap_err) {
            assert_eq!((e.exit_code(), files()), (1, before.clone()));
            assert!(e.remedy().unwrap().starts_with("uhc auth reset"), "{e}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The session deleted while another process kept the lock, and a Chrome
    /// open on the browser profile: the error is the lock's, which says to run
    /// the command again, and the browser's is a warning.
    #[test]
    fn a_browser_error_does_not_replace_the_removals() {
        let lock = own_lock().wait_at_most(std::time::Duration::from_millis(50));
        let in_use = || Err(BrowserError::ProfileInUse("a Chrome has it".into()));
        let held = |f: &dyn Fn() -> Result<LoggedOut, CliError>| RefreshLock::at(lock.path()).hold(|| Ok(f())).unwrap();
        let e = held(&|| run_logout(&lock, || Ok(true), Some(in_use), &adult1())).unwrap_err();
        assert_eq!(e.exit_code(), 5, "{e}");
        assert!(!e.message().contains("a Chrome has it"), "{e}");
        // With the lock had, the browser's error is the command's.
        let e = run_logout(&lock, || Ok(true), Some(in_use), &adult1()).unwrap_err();
        assert!(e.message().contains("a Chrome has it"), "{e}");
    }

    /// A session that was deleted while another process kept the refresh lock:
    /// the browser profile goes too, and the error is the lock's. A session
    /// that stayed keeps the browser profile, and an error with no remedy of
    /// its own names the command to run again.
    #[test]
    fn a_logout_without_the_lock_removes_the_browser_profile_too() {
        let lock = own_lock().wait_at_most(std::time::Duration::from_millis(50));
        let forgotten = Cell::new(false);
        let browser = || {
            forgotten.set(true);
            Ok(true)
        };
        let held = |f: &dyn Fn() -> Result<LoggedOut, CliError>| RefreshLock::at(lock.path()).hold(|| Ok(f())).unwrap();
        let e = held(&|| run_logout(&lock, || Ok(true), Some(browser), &adult1())).unwrap_err();
        assert_eq!(e.exit_code(), 5, "{e}");
        assert!(forgotten.replace(false), "the browser profile stayed");
        let remedy = e.remedy().unwrap();
        assert!(remedy.contains("the browser profile was removed"), "{remedy}");
        assert!(remedy.contains(&format!("{BIN} auth logout --profile")), "{remedy}");

        let stays = || Err(CliError::Other("deleting the entry: no".into()));
        let e = run_logout(&lock, stays, Some(browser), &adult1()).unwrap_err();
        assert!(!forgotten.get());
        let remedy = e.remedy().unwrap();
        assert!(remedy.contains("left in place"), "{remedy}");
        assert!(
            remedy.contains(&format!("{BIN} auth logout --profile {}", adult1())),
            "{remedy}"
        );
    }
}
