//! The commands.

use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{CommandFactory, Parser};
use pk_cli_config::profile::command::{run_without_adopt, update_in, Change, DropEntry, ProfileHost};
use pk_cli_config::profile::leftovers::{Leftover, Leftovers, LeftoversArgs};
use pk_cli_config::profile::{Profiles, StoredProfile};
use pk_cli_config::ConfigStore;
use pk_cli_core::info::{AuthInfo, CliInfo};
use pk_cli_core::private_file::{self, Replace};
use pk_cli_core::{dates, output, CliError, Paged, RangeArgs, Reason};
use pk_cli_documents::{fs_safe, verify_pdf, Document, DownloadBatch, SavedDocument, SkippedDocument};
use pk_cli_selfupdate::Updater;
use pk_med_records::dto::{kind, member_role, method, relationship};
use pk_med_records::{
    create_export_file, require_source, EarlierSignIns, Finished, Header, Organization, PatientContext, RawResource,
    RecordsExport, RecordsSource, RecordsWriter, Skip, Source, SourceFlags, Trailer,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::cents::Cents;
use crate::cli::*;
use crate::eob::Issue;
use crate::fhir;
use crate::files::{self, Scan};
use crate::model::{Balances, Book, ClaimRecord, Member, StatementFile, ORGANIZATION, ORGANIZATION_NAME};

const REPO: &str = "own-your-health/uhc-cli";
/// `info`'s profiles: health-records/v1 and documents/v1.
pub const PROFILES: &[&str] = &[pk_med_records::PROFILE, pk_cli_documents::PROFILE];
/// Where the statements come from; the stream's `organization.fhir_base`.
pub const SITE_BASE: &str = "https://member.uhc.com/myuhc";
/// `Skip.code` (an open set) for a statement read with issues.
const STATEMENT_ISSUES: &str = "statement_issues";
/// The command that counts what a statements folder holds, for messages.
const IMPORT_CHECK: &str = "uhc --files <DIR> import check";
pub(crate) const CLAIM_COLUMNS: &[&str] = &[
    "service_start",
    "first_name",
    "provider",
    "billed",
    "plan_paid",
    "you_owe",
    "claim_number",
];
pub(crate) const BALANCE_COLUMNS: &[&str] = &[
    "plan_year",
    "first_name",
    "network",
    "limit",
    "used",
    "maximum",
    "remaining",
    "met",
    "as_of",
];
pub(crate) const PATIENT_COLUMNS: &[&str] = &["label", "name", "id", "member_role", "claims", "latest_statement"];

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Config {
    /// The statements folder v0.3.6 and earlier read without `--files`.
    /// Not read; kept for them until `config unset import_dir`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub import_dir: Option<String>,
    /// The member-site logins, one per account (`uhc profiles add <NAME>`).
    #[serde(default, skip_serializing_if = "Profiles::is_empty")]
    pub profiles: Profiles,
    /// Keys this release does not know, kept through a rewrite: a site read
    /// records grants without being asked (`src/grants.rs`), so a newer
    /// release's keys must survive an older one.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

struct Ctx<'a> {
    cli: &'a Cli,
    store: ConfigStore,
    /// The statements folder a files-source command reads; empty for a
    /// command that reads none.
    dir: PathBuf,
}

/// uhc's config: `--config`'s file, or the usual one.
pub(crate) fn config_store(cli: &Cli) -> ConfigStore {
    ConfigStore::new(BIN).with_override(cli.config.clone())
}

impl Ctx<'_> {
    fn json(&self) -> bool {
        self.cli.common.json
    }

    fn note(&self, msg: &str) {
        if !self.cli.common.quiet {
            eprintln!("{msg}");
        }
    }

    fn scan(&self) -> Result<Scan, CliError> {
        let scan = files::scan(&expand(&self.dir))?;
        if self.cli.common.verbose {
            eprintln!(
                "read {} statement(s) from {} PDF(s); {} skipped",
                scan.book.files.len(),
                scan.pdfs,
                scan.skipped.len()
            );
        }
        Ok(scan)
    }

    /// The statements, for a command that reads what they say. Says on
    /// stderr how many were read with issues (counts only), and fails when
    /// statements were found but none could be read: a changed layout, not
    /// an empty folder.
    fn records(&self) -> Result<Scan, CliError> {
        let scan = self.scan()?;
        let files = &scan.book.files;
        let with_issues = files.iter().filter(|f| !f.statement.issues.is_empty()).count();
        if with_issues > 0 {
            self.note(&format!(
                "note: {with_issues} statement(s) read with issues; `{IMPORT_CHECK}` counts them"
            ));
        }
        let unread = |f: &&StatementFile| f.statement.claims.is_empty() && f.statement.balances.is_empty();
        if !files.is_empty() && files.iter().all(|f| unread(&f)) {
            return Err(CliError::Upstream(format!(
                "{UNREADABLE}{} PDF(s) look like UnitedHealthcare EOB statements, but no claim or balance came \
                 out of any; the statement layout may have changed (`{IMPORT_CHECK}`)",
                files.len()
            ))
            .because(UNREADABLE_STATEMENTS));
        }
        Ok(scan)
    }
}

fn expand(p: &Path) -> PathBuf {
    match (p.strip_prefix("~"), std::env::var_os("HOME")) {
        (Ok(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => p.to_path_buf(),
    }
}

pub fn main() {
    // A reader that closes the pipe early (`uhc claims list | head`) ends the
    // process quietly, as it does any Unix tool, instead of a panic in println!.
    #[cfg(unix)]
    // SAFETY: called first, before any thread starts; it only resets the
    // disposition Rust's runtime set for SIGPIPE back to the default.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    match run(&cli) {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(e) => {
            // An export that failed before its stream began: after the line
            // people read, its `--json` document as stderr's last line, for
            // medrec to read its reason (medical-common v0.6.20). One that
            // failed after the header ended its stream already.
            if let Command::Records(RecordsCmd::Export(a)) = &cli.command {
                if a.ndjson && !cli.common.json {
                    std::process::exit(pk_med_records::fail_before_header(&e));
                }
            }
            std::process::exit(fail(&e, cli.common.json));
        }
    }
}

/// How the exit 5 for a folder of unreadable statements begins.
const UNREADABLE: &str = "the statements could not be read: ";
/// Its cause, which [`fail`] prints without cli-common's "network/upstream
/// error:" line.
const UNREADABLE_STATEMENTS: Reason = Reason::Provider("unreadable-statements");

/// `output::fail`, except for statements that could not be read: cli-common
/// prints every exit 5 as "network/upstream error: …", and reading a folder
/// involves no network.
fn fail(e: &CliError, json: bool) -> i32 {
    if e.reason() != Some(UNREADABLE_STATEMENTS) {
        return output::fail(e, json);
    }
    if json {
        output::json(&serde_json::json!({"error": {"code": e.code(), "message": e.message()}}));
    }
    eprintln!("error: {}", e.message());
    e.exit_code()
}

/// The command; `Ok` with the exit code to end with: a report's own (`auth
/// key`), else 0.
pub fn run(cli: &Cli) -> Result<i32, CliError> {
    let ctx = |dir: PathBuf| Ctx {
        cli,
        store: config_store(cli),
        dir,
    };
    let no_dir = PathBuf::new;
    // The configured profiles, for a command that may sign in.
    let profiles = || configured(&config_store(cli));
    // A command that reads either source reads the one named
    // (`require_source`), before anything else it does.
    let files = || -> Result<Result<Ctx, StoredProfile>, CliError> {
        Ok(match require_source(&cli.source, &profiles()?, BIN, EARLIER)? {
            RecordsSource::Files(dir) => Ok(ctx(dir)),
            RecordsSource::Login(profile) => Err(profile),
        })
    };
    let done = match &cli.command {
        Command::Auth(cmd) => return auth(&ctx(no_dir()), cmd, &profiles),
        Command::Config(cmd) => {
            cli.source.refuse(BIN, "config")?;
            config(&ctx(no_dir()), cmd)
        }
        Command::Profiles(cmd) => {
            cli.source.refuse(BIN, "profiles")?;
            run_without_adopt(cmd, &Host(&config_store(cli)), &cli.common)
        }
        Command::Patients(PatientsCmd::List) => match files()? {
            Ok(ctx) => patients(&ctx),
            Err(profile) => site_exit(cli, &profile),
        },
        // A label belongs to a profile's grant (medical-common DESIGN §1.1).
        Command::Patients(PatientsCmd::Label(_)) => match files()? {
            Ok(_) => Err(CliError::Usage(
                "patients label takes --profile: a label belongs to a sign-in, and --files has none".into(),
            )),
            Err(profile) => site_exit(cli, &profile),
        },
        Command::Records(RecordsCmd::Export(args)) => {
            // Its own checks come first, whichever the source.
            export_args(cli, args)?;
            match files()? {
                Ok(ctx) => export(&ctx, args),
                Err(profile) => site_exit(cli, &profile),
            }
        }
        Command::Claims(ClaimsCmd::List(args)) => match files()? {
            Ok(ctx) => claims_list(&ctx, args),
            Err(profile) => site_exit(cli, &profile),
        },
        Command::Claims(ClaimsCmd::Get { claim }) => match files()? {
            Ok(ctx) => claims_get(&ctx, claim),
            Err(profile) => site_exit(cli, &profile),
        },
        Command::Accumulators(args) => match files()? {
            Ok(ctx) => accumulators(&ctx, args),
            Err(profile) => site_exit(cli, &profile),
        },
        Command::Documents(DocumentsCmd::List(range)) => match files()? {
            Ok(ctx) => documents_list(&ctx, range),
            Err(profile) => site_exit(cli, &profile),
        },
        Command::Documents(DocumentsCmd::Download(args)) => match files()? {
            Ok(ctx) => documents_download(&ctx, args),
            Err(profile) => site_exit(cli, &profile),
        },
        Command::Api(_) => site_exit(cli, &cli.source.login(&profiles()?, BIN, EARLIER)?),
        Command::Import(ImportCmd::Check) => {
            let dir = cli.source.files(BIN, "import check", "EOB statements from myuhc.com")?;
            import_check(&ctx(dir))
        }
        Command::SelfUpdate(args) => {
            cli.source.refuse(BIN, "self-update")?;
            Updater {
                repo: REPO.into(),
                binary: BIN.into(),
                target: env!("BUILD_TARGET").into(),
                current: env!("CARGO_PKG_VERSION").into(),
            }
            .run(args, cli.common.json, cli.common.quiet)
        }
        Command::Completions { shell } => {
            cli.source.refuse(BIN, "completions")?;
            clap_complete::generate(*shell, &mut Cli::command(), BIN, &mut std::io::stdout());
            Ok(())
        }
        Command::Info => {
            cli.source.refuse(BIN, "info")?;
            let info = CliInfo::new(
                BIN,
                env!("CARGO_PKG_VERSION"),
                &format!("https://github.com/{REPO}"),
                // Without --files, every record command signs in (DESIGN.md
                // §1.1 of medical-common), so a records store passes --profile.
                AuthInfo {
                    required: true,
                    method: "browser-session".into(),
                    login_hint: Some(format!("{BIN} auth login --browser --profile <NAME>")),
                },
                &[
                    "profiles",
                    "patients",
                    "records",
                    "claims",
                    "accumulators",
                    "documents",
                    "import",
                    "api",
                    // The login commands, records export among them, take
                    // --profile.
                    pk_med_records::LOGIN_PROFILES,
                    // `records export --files <DIR>` reads the statement
                    // files with no sign-in (medical-common DESIGN.md §1.1).
                    pk_med_records::RECORDS_FILES,
                    // `patients label` gives a member the household's own
                    // name (DESIGN.md §1).
                    pk_med_records::PATIENT_LABELS,
                ],
            )
            .with_profiles(PROFILES);
            output::json(&serde_json::to_value(&info).expect("CliInfo serializes"));
            Ok(())
        }
    };
    done.map(|()| 0)
}

// ------------------------------------------------------------------ auth

/// `auth`; `Ok` with the exit code to end with: `auth key`'s report's own,
/// else 0. `auth key` and `auth reset` take no profile; the others resolve
/// theirs.
fn auth(ctx: &Ctx, cmd: &AuthCmd, profiles: &dyn Fn() -> Result<Profiles, CliError>) -> Result<i32, CliError> {
    let cli = ctx.cli;
    let quiet = cli.common.quiet;
    let signed_in = || ctx.cli.source.login(&profiles()?, BIN, EARLIER);
    let done = match cmd {
        AuthCmd::Key(args) => return auth_key(cli, args),
        AuthCmd::Reset { force } => {
            cli.source.refuse(BIN, "auth reset")?;
            crate::auth::reset(*force, cli.common.interactive(), cli.common.json, quiet, profiles)
        }
        AuthCmd::Login(args) => crate::auth::login(args, &signed_in()?, ctx.json(), quiet, || configured(&ctx.store)),
        AuthCmd::Status => crate::auth::status(&signed_in()?, ctx.json(), quiet),
        AuthCmd::Logout => crate::auth::logout(&signed_in()?, ctx.json(), quiet),
    };
    done.map(|()| 0)
}

/// `auth key`: the vault's key read past every cache, with a lost key naming
/// `auth reset`, as every other read does. Its report is printed here, and its
/// exit code returned for `main` to end with.
pub fn auth_key(cli: &Cli, args: &pk_cli_auth::key::KeyArgs) -> Result<i32, CliError> {
    cli.source.refuse(BIN, "auth key")?;
    let store = crate::session::SessionStore::open()?;
    let check = store.vault().check_key(args)?.map_failure(crate::session::lost_key);
    Ok(check.emit(cli.common.json))
}

// -------------------------------------------------------------- profiles

/// uhc has had profiles from its first sign-in.
pub(crate) const EARLIER: EarlierSignIns = EarlierSignIns::Never;

/// The profiles in the config as it is now.
fn configured(store: &ConfigStore) -> Result<Profiles, CliError> {
    Ok(store.load::<Config>()?.profiles)
}

/// What uhc keeps for a profile beside its config entry, which holds its
/// grants: the vault entry and the browser profile, under its storage name.
struct Host<'a>(&'a ConfigStore);

impl ProfileHost for Host<'_> {
    type Help = SourceFlags<crate::cli::Help>;
    fn bin(&self) -> &str {
        BIN
    }
    fn load(&self) -> Result<Profiles, CliError> {
        configured(self.0)
    }
    fn save(&self, profiles: &Profiles) -> Result<(), CliError> {
        self.update(&mut |now| {
            *now = profiles.clone();
            Ok(())
        })
    }
    fn update(&self, change: Change<'_>) -> Result<(), CliError> {
        update_in(self.0, |cfg: &mut Config| &mut cfg.profiles, change)
    }
    fn remove_data(&self, gone: &StoredProfile, drop_entry: DropEntry<'_>) -> Result<(), CliError> {
        crate::auth::remove_login(gone, drop_entry)
    }
    fn leftovers(&self, args: &LeftoversArgs, found: &mut Leftovers) -> Result<(), CliError> {
        crate::auth::leftovers(args, found)
    }
    fn remove_leftover(&self, left: &Leftover) -> Result<(), CliError> {
        crate::auth::remove_leftover(left)
    }
}

// ---------------------------------------------------------------- config

fn config(ctx: &Ctx, cmd: &ConfigCmd) -> Result<(), CliError> {
    match cmd {
        ConfigCmd::Path => {
            let path = ctx.store.path()?;
            if ctx.json() {
                output::json(&json!({ "schema": "config-path/v1", "path": path.display().to_string() }));
            } else {
                println!("{}", path.display());
            }
            Ok(())
        }
        ConfigCmd::Show => {
            let cfg: Config = ctx.store.load()?;
            let mut v = serde_json::to_value(&cfg).unwrap_or_default();
            if ctx.json() {
                v["schema"] = "config/v1".into();
                output::json(&v);
            } else if v.as_object().is_some_and(|o| o.is_empty()) {
                ctx.note(&format!("nothing is configured (`{BIN} profiles add <NAME>`)"));
            } else {
                output::render(&v);
            }
            if cfg.import_dir.is_some() {
                ctx.note(&format!(
                    "note: import_dir is not read; pass --files <DIR>, or drop it with `{BIN} config unset import_dir`"
                ));
            }
            Ok(())
        }
        ConfigCmd::Set { key, .. } if key == "import_dir" => Err(CliError::Usage(
            "import_dir is no longer read; pass --files <DIR> on each command that reads the statements".into(),
        )),
        ConfigCmd::Set { key, .. } => Err(CliError::Usage(format!(
            "unknown config key `{key}`: {BIN} has no key to set"
        ))),
        ConfigCmd::Unset { key } => {
            if key != "import_dir" {
                return Err(CliError::Usage(format!(
                    "unknown config key `{key}` (known: import_dir)"
                )));
            }
            ctx.store.update(|cfg: &mut Config| {
                cfg.import_dir = None;
                Ok(())
            })?;
            ctx.note(&format!("{key} unset"));
            Ok(())
        }
    }
}

// -------------------------------------------------------------- patients

/// A member by id or, with `labels` (the member site's members), by first
/// name when only one member has it. A label belongs to a profile, so the
/// files source matches ids only (medical-common DESIGN.md §1.1). The errors
/// name ids only, never another member's name.
pub(crate) fn find_member<'a>(members: &'a [Member], q: &str, labels: bool) -> Result<&'a Member, CliError> {
    if members.is_empty() {
        return Err(CliError::NotFound(format!(
            "no member: the folder holds no UnitedHealthcare EOB statement (`{IMPORT_CHECK}`)"
        )));
    }
    let q = q.trim();
    if q.is_empty() {
        return Err(CliError::Usage("the member reference is empty".into()));
    }
    if let Some(m) = members.iter().find(|m| m.id == q) {
        return Ok(m);
    }
    // Error text names no member: an id is handled as the member id it is
    // derived from, and a first name is the source's (medical-common DESIGN
    // §1.3). The list command shows both, in the owner's terminal.
    if !labels {
        return Err(
            CliError::NotFound("no member has that id; from --files, --patient takes an id".into())
                .with_remedy(format!("{} lists them", list_hint(labels))),
        );
    }
    // The household's label (`uhc patients label`), never the first name the
    // site shows: that is the member's `name` (DESIGN §1.3).
    let hits: Vec<&Member> = members
        .iter()
        .filter(|m| m.grant_label.as_deref().is_some_and(|l| crate::grants::same(l, q)))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one),
        [] => Err(
            CliError::NotFound("no member has that id or label".into()).with_remedy(format!(
                "{} lists them; `{BIN} --profile <NAME> patients label` gives one a label",
                list_hint(labels)
            )),
        ),
        many => Err(CliError::NotFound(format!("that label matches {} members", many.len()))
            .with_remedy(format!("pass one member's id from {}", list_hint(labels)))),
    }
}

/// The command that lists the members of the source in use: the member
/// site's (`labels`) or the files'. Plain `patients list` names no source,
/// so it would be exit 2.
fn list_hint(labels: bool) -> String {
    if labels {
        format!("`{BIN} --profile <NAME> patients list`")
    } else {
        format!("`{BIN} --files <DIR> patients list`")
    }
}

/// `--patient`'s member: `q`, or with none given the only member there is.
pub(crate) fn pick_member<'a>(members: &'a [Member], q: Option<&str>, labels: bool) -> Result<&'a Member, CliError> {
    match (q, members) {
        (Some(q), _) => find_member(members, q, labels),
        (None, [one]) => Ok(one),
        (None, []) => find_member(members, "", labels),
        (None, many) => Err(
            CliError::Usage(format!("there are {} members and no --patient", many.len())).with_remedy(format!(
                "pass --patient {}; {} lists them",
                if labels { "<ID or LABEL>" } else { "<ID>" },
                list_hint(labels)
            )),
        ),
    }
}

/// A `patient-list/v1` item: the profile's `PatientContext`, and what the
/// statements say about the member's plan.
#[derive(Serialize)]
pub(crate) struct PatientRow {
    #[serde(flatten)]
    pub(crate) context: PatientContext,
    pub(crate) member_id: String,
    /// Coverage's relationship to the subscriber: self, spouse, common, child.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) coverage_relationship: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) group_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) group_name: Option<String>,
    pub(crate) claims: u64,
    /// EOB statements naming the member.
    pub(crate) statements: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) latest_statement: Option<String>,
}

pub(crate) fn organization() -> Organization {
    Organization {
        id: ORGANIZATION.into(),
        name: ORGANIZATION_NAME.into(),
        fhir_base: SITE_BASE.into(),
        vendor: Some("uhc".into()),
        location: None,
        aliases: Vec::new(),
    }
}

/// The member's role on the plan, from the relationship code the statements
/// addressed to them print; none for a member no statement is addressed to.
pub(crate) fn role(m: &Member) -> Option<&'static str> {
    match m.relationship.as_deref() {
        Some("self") => Some(member_role::SUBSCRIBER),
        Some(_) => Some(member_role::DEPENDENT),
        None => None,
    }
}

pub(crate) fn context(m: &Member, name: Option<String>) -> PatientContext {
    let role = role(m);
    PatientContext {
        id: m.id.clone(),
        organization: ORGANIZATION.into(),
        // The household's label, if it gave one (`uhc patients label`).
        label: m.grant_label.clone(),
        // The subscriber downloads the statements: their own record. A
        // dependant's claims are read through the subscriber's account.
        relationship: (role == Some(member_role::SUBSCRIBER)).then(|| relationship::SELF.into()),
        kind: Some(kind::MEMBER.into()),
        member_role: role.map(str::to_string),
        fhir_user: None,
        name,
        session: None,
    }
}

fn patients(ctx: &Ctx) -> Result<(), CliError> {
    let scan = ctx.records()?;
    let book = &scan.book;
    let rows: Vec<PatientRow> = book
        .members()
        .into_iter()
        .map(|m| PatientRow {
            // The name the statements print: the addressee's full name, or a
            // first name.
            context: files_context(&m, book.full_name(&m.id).or_else(|| Some(m.label.clone()))),
            member_id: m.member_id.clone(),
            coverage_relationship: m.relationship.clone(),
            group_number: m.group_number.clone(),
            group_name: m.group_name.clone(),
            claims: m.claims,
            statements: m.statements,
            latest_statement: m.latest_statement.clone(),
        })
        .collect();
    if !ctx.json() && rows.is_empty() {
        ctx.note(&format!(
            "no member: the folder holds no UnitedHealthcare EOB statement (`{IMPORT_CHECK}`)"
        ));
        return Ok(());
    }
    if ctx.json() {
        Paged::new("patient", rows).emit(true);
    } else {
        let items: Vec<Value> = rows
            .iter()
            .map(|r| serde_json::to_value(r).unwrap_or_default())
            .collect();
        output::table(&output::table_view(&items, PATIENT_COLUMNS));
    }
    Ok(())
}

// --------------------------------------------------------------- records

pub(crate) fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    dates::fmt_rfc3339(secs)
}

/// A member's context from the files source: as the site's, the same
/// `organization` and `id`, with no `label`, which belongs to a profile.
pub(crate) fn files_context(m: &Member, name: Option<String>) -> PatientContext {
    PatientContext {
        label: None,
        ..context(m, name)
    }
}

/// The stream header for `patient`, from either source.
pub(crate) fn header(patient: PatientContext, since: Option<&str>) -> Header {
    let mut h = Header::new(
        Source::new(BIN, env!("CARGO_PKG_VERSION")),
        organization(),
        patient,
        now_rfc3339(),
    );
    h.method = Some(method::PORTAL.into());
    if let Some(s) = since {
        h.since = Some(s.into());
        // Exported whatever the date: the member, the plan and the payer.
        h.since_unbounded = vec!["Coverage".into(), "Organization".into(), "Patient".into()];
    }
    h
}

/// The exit code of a stream that ended incomplete: its error's.
pub(crate) fn incomplete_exit(trailer: &Trailer) -> i32 {
    trailer.error.as_ref().and_then(|e| e.exit_code).unwrap_or(1)
}

/// A `YYYY-MM-DD` date, zero-padded, so it compares as a string.
pub(crate) fn iso(d: &str) -> Result<String, CliError> {
    Ok(dates::fmt_iso(dates::parse_iso(d.trim())?))
}

/// What one member's export carries: the member's claims (with `since`,
/// those on a statement dated that day or later: what changed since) and
/// every statement that carried one of them (with `since`, those dated
/// that day or later).
pub struct Selection<'a> {
    pub claims: Vec<ClaimRecord>,
    pub files: Vec<(&'a StatementFile, Vec<usize>)>,
}

pub fn select<'a>(book: &'a Book, m: &Member, since: Option<&str>) -> Selection<'a> {
    let on_or_after = |d: Option<&str>| match since {
        Some(s) => d.is_none_or(|d| d >= s),
        None => true,
    };
    let claims: Vec<ClaimRecord> = book
        .claims()
        .into_iter()
        .filter(|c| c.patient == m.id)
        .filter(|c| match since {
            Some(s) => c
                .statement_date
                .as_deref()
                .or(c.service_start.as_deref())
                .is_some_and(|d| d >= s),
            None => true,
        })
        .collect();
    let files = book
        .files
        .iter()
        .filter(|f| on_or_after(f.statement.statement_date.as_deref()))
        .filter_map(|f| {
            let related: Vec<usize> = (0..claims.len())
                .filter(|&i| claims[i].documents.contains(&f.id))
                .collect();
            (!related.is_empty()).then_some((f, related))
        })
        .collect();
    Selection { claims, files }
}

/// Every resource of one member's export, in stream order.
pub fn member_resources(book: &Book, m: &Member, sel: &Selection) -> Result<Vec<Value>, CliError> {
    let coverage = fhir::coverage_id(m);
    // The member, the plan and the payer as of the member's latest statement.
    let latest = m.latest_statement.as_deref();
    let mut out = vec![
        fhir::issued(fhir::organization(crate::model::Origin::Statements), latest),
        fhir::issued(fhir::patient(m, book.full_name(&m.id).as_deref()), latest),
        fhir::issued(fhir::coverage(m), latest),
    ];
    for c in &sel.claims {
        let balances = c
            .document
            .as_deref()
            .map(|d| book.balances_in(d, &c.claim.patient))
            .unwrap_or_default();
        let refs: Vec<&Balances> = balances.iter().collect();
        out.push(fhir::issued(
            fhir::explanation_of_benefit(c, &coverage, &refs, None),
            c.statement_date.as_deref(),
        ));
    }
    for (f, related) in &sel.files {
        let related: Vec<&ClaimRecord> = related.iter().map(|&i| &sel.claims[i]).collect();
        let bytes = std::fs::read(&f.path).map_err(|e| CliError::Other(format!("reading a statement again: {e}")))?;
        let dated = f.statement.statement_date.as_deref();
        out.push(fhir::issued(fhir::document_reference(f, &m.id, &related), dated));
        out.push(fhir::issued(fhir::binary(f, &m.id, &bytes), dated));
    }
    Ok(out)
}

/// `records export`'s argument checks, before any source is read.
pub(crate) fn export_args(cli: &Cli, args: &ExportArgs) -> Result<(), CliError> {
    if args.ndjson && cli.common.json {
        return Err(CliError::Usage("--ndjson is the output; drop --json".into()));
    }
    args.since.as_deref().map(iso).transpose()?;
    if !args.ndjson && args.output.is_none() {
        return Err(CliError::Usage(
            "say where the records go: --ndjson for stdout (`| medrec import --from uhc`) or -o <DIR>".into(),
        ));
    }
    Ok(())
}

/// A member-site command run as the binary: its exit code is the process's.
fn site_exit(cli: &Cli, profile: &StoredProfile) -> Result<(), CliError> {
    let env = crate::site_cmd::Env::for_binary(cli)?;
    let stdout = std::io::stdout();
    let code = crate::site_cmd::run(cli, &env, profile, &mut stdout.lock())?;
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

fn export(ctx: &Ctx, args: &ExportArgs) -> Result<(), CliError> {
    let since = args.since.as_deref().map(iso).transpose()?;
    let scan = ctx.records()?;
    let members = scan.book.members();
    let m = pick_member(&members, args.who.patient.as_deref(), false)?;
    let since = since.as_deref();

    if let Some(dir) = &args.output {
        // A plain file of records, so every statement in the folder must be
        // synthetic: a member's export draws on statements beyond the ones
        // carrying their claims (names, group, the statement a claim's
        // dependant appears on).
        if scan.book.files.iter().any(|f| !f.statement.synthetic) {
            return Err(CliError::Usage(
                "-o writes records to a plain file, so it is for folders of synthetic statements only".into(),
            )
            .with_remedy(format!(
                "pipe real records into medrec: `{BIN} --files <DIR> records export --patient <ID> --ndjson | medrec \
                 import --from uhc`"
            )));
        }
        // Written 0600 under a temporary name; a symbolic link at
        // records.ndjson is refused (exit 2). The commit renames a complete
        // stream to records.ndjson, and an incomplete one to
        // records.incomplete.ndjson, keeping the last complete export. A
        // write error drops the export uncommitted, which removes the file.
        let (path, finished) = export_to_dir(dir, &scan.book, m, since)?;
        let summary = RecordsExport::new(path.display().to_string(), &finished);
        if ctx.json() {
            output::json(&serde_json::to_value(&summary).unwrap_or_default());
        } else {
            ctx.note(&format!(
                "wrote {} ({} resources)",
                path.display(),
                finished.trailer.total()
            ));
        }
        if !finished.trailer.complete {
            // The summary is the one document; the trailer carries the error.
            std::process::exit(incomplete_exit(&finished.trailer));
        }
        return Ok(());
    }
    let stdout = std::io::stdout();
    match write_stream(stdout.lock(), &scan.book, m, since) {
        Ok(finished) if finished.trailer.complete => Ok(()),
        // The trailer carries the error; exit without a second document.
        Ok(finished) => std::process::exit(incomplete_exit(&finished.trailer)),
        // stdout is the stream, so a write error goes to stderr only.
        Err(e) => {
            eprintln!("error: {}", e.message());
            std::process::exit(e.exit_code());
        }
    }
}

/// `records export -o DIR`: the stream written beside `DIR/records.ndjson`
/// and committed once finished (complete to `records.ndjson`, incomplete to
/// `records.incomplete.ndjson`). Where it went, and what was written.
fn export_to_dir(dir: &Path, book: &Book, m: &Member, since: Option<&str>) -> Result<(PathBuf, Finished), CliError> {
    let mut export = create_export_file(dir)?;
    let finished = write_stream(std::io::BufWriter::new(&mut export), book, m, since)?;
    let path = export.commit(&finished)?;
    Ok((path, finished))
}

fn write_stream<W: Write>(out: W, book: &Book, m: &Member, since: Option<&str>) -> Result<Finished, CliError> {
    let mut w = RecordsWriter::start(out, &header(files_context(m, None), since))?;
    let sel = select(book, m, since);
    for (f, _) in &sel.files {
        if !f.statement.issues.is_empty() {
            let codes: Vec<&str> = f.statement.issues.iter().map(|i| i.code()).collect();
            w.skip(Skip::resource(
                "ExplanationOfBenefit",
                "",
                STATEMENT_ISSUES,
                // The statement's own id, not its DocumentReference's, which
                // carries the member's.
                format!(
                    "statement {} ({}) was read with issues ({}); a claim on it may be incomplete",
                    f.id,
                    f.statement.statement_date.as_deref().unwrap_or("undated"),
                    codes.join(", ")
                ),
            ));
        }
    }
    match member_resources(book, m, &sel) {
        Ok(resources) => {
            for r in &resources {
                w.resource(&RawResource::from_value(r)?)?;
            }
            w.finish(now_rfc3339(), None)
        }
        Err(e) => w.finish(now_rfc3339(), Some(&e)),
    }
}

// ---------------------------------------------------------------- claims

fn amounts_json(a: &crate::eob::Amounts) -> Map<String, Value> {
    a.fields()
        .iter()
        .map(|(k, c)| ((*k).to_string(), serde_json::to_value(c.money()).unwrap_or_default()))
        .collect()
}

pub(crate) fn claim_json(c: &ClaimRecord, detail: bool) -> Value {
    let mut v = Map::new();
    v.insert("id".into(), c.id.clone().into());
    if let Some(n) = &c.claim_number {
        v.insert("claim_number".into(), n.clone().into());
    }
    v.insert("patient".into(), c.patient.clone().into());
    // The first name the source prints: the member's name, not a label.
    v.insert("first_name".into(), c.label.clone().into());
    if let Some(p) = &c.claim.provider {
        v.insert("provider".into(), p.clone().into());
    }
    if let Some(n) = c.claim.network {
        v.insert("network".into(), n.code().into());
    }
    if let Some(s) = &c.service_start {
        v.insert("service_start".into(), s.clone().into());
    }
    if let Some(e) = &c.service_end {
        v.insert("service_end".into(), e.clone().into());
    }
    v.extend(amounts_json(&c.totals));
    if let Some(d) = &c.statement_date {
        v.insert("statement_date".into(), d.clone().into());
    }
    if let Some(d) = &c.processed {
        v.insert("processed".into(), d.clone().into());
    }
    v.insert("type".into(), c.kind.code().into());
    if let Some(s) = &c.status {
        v.insert("status".into(), s.clone().into());
    }
    if c.reversed {
        v.insert("reversed".into(), true.into());
    }
    if let Some(d) = &c.document {
        v.insert("document".into(), d.clone().into());
    }
    v.insert("versions".into(), c.versions.into());
    if detail {
        if let Some(a) = &c.claim.account_number {
            v.insert("patient_account_number".into(), a.clone().into());
        }
        let lines: Vec<Value> = c
            .claim
            .lines
            .iter()
            .map(|l| {
                let mut lv = Map::new();
                lv.insert("description".into(), l.description.clone().into());
                if let Some(d) = &l.date {
                    lv.insert("date".into(), d.clone().into());
                }
                if let Some(d) = &l.date_end {
                    lv.insert("date_end".into(), d.clone().into());
                }
                if !l.codes.is_empty() {
                    lv.insert("codes".into(), json!(l.codes));
                }
                let coded = |c: &crate::eob::Coded| json!({ "code": c.code, "display": c.display });
                if let Some(p) = &l.procedure {
                    let mut pv = coded(p);
                    if let Some(s) = &l.procedure_suffix {
                        pv["suffix"] = s.clone().into();
                        pv["site_code"] = format!("{}{s}", p.code).into();
                    }
                    lv.insert("procedure".into(), pv);
                }
                if let Some(r) = &l.revenue {
                    lv.insert("revenue".into(), coded(r));
                }
                if let Some(t) = &l.tooth {
                    lv.insert("tooth".into(), t.clone().into());
                }
                lv.insert("counted".into(), (!l.left_out).into());
                lv.extend(amounts_json(&l.amounts));
                Value::Object(lv)
            })
            .collect();
        v.insert("lines".into(), Value::Array(lines));
        if !c.codes.is_empty() {
            v.insert("codes".into(), json!(c.codes));
        }
    } else if c.detailed {
        // A site claim's lines are read with its detail (`claims get`).
        v.insert("lines".into(), c.claim.lines.len().into());
    }
    Value::Object(v)
}

/// `--since` / `--until`, checked and zero-padded so they compare as strings.
pub(crate) struct Window {
    pub(crate) since: Option<String>,
    pub(crate) until: Option<String>,
}

impl Window {
    pub(crate) fn of(range: &RangeArgs) -> Result<Window, CliError> {
        range.validate()?;
        let w = Window {
            since: range.since.as_deref().map(iso).transpose()?,
            until: range.until.as_deref().map(iso).transpose()?,
        };
        if let (Some(s), Some(u)) = (&w.since, &w.until) {
            if s > u {
                return Err(CliError::Usage(format!("--since {s} is after --until {u}")));
            }
        }
        Ok(w)
    }

    pub(crate) fn contains(&self, date: Option<&str>) -> bool {
        match date {
            Some(d) => self.since.as_deref().is_none_or(|s| d >= s) && self.until.as_deref().is_none_or(|u| d <= u),
            None => self.since.is_none() && self.until.is_none(),
        }
    }
}

fn claims_list(ctx: &Ctx, args: &ClaimsListArgs) -> Result<(), CliError> {
    let window = Window::of(&args.range)?;
    let scan = ctx.records()?;
    let members = scan.book.members();
    let patient = args
        .patient
        .as_deref()
        .map(|q| find_member(&members, q, false))
        .transpose()?;
    let claims: Vec<Value> = scan
        .book
        .claims()
        .iter()
        .filter(|c| patient.is_none_or(|m| c.patient == m.id))
        .filter(|c| window.contains(c.service_start.as_deref().or(c.statement_date.as_deref())))
        .take(args.range.limit.map(|n| n as usize).unwrap_or(usize::MAX))
        .map(|c| claim_json(c, false))
        .collect();
    if ctx.json() {
        Paged::new("claim", claims).emit(true);
    } else if claims.is_empty() {
        ctx.note("no claims");
    } else {
        output::table(&output::table_view(&claims, CLAIM_COLUMNS));
    }
    Ok(())
}

fn claims_get(ctx: &Ctx, q: &str) -> Result<(), CliError> {
    let scan = ctx.records()?;
    let claims = scan.book.claims();
    let q = q.trim();
    let c = claims
        .iter()
        .find(|c| c.id == q || c.claim_number.as_deref() == Some(q))
        .ok_or_else(|| {
            CliError::NotFound(format!(
                "no claim {q} in the statements (`{BIN} --files <DIR> claims list`)"
            ))
        })?;
    output::emit_one(ctx.json(), "claim", claim_json(c, true));
    Ok(())
}

// ---------------------------------------------------------- accumulators

fn accumulators(ctx: &Ctx, args: &AccumulatorsArgs) -> Result<(), CliError> {
    let scan = ctx.records()?;
    let members = scan.book.members();
    let patient = args
        .patient
        .as_deref()
        .map(|q| find_member(&members, q, false))
        .transpose()?;
    let items: Vec<Value> = scan
        .book
        .balances()
        .iter()
        .filter(|b| args.year.is_none_or(|y| b.plan_year == Some(y)))
        .filter(|b| match patient {
            Some(m) => b.patient == m.id || (b.family && b.member_id == m.member_id),
            None => true,
        })
        .map(balance_json)
        .collect();
    if ctx.json() {
        Paged::new("accumulator", items).emit(true);
    } else if items.is_empty() {
        ctx.note("no plan balances in the statements");
    } else {
        output::table(&output::table_view(&items, BALANCE_COLUMNS));
    }
    Ok(())
}

pub(crate) fn balance_json(b: &Balances) -> Value {
    let mut v = Map::new();
    v.insert("patient".into(), b.patient.clone().into());
    // The first name the source prints, or none for the family's rows.
    v.insert(
        "first_name".into(),
        if b.family { Value::Null } else { b.label.clone().into() },
    );
    v.insert("family".into(), b.family.into());
    if let Some(y) = b.plan_year {
        v.insert("plan_year".into(), y.into());
    }
    if let Some(d) = &b.as_of {
        v.insert("as_of".into(), d.clone().into());
    }
    if let Some(p) = &b.period {
        v.insert("period".into(), json!({ "start": p.start, "end": p.end }));
    }
    v.insert("network".into(), b.network.code().into());
    v.insert("limit".into(), b.limit.code().into());
    let money = |c: Cents| serde_json::to_value(c.money()).unwrap_or_default();
    v.insert("maximum".into(), money(b.maximum));
    v.insert("used".into(), money(b.used));
    v.insert("remaining".into(), money(b.remaining));
    v.insert("met".into(), b.met.into());
    if let Some(d) = &b.document {
        v.insert("document".into(), d.clone().into());
    }
    Value::Object(v)
}

// ------------------------------------------------------------- documents

/// The member's own file name for a statement, made safe, as a PDF.
fn file_name(f: &StatementFile) -> Option<String> {
    f.path
        .file_stem()
        .and_then(|n| n.to_str())
        .map(|stem| format!("{}.pdf", fs_safe(stem)))
}

fn document_of(f: &StatementFile, id: String, label: Option<&str>) -> Document {
    let mut name = match &f.statement.statement_date {
        Some(date) => format!("UnitedHealthcare EOB {date}"),
        None => "UnitedHealthcare EOB".to_string(),
    };
    if let Some(label) = label {
        name.push_str(&format!(", {label}"));
    }
    let mut d = Document::new(id, name);
    d.date = f.statement.statement_date.clone();
    d.category = Some("eob".into());
    d.file = file_name(f);
    d
}

/// Each statement's members, as `Book::document_members` gives them.
type DocumentMembers = std::collections::HashMap<String, Vec<(String, String)>>;

/// A statement's `documents/v1` rows: one per `DocumentReference` the export
/// writes for it, so `Document.id` is the `DocumentReference.id`. A
/// statement no export carries is listed once under its statement id, so no
/// row names a `DocumentReference` that is never written.
fn documents_of(members: &DocumentMembers, f: &StatementFile) -> Vec<Document> {
    let Some(members) = members.get(&f.id).filter(|m| !m.is_empty()) else {
        return vec![document_of(f, f.id.clone(), None)];
    };
    members
        .iter()
        .map(|(id, label)| document_of(f, fhir::document_id(&f.id, id), Some(label)))
        .collect()
}

fn documents_list(ctx: &Ctx, range: &RangeArgs) -> Result<(), CliError> {
    let window = Window::of(range)?;
    let scan = ctx.scan()?;
    let members = scan.book.document_members();
    let docs: Vec<Document> = scan
        .book
        .files
        .iter()
        .rev()
        .filter(|f| window.contains(f.statement.statement_date.as_deref()))
        .flat_map(|f| documents_of(&members, f))
        .take(range.limit.map(|n| n as usize).unwrap_or(usize::MAX))
        .collect();
    if !ctx.json() && docs.is_empty() {
        ctx.note(&format!("no statements in the folder (`{IMPORT_CHECK}`)"));
        return Ok(());
    }
    Paged::new("document", docs).emit(ctx.json());
    Ok(())
}

/// The statement a document id names: a `documents list` id, all of it or
/// a prefix of it, or a prefix of the statement id `claims list` shows.
fn find_document<'a>(book: &'a Book, q: &str) -> Result<(&'a StatementFile, Document), CliError> {
    let q = q.trim().to_ascii_lowercase();
    if q.len() < 6 {
        return Err(CliError::Usage("give at least 6 characters of the document id".into()));
    }
    let members = book.document_members();
    let mut hits: Vec<(&StatementFile, Document)> = Vec::new();
    for f in &book.files {
        let docs = documents_of(&members, f);
        if let Some(d) = docs.iter().find(|d| d.id == q) {
            return Ok((f, d.clone()));
        }
        // Two rows of one statement are the same file: the first serves.
        if let Some(d) = docs.iter().find(|d| d.id.starts_with(&q)) {
            hits.push((f, d.clone()));
        } else if f.id.starts_with(&q) {
            hits.push((f, docs[0].clone()));
        }
    }
    match hits.len() {
        1 => Ok(hits.remove(0)),
        0 => Err(CliError::NotFound(format!(
            "no document {q} (`{BIN} --files <DIR> documents list`)"
        ))),
        n => Err(CliError::NotFound(format!(
            "{q} matches {n} documents; give more of the id"
        ))),
    }
}

/// Write `bytes` to `path`, owner-only (`pk_cli_core::private_file`): an
/// existing file only with `overwrite`, replaced by rename so a failed
/// write leaves the old file and never a partial one.
pub(crate) fn write_private(path: &Path, bytes: &[u8], overwrite: bool) -> Result<(), CliError> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        return Err(CliError::Usage(format!("{} is a folder", path.display())));
    }
    let replace = if overwrite { Replace::Always } else { Replace::Never };
    private_file::write(path, bytes, replace).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            CliError::Usage(format!("{} exists; pass --overwrite to replace it", path.display()))
        } else {
            CliError::Other(format!("writing {}: {e}", path.display()))
        }
    })
}

/// Whether the file at `path` holds exactly `bytes`.
fn same_content(path: &Path, bytes: &[u8]) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
        && std::fs::read(path).is_ok_and(|b| b == bytes)
}

fn saved_name(f: &StatementFile) -> String {
    match file_name(f) {
        Some(name) if !name.is_empty() => name,
        _ => format!(
            "{}_uhc-eob_{}.pdf",
            f.statement.statement_date.as_deref().unwrap_or("undated"),
            f.id
        ),
    }
}

fn documents_download(ctx: &Ctx, args: &DownloadArgs) -> Result<(), CliError> {
    let scan = ctx.scan()?;
    if args.all {
        let dir = args.output.clone().unwrap_or_else(|| PathBuf::from("."));
        if dir.as_os_str() == "-" {
            return Err(CliError::Usage("--all writes a folder, not stdout".into()));
        }
        std::fs::create_dir_all(&dir).map_err(|e| CliError::Other(format!("creating {}: {e}", dir.display())))?;
        let mut saved = Vec::new();
        let mut skipped = Vec::new();
        let mut files_written = 0usize;
        let members = scan.book.document_members();
        // Names taken in this batch, case-folded: APFS and NTFS ignore case.
        let mut used = std::collections::HashSet::new();
        for f in &scan.book.files {
            let bytes = std::fs::read(&f.path).map_err(|e| CliError::Other(format!("reading a statement: {e}")))?;
            verify_pdf(&bytes)?;
            // The member's file name, else one with the document id. A name
            // already in the folder counts as this statement only when the
            // file there holds the same bytes; otherwise the next name is tried.
            let plain = saved_name(f);
            let candidates = [plain.clone(), format!("{}_{plain}", f.id)];
            let mut outcome = None;
            for name in candidates.iter() {
                if used.contains(&name.to_lowercase()) {
                    continue;
                }
                let path = dir.join(name);
                if same_content(&path, &bytes) && !args.overwrite {
                    used.insert(name.to_lowercase());
                    outcome = Some(Err("exists"));
                    break;
                }
                if std::fs::symlink_metadata(&path).is_ok() && !args.overwrite {
                    continue;
                }
                used.insert(name.to_lowercase());
                outcome = Some(Ok(path));
                break;
            }
            if let Some(Ok(path)) = &outcome {
                write_private(path, &bytes, args.overwrite)?;
                files_written += 1;
            }
            // Every row of the statement shares its one file.
            for doc in documents_of(&members, f) {
                match &outcome {
                    Some(Ok(path)) => saved.push(SavedDocument::from_document(
                        &doc,
                        path.display().to_string(),
                        bytes.len() as u64,
                    )),
                    Some(Err(code)) => skipped.push(
                        SkippedDocument::new(doc.id.clone(), "already saved; --overwrite replaces it").with_code(*code),
                    ),
                    None => skipped.push(
                        SkippedDocument::new(doc.id.clone(), "other files hold its names; --overwrite replaces them")
                            .with_code("name_taken"),
                    ),
                }
            }
        }
        let count = |code: &str| skipped.iter().filter(|k| k.code.as_deref() == Some(code)).count();
        let (kept, taken) = (count("exists"), count("name_taken"));
        let batch = DownloadBatch::new(dir.display().to_string(), saved).with_skipped(skipped);
        if ctx.json() {
            output::json(&serde_json::to_value(&batch).unwrap_or_default());
        } else {
            let mut note = format!("saved {} document(s) to {}", batch.count, batch.dir);
            if files_written as u64 != batch.count {
                note.push_str(&format!(" in {files_written} file(s)"));
            }
            if kept > 0 {
                note.push_str(&format!("; {kept} already there"));
            }
            if taken > 0 {
                note.push_str(&format!(
                    "; {taken} not saved, other files hold their names (--overwrite)"
                ));
            }
            ctx.note(&note);
        }
        return Ok(());
    }
    let id = args.id.as_deref().expect("clap requires an id without --all");
    let (f, doc) = find_document(&scan.book, id)?;
    let bytes = std::fs::read(&f.path).map_err(|e| CliError::Other(format!("reading a statement: {e}")))?;
    verify_pdf(&bytes)?;
    match args.output.as_deref() {
        Some(p) if p.as_os_str() == "-" => {
            std::io::stdout()
                .write_all(&bytes)
                .map_err(|e| CliError::Other(format!("writing stdout: {e}")))?;
            Ok(())
        }
        other => {
            let path = match other {
                Some(p) if p.is_dir() => p.join(saved_name(f)),
                Some(p) => p.to_path_buf(),
                None => PathBuf::from(saved_name(f)),
            };
            write_private(&path, &bytes, args.overwrite)?;
            let saved = SavedDocument::from_document(&doc, path.display().to_string(), bytes.len() as u64);
            if ctx.json() {
                output::json(&serde_json::to_value(&saved).unwrap_or_default());
            } else {
                ctx.note(&format!("saved {}", saved.path));
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------- import

fn import_check(ctx: &Ctx) -> Result<(), CliError> {
    let scan = ctx.scan()?;
    let book = &scan.book;
    let mut skipped: std::collections::BTreeMap<&str, u64> = std::collections::BTreeMap::new();
    for s in &scan.skipped {
        *skipped.entry(s.code).or_insert(0) += 1;
    }
    let mut issues: std::collections::BTreeMap<&str, u64> = std::collections::BTreeMap::new();
    let mut with_issues = 0u64;
    for f in &book.files {
        if !f.statement.issues.is_empty() {
            with_issues += 1;
        }
        for i in &f.statement.issues {
            *issues.entry(Issue::code(*i)).or_insert(0) += 1;
        }
    }
    let claims = book.claims();
    let mut years: Vec<i32> = book
        .files
        .iter()
        .flat_map(|f| f.statement.balances.iter().filter_map(|b| b.plan_year))
        .collect();
    years.sort_unstable();
    years.dedup();
    let dto = json!({
        "schema": "import-check/v1",
        "pdfs": scan.pdfs,
        "statements": book.files.len(),
        "synthetic_statements": book.files.iter().filter(|f| f.statement.synthetic).count(),
        "skipped": skipped,
        "members": book.members().len(),
        "claims": claims.len(),
        "claims_without_number": claims.iter().filter(|c| c.claim_number.is_none()).count(),
        "reprocessed_claims": claims.iter().filter(|c| c.versions > 1).count(),
        "claim_lines": claims.iter().map(|c| c.claim.lines.len()).sum::<usize>(),
        "balance_rows": book.files.iter().flat_map(|f| f.statement.balances.iter()).map(|b| b.rows.len()).sum::<usize>(),
        "plan_years": years,
        "statements_with_issues": with_issues,
        "issues": issues,
        // Every PDF read as a statement without an issue, and something read.
        // A PDF that is not an EOB (a letter saved alongside) is not a problem.
        "ok": !book.files.is_empty() && with_issues == 0 && skipped.keys().all(|k| *k == "not_eob"),
    });
    output::emit_one(ctx.json(), "import-check/v1", dto);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::StatementFile;
    use crate::session::{Session, SessionStore};
    use pk_cli_auth::vault::{MemoryKeys, Vault};
    use pk_cli_config::profile::ProfileName;
    use pk_cli_secrets::Secret;

    fn book_at(path: PathBuf) -> Book {
        let text = include_str!("../tests/fixtures/eob/2026-04-30-statement.txt");
        Book {
            files: vec![StatementFile {
                id: "feedfacecafebeef".into(),
                sha256: "0".repeat(64),
                path,
                bytes: 1,
                statement: crate::eob::parse(text),
            }],
        }
    }

    /// A config with `names`, as v0.3.6 wrote them, and sessions over `keys`.
    fn home(
        tag: &str,
        names: &str,
        keys: impl pk_cli_auth::vault::KeyStore + 'static,
    ) -> (PathBuf, ConfigStore, SessionStore) {
        let dir = std::env::temp_dir().join(format!("uhc-app-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, format!(r#"{{"profiles":{names}}}"#)).unwrap();
        let config = ConfigStore::new(BIN).with_override(Some(&path)).with_lock_dir(&dir);
        let sessions = SessionStore::with_vault(Vault::new(keys, dir.join("vault")));
        (dir, config, sessions)
    }

    fn name(name: &str) -> ProfileName {
        ProfileName::parse(name).unwrap()
    }

    /// A sign-in stores under the config as it is once the person is done:
    /// nothing for a profile removed meanwhile, also when one of its name was
    /// added again, and the same entry for one renamed.
    #[test]
    fn a_sign_in_whose_profile_is_gone_stores_nothing() {
        let (dir, config, sessions) = home("signin", r#"{"adult1":{},"adult2":{}}"#, MemoryKeys::new());
        std::env::set_var("UHC_TEST_COOKIES", "dummy_a=1");
        let words = [
            "uhc",
            "auth",
            "login",
            "--from-env",
            "UHC_TEST_COOKIES",
            "--user-agent",
            "Mozilla/5.0 (test)",
            "--no-verify",
        ];
        let Command::Auth(AuthCmd::Login(login)) = Cli::try_parse_from(words).unwrap().command else {
            panic!("not auth login")
        };
        let started = |n: &str| configured(&config).unwrap().stored(&name(n)).unwrap();
        let finish =
            |who: &StoredProfile| crate::auth::login_in(&sessions, &login, who, false, true, || configured(&config));
        let (adult1, adult2) = (started("adult1"), started("adult2"));
        config
            .update(|c: &mut Config| {
                c.profiles.remove(&name("adult1"));
                c.profiles.rename(&name("adult2"), &name("home"))
            })
            .unwrap();
        let e = finish(&adult1).unwrap_err();
        assert_eq!(e.exit_code(), 1, "{e}");
        config
            .update(|c: &mut Config| {
                c.profiles.add(name("adult1"));
                Ok(())
            })
            .unwrap();
        assert!(finish(&adult1).is_err());
        assert!(sessions.get(&adult1).unwrap().is_none());
        assert!(sessions.get(&started("adult1")).unwrap().is_none());

        finish(&adult2).unwrap();
        assert!(sessions.get(&started("home")).unwrap().is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Sign-ins of one profile that overlap store one entry, whichever ends
    /// last, so a sign-out or a removal leaves nothing in the vault.
    #[test]
    fn overlapping_sign_ins_leave_one_entry() {
        let keys = std::sync::Arc::new(MemoryKeys::new());
        let (dir, config, sessions) = home("overlap", r#"{"adult1":{}}"#, keys.clone());
        let adult1 = configured(&config).unwrap().stored(&name("adult1")).unwrap();
        let entries = || {
            let files = std::fs::read_dir(dir.join("vault")).unwrap();
            let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
            names.filter(|f| !f.starts_with('.')).count()
        };
        let both = std::sync::Barrier::new(2);
        let sign_in = |cookie: &str| {
            let session = Session::new(Secret::new(cookie), None);
            both.wait();
            let store = SessionStore::with_vault(Vault::new(keys.clone(), dir.join("vault")));
            let load = || configured(&config);
            pk_cli_auth::profile::store_signin(&store.lock, load, &adult1, |_| store.put(&adult1, &session)).unwrap();
        };
        for removal in [false, true] {
            std::thread::scope(|s| {
                s.spawn(|| sign_in("dummy_a=1"));
                s.spawn(|| sign_in("dummy_b=2"));
            });
            assert_eq!(entries(), 1);
            if removal {
                let drop_entry = || {
                    config
                        .update(|c: &mut Config| Ok(c.profiles.remove(&name("adult1"))))
                        .map(drop)
                };
                crate::auth::remove_from(&sessions, &adult1, |_| Ok(true), &drop_entry).unwrap();
            } else {
                assert!(sessions.lock.forget(|| sessions.delete(&adult1)).unwrap());
            }
            assert_eq!(entries(), 0, "removal: {removal}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A keychain that would ask: a read of it fails the test.
    struct WouldAsk;
    impl pk_cli_auth::vault::KeyStore for WouldAsk {
        fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
            panic!("the keychain item {account} was read, which can raise a dialog")
        }
        fn set(&self, account: &str, _: &Secret) -> Result<(), CliError> {
            panic!("the keychain item {account} was written")
        }
        fn delete(&self, account: &str) -> Result<bool, CliError> {
            panic!("the keychain item {account} was deleted")
        }
    }

    /// `profiles remove` deletes the profile's session and no other's with
    /// the vault's key lost, and without a read that could raise a dialog.
    #[test]
    fn removing_a_profile_needs_no_key() {
        let both = r#"{"adult1":{},"adult2":{}}"#;
        for lost in [true, false] {
            let keys = std::sync::Arc::new(MemoryKeys::new());
            let (dir, config, sessions) = home("remove", both, keys.clone());
            let stored = |n: &str| configured(&config).unwrap().stored(&name(n)).unwrap();
            let (gone, stays) = (stored("adult1"), stored("adult2"));
            for who in [&gone, &stays] {
                let session = Session::new(Secret::new("dummy_a=1"), None);
                sessions.put(who, &session).unwrap();
            }
            let vault = dir.join("vault");
            let later = if lost {
                keys.forget();
                SessionStore::with_vault(Vault::new(keys.clone(), &vault))
            } else {
                SessionStore::with_vault(Vault::new(WouldAsk, &vault))
            };
            let reads = keys.reads();
            let drop_entry = || {
                config.update(|c: &mut Config| {
                    c.profiles.remove(&name("adult1"));
                    Ok(())
                })
            };
            crate::auth::remove_from(&later, &gone, |_| Ok(true), &drop_entry).unwrap();
            assert_eq!(keys.reads(), reads, "lost: {lost}");
            let names: Vec<String> = configured(&config).unwrap().names().map(ToString::to_string).collect();
            assert_eq!(names, ["adult2"]);
            // The store that still has the key cached sees what is left.
            assert!(sessions.get(&gone).unwrap().is_none());
            let entries = std::fs::read_dir(&vault).unwrap();
            let left = entries.filter(|f| {
                let file = f.as_ref().unwrap().file_name();
                !file.to_string_lossy().starts_with('.')
            });
            assert_eq!(left.count(), 1);
            if !lost {
                assert!(sessions.get(&stays).unwrap().is_some());
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn an_incomplete_export_keeps_the_last_complete_one() {
        let dir = std::env::temp_dir().join(format!("uhc-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pdf = dir.join("statement.pdf");
        std::fs::write(&pdf, b"%PDF-1.4 synthetic").unwrap();
        let book = book_at(pdf.clone());
        let m = book.members().into_iter().find(|m| m.label == "Alex").unwrap();

        let (path, finished) = export_to_dir(&dir.join("out"), &book, &m, None).unwrap();
        assert!(finished.trailer.complete);
        assert_eq!(path, dir.join("out").join(pk_med_records::EXPORT_FILE));
        let complete = std::fs::read(&path).unwrap();

        // The statement is gone when the export reads it again: the stream
        // ends incomplete, beside the complete one, which stays as it was.
        std::fs::remove_file(&pdf).unwrap();
        let (path, finished) = export_to_dir(&dir.join("out"), &book, &m, None).unwrap();
        assert!(!finished.trailer.complete);
        assert_eq!(path, dir.join("out").join(pk_med_records::INCOMPLETE_FILE));
        assert_eq!(
            std::fs::read(dir.join("out").join(pk_med_records::EXPORT_FILE)).unwrap(),
            complete
        );
        let mut names: Vec<String> = std::fs::read_dir(dir.join("out"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [pk_med_records::INCOMPLETE_FILE, pk_med_records::EXPORT_FILE]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
