use std::collections::BTreeMap;
use std::io::{BufWriter, Write, stdin, stdout};
use std::sync::mpsc::{Receiver, channel};
use std::thread::spawn;
use std::{mem::forget, path::PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, error::ErrorKind};
use serde::Deserialize;
use tiger_lib::ModMetadata;
use tiger_lib::{
    Everything, VariableTypes, announce_check, check_syntax, disable_ansi_colors, emit_reports,
    get_version_from_launcher, is_canceled, reset_for_reload, set_keep_parsed_files,
    set_show_loaded_mods, set_show_vanilla, set_unsaved_files, start_check, suppress_from_json,
    validate_config_file,
};

use crate::gamedir::{find_game_directory_steam, find_workshop_directory_steam};
use crate::version::warn_versions;
use crate::{APP_ID, GAME_NAME, GAME_NAME_SHORT, GAME_VERSION, SIGNATURE_FILE};

#[derive(Parser)]
struct Cli {
    /// Path to folder of mod to check.
    #[clap(required_unless_present = "vanilla")]
    modpath: Option<PathBuf>,
    /// Check the base game itself, without a mod. Implies --show-vanilla.
    #[clap(long, conflicts_with = "modpath")]
    vanilla: bool,
    #[clap(visible_alias = "vic3")]
    #[clap(long)]
    /// Path to game main directory.
    game: Option<PathBuf>,
    #[clap(long)]
    /// Path to game workshop directory.
    workshop: Option<PathBuf>,
    /// Path to custom .conf file.
    #[clap(long)]
    config: Option<PathBuf>,
    /// Show errors in the base game script code as well
    #[clap(long)]
    show_vanilla: bool,
    /// Show errors in other loaded mods as well
    #[clap(long)]
    show_mods: bool,
    /// Output the reports in JSON format
    #[clap(long)]
    json: bool,
    /// Consolidate certain repeated errors
    #[clap(long, short)]
    consolidate: bool,
    /// Warn about items that are defined but unused
    #[clap(long)]
    unused: bool,
    /// Omit color from the output. False by default.
    /// Can also be configured in the config file.
    #[clap(long)]
    no_color: bool,
    /// Load a JSON file of reports to remove from the output.
    #[clap(long)]
    suppress: Option<PathBuf>,
    /// Keep running, and check the mod each time a request is read from stdin. Used by tiger-lsp.
    #[clap(long, conflicts_with_all = ["vanilla", "consolidate"])]
    serve: bool,
    /// Keep running, and check the syntax of one file each time a request is read from stdin. Used by tiger-lsp.
    #[clap(long, conflicts_with_all = ["vanilla", "consolidate", "serve"])]
    serve_syntax: bool,
}

/// Run the main tiger application.
///
/// It validates the mod given on the command line, with options controlling the paths and output.
#[allow(clippy::missing_panics_doc)] // the unwrap after `from_arg_matches` can't fail: errors exit first
pub fn run(current_version: &'static str, bin_name: &'static str) -> Result<()> {
    use clap::{CommandFactory, FromArgMatches};

    let matches = Cli::command().version(current_version).name(bin_name).get_matches();
    let mut args = Cli::from_arg_matches(&matches).map_err(|err| err.exit()).unwrap();

    if args.vanilla {
        args.show_vanilla = true;
    }

    if args.json && args.consolidate {
        Cli::command()
            .error(ErrorKind::ArgumentConflict, "Can't use report consolidation with JSON output.")
            .exit();
    }

    #[cfg(windows)]
    if !args.no_color {
        let _ = ansiterm::enable_ansi_support()
            .map_err(|_| eprintln!("Failed to enable ANSI support for Windows10 users. Continuing probably without colored output."));
    }

    if args.game.is_none() {
        args.game = find_game_directory_steam(APP_ID).ok();
    }
    if args.workshop.is_none() {
        args.workshop = find_workshop_directory_steam(APP_ID).ok();
    }
    if let Some(ref mut game) = args.game {
        eprintln!("Using {GAME_NAME_SHORT} directory: {}", game.display());
        let mut sig = game.clone();
        sig.push(SIGNATURE_FILE);
        if !sig.is_file() {
            eprintln!("That does not look like a {GAME_NAME_SHORT} directory.");
            game.push("..");
            eprintln!("Trying: {}", game.display());
            sig.clone_from(game);
            sig.push(SIGNATURE_FILE);
            if sig.is_file() {
                eprintln!("Ok.");
            } else {
                bail!(
                    "Cannot find {GAME_NAME_SHORT} directory. Please supply it as the --game option."
                );
            }
        }
    } else {
        bail!("Cannot find {GAME_NAME_SHORT} directory. Please supply it as the --game option.");
    }

    if let Some(ref game_dir) = args.game {
        if let Ok(launcher_game_version) = get_version_from_launcher(game_dir) {
            if warn_versions(GAME_NAME, GAME_VERSION, &launcher_game_version).is_err() {
                eprintln!("Tiger was made for {GAME_NAME} version {GAME_VERSION}.");
                eprintln!("Comparing this to the game's version {launcher_game_version} failed.");
                eprintln!("If you are using a newer version of {GAME_NAME}, it may be inaccurate.");
            }
        } else {
            eprintln!("Tiger was made for {GAME_NAME} version {GAME_VERSION}.");
            eprintln!("If you are using a newer version of {GAME_NAME}, it may be inaccurate.");
        }
    }

    args.config = validate_config_file(args.config);

    if let Some(suppress) = &args.suppress {
        eprintln!("Suppressing reports from: {}", suppress.display());
        suppress_from_json(suppress)?;
    }

    if args.show_vanilla {
        eprintln!(
            "Showing warnings for base game files too. There will be many false positives in those."
        );
    }

    if args.show_mods {
        eprintln!("Showing warnings for other loaded mods too.");
    }

    if args.unused {
        eprintln!(
            "Showing warnings for unused localization, files, and script. There will be many false positives."
        );
    }

    if args.no_color {
        // Disable colors both here and after reading the config, because reading the modfile and config may emit errors.
        disable_ansi_colors();
    }

    if args.serve {
        return serve(&args);
    }
    if args.serve_syntax {
        return serve_syntax(&args);
    }

    let mut everything = load(&args)?;

    // Print a blank line between the preamble and the first report:
    eprintln!();

    everything.load_output_settings(true);
    everything.load_config_filtering_rules();

    // Buffer the output: the report writers do many small writes, and `Stdout` is line buffered.
    // Flush after each `emit_reports` so the output stays ordered with respect to stderr.
    let mut output = BufWriter::new(stdout());

    if !args.json && emit_reports(&mut output, false, args.consolidate, false) {
        output.flush()?;
        bail!("Invalid config");
    }
    output.flush()?;

    // We must apply the --no-color flag AFTER loading and applying the config,
    // because we want it to override the config.
    if args.no_color {
        disable_ansi_colors();
    }
    load_files(&args, &mut everything);
    validate(&args, &mut everything);

    let any_printed = emit_reports(&mut output, args.json, args.consolidate, true);
    output.flush()?;

    if !args.json && !any_printed {
        eprintln!("No problems found.");
    }

    // Properly dropping `everything` takes a noticeable amount of time, and we're exiting anyway.
    forget(everything);
    Ok(())
}

/// Read the config and find all the files.
fn load(args: &Cli) -> Result<Everything> {
    let replace_paths = if let Some(modpath) = &args.modpath {
        let metadata = ModMetadata::read(modpath)?;
        eprintln!("Using mod directory: {}", metadata.modpath().display());
        metadata.replace_paths()
    } else {
        eprintln!("Checking the base game without a mod.");
        Vec::new()
    };

    Everything::new(
        args.config.as_deref(),
        args.game.as_deref(),
        args.workshop.as_deref(),
        args.modpath.as_deref(),
        replace_paths,
    )
}

/// Load the files.
fn load_files(args: &Cli, everything: &mut Everything) {
    // The command line options override the config, so apply them after the config was loaded.
    if args.show_vanilla {
        set_show_vanilla(true);
    }
    if args.show_mods {
        set_show_loaded_mods(true);
    }

    everything.load_all();
}

/// Validate the files after they were loaded.
fn validate(args: &Cli, everything: &mut Everything) {
    everything.validate_all();
    everything.check_rivers();

    if args.unused {
        everything.check_unused();
    }
}

/// A request to check the mod.
#[derive(Deserialize)]
struct Request {
    /// The contents of files with unsaved changes, by full path.
    unsaved: BTreeMap<PathBuf, String>,
    /// The full path of a file to check before the others.
    first: Option<PathBuf>,
}

/// A request to check the syntax of one file.
#[derive(Deserialize)]
struct SyntaxRequest {
    /// The full path of a file in the mod.
    path: PathBuf,
    contents: String,
}

/// Check the syntax of one file for every request, until stdin is closed.
///
/// Each request is a JSON object on one line. The response to it is the JSON array of reports, also
/// on one line.
fn serve_syntax(args: &Cli) -> Result<()> {
    let modpath = args.modpath.as_deref().context("no mod to check")?;
    for line in stdin().lines() {
        let request: SyntaxRequest = serde_json::from_str(&line?).context("invalid request")?;
        check_syntax(args.config.as_deref(), modpath, &request.path, request.contents)?;
        let mut response = Vec::new();
        emit_reports(&mut response, true, false, false);
        write_line(response)?;
    }
    Ok(())
}

/// Write a JSON response as a single line.
fn write_line(mut response: Vec<u8>) -> Result<()> {
    // Newlines inside strings are escaped, so these are only there for formatting.
    response.retain(|&c| c != b'\n');
    response.push(b'\n');
    let mut output = stdout().lock();
    output.write_all(&response)?;
    output.flush()?;
    Ok(())
}

/// Check the mod once for every request, until stdin is closed.
///
/// Each request is a JSON object on one line. The response to it is a JSON object, also on one line.
/// Its `reports` field has the array of reports, and `scopes` has the scope types of the script blocks
/// for each file. A request cancels the check that is in progress, which then has `null` as its
/// response. If a check fails then the process exits with an error.
///
/// If the request has a `first` file, then there can be another response before that one. Its `preview`
/// field has the reports from checking only that file.
fn serve(args: &Cli) -> Result<()> {
    set_keep_parsed_files(true);
    let mut variable_types: Option<VariableTypes> = None;
    for request in read_requests() {
        start_check();
        reset_for_reload();
        let request = request?;
        set_unsaved_files(request.unsaved);
        let mut everything = load(args)?;
        everything.load_config_filtering_rules();
        // Without the types from an earlier check, a preview would have wrong reports.
        let first = request.first.filter(|_| variable_types.is_some());
        everything.set_variable_types(variable_types.clone().unwrap_or_default());
        everything.enable_scope_hints();
        load_files(args, &mut everything);
        if let Some(reports) = first.and_then(|path| everything.preview_file(&path))
            && !is_canceled()
        {
            let mut response = br#"{"preview":"#.to_vec();
            response.extend(reports);
            response.push(b'}');
            write_line(response)?;
        }
        validate(args, &mut everything);

        let mut response = Vec::new();
        if is_canceled() {
            response.extend_from_slice(b"null");
        } else {
            variable_types = Some(everything.take_variable_types());
            response.extend_from_slice(br#"{"reports":"#);
            emit_reports(&mut response, true, false, false);
            response.extend_from_slice(br#","scopes":"#);
            serde_json::to_writer(&mut response, &everything.scope_hints())?;
            response.push(b'}');
        }
        write_line(response)?;
        // This takes long enough to delay the next check.
        spawn(move || drop(everything));
    }
    Ok(())
}

/// Read the requests in the background, so that each one can cancel the check before it.
fn read_requests() -> Receiver<Result<Request>> {
    let (sender, receiver) = channel();
    spawn(move || {
        for line in stdin().lines() {
            let request = line
                .map_err(Into::into)
                .and_then(|line| serde_json::from_str(&line).context("invalid request"));
            announce_check();
            if sender.send(request).is_err() {
                break;
            }
        }
    });
    receiver
}
