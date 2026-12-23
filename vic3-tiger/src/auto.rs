use std::fs::{DirEntry, File, read_dir};
use std::io::{BufWriter, Write};
use std::mem::forget;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use console::Term;
use tiger_lib::ModMetadata;
use tiger_lib::{Everything, emit_reports};

use crate::gamedir::{
    find_game_directory_steam, find_paradox_directory, find_workshop_directory_steam,
};
use crate::{APP_ID, GAME_NAME, GAME_NAME_SHORT, GAME_VERSION, PARADOX_DIR, SIGNATURE_FILE};

/// Run the automatic version of the tiger application.
///
/// It can search the paradox mod folder, detect mods and list them for user selection. However,
/// it has **no** command line arguments and hence less customizable compared to the main application.
pub fn run() -> Result<()> {
    // Colors are off by default, but enable ANSI support in case the config file turns colors on again.
    #[cfg(windows)]
    let _ = ansiterm::enable_ansi_support().map_err(|_| {
        eprintln!("Failed to enable ANSI support for Windows10 users. Continuing anyway.")
    });

    eprintln!("This validator was made for {GAME_NAME} version {GAME_VERSION}.");
    eprintln!("If you are using a newer version of {GAME_NAME}, it may be inaccurate.");

    let game = find_game_directory_steam(APP_ID).context("Cannot find the game directory.")?;
    let workshop = find_workshop_directory_steam(APP_ID).ok();
    eprintln!("Using {GAME_NAME_SHORT} directory: {}", game.display());
    let sig = game.clone().join(SIGNATURE_FILE);
    if !sig.is_file() {
        eprintln!("That does not look like a {GAME_NAME_SHORT} directory.");
        bail!("Cannot find the game directory.");
    }

    let pdx = get_paradox_directory(&PathBuf::from(PARADOX_DIR))?;
    let pdxmod = pdx.join("mod");
    let pdxlogs = pdx.join("logs");

    let mut entries: Vec<_> =
        read_dir(pdxmod)?.filter_map(Result::ok).filter(is_local_mod_entry).collect();
    entries.sort_by_key(DirEntry::file_name);

    if entries.len() == 1 {
        validate_mod(&game, workshop.as_deref(), &entries[0].path(), &pdxlogs)?;
    } else if entries.is_empty() {
        bail!("Did not find any mods to validate.");
    } else {
        eprintln!("Found several possible mods to validate:");
        for (i, entry) in entries.iter().enumerate().take(35) {
            #[allow(clippy::cast_possible_truncation)] // known to be <= 35
            let ordinal = (i + 1) as u32;
            if ordinal <= 9 {
                eprintln!("{}. {}", ordinal, entry.file_name().to_str().unwrap_or(""));
            } else {
                let modkey = char::from_u32(ordinal - 10 + 'A' as u32).unwrap_or('?');
                eprintln!("{modkey}. {}", entry.file_name().to_str().unwrap_or(""));
            }
        }
        let term = Term::stdout();
        // This takes me back to the 80s...
        loop {
            eprint!("\nChoose one by typing its key: ");
            let ch = term.read_char();
            if let Ok(ch) = ch {
                let modnr = if ('1'..='9').contains(&ch) {
                    ch as usize - '1' as usize
                } else if ch.is_ascii_lowercase() {
                    9 + ch as usize - 'a' as usize
                } else if ch.is_ascii_uppercase() {
                    9 + ch as usize - 'A' as usize
                } else {
                    continue;
                };
                if modnr < entries.len() {
                    eprintln!();
                    validate_mod(&game, workshop.as_deref(), &entries[modnr].path(), &pdxlogs)?;
                    return Ok(());
                }
            } else {
                bail!("Cannot read user input. Giving up.");
            }
        }
    }

    Ok(())
}

fn validate_mod(game: &Path, workshop: Option<&Path>, modpath: &Path, logdir: &Path) -> Result<()> {
    let mut everything;

    eprintln!("Using mod directory: {}", modpath.display());
    let output_filename =
        format!("{GAME_NAME_SHORT}-tiger-{}.log", modpath.file_name().unwrap().to_string_lossy());
    let output_file = &logdir.join(output_filename);
    let mut output = BufWriter::new(File::create(output_file)?);
    eprintln!("Writing error reports to {} ...", output_file.display());
    eprintln!("This will take a few seconds.");

    {
        let metadata = ModMetadata::read(modpath)?;
        everything =
            Everything::new(None, Some(game), workshop, Some(modpath), metadata.replace_paths())?;
    }

    // Unfortunately have to disable the colors by default because
    // on Windows there's no easy way to view a file that contains those escape sequences.
    // There are workarounds but those defeat the purpose of -auto.
    // The colors can be enabled again in the config file.
    everything.load_output_settings(false);
    everything.load_config_filtering_rules();
    if emit_reports(&mut output, false, false, false) {
        output.flush()?;
        bail!("Invalid config");
    }

    everything.load_all();
    everything.validate_all();
    everything.check_rivers();
    emit_reports(&mut output, false, false, true);
    output.flush()?;

    // Properly dropping `everything` takes a noticeable amount of time, and we're exiting anyway.
    forget(everything);

    Ok(())
}

fn is_local_mod_entry(entry: &DirEntry) -> bool {
    entry.path().join(".metadata/metadata.json").is_file()
}

fn get_paradox_directory(paradox_dir: &Path) -> Result<PathBuf> {
    if let Some(pdx) = find_paradox_directory(paradox_dir) {
        Ok(pdx)
    } else {
        bail!("Cannot find the Paradox directory.");
    }
}
