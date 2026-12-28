//! Checking the syntax of a single file, without loading the rest of the mod.

use std::path::Path;

use anyhow::Result;

use crate::block::Block;
use crate::config_load::load_filter;
use crate::data::{
    assets::Assets, coa::Coas, data_binding::DataBindings, defines::Defines, events::Events,
    gui::Gui, localization::Localization, music::Musics, on_actions::OnActions,
    script_values::ScriptValues, scripted_effects::Effects, scripted_lists::ScriptedLists,
    scripted_modifiers::ScriptedModifiers, scripted_triggers::Triggers,
};
use crate::everything::Everything;
use crate::fileset::{FileEntry, FileHandler, FileKind};
use crate::item::ItemLoader;
use crate::parse::ParserMemory;
use crate::pdxfile::PdxFile;
use crate::report::reset_for_reload;
use crate::unsaved::set_unsaved_files;
use crate::vic3::data::history::History;

/// Parse one file of the mod in `mod_root` as if it has these contents. The reports are the same ones
/// that parsing it gives when the whole mod is loaded. Files that tiger doesn't parse are skipped.
///
/// This forgets everything that was loaded before, like [`reset_for_reload`].
pub fn check_syntax(
    config_filepath: Option<&Path>,
    mod_root: &Path,
    fullpath: &Path,
    contents: String,
) -> Result<()> {
    reset_for_reload();
    set_unsaved_files([(fullpath.to_path_buf(), contents)]);
    let config = Everything::load_config(config_filepath, Some(mod_root))?;
    load_filter(&config);

    let Ok(path) = fullpath.strip_prefix(mod_root) else { return Ok(()) };
    if path.file_name().is_none() {
        return Ok(());
    }
    let mut entry = FileEntry::new(path.to_path_buf(), FileKind::Mod, fullpath.to_path_buf());
    entry.store_in_pathtable();

    let parser = ParserMemory::default();
    for loader in inventory::iter::<ItemLoader>.into_iter().filter(|loader| loader.reads(&entry)) {
        PdxFile::read_encoded(&entry, loader.encoding(), &parser);
    }
    parse_with::<_, Assets>(&entry, &config, &parser);
    parse_with::<_, Coas>(&entry, &config, &parser);
    parse_with::<_, DataBindings>(&entry, &config, &parser);
    parse_with::<_, Defines>(&entry, &config, &parser);
    parse_with::<_, Effects>(&entry, &config, &parser);
    parse_with::<_, Events>(&entry, &config, &parser);
    parse_with::<_, Gui>(&entry, &config, &parser);
    parse_with::<_, History>(&entry, &config, &parser);
    parse_with::<_, Localization>(&entry, &config, &parser);
    parse_with::<_, Musics>(&entry, &config, &parser);
    parse_with::<_, OnActions>(&entry, &config, &parser);
    parse_with::<_, ScriptValues>(&entry, &config, &parser);
    parse_with::<_, ScriptedLists>(&entry, &config, &parser);
    parse_with::<_, ScriptedModifiers>(&entry, &config, &parser);
    parse_with::<_, Triggers>(&entry, &config, &parser);
    Ok(())
}

fn parse_with<T: Send, H: FileHandler<T> + Default>(
    entry: &FileEntry,
    config: &Block,
    parser: &ParserMemory,
) {
    let mut handler = H::default();
    if entry.path().starts_with(handler.subpath()) {
        handler.config(config);
        handler.load_file(entry, parser);
    }
}
