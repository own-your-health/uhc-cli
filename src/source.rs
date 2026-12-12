//! Which source a command reads, and as which profile (medical-common
//! DESIGN.md §1.1). Both are named on the command line and nowhere else: no
//! environment variable, setting or default stands in for either flag.
//!
//! - A command that reads records takes exactly one of `--files <DIR>` (the
//!   downloaded statements) and `--profile <NAME>` (the member site). Both
//!   or neither is exit 2, and no flag never means the files.
//! - A command about a sign-in takes `--profile`, and `import check` takes
//!   `--files`.
//! - A profile must be configured (`uhc profiles add <NAME>`):
//!   `pk_med_records::require_profile` makes a missing, malformed or unknown
//!   name exit 2 listing the configured ones, and never picks a lone one.
//! - The commands that need neither ([`no_profile`]) refuse `--profile`.
//!
//! `tests/profile_required.rs` holds every command to one of these.

use std::path::PathBuf;

use pk_cli_config::profile::{ProfileName, Profiles};
use pk_cli_core::CliError;
use pk_med_records::EarlierSignIns;

use crate::cli::{Cli, BIN};

/// Where a command reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The EOB statement PDFs downloaded into this folder.
    Files(PathBuf),
    /// The member site, signed in as this profile.
    Site(ProfileName),
}

fn require(given: Option<&str>, configured: &Profiles) -> Result<ProfileName, CliError> {
    pk_med_records::require_profile(given, configured, BIN, EarlierSignIns::Never)
}

/// The source of a command that reads either.
pub fn source(cli: &Cli, configured: &Profiles) -> Result<Source, CliError> {
    let profile = cli.profile.profile.as_deref();
    match (profile, &cli.dir) {
        (Some(_), Some(_)) => Err(CliError::Usage(
            "--profile reads the member site and --files the downloaded statements; give one".into(),
        )),
        (None, Some(dir)) => Ok(Source::Files(dir.clone())),
        (given, None) => require(given, configured).map(Source::Site).map_err(|e| {
            if given.is_some_and(|g| !g.is_empty()) {
                return e;
            }
            // The other way to run it, beside the configured profiles.
            let remedy = e.remedy().map(str::to_string);
            let both = CliError::Usage(format!(
                "{}; or pass `--files <DIR>` to read the EOB statements downloaded into a folder",
                e.message()
            ));
            match remedy {
                Some(r) => both.with_remedy(r),
                None => both,
            }
        }),
    }
}

/// The profile of a command that only the member site has (`auth login`,
/// `status`, `logout`, `api`).
pub fn site_profile(cli: &Cli, configured: &Profiles) -> Result<ProfileName, CliError> {
    if cli.dir.is_some() {
        return Err(CliError::Usage(
            "the sign-in is the member site's; --files reads downloaded statements and needs none".into(),
        ));
    }
    require(cli.profile.profile.as_deref(), configured)
}

/// The folder of a command that only the files source has (`import check`).
pub fn files_only(cli: &Cli, command: &str) -> Result<PathBuf, CliError> {
    no_profile(cli, command)?;
    match &cli.dir {
        Some(dir) => Ok(dir.clone()),
        None => Err(CliError::Usage(format!(
            "`{BIN} {command}` needs `--files <DIR>`: the folder your EOB statements from myuhc.com are \
             downloaded into"
        ))),
    }
}

/// For a command that needs no sign-in: `--profile` is exit 2.
pub fn no_profile(cli: &Cli, command: &str) -> Result<(), CliError> {
    if cli.profile.profile.is_some() {
        return Err(CliError::Usage(format!(
            "`{BIN} {command}` needs no sign-in and takes no --profile"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).unwrap()
    }

    fn configured(names: &[&str]) -> Profiles {
        let mut p = Profiles::new();
        for n in names {
            p.add(ProfileName::parse(n).unwrap());
        }
        p
    }

    #[test]
    fn the_source_is_the_flag_given_before_or_after_the_command() {
        let p = configured(&["adult1", "adult2"]);
        let site = Source::Site(ProfileName::parse("adult1").unwrap());
        let files = Source::Files("/tmp/x".into());
        for (args, want) in [
            (&["uhc", "--profile", "adult1", "claims", "list"], &site),
            (&["uhc", "claims", "list", "--profile", "adult1"], &site),
            (&["uhc", "--files", "/tmp/x", "claims", "list"], &files),
            (&["uhc", "claims", "list", "--files", "/tmp/x"], &files),
            (&["uhc", "--dir", "/tmp/x", "claims", "list"], &files),
        ] {
            assert_eq!(&source(&parse(args), &p).unwrap(), want, "{args:?}");
        }
    }

    /// Neither flag, both, or an empty profile is exit 2, and neither names both
    /// ways to run the command and the configured profiles.
    #[test]
    fn the_source_is_never_assumed() {
        for names in [&["adult1"][..], &["adult1", "adult2"]] {
            let p = configured(names);
            for args in [&["uhc", "claims", "list"][..], &["uhc", "claims", "list", "--profile="]] {
                let e = source(&parse(args), &p).unwrap_err();
                assert_eq!(e.exit_code(), 2);
                for want in ["--profile <NAME>", "--files <DIR>", &names.join(", ")] {
                    assert!(e.message().contains(want), "{want}: {e}");
                }
            }
            for args in [
                &["uhc", "claims", "list", "--profile", "adult1", "--files", "/tmp/x"][..],
                &["uhc", "claims", "list", "--profile=", "--files", "/tmp/x"],
            ] {
                assert_eq!(source(&parse(args), &p).unwrap_err().exit_code(), 2, "{args:?}");
            }
        }
    }

    /// Malformed or not configured is exit 2 naming the configured ones, or
    /// with none, `profiles add`, the one way uhc makes a profile.
    #[test]
    fn a_profile_must_be_configured() {
        let one = configured(&["adult1"]);
        for name in ["Bad Name", "adult3", "-x", "Adult1"] {
            let cli = parse(&["uhc", &format!("--profile={name}"), "claims", "list"]);
            assert_eq!(source(&cli, &one).unwrap_err().exit_code(), 2, "{name}");
        }
        let cli = parse(&["uhc", "--profile", "adult3", "claims", "list"]);
        assert!(source(&cli, &one).unwrap_err().to_string().contains("adult1"));
        let e = source(&cli, &Profiles::new()).unwrap_err();
        assert_eq!(e.remedy(), Some("add one with `uhc profiles add adult3`"));
        let e = site_profile(&parse(&["uhc", "auth", "status"]), &Profiles::new()).unwrap_err();
        assert_eq!(e.remedy(), Some("add one with `uhc profiles add <NAME>`"));
    }

    #[test]
    fn each_kind_of_command_refuses_the_other_flag() {
        let p = configured(&["adult1"]);
        let cli = parse(&["uhc", "auth", "status", "--profile", "adult1"]);
        assert_eq!(site_profile(&cli, &p).unwrap().as_str(), "adult1");
        assert_eq!(no_profile(&cli, "info").unwrap_err().exit_code(), 2);
        assert_eq!(files_only(&cli, "import check").unwrap_err().exit_code(), 2);
        let cli = parse(&["uhc", "--files", "/tmp/x", "auth", "status", "--profile", "adult1"]);
        assert_eq!(site_profile(&cli, &p).unwrap_err().exit_code(), 2);
        let cli = parse(&["uhc", "--files", "/tmp/x", "import", "check"]);
        assert_eq!(files_only(&cli, "import check").unwrap(), PathBuf::from("/tmp/x"));
        let e = files_only(&parse(&["uhc", "import", "check"]), "import check").unwrap_err();
        assert!(e.exit_code() == 2 && e.message().contains("--files <DIR>"), "{e}");
    }
}
