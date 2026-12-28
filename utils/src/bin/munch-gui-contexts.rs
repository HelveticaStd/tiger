//! Infer the types of datamodel items, and the types that the game supplies to each window, from how
//! the vanilla gui files use them.
//!
//! The input is the stderr of vic3-tiger, run on an empty mod with `--show-vanilla` and with
//! `TIGER_DUMP_GUI_CONTEXTS=1` in the environment.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{read_to_string, write};
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;

use utils::datatypes::add_game_wrapper;

#[derive(Debug, Parser)]
struct Cli {
    /// File with the output from vic3-tiger (input)
    #[arg(long)]
    dump: PathBuf,

    /// Directory with the Rust include files (output)
    #[arg(long)]
    out: PathBuf,
}

type Types = BTreeSet<String>;

/// Datamodels for which the vanilla gui files leave more than one possible type, with the type that
/// their items have when tested in the game.
// LAST UPDATED VIC3 VERSION 1.15.3
const TESTED_ITEM_TYPES: &[(&str, &str)] = &[
    ("Building.GetCappedOwnersLong", "BuildingOwnership"),
    ("Building.GetCappedOwnersShort", "BuildingOwnership"),
    ("Building.GetShipsWithAssignments", "Ship"),
];

/// The localization shown in other windows is evidence of what the game supplies to them, because they
/// are made for specific objects. This one has all the panels, and vanilla has mistakes in it.
const GENERAL_WINDOW: &str = "widget ingame_hud";

/// The types that are used in each window, by the datamodels of the surrounding items.
type Uses<'a> = BTreeMap<(&'a str, Vec<&'a str>), Types>;

/// Find the types that all uses of a datamodel have in common, not counting the types that are also
/// used outside of its items.
fn infer_item_types(uses: &Uses) -> BTreeMap<String, Types> {
    let mut inferred: BTreeMap<String, Types> = BTreeMap::new();
    for ((window, models), types) in uses {
        let Some((model, _)) = models.split_last() else { continue };
        let mut types = types.clone();
        for n in 0..models.len() {
            if let Some(outer) = uses.get(&(*window, models[..n].to_vec())) {
                types.retain(|t| !outer.contains(t));
            }
        }
        if !types.is_empty() {
            inferred
                .entry((*model).to_owned())
                .and_modify(|old| old.retain(|t| types.contains(t)))
                .or_insert(types);
        }
    }
    inferred.retain(|_, types| !types.is_empty());
    inferred
}

/// The types that are not supplied by the datamodels must be supplied by the game code.
fn infer_window_types<'a>(
    uses: &Uses<'a>,
    items: &BTreeMap<String, Types>,
) -> BTreeMap<&'a str, Types> {
    let mut windows: BTreeMap<&str, Types> = BTreeMap::new();
    for ((window, models), types) in uses {
        let supplied: Option<Vec<&Types>> = models.iter().map(|m| items.get(*m)).collect();
        let Some(supplied) = supplied else { continue };
        let missing = types.iter().filter(|t| !supplied.iter().any(|s| s.contains(*t))).cloned();
        windows.entry(window).or_default().extend(missing);
    }
    windows
}

fn format_types(types: &Types) -> String {
    types.iter().map(|t| add_game_wrapper(t)).collect::<Vec<_>>().join(", ")
}

fn main() -> Result<()> {
    let args = Cli::parse();
    let dump = read_to_string(args.dump)?;

    let mut uses = Uses::new();
    let mut loca_uses = Uses::new();
    for line in dump.lines() {
        let fields: Vec<_> = line.split('\t').collect();
        if let ["CONTEXT", place, dtype, window, models] = fields[..] {
            let models = models.split(';').filter(|m| !m.is_empty()).collect();
            let uses = if place == "gui" { &mut uses } else { &mut loca_uses };
            uses.entry((window, models)).or_default().insert(dtype.to_owned());
        }
    }

    let mut items = infer_item_types(&uses);
    for (model, dtype) in TESTED_ITEM_TYPES {
        if let Some(types) = items.get_mut(*model) {
            *types = Types::from([(*dtype).to_owned()]);
        }
    }
    for (key, types) in loca_uses {
        if key.0 != GENERAL_WINDOW {
            uses.entry(key).or_default().extend(types);
        }
    }
    let windows = infer_window_types(&uses, &items);

    let mut lines: Vec<_> = items
        .iter()
        .filter_map(|(model, types)| {
            let (owner, name) = model.split_once('.')?;
            let owner = add_game_wrapper(owner);
            Some(format!("    (\"{name}\", {owner}, &[{}]),\n", format_types(types)))
        })
        .collect();
    lines.sort();
    write(args.out.join("data_item_types.rs"), format!("&[\n{}]\n", lines.concat()))?;

    let lines: Vec<_> = windows
        .iter()
        .map(|(window, types)| format!("    (\"{window}\", &[{}]),\n", format_types(types)))
        .collect();
    write(args.out.join("data_window_contexts.rs"), format!("&[\n{}]\n", lines.concat()))?;
    Ok(())
}
