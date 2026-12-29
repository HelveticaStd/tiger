use std::collections::BTreeMap;
use std::io::{BufWriter, Write, stdin, stdout};
use std::mem::{forget, replace};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, RwLock};
use std::thread::{JoinHandle, spawn};

use anyhow::{Context, Result, bail};
use clap::{Parser, error::ErrorKind};
use serde::{Deserialize, Serialize};
use tiger_lib::ModMetadata;
use tiger_lib::{
    CompletionContext, Completions, Definition, Everything, Highlight, Index, LastCheck, Script,
    SymbolInfo, VariableTypes, allow_canceling, announce_check, check_syntax, disable_ansi_colors,
    emit_reports, get_version_from_launcher, is_canceled, postpone_canceling, reset_for_reload,
    set_keep_parsed_files, set_show_loaded_mods, set_show_vanilla, set_unsaved_files, start_check,
    suppress_from_json, validate_config_file,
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
    /// With --serve, use about a third less memory. This makes previews slower.
    #[clap(long)]
    low_memory: bool,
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

/// A question about the mod, as it was in the latest complete check.
#[derive(Deserialize)]
struct Query {
    /// Used in the answer.
    id: u64,
    #[serde(flatten)]
    question: Question,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Question {
    /// Find the definitions of what is at this place.
    Definition(Place),
    /// Describe what is at this place.
    Hover(Place),
    /// Find names that can be typed here.
    Completion(CompletionContext),
    /// Describe the words of a script.
    Highlight(Script),
}

#[derive(Deserialize)]
struct Place {
    /// The full path of the file.
    path: PathBuf,
    /// Both start at 1, and the column counts characters.
    line: u32,
    column: u32,
    /// The word at this place. It's used if tiger doesn't know what the place refers to.
    word: String,
    /// If the word is in a datafunction expression, this is the text from the `[` to the end of the
    /// word.
    expression: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Message {
    Query(Query),
    Check(Request),
}

#[derive(Serialize)]
struct Answer<'a> {
    id: u64,
    #[serde(flatten)]
    result: Found<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Found<'a> {
    Definitions(Vec<Definition<'a>>),
    Symbols(Vec<SymbolInfo<'a>>),
    Completions(Completions<'a>),
    Highlights(Vec<Highlight>),
}

/// The index from the latest complete check.
type SharedIndex = Arc<RwLock<Index>>;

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

fn write_preview(reports: &[u8]) -> Result<()> {
    let mut response = br#"{"preview":"#.to_vec();
    response.extend(reports);
    response.push(b'}');
    write_line(response)
}

/// Check the mod once for every request, until stdin is closed.
///
/// Each request is a JSON object on one line. The response to it is a JSON object, also on one line.
/// Its `reports` field has the array of reports, and `scopes` has the scope types of the script blocks
/// for each file. A request cancels the check that is in progress, which then has `null` as its
/// response. If a check fails then the process exits with an error.
///
/// If the request has a `first` file, then there can be another response before that one. Its `preview`
/// field has the reports from checking only that file. The check is not canceled before that. It's
/// based on the previous complete check if possible, because that is much faster.
///
/// Some time after each complete check there is an extra response with an `indexed` field. From then
/// on, a [`Query`] is answered with the results of that check. Queries are answered right away, also
/// during a check. Those responses have the `id` of the query.
///
/// The protocol is described in `serve.md`. Update that file when you change it.
fn serve(args: &Cli) -> Result<()> {
    set_keep_parsed_files(true);
    let mut variable_types: Option<VariableTypes> = None;
    let index = SharedIndex::default();
    let mut indexer: Option<JoinHandle<()>> = None;
    let mut last_check: Option<LastCheck> = None;
    for request in read_requests(Arc::clone(&index)) {
        start_check();
        let request = request?;
        if is_canceled() {
            write_line(b"null".to_vec())?;
            continue;
        }
        // Without the types from an earlier check, a preview would have wrong reports.
        let mut first = request.first.filter(|_| variable_types.is_some());
        if first.is_some() {
            // Otherwise there would be no previews while the user keeps typing.
            postpone_canceling();
        }
        set_unsaved_files(request.unsaved.clone());
        if let Some(mut last) = last_check.take() {
            if let Some(path) = &first
                && let Some(reports) = last.preview(&request.unsaved, path)
            {
                write_preview(&reports)?;
                first = None;
                last_check = Some(last);
                allow_canceling();
                if is_canceled() {
                    write_line(b"null".to_vec())?;
                    continue;
                }
            } else {
                // It's outdated. Dropping it can take a while.
                spawn(move || drop(last));
            }
        }
        reset_for_reload();
        let mut everything = load(args)?;
        everything.load_config_filtering_rules();
        let first = first.filter(|path| everything.has_file(path));
        if first.is_none() {
            allow_canceling();
        }
        everything.set_variable_types(variable_types.clone().unwrap_or_default());
        everything.enable_scope_hints();
        everything.enable_references();
        load_files(args, &mut everything);
        if let Some(reports) = first.and_then(|path| everything.preview_file(&path))
            && !is_canceled()
        {
            write_preview(&reports)?;
        }
        allow_canceling();
        validate(args, &mut everything);

        let mut response = Vec::new();
        let is_complete = !is_canceled();
        if is_complete {
            variable_types = Some(everything.variable_types());
            response.extend_from_slice(br#"{"reports":"#);
            emit_reports(&mut response, true, false, false);
            response.extend_from_slice(br#","scopes":"#);
            serde_json::to_writer(&mut response, &everything.scope_hints())?;
            response.push(b'}');
        } else {
            response.extend_from_slice(b"null");
        }
        write_line(response)?;
        // Both of these take long enough to delay the next check.
        if is_complete {
            // Keep the indexes in order
            if let Some(previous) = indexer.take() {
                let _ = previous.join();
            }
            let everything = Arc::new(everything);
            if !args.low_memory {
                let last = LastCheck::new(Arc::clone(&everything), request.unsaved);
                let old = last_check.replace(last);
                spawn(move || drop(old));
            }
            let index = Arc::clone(&index);
            indexer = Some(spawn(move || {
                let new = Index::new(&everything);
                // Keep the lock while writing, so that no answer from the new index comes first.
                let mut current = index.write().unwrap();
                let old = replace(&mut *current, new);
                // This only fails if stdout is closed, and then the next response fails too.
                let _ = write_line(br#"{"indexed":true}"#.to_vec());
                drop(current);
                drop(old);
                drop(everything);
            }));
        } else {
            spawn(move || drop(everything));
        }
    }
    Ok(())
}

fn answer(query: &Query, index: &Index) -> Result<()> {
    let result = match &query.question {
        Question::Definition(Place { path, line, column, word, .. }) => {
            Found::Definitions(index.find_definitions(path, *line, *column, word))
        }
        Question::Hover(Place { path, line, column, word, expression }) => {
            let mut found =
                expression.as_ref().map_or_else(Vec::new, |text| index.describe_expression(text));
            if found.is_empty() {
                found = index.describe(path, *line, *column, word);
            }
            Found::Symbols(found)
        }
        Question::Completion(context) => Found::Completions(index.complete(context)),
        Question::Highlight(script) => Found::Highlights(index.highlight(script)),
    };
    write_line(serde_json::to_vec(&Answer { id: query.id, result })?)
}

/// Read the requests in the background, so that each one can cancel the check before it.
/// Queries are answered here.
fn read_requests(index: SharedIndex) -> Receiver<Result<Request>> {
    let (sender, receiver) = channel();
    spawn(move || {
        for line in stdin().lines() {
            let message = line
                .map_err(Into::into)
                .and_then(|line| serde_json::from_str(&line).context("invalid request"));
            let request = match message {
                Ok(Message::Query(query)) => match answer(&query, &index.read().unwrap()) {
                    Ok(()) => continue,
                    Err(error) => Err(error),
                },
                Ok(Message::Check(request)) => Ok(request),
                Err(error) => Err(error),
            };
            announce_check();
            if sender.send(request).is_err() {
                break;
            }
        }
    });
    receiver
}
