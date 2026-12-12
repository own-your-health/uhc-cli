//! The commands that read the member site (`--profile <NAME>`), producing
//! what the files source produces for the same command: the same schemas,
//! ids and FHIR, with what the site adds (procedure and remark codes,
//! claim types, network, the members' birth dates and plan periods).
//!
//! [`run`] takes an [`Env`]: where sessions are kept and which site is
//! read. The binary's is the vault and member.uhc.com one second apart; the
//! tests' is an in-memory vault and a loopback server. Every document goes
//! to `out`; the session is written back once the command has done what it
//! was asked, never after an error or an incomplete export.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pk_cli_config::profile::{ProfileName, StoredProfile};
use pk_cli_config::ConfigStore;
use pk_cli_core::{output, CliError, Paged};
use pk_cli_documents::{fs_safe, Document, DownloadBatch, SavedDocument, SkippedDocument};
use pk_med_records::{require_source, RecordsSource};
use pk_med_records::{stream::skip, RawResource, RecordsWriter, Skip};
use serde_json::Value;

use crate::app::{
    balance_json, claim_json, context, export_args, find_member, header, incomplete_exit, iso, now_rfc3339,
    pick_member, write_private, PatientRow, Window, BALANCE_COLUMNS, CLAIM_COLUMNS, PATIENT_COLUMNS,
};
use crate::cli::*;
use crate::fhir;
use crate::grants;
use crate::model::{BenefitPeriod, ClaimRecord, Member, Origin, SiteDocument};
use crate::portal::{self, Household, PlanBalances, Site};
use crate::session::SessionStore;

/// `Skip.code` for a claim the plan has not processed: its id changes once
/// it is.
const IN_PROCESS: &str = "in_process";

/// Where the site commands keep sessions and what they read.
pub struct Env {
    pub sessions: SessionStore,
    /// uhc's config, whose profiles hold the grants.
    pub config: ConfigStore,
    /// The site's origin, or a test's loopback server.
    pub base: String,
    /// The least time between one answer and the next request.
    pub pace: Duration,
    /// The day the reads are as of; none for the clock's (a test fixes it).
    pub today: Option<String>,
}

impl Env {
    /// The binary's: the vault, member.uhc.com, one request a second.
    pub fn for_binary(cli: &Cli) -> Result<Env, CliError> {
        Ok(Env {
            sessions: SessionStore::open()?,
            config: crate::app::config_store(cli),
            base: crate::client::BASE.into(),
            pace: crate::client::PACE,
            today: None,
        })
    }
}

struct Ctx<'a> {
    cli: &'a Cli,
    site: Site<'a>,
    config: &'a ConfigStore,
    profile: &'a StoredProfile,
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
}

fn put(out: &mut dyn Write, v: &Value) -> Result<(), CliError> {
    let text = serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string());
    writeln!(out, "{text}").map_err(|e| CliError::Other(format!("writing the output: {e}")))
}

/// `--json`'s list document to `out`, else a table on stdout.
fn emit_list(
    ctx: &Ctx,
    out: &mut dyn Write,
    record: &str,
    items: Vec<Value>,
    columns: &[&str],
    empty: &str,
) -> Result<(), CliError> {
    if ctx.json() {
        return put(
            out,
            &serde_json::to_value(Paged::new(record, items)).unwrap_or_default(),
        );
    }
    if items.is_empty() {
        ctx.note(empty);
    } else {
        output::table(&output::table_view(&items, columns));
    }
    Ok(())
}

/// One member-site command as `profile`, its documents to `out`. The exit
/// code is not 0 only for an export whose stream ended incomplete (the
/// trailer carries the error).
pub fn run(cli: &Cli, env: &Env, stored: &StoredProfile, out: &mut dyn Write) -> Result<i32, CliError> {
    let profile = stored.name();
    // Reads only the config: no request, no secret (medical-common DESIGN §1).
    if let Command::Patients(PatientsCmd::Label(args)) = &cli.command {
        return label(cli, &env.config, stored, args, out).map(|()| 0);
    }
    if let Command::Records(RecordsCmd::Export(args)) = &cli.command {
        export_args(cli, args)?;
        if args.output.is_some() {
            return Err(CliError::Usage(
                "-o writes records to a plain file, for folders of synthetic statements only; the member site's \
                 are real"
                    .into(),
            )
            .with_remedy(format!(
                "pipe them into medrec: `{BIN} --profile {profile} records export --patient <ID> --ndjson | medrec \
                 import --from uhc`"
            )));
        }
    }
    // Checked before the session is read, so a refused request reads nothing.
    let api = match &cli.command {
        Command::Api(args) => Some(crate::client::api_request(
            args.method,
            &args.path,
            args.data.as_deref(),
        )?),
        _ => None,
    };
    let mut site = Site::open(&env.sessions, &env.config, stored, &env.base, env.pace)?;
    if let Some(day) = &env.today {
        site = site.as_of(day);
    }
    let ctx = Ctx {
        cli,
        site,
        config: &env.config,
        profile: stored,
    };
    let code = match &cli.command {
        Command::Patients(PatientsCmd::List) => patients(&ctx, out).map(|()| 0),
        Command::Claims(ClaimsCmd::List(args)) => claims_list(&ctx, args, out).map(|()| 0),
        Command::Claims(ClaimsCmd::Get { claim }) => claims_get(&ctx, claim, out).map(|()| 0),
        Command::Accumulators(args) => accumulators(&ctx, args, out).map(|()| 0),
        Command::Documents(DocumentsCmd::List(range)) => documents_list(&ctx, range, out).map(|()| 0),
        Command::Documents(DocumentsCmd::Download(args)) => documents_download(&ctx, args, out).map(|()| 0),
        Command::Records(RecordsCmd::Export(args)) => export(&ctx, args, out),
        Command::Api(_) => match &api {
            Some(request) => ctx.site.api(request).and_then(|doc| put(out, &doc)).map(|()| 0),
            None => Err(CliError::Other("the api request was not checked".into())),
        },
        _ => Err(CliError::Other("not a member-site command".into())),
    }?;
    // Only after the command did what it was asked: an export that ended
    // incomplete may have ended on a refused session.
    if code == 0 {
        match ctx.site.finish() {
            Ok(true) if cli.common.verbose => eprintln!("the session's cookies were updated"),
            Ok(_) => {}
            // The output is complete and the stored session is the one that
            // worked, so a failed write-back fails nothing.
            Err(e) => eprintln!("warning: the session's updated cookies were not saved: {}", e.message()),
        }
    }
    Ok(code)
}

/// [`run`] for a command line, resolving its source as the binary does:
/// for the in-process tests.
pub fn run_args(cli: &Cli, env: &Env, out: &mut dyn Write) -> Result<i32, CliError> {
    let profiles = env.config.load::<crate::app::Config>()?.profiles;
    match require_source(&cli.source, &profiles, BIN, crate::app::EARLIER)? {
        RecordsSource::Login(profile) => run(cli, env, &profile, out),
        RecordsSource::Files(_) => Err(CliError::Usage("a member-site command takes --profile".into())),
    }
}

/// Record a grant for each of `members` the profile has none for, so
/// `patients label` can name it without reading the site, and give each the
/// household's label from its grant. Best effort: a read of the site does
/// not fail on the profile's settings, which only `patients label` must
/// read.
fn labelled(ctx: &Ctx, members: &mut [Member]) -> Result<(), CliError> {
    let mut settings = match grants::load(ctx.config, ctx.profile) {
        Ok(loaded) => loaded,
        Err(e) => {
            eprintln!(
                "warning: the profile's labels were not read, so --patient takes ids only: {}",
                e.message()
            );
            return Ok(());
        }
    };
    let ids = || members.iter().map(|m| m.id.as_str());
    if settings.record(ids()) {
        // The members were read; a config that cannot be written costs only
        // the next `patients label` a `patients list` first.
        if let Err(e) = grants::update(ctx.config, ctx.profile, |now| Ok(now.record(ids()))) {
            eprintln!("warning: the profile's members were not recorded: {}", e.message());
        }
    }
    for m in members.iter_mut() {
        m.grant_label = settings.label(&m.id).map(str::to_string);
    }
    Ok(())
}

fn household(ctx: &Ctx) -> Result<Household, CliError> {
    let mut house = ctx.site.household()?;
    labelled(ctx, &mut house.members)?;
    Ok(house)
}

fn household_with_documents(ctx: &Ctx) -> Result<(Household, Vec<SiteDocument>), CliError> {
    let mut house = household(ctx)?;
    let docs = ctx.site.documents(&house)?;
    portal::link_documents(&mut house, &docs);
    Ok((house, docs))
}

fn no_member() -> CliError {
    CliError::NotFound("the member site lists no member for this profile".into())
}

fn member<'a>(members: &'a [Member], q: &str) -> Result<&'a Member, CliError> {
    if members.is_empty() {
        return Err(no_member());
    }
    find_member(members, q, true)
}

// -------------------------------------------------------------- patients

/// `patients label`: set or clear the household's label for one member of
/// `profile`, in its grant (medical-common DESIGN §1). Errors name no member
/// and do not repeat `--patient` (§1.3).
fn label(
    cli: &Cli,
    config: &ConfigStore,
    stored: &StoredProfile,
    args: &PatientsLabelArgs,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let profile = stored.name();
    let who = if args.clear { None } else { args.who.as_deref() };
    if who.is_some_and(|w| w.trim().is_empty()) {
        return Err(CliError::Usage("the label is empty".into()));
    }
    let (grant, changed) = grants::update(config, stored, |settings| {
        if settings.grants.is_empty() {
            return Err(
                CliError::NotFound(format!("profile `{profile}` has no members recorded yet")).with_remedy(format!(
                    "`{BIN} --profile {profile} patients list` reads them from the site"
                )),
            );
        }
        let i = settings.find(&args.patient).ok_or_else(|| {
            CliError::NotFound(format!("no member of profile `{profile}` has that id or label"))
                .with_remedy(format!("`{BIN} --profile {profile} patients list` lists them"))
        })?;
        let changed = settings.set_label(i, who)?;
        Ok((settings.grants[i].clone(), changed))
    })?;
    if cli.common.json {
        let item = pk_med_records::PatientContext {
            id: grant.patient.clone(),
            organization: grant.organization.clone(),
            label: grant.label.clone(),
            relationship: None,
            kind: Some(pk_med_records::dto::kind::MEMBER.into()),
            member_role: None,
            fhir_user: None,
            name: None,
            session: None,
        };
        let doc = serde_json::to_value(pk_med_records::patient_list(vec![item]))
            .map_err(|e| CliError::Other(format!("serializing the output: {e}")))?;
        return put(out, &doc);
    }
    let line = match (&grant.label, changed) {
        (Some(l), true) => format!("member {} of profile `{profile}` is labelled `{l}`", grant.patient),
        (Some(l), false) => format!(
            "member {} of profile `{profile}` was labelled `{l}` already",
            grant.patient
        ),
        (None, true) => format!("member {} of profile `{profile}` has no label now", grant.patient),
        (None, false) => format!("member {} of profile `{profile}` had no label", grant.patient),
    };
    writeln!(out, "{line}").map_err(|e| CliError::Other(format!("writing the output: {e}")))
}

fn patients(ctx: &Ctx, out: &mut dyn Write) -> Result<(), CliError> {
    let (house, _) = household_with_documents(ctx)?;
    let rows: Vec<Value> = house
        .members
        .iter()
        .map(|m| {
            let row = PatientRow {
                context: context(m, m.site.as_ref().map(|s| s.full_name())),
                member_id: m.member_id.clone(),
                coverage_relationship: m.relationship.clone(),
                group_number: m.group_number.clone(),
                group_name: m.group_name.clone(),
                claims: m.claims,
                statements: m.statements,
                latest_statement: m.latest_statement.clone(),
            };
            serde_json::to_value(row).unwrap_or_default()
        })
        .collect();
    emit_list(
        ctx,
        out,
        "patient",
        rows,
        PATIENT_COLUMNS,
        "the member site lists no member",
    )
}

// ---------------------------------------------------------------- claims

fn claims_list(ctx: &Ctx, args: &ClaimsListArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let window = Window::of(&args.range)?;
    let house = household(ctx)?;
    let patient = args.patient.as_deref().map(|q| member(&house.members, q)).transpose()?;
    let claims: Vec<Value> = house
        .claims
        .iter()
        .filter(|c| patient.is_none_or(|m| c.patient == m.id))
        .filter(|c| window.contains(c.service_start.as_deref().or(c.processed.as_deref())))
        .take(args.range.limit.map(|n| n as usize).unwrap_or(usize::MAX))
        .map(|c| claim_json(c, false))
        .collect();
    emit_list(ctx, out, "claim", claims, CLAIM_COLUMNS, "no claims")
}

fn claims_get(ctx: &Ctx, q: &str, out: &mut dyn Write) -> Result<(), CliError> {
    let (house, _) = household_with_documents(ctx)?;
    let q = q.trim();
    let mut c = house
        .claims
        .iter()
        .find(|c| c.id == q || c.claim_number.as_deref() == Some(q))
        .cloned()
        .ok_or_else(|| {
            CliError::NotFound(format!(
                "no claim {q} on the member site (`{BIN} --profile {} claims list`)",
                ctx.profile.name()
            ))
        })?;
    ctx.site.detail(&house, &mut c)?;
    let v = claim_json(&c, true);
    if ctx.json() {
        put(out, &output::tagged("claim", v))
    } else {
        output::render(&v);
        Ok(())
    }
}

// ---------------------------------------------------------- accumulators

fn accumulators(ctx: &Ctx, args: &AccumulatorsArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let PlanBalances {
        mut members,
        balances: rows,
        ..
    } = ctx.site.balances()?;
    labelled(ctx, &mut members)?;
    let patient = args.patient.as_deref().map(|q| member(&members, q)).transpose()?;
    let items: Vec<Value> = rows
        .iter()
        .filter(|b| args.year.is_none_or(|y| b.plan_year == Some(y)))
        .filter(|b| match patient {
            Some(m) => b.patient == m.id || (b.family && b.member_id == m.member_id),
            None => true,
        })
        .map(balance_json)
        .collect();
    emit_list(
        ctx,
        out,
        "accumulator",
        items,
        BALANCE_COLUMNS,
        "no plan balances on the member site",
    )
}

// ------------------------------------------------------------- documents

/// A site document's `documents/v1` row: one per document id, its id the
/// export's `DocumentReference` id when it is addressed to a member.
fn document_row(d: &SiteDocument) -> Document {
    let id = match &d.patient {
        Some(p) => fhir::document_id(&d.id, p),
        None => d.id.clone(),
    };
    let what = d.name.clone().unwrap_or_else(|| d.doc_type.clone());
    let mut name = match &d.date {
        Some(date) => format!("UnitedHealthcare {what} {date}"),
        None => format!("UnitedHealthcare {what}"),
    };
    if let Some(label) = &d.label {
        name.push_str(&format!(", {label}"));
    }
    let mut doc = Document::new(id, name);
    doc.date = d.date.clone();
    doc.category = Some(d.category());
    doc.file = Some(file_name(d));
    doc
}

/// `<date>_uhc-<category>_<document id>.pdf`: the same name each time, so a
/// re-run finds what it saved.
fn file_name(d: &SiteDocument) -> String {
    let stem = fs_safe(&format!(
        "{}_uhc-{}_{}",
        d.date.as_deref().unwrap_or("undated"),
        d.category(),
        d.id
    ));
    format!("{stem}.pdf")
}

fn documents_list(ctx: &Ctx, range: &pk_cli_core::RangeArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let window = Window::of(range)?;
    let (_, docs) = household_with_documents(ctx)?;
    let rows: Vec<Value> = docs
        .iter()
        .filter(|d| window.contains(d.date.as_deref()))
        .take(range.limit.map(|n| n as usize).unwrap_or(usize::MAX))
        .map(|d| serde_json::to_value(document_row(d)).unwrap_or_default())
        .collect();
    if ctx.json() {
        return put(
            out,
            &serde_json::to_value(Paged::new("document", rows)).unwrap_or_default(),
        );
    }
    if rows.is_empty() {
        ctx.note("no documents on the member site");
        return Ok(());
    }
    output::table(&output::table_view(&rows, &["date", "category", "name", "id"]));
    Ok(())
}

/// The document a `documents list` id names, all of it or a prefix of it or
/// of the site's document id (6 characters or more).
fn find_document<'a>(docs: &'a [SiteDocument], q: &str, profile: &ProfileName) -> Result<&'a SiteDocument, CliError> {
    let q = q.trim().to_ascii_lowercase();
    if q.len() < 6 {
        return Err(CliError::Usage("give at least 6 characters of the document id".into()));
    }
    if let Some(d) = docs.iter().find(|d| document_row(d).id == q || d.id == q) {
        return Ok(d);
    }
    let hits: Vec<&SiteDocument> = docs
        .iter()
        .filter(|d| document_row(d).id.starts_with(&q) || d.id.starts_with(&q))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one),
        [] => Err(CliError::NotFound(format!(
            "no document {q} (`{BIN} --profile {profile} documents list`)"
        ))),
        many => Err(CliError::NotFound(format!(
            "{q} matches {} documents; give more of the id",
            many.len()
        ))),
    }
}

fn documents_download(ctx: &Ctx, args: &DownloadArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let (_, docs) = household_with_documents(ctx)?;
    if args.all {
        let dir = args.output.clone().unwrap_or_else(|| PathBuf::from("."));
        if dir.as_os_str() == "-" {
            return Err(CliError::Usage("--all writes a folder, not stdout".into()));
        }
        std::fs::create_dir_all(&dir).map_err(|e| CliError::Other(format!("creating {}: {e}", dir.display())))?;
        let mut saved = Vec::new();
        let mut skipped = Vec::new();
        for d in &docs {
            let row = document_row(d);
            let path = dir.join(file_name(d));
            // The site's bytes differ on each download, so a file of this
            // name is this document saved before: not read again.
            if std::fs::symlink_metadata(&path).is_ok() && !args.overwrite {
                skipped.push(
                    SkippedDocument::new(row.id.clone(), "already saved; --overwrite replaces it").with_code("exists"),
                );
                continue;
            }
            let bytes = ctx.site.pdf(d)?;
            write_private(&path, &bytes, args.overwrite)?;
            saved.push(SavedDocument::from_document(
                &row,
                path.display().to_string(),
                bytes.len() as u64,
            ));
        }
        let kept = skipped.len();
        let batch = DownloadBatch::new(dir.display().to_string(), saved).with_skipped(skipped);
        if ctx.json() {
            return put(out, &serde_json::to_value(&batch).unwrap_or_default());
        }
        let mut note = format!("saved {} document(s) to {}", batch.count, batch.dir);
        if kept > 0 {
            note.push_str(&format!("; {kept} already there"));
        }
        ctx.note(&note);
        return Ok(());
    }
    let id = args.id.as_deref().expect("clap requires an id without --all");
    let d = find_document(&docs, id, ctx.profile.name())?;
    let row = document_row(d);
    let target = match args.output.as_deref() {
        Some(p) if p.as_os_str() == "-" => None,
        Some(p) if p.is_dir() => Some(p.join(file_name(d))),
        Some(p) => Some(p.to_path_buf()),
        None => Some(PathBuf::from(file_name(d))),
    };
    // An existing file is refused before the download.
    if let Some(path) = &target {
        refuse_existing(path, args.overwrite)?;
    }
    let bytes = ctx.site.pdf(d)?;
    match target {
        None => out
            .write_all(&bytes)
            .map_err(|e| CliError::Other(format!("writing stdout: {e}"))),
        Some(path) => {
            write_private(&path, &bytes, args.overwrite)?;
            let saved = SavedDocument::from_document(&row, path.display().to_string(), bytes.len() as u64);
            if ctx.json() {
                put(out, &serde_json::to_value(&saved).unwrap_or_default())
            } else {
                ctx.note(&format!("saved {}", saved.path));
                Ok(())
            }
        }
    }
}

fn refuse_existing(path: &Path, overwrite: bool) -> Result<(), CliError> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => Err(CliError::Usage(format!("{} is a folder", path.display()))),
        Ok(_) if !overwrite => Err(CliError::Usage(format!(
            "{} exists; pass --overwrite to replace it",
            path.display()
        ))),
        _ => Ok(()),
    }
}

// --------------------------------------------------------------- records

/// `records export --ndjson` from the site, streamed as it is read: the
/// member, the plan and the payer, each claim with its detail (with
/// `--since`, those processed on or after that day) and, where the plan
/// counts by calendar year, its year of service as its benefit period,
/// then each document addressed to the member (with `--since`, created on
/// or after it) with its PDF. A claim still in process is skipped (`in_process`): its id
/// changes once it is processed. A read that fails ends the stream
/// incomplete, the error in its trailer.
fn export(ctx: &Ctx, args: &ExportArgs, out: &mut dyn Write) -> Result<i32, CliError> {
    let since = args.since.as_deref().map(iso).transpose()?;
    let since = since.as_deref();
    let (house, docs) = household_with_documents(ctx)?;
    if house.members.is_empty() {
        return Err(no_member());
    }
    let m = pick_member(&house.members, args.who.patient.as_deref(), true)?.clone();
    let after = |d: Option<&str>| since.is_none_or(|s| d.is_some_and(|d| d >= s));
    let selected_docs: Vec<&SiteDocument> = docs
        .iter()
        .filter(|d| d.patient.as_deref() == Some(m.id.as_str()) && after(d.date.as_deref()))
        .collect();
    let exported_doc = |id: &str| selected_docs.iter().any(|d| d.id == id);

    // Whether the plan counts by calendar year, from the plan balances.
    // Only a refused session stops the export over it; another failure
    // leaves the claims without a benefit period, said in the trailer.
    let calendar_year = match ctx.site.balances() {
        Ok(b) => Ok(b.calendar_year.contains(&m.id)),
        Err(e) if e.exit_code() == 3 => return Err(e),
        Err(e) => Err(e),
    };

    let head = header(context(&m, None), since);
    let read = head.pulled_at.clone();
    let mut w = RecordsWriter::start(out, &head)?;
    let calendar_year = calendar_year.unwrap_or_else(|e| {
        w.skip(Skip::resource(
            "ExplanationOfBenefit",
            "",
            skip::UPSTREAM,
            format!(
                "the claims carry no benefitPeriod: the plan balances could not be read ({})",
                e.message()
            ),
        ));
        false
    });
    let mut claims: Vec<ClaimRecord> = Vec::new();
    for c in house.claims.iter().filter(|c| c.patient == m.id) {
        if c.status.as_deref() == Some(IN_PROCESS) {
            w.skip(Skip::resource(
                "ExplanationOfBenefit",
                &c.id,
                IN_PROCESS,
                format!(
                    "claim {} is still in process; it is exported once processed, under its final id",
                    c.id
                ),
            ));
            continue;
        }
        if after(c.processed.as_deref()) {
            claims.push(c.clone());
        }
    }
    let written = (|| -> Result<(), CliError> {
        let coverage = fhir::coverage_id(&m);
        let full_name = m.site.as_ref().map(|s| s.full_name());
        for r in [
            fhir::organization(Origin::Site),
            fhir::patient(&m, full_name.as_deref()),
            fhir::coverage(&m),
        ] {
            w.resource(&RawResource::from_value(&fhir::read_at(r, &read))?)?;
        }
        for c in &mut claims {
            ctx.site.detail(&house, c)?;
            // A document reference only to a document this stream carries.
            if c.document.as_deref().is_some_and(|d| !exported_doc(d)) {
                c.document = None;
            }
            let period = c
                .service_start
                .as_deref()
                .filter(|_| calendar_year)
                .and_then(BenefitPeriod::calendar_year_of);
            w.resource(&RawResource::from_value(&fhir::read_at(
                fhir::explanation_of_benefit(c, &coverage, &[], period.as_ref()),
                &read,
            ))?)?;
        }
        for d in &selected_docs {
            let bytes = ctx.site.pdf(d)?;
            let related: Vec<&ClaimRecord> = claims.iter().filter(|c| c.documents.contains(&d.id)).collect();
            // A document is as it was issued, whenever it is read.
            let issued = d.date.as_deref();
            let doc_ref = fhir::site_document_reference(d, &m.id, &related, bytes.len() as u64);
            w.resource(&RawResource::from_value(&fhir::issued(doc_ref, issued))?)?;
            w.resource(&RawResource::from_value(&fhir::issued(
                fhir::site_binary(d, &m.id, &bytes),
                issued,
            ))?)?;
        }
        Ok(())
    })();
    let finished = match written {
        Ok(()) => w.finish(now_rfc3339(), None)?,
        // A session refused partway is the stream's error, and the command's.
        Err(e) => w.finish(now_rfc3339(), Some(&e))?,
    };
    Ok(if finished.trailer.complete {
        0
    } else {
        incomplete_exit(&finished.trailer)
    })
}
