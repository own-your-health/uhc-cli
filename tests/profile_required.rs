//! Every command names its account, and nothing picks one silently
//! (medical-common DESIGN.md §1.1). The tests are pk-med-records'; this is
//! uhc's command table.

use clap::CommandFactory;
use pk_med_records::test_util::commands::{Commands, Needs::*};

fn commands() -> Commands {
    Commands::new(
        env!("CARGO_BIN_EXE_uhc"),
        uhc::cli::Cli::command(),
        // The arguments leave only the command's source missing.
        &[
            ("auth login", &["--browser"], Login),
            ("auth status", &[], Login),
            ("auth logout", &[], Login),
            ("patients label", &["--patient", "x", "Robin"], Login),
            ("api", &["GET", "/x"], Login),
            ("patients list", &[], Records),
            ("records export", &["--patient", "x", "--ndjson"], Records),
            ("claims list", &[], Records),
            ("claims get", &["x"], Records),
            ("accumulators", &[], Records),
            ("documents list", &[], Records),
            ("documents download", &["abcdef"], Records),
            ("import check", &[], Files),
            // Every profile's sessions, by its name and after asking.
            ("auth reset", &[], Nothing),
            ("auth key", &[], Nothing),
            ("config path", &[], Nothing),
            ("config show", &[], Nothing),
            ("config set", &["key", "value"], Nothing),
            ("config unset", &["import_dir"], Nothing),
            ("profiles list", &[], Nothing),
            ("profiles add", &["adult9"], Nothing),
            ("profiles rename", &["adult1", "adult9"], Nothing),
            ("profiles remove", &["adult1"], Nothing),
            ("profiles leftovers", &[], Nothing),
            ("self-update", &["--check"], Nothing),
            ("completions", &["bash"], Nothing),
            ("info", &[], Nothing),
        ],
    )
    .old_files_variable("UHC_IMPORT_DIR")
    .old_files_key("import_dir")
    .failing_config("config set", "uhc has no key to set")
}

pk_med_records::command_tests!(commands());
