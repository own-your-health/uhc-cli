//! Every command names its account, and nothing picks one silently
//! (medical-common DESIGN.md §1.1).
//!
//! [`COMMANDS`] says what each command needs. The walk of the clap tree
//! fails for a command that is not in it, so a new one is put in a group
//! before it ships. The matrix runs each command that needs a source with
//! the flag missing, empty, unknown, and only in the variables earlier
//! releases read, with one and with two profiles configured: exit 2, the
//! profiles listed, no request and no keychain read.
//!
//! [`Sandbox`] is what shows the last two. The vault's folder is a plain
//! file, so any look at a stored sign-in fails with another exit code, and
//! the keychain holds only the vault's key, read after an entry. The proxy
//! variables name a listener of the test's, so any request arrives there.
//! `the_traps_work` shows that both spring.
//!
//! To copy to another CLI, change the block below and nothing after it.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use clap::CommandFactory;
use Needs::{Either, Files, Nothing, Profile};

// ------------------------------------------------------ this CLI's own part

use uhc::cli::Cli;

const BIN: &str = "uhc";
const EXE: &str = env!("CARGO_BIN_EXE_uhc");
/// `<PREFIX>_KEYCHAIN_SERVICE` names a keychain service that holds nothing.
const PREFIX: &str = "UHC";
/// The variables earlier releases read, by what they named.
const OLD_PROFILE_VARIABLES: &[&str] = &["UHC_PROFILE"];
const OLD_FILES_VARIABLES: &[&str] = &["UHC_FILES", "UHC_IMPORT_DIR"];
/// The config keys earlier releases read a folder from.
const OLD_FILES_KEYS: &[&str] = &["import_dir"];

/// Every command: its path, the arguments that leave only its source
/// missing, and what it needs.
const COMMANDS: &[(&str, &[&str], Needs)] = &[
    ("auth login", &["--browser"], Profile),
    ("auth status", &[], Profile),
    ("auth logout", &[], Profile),
    ("patients label", &["--patient", "x", "Robin"], Profile),
    ("api", &["GET", "/x"], Profile),
    ("patients list", &[], Either),
    ("records export", &["--patient", "x", "--ndjson"], Either),
    ("claims list", &[], Either),
    ("claims get", &["x"], Either),
    ("accumulators", &[], Either),
    ("documents list", &[], Either),
    ("documents download", &["abcdef"], Either),
    ("import check", &[], Files),
    // Every profile's sessions, by its name and after asking.
    ("auth reset", &[], Nothing),
    ("config path", &[], Nothing),
    ("config show", &[], Nothing),
    ("config set", &["key", "value"], Nothing),
    ("config unset", &["import_dir"], Nothing),
    ("profiles list", &[], Nothing),
    ("profiles add", &["adult9"], Nothing),
    ("profiles rename", &["adult1", "adult9"], Nothing),
    ("profiles remove", &["adult1"], Nothing),
    ("self-update", &["--check"], Nothing),
    ("completions", &["bash"], Nothing),
    ("info", &[], Nothing),
];

/// A command that looks at `adult1`'s stored sign-in.
const READS_A_SIGN_IN: &[&str] = &["auth", "status", "--profile", "adult1"];
/// A command that makes a request and needs no sign-in.
const MAKES_A_REQUEST: &[&str] = &["self-update", "--check"];

// ------------------------------------------------- the same for every CLI

/// A CLI with one source uses only some of these.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
enum Needs {
    /// `--profile <NAME>`, and refuses `--files`.
    Profile,
    /// `--profile <NAME>` or `--files <DIR>`.
    Either,
    /// `--files <DIR>`.
    Files,
    /// Neither: it uses no sign-in and reads no records.
    Nothing,
}

/// A home of the test's own, with both traps set.
struct Sandbox {
    dir: PathBuf,
    proxy: TcpListener,
}

impl Sandbox {
    fn new(profiles: &[&str]) -> Sandbox {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "{BIN}-profile-required-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let config = dir.join(".config").join(BIN);
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir(dir.join("records")).unwrap();
        let mut json = serde_json::json!({ "profiles": {} });
        for name in profiles {
            json["profiles"][name] = serde_json::json!({});
        }
        for key in OLD_FILES_KEYS {
            json[key] = dir.join("records").to_str().unwrap().into();
        }
        std::fs::write(config.join("config.json"), json.to_string()).unwrap();
        std::fs::write(config.join("vault"), "not a folder").unwrap();
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        Sandbox { dir, proxy }
    }

    fn records(&self) -> String {
        self.dir.join("records").to_str().unwrap().to_string()
    }

    fn run(&self, args: &[&str], variables: &[(&str, &str)]) -> Output {
        let proxy = format!("http://{}", self.proxy.local_addr().unwrap());
        Command::new(EXE)
            .args(args)
            .current_dir(&self.dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join(".config"))
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .env(
                format!("{PREFIX}_KEYCHAIN_SERVICE"),
                format!("piekstra.{BIN}.hermetic-tests"),
            )
            .env(format!("{PREFIX}_CHROME"), self.dir.join("no-chrome"))
            .env("HTTP_PROXY", &proxy)
            .env("HTTPS_PROXY", &proxy)
            .envs(variables.iter().copied())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    }

    /// Whether a request arrived since the last look.
    fn requested(&self) -> bool {
        self.proxy.accept().is_ok()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The command's own arguments after its path, then `flags`.
fn line<'a>(path: &'a str, args: &[&'a str], flags: &[&'a str]) -> Vec<&'a str> {
    path.split(' ').chain(args.iter().chain(flags).copied()).collect()
}

/// The path of every command that has no subcommands of its own.
fn leaves(cmd: &clap::Command, path: &str, found: &mut Vec<String>) {
    for sub in cmd.get_subcommands().filter(|c| c.get_name() != "help") {
        let path = format!("{path} {}", sub.get_name()).trim().to_string();
        if sub.has_subcommands() {
            leaves(sub, &path, found);
        } else {
            found.push(path);
        }
    }
}

#[test]
fn every_command_is_in_a_group() {
    let mut tree = Vec::new();
    leaves(&Cli::command(), "", &mut tree);
    let mut listed: Vec<&str> = COMMANDS.iter().map(|c| c.0).collect();
    for path in &tree {
        assert!(
            listed.contains(&path.as_str()),
            "`{BIN} {path}` is not in COMMANDS: say whether it needs --profile, --files or neither"
        );
    }
    listed.retain(|path| !tree.iter().any(|t| t == path));
    assert!(listed.is_empty(), "COMMANDS lists what {BIN} does not have: {listed:?}");
}

/// No flag takes its value from the environment, and the two that name a
/// source have no default.
#[test]
fn no_flag_is_filled_from_the_environment() {
    fn check(cmd: &clap::Command) {
        for arg in cmd.get_arguments() {
            let name = arg.get_id();
            assert!(arg.get_env().is_none(), "{}: {name} reads a variable", cmd.get_name());
            if ["profile", "files"].iter().any(|f| arg.get_long() == Some(f)) {
                assert!(arg.get_default_values().is_empty(), "{name} has a default");
            }
        }
        cmd.get_subcommands().for_each(check);
    }
    check(&Cli::command());
}

#[test]
fn a_command_without_its_source_is_exit_2_before_any_work() {
    for names in [&["adult1"][..], &["adult1", "adult2"]] {
        let sandbox = Sandbox::new(names);
        let records = sandbox.records();
        let records = records.as_str();
        let old: Vec<(&str, &str)> = (OLD_PROFILE_VARIABLES.iter().map(|v| (*v, "adult1")))
            .chain(OLD_FILES_VARIABLES.iter().map(|v| (*v, records)))
            .collect();
        for (path, args, needs) in COMMANDS.iter().filter(|c| c.2 != Nothing) {
            let mut runs = vec![line(path, args, &[])];
            if *needs != Files {
                runs.push(line(path, args, &["--profile="]));
                runs.push(line(path, args, &["--profile", "adult3"]));
            }
            if *needs != Profile {
                runs.push(line(path, args, &["--files="]));
            }
            for run in runs {
                // Alone, with each old variable, and with all of them.
                let alone = old.iter().map(std::slice::from_ref);
                for variables in [&[][..], &old].into_iter().chain(alone) {
                    let out = sandbox.run(&run, variables);
                    let text = stderr(&out);
                    let case = format!("{run:?} with {variables:?}, {names:?} configured: {text}");
                    assert_eq!(out.status.code(), Some(2), "{case}");
                    assert!(out.stdout.is_empty(), "{case}");
                    if run.last() == Some(&"--files=") {
                        assert!(text.contains("--files"), "{case}");
                    } else if *needs == Files {
                        assert!(text.contains("--files <DIR>"), "{case}");
                    } else {
                        assert!(text.contains(&names.join(", ")), "{case}");
                    }
                    if *needs == Either && run.len() == line(path, args, &[]).len() {
                        assert!(text.contains("--files <DIR>"), "{case}");
                    }
                    assert!(!sandbox.requested(), "{case}");
                }
            }
        }
    }
}

/// One source at a time, and only the kind the command takes.
#[test]
fn a_source_the_command_does_not_take_is_exit_2() {
    let sandbox = Sandbox::new(&["adult1"]);
    let records = sandbox.records();
    let both = ["--profile", "adult1", "--files", &records];
    for (path, args, needs) in COMMANDS {
        let flags = match needs {
            Nothing => &both[..2],
            _ => &both[..],
        };
        let run = line(path, args, flags);
        let out = sandbox.run(&run, &[]);
        assert_eq!(out.status.code(), Some(2), "{run:?}: {}", stderr(&out));
        assert!(!sandbox.requested(), "{run:?}");
    }
}

/// A command that needs neither flag never asks for one. The one that makes
/// a request is `the_traps_work`'s, which answers it.
#[test]
fn the_other_commands_run_without_a_profile() {
    for (path, args, _) in COMMANDS.iter().filter(|c| c.2 == Nothing) {
        let sandbox = Sandbox::new(&["adult1"]);
        let run = line(path, args, &[]);
        if run == MAKES_A_REQUEST {
            continue;
        }
        let text = stderr(&sandbox.run(&run, &[]));
        assert!(!text.contains("--profile <NAME>`;"), "{run:?}: {text}");
    }
}

/// With no profile at all the error says how to add one, and names no
/// command this CLI lacks.
#[test]
fn with_no_profile_the_error_says_how_to_add_one() {
    let sandbox = Sandbox::new(&[]);
    for (path, args, _) in COMMANDS.iter().filter(|c| matches!(c.2, Profile | Either)) {
        let run = line(path, args, &[]);
        let out = sandbox.run(&run, &[]);
        let text = stderr(&out);
        assert_eq!(out.status.code(), Some(2), "{run:?}: {text}");
        assert!(text.contains(&format!("{BIN} profiles add <NAME>")), "{run:?}: {text}");
        assert!(!text.contains("adopt"), "{run:?}: {text}");
    }
}

/// A command that does reach a stored sign-in, or the network, is caught.
#[test]
fn the_traps_work() {
    let sandbox = Sandbox::new(&["adult1"]);
    let out = sandbox.run(READS_A_SIGN_IN, &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("vault"), "{}", stderr(&out));
    assert!(!sandbox.requested());

    // Hangs up on whatever arrives, so the command ends.
    let proxy = sandbox.proxy.try_clone().unwrap();
    proxy.set_nonblocking(false).unwrap();
    let arrived = std::thread::spawn(move || proxy.accept().is_ok());
    let out = sandbox.run(MAKES_A_REQUEST, &[]);
    assert!(!out.status.success(), "it reached the network past the trap");
    assert!(arrived.join().unwrap());
}
