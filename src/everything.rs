//! Stores everything known about the game and mod being validated.
//!
//! References to [`Everything`] are passed down through nearly all of the validation logic, so
//! that individual functions can access all the defined game items.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use anyhow::Result;
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use rayon::{Scope, scope};
use strum::IntoEnumIterator;
use thiserror::Error;

use crate::block::BV;
use crate::block::Block;
use crate::cancel::is_canceled;
use crate::config_load::{check_for_legacy_ignore, load_filter};
use crate::context::ScopeContext;
use crate::data::data_binding::DataBindings;
use crate::data::{
    assets::Assets,
    defines::Defines,
    gui::Gui,
    localization::{self, Localization},
    on_actions::OnActions,
    scripted_effects::{Effect, Effects},
    scripted_triggers::{Trigger, Triggers},
};
use crate::data::{
    coa::Coas, events::Events, music::Musics, script_values::ScriptValues,
    scripted_lists::ScriptedLists, scripted_modifiers::ScriptedModifiers,
};
use crate::db::{Db, DbKind};
use crate::dds::DdsFiles;
use crate::dead_code::CodeGraph;
use crate::fileset::{FileEntry, FileHandler, FileKind, Fileset};
use crate::helpers::TigerHashSet;
use crate::index::{References, ScriptBlocks, Symbol};
use crate::item::{Item, ItemExt, ItemLoader};
use crate::lowercase::Lowercase;
use crate::parse::ParserMemory;
use crate::parse::contract::{clear_contract_annotations, report_unused_contract_annotations};
use crate::parse::inject::{clear_inject_annotations, report_unused_inject_annotations};
use crate::parse::json::parse_json_file;
use crate::parse::no_ideology::{
    clear_no_ideology_annotations, report_unused_no_ideology_annotations,
};
use crate::pdxfile::{self, PdxFile};
use crate::report::err;
use crate::report::warn;
use crate::report::{
    ErrorKey, OutputStyle, Severity, emit_reports, forget_files, report, restore_reports,
    set_muted, set_output_style, take_reports,
};
use crate::rivers::Rivers;
use crate::scope_hints::{ScopeHint, ScopeHints};
use crate::scopes::Scopes;
use crate::selection::Selection;
use crate::shaders::Shaders;
use crate::shared::Shared;
use crate::token::{Loc, Token};
use crate::variables::{VarKind, VariableTypes, Variables};
use crate::vic3::data::{
    buy_packages::BuyPackage, history::History, provinces::Vic3Provinces,
    strategic_regions::StrategicRegion, terrain::TerrainMask,
};
use crate::vic3::tables::misc::*;

/// The limit on how often the script is validated in order to infer the scope types of variables.
/// It only matters if the inferred types keep changing.
const MAX_INFERENCE_PASSES: usize = 8;

/// Register the names of the script variables in all script of an [`Everything`]. It's a macro, so that
/// other fields can be loaded at the same time.
macro_rules! scan_variables {
    ($data:expr) => {{
        let mut blocks = Vec::new();
        $data.triggers.add_script_blocks(&mut blocks);
        $data.effects.add_script_blocks(&mut blocks);
        $data.on_actions.add_script_blocks(&mut blocks);
        $data.events.add_script_blocks(&mut blocks);
        $data.history.add_script_blocks(&mut blocks);
        $data.coas.add_script_blocks(&mut blocks);
        $data.scripted_lists.add_script_blocks(&mut blocks);
        $data.scripted_modifiers.add_script_blocks(&mut blocks);
        $data.script_values.add_script_blocks(&mut blocks);
        $data.music.add_script_blocks(&mut blocks);
        $data.database.add_script_blocks(&mut blocks);
        $data.variables.scan(&blocks, &$data.effects.macro_effects(), &$data.parser.pdxfile);
    }};
}

#[derive(Debug, Error)]
#[allow(clippy::enum_variant_names)]
pub enum FilesError {
    #[error("Could not read game files at {path}")]
    VanillaUnreadable { path: PathBuf, source: std::io::Error },
    #[error("Could not read mod files at {path}")]
    ModUnreadable { path: PathBuf, source: std::io::Error },
    #[error("Could not read config file at {path}")]
    ConfigUnreadable { path: PathBuf },
}

/// A record of everything known about the game and mod being validated.
///
/// References to [`Everything`] are passed down through nearly all of the validation logic, so
/// that individual functions can access all the defined game items.
///
/// The validator has two main phases: parsing and validation.
/// * During parsing, the script files are read, parsed, and loaded into the various databases.
///   `Everything` is mutable during this period.
/// * During validation, `Everything` is immutable and cross-checking between item types can be done safely.
#[derive(Debug)]
pub struct Everything {
    /// Config from file
    config: Block,

    /// The global parser state, carrying information between files.
    /// Currently only used by the pdxfile parser, to handle the `reader_export` directory,
    /// which is specially processed before all other files.
    pub parser: ParserMemory,

    /// A cache of define values (from common/defines) that are missing and that have already been
    /// warned about as missing. This is to avoid duplicate warnings.
    warned_defines: RwLock<TigerHashSet<String>>,

    /// Tracks all the files (vanilla and mods) that are relevant to the current validation.
    pub(crate) fileset: Shared<Fileset>,

    /// Tracks specifically the .dds files, and their formats and sizes.
    pub(crate) dds: Shared<DdsFiles>,

    /// Tracks the effects defined in the .shader files.
    pub(crate) shaders: Shared<Shaders>,

    /// A general database of item types. Most items go here. The ones that need special handling
    /// go in the separate databases listed below.
    pub(crate) database: Shared<Db>,

    pub(crate) localization: Shared<Localization>,

    pub(crate) scripted_lists: Shared<ScriptedLists>,

    pub(crate) defines: Shared<Defines>,

    pub(crate) events: Shared<Events>,

    pub(crate) scripted_modifiers: Shared<ScriptedModifiers>,
    pub(crate) on_actions: Shared<OnActions>,

    pub(crate) provinces: Shared<Vic3Provinces>,

    pub(crate) script_values: Shared<ScriptValues>,

    pub(crate) triggers: Shared<Triggers>,
    pub(crate) effects: Shared<Effects>,

    pub(crate) gui: Shared<Gui>,
    pub(crate) data_bindings: Shared<DataBindings>,

    pub(crate) assets: Shared<Assets>,
    pub(crate) music: Shared<Musics>,

    pub(crate) coas: Shared<Coas>,

    pub(crate) history: Shared<History>,

    pub(crate) variables: Variables,

    pub(crate) scope_hints: ScopeHints,

    pub(crate) references: References,

    pub(crate) script_blocks: ScriptBlocks,
}

impl Everything {
    /// Create a new `Everything` instance, ready for validating a mod.
    ///
    /// `vanilla_dir` is the path to the base game files. If it's `None`, then no vanilla files
    /// will be loaded. This will seriously affect validation, but it's ok if you just want to load
    /// and examine the mod files.
    ///
    /// `mod_root` is the path to the mod files. The config file will also be looked for there.
    /// If it's `None`, then only the base game is loaded, plus any mods from the config file.
    ///
    /// `replace_paths` is from the similarly named field in the `.mod` file.
    pub fn new(
        config_filepath: Option<&Path>,
        vanilla_dir: Option<&Path>,
        workshop_dir: Option<&Path>,
        mod_root: Option<&Path>,
        replace_paths: Vec<PathBuf>,
    ) -> Result<Self> {
        let mut fileset = Fileset::new(vanilla_dir, mod_root.map(Path::to_path_buf), replace_paths);

        let config = Self::load_config(config_filepath, mod_root)?;
        fileset.config(config.clone(), workshop_dir)?;

        fileset.scan_all()?;
        fileset.finalize();

        let mut variables = Variables::new();

        if let Some(block) = config.get_field_block("scope_override") {
            for (key, token) in block.iter_assignments() {
                let mut scopes = Scopes::empty();
                if token.lowercase_is("all") {
                    scopes = Scopes::all();
                } else {
                    for part in token.split('|') {
                        if let Some(scope) = Scopes::from_snake_case(part.as_str()) {
                            scopes |= scope;
                        } else {
                            let msg = format!("unknown scope type `{part}`");
                            warn(ErrorKey::Config).msg(msg).loc(part).push();
                        }
                    }
                }
                for (prefix, kind) in [
                    ("var:", VarKind::Variable),
                    ("var_list:", VarKind::List),
                    ("global_var:", VarKind::GlobalVariable),
                    ("global_list:", VarKind::GlobalList),
                ] {
                    if let Some(name) = key.strip_prefix(prefix) {
                        variables.config_override(kind, name.text().clone(), scopes);
                    }
                }
            }
        }

        Ok(Everything {
            parser: ParserMemory::default(),
            fileset: Shared::new(fileset),
            dds: Shared::default(),
            shaders: Shared::default(),
            config,
            warned_defines: RwLock::new(TigerHashSet::default()),
            database: Shared::default(),
            localization: Shared::default(),
            scripted_lists: Shared::default(),
            defines: Shared::default(),
            events: Shared::default(),
            scripted_modifiers: Shared::default(),
            on_actions: Shared::default(),
            provinces: Shared::default(),
            script_values: Shared::default(),
            triggers: Shared::default(),
            effects: Shared::default(),
            gui: Shared::default(),
            data_bindings: Shared::default(),
            assets: Shared::default(),
            music: Shared::default(),
            coas: Shared::default(),
            history: Shared::default(),
            variables,
            scope_hints: ScopeHints::default(),
            references: References::default(),
            script_blocks: ScriptBlocks::default(),
        })
    }

    /// Read the given config file, or else the one in the mod. Return an empty config if there is none.
    pub(crate) fn load_config(
        config_filepath: Option<&Path>,
        mod_root: Option<&Path>,
    ) -> Result<Block> {
        let config_file_name = "vic3-tiger.conf";
        let config_file = config_filepath
            .map(Path::to_path_buf)
            .or_else(|| mod_root.map(|root| root.join(config_file_name)));

        Ok(match config_file {
            Some(path) if path.is_file() => Self::read_config(config_file_name, &path)
                .ok_or(FilesError::ConfigUnreadable { path })?,
            path => {
                let path = path.unwrap_or_else(|| PathBuf::from(config_file_name));
                Block::new(Loc::for_file(&path, FileKind::Mod, &path))
            }
        })
    }

    fn read_config(name: &str, path: &Path) -> Option<Block> {
        let entry = FileEntry::new(PathBuf::from(name), FileKind::Mod, path.to_owned());
        PdxFile::read_optional_bom(&entry, &ParserMemory::default())
    }

    pub fn load_config_filtering_rules(&self) {
        check_for_legacy_ignore(&self.config);
        load_filter(&self.config);
    }

    /// Load the `OutputStyle` settings from the config.
    /// Note that the settings from the config can still be overridden
    /// by supplying the --no-color flag.
    fn load_output_styles(&self, default_color: bool) -> OutputStyle {
        // Treat a missing output_style block and an empty output_style block exactly the same.
        let block = match self.config.get_field_block("output_style") {
            Some(block) => Cow::Borrowed(block),
            None => Cow::Owned(Block::new(self.config.loc)),
        };
        if !block.get_field_bool("enable").unwrap_or(default_color) {
            return OutputStyle::no_color();
        }
        let mut style = OutputStyle::default();
        for severity in Severity::iter() {
            if let Some(error_block) =
                block.get_field_block(format!("{severity}").to_ascii_lowercase().as_str())
                && let Some(color) = error_block.get_field_value("color")
            {
                style.set(severity, color.as_str());
            }
        }
        style
    }

    pub fn load_output_settings(&self, default_colors: bool) {
        set_output_style(self.load_output_styles(default_colors));
    }

    fn load_json<F>(fileset: &Fileset, db: &mut Db, itype: Item, add_json: F)
    where
        F: Fn(&mut Db, Block) + Sync + Send,
    {
        for block in fileset.filter_map_under(&PathBuf::from(itype.path()), |entry| {
            if entry.filename().to_string_lossy().ends_with(".json") {
                parse_json_file(entry)
            } else {
                None
            }
        }) {
            add_json(db, block);
        }
    }

    /// Read and parse the files for one [`ItemLoader`], and split them into the items to add.
    /// The items are returned in the order they should be added to the database.
    fn read_pdx_items(
        fileset: &Fileset,
        parser: &ParserMemory,
        loader: &ItemLoader,
    ) -> Vec<(Token, Block)> {
        let path = PathBuf::from(loader.itype().path());
        let mut items = Vec::new();
        for mut block in fileset.filter_map_under(&path, |entry| {
            if loader.reads(entry) {
                PdxFile::read_encoded(entry, loader.encoding(), parser)
            } else {
                None
            }
        }) {
            if loader.whole_file() {
                let fname = block.loc.filename();
                // unwrap is safe here because of the ends_with check above.
                let key = fname.strip_suffix(loader.extension()).unwrap();
                let key = Token::new(key, block.loc);
                items.push((key, block));
            } else {
                items.extend(block.drain_definitions_warn());
            }
        }
        items
    }

    /// Load the items that have an [`ItemLoader`].
    fn load_all_normal_pdx_files(&self) -> Db {
        // Most loaders only have a few files, so parse the files for all of them in parallel
        // instead of one loader at a time. The items are then added to the database in the
        // same order as before: loader by loader, file by file.
        let loaders: Vec<&ItemLoader> = inventory::iter::<ItemLoader>.into_iter().collect();
        let fileset = &self.fileset;
        let parser = &self.parser;
        let loaded: Vec<Vec<(Token, Block)>> = loaders
            .par_iter()
            .map(|loader| Self::read_pdx_items(fileset, parser, loader))
            .collect();
        let mut database = Db::default();
        for (loader, items) in loaders.into_iter().zip(loaded) {
            for (key, block) in items {
                (loader.adder())(&mut database, key, block);
            }
        }
        database.apply_prefixed();
        database
    }

    /// Return a copy where the file at `fullpath` and the items it can affect are loaded again. The
    /// rest of the data is shared, and the results of earlier validation are forgotten in both.
    /// Returns `None` if the file is not one that this is possible for.
    ///
    /// Other changed files are only noticed if they have the same kind of items.
    pub(crate) fn with_changed_file(&self, fullpath: &Path) -> Option<Self> {
        let entry = self.fileset.find_entry(fullpath)?;
        let path = entry.path();
        // These take too long to load
        let slow = [self.assets.subpath(), self.gui.subpath(), self.localization.subpath()];
        if !self.fileset.has_valid_indexes() || slow.iter().any(|dir| path.starts_with(dir)) {
            return None;
        }

        take_reports();
        clear_inject_annotations();
        clear_no_ideology_annotations();
        clear_contract_annotations();
        let mut new = Self {
            config: self.config.clone(),
            parser: self.parser.clone(),
            warned_defines: RwLock::default(),
            fileset: self.fileset.clone(),
            dds: self.dds.clone(),
            shaders: self.shaders.clone(),
            database: self.database.clone(),
            localization: self.localization.clone(),
            scripted_lists: self.scripted_lists.clone(),
            defines: self.defines.clone(),
            events: self.events.clone(),
            scripted_modifiers: self.scripted_modifiers.clone(),
            on_actions: self.on_actions.clone(),
            provinces: self.provinces.clone(),
            script_values: self.script_values.clone(),
            triggers: self.triggers.clone(),
            effects: self.effects.clone(),
            gui: self.gui.clone(),
            data_bindings: self.data_bindings.clone(),
            assets: self.assets.clone(),
            music: self.music.clone(),
            coas: self.coas.clone(),
            history: self.history.clone(),
            variables: self.variables.without_names(),
            scope_hints: ScopeHints::default(),
            references: References::default(),
            script_blocks: ScriptBlocks::default(),
        };
        let is_reloaded = [
            self.reload_if_in(path, &mut new.scripted_lists),
            self.reload_if_in(path, &mut new.defines),
            self.reload_if_in(path, &mut new.events),
            self.reload_if_in(path, &mut new.scripted_modifiers),
            self.reload_if_in(path, &mut new.on_actions),
            self.reload_if_in(path, &mut new.script_values),
            self.reload_if_in(path, &mut new.triggers),
            self.reload_if_in(path, &mut new.effects),
            self.reload_if_in(path, &mut new.data_bindings),
            self.reload_if_in(path, &mut new.music),
            self.reload_if_in(path, &mut new.coas),
            self.reload_if_in(path, &mut new.history),
            self.reload_database_if_in(entry, &mut new.database),
        ];
        if !is_reloaded.contains(&true) {
            return None;
        }
        new.clear_caches();
        scan_variables!(new);
        report_unused_inject_annotations();
        report_unused_no_ideology_annotations();
        report_unused_contract_annotations();
        (!is_canceled()).then_some(new)
    }

    /// Load all files for `handler` again if `path` is one of them. Return whether it was.
    fn reload_if_in<T: Send, H: FileHandler<T> + Default>(
        &self,
        path: &Path,
        handler: &mut Shared<H>,
    ) -> bool {
        let subpath = handler.subpath();
        if !path.starts_with(&subpath) {
            return false;
        }
        forget_files(self.fileset.get_files_under(&subpath));
        let mut new = H::default();
        self.fileset.handle(&mut new, &self.parser);
        *handler = Shared::new(new);
        true
    }

    /// Like [`Self::reload_if_in`], for the items that are in `database`.
    fn reload_database_if_in(&self, entry: &FileEntry, database: &mut Shared<Db>) -> bool {
        let loaders: Vec<_> = inventory::iter::<ItemLoader>
            .into_iter()
            .map(|loader| (loader, PathBuf::from(loader.itype().path())))
            .collect();
        if !loaders.iter().any(|(l, dir)| entry.path().starts_with(dir) && l.reads(entry)) {
            return false;
        }
        for (loader, dir) in &loaders {
            let files = self.fileset.get_files_under(dir);
            forget_files(files.iter().filter(|entry| loader.reads(entry)));
        }
        let mut new = self.load_all_normal_pdx_files();
        Self::load_json(&self.fileset, &mut new, Item::TerrainMask, TerrainMask::add_json);
        new.add_subitems();
        *database = Shared::new(new);
        true
    }

    pub fn load_all(&mut self) {
        *self.database = self.load_all_normal_pdx_files();

        std::thread::scope(|s| {
            // These take the longest, and the scan for variables below doesn't need them.
            s.spawn(|| self.fileset.handle(&mut *self.localization, &self.parser));
            s.spawn(|| self.fileset.handle(&mut *self.gui, &self.parser));
            s.spawn(|| self.fileset.handle(&mut *self.provinces, &self.parser));

            scope(|s| {
                s.spawn(|_| self.fileset.handle(&mut *self.dds, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.shaders, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.defines, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.triggers, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.effects, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.assets, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.on_actions, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.events, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.history, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.data_bindings, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.coas, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.scripted_lists, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.scripted_modifiers, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.script_values, &self.parser));
                s.spawn(|_| self.fileset.handle(&mut *self.music, &self.parser));
                s.spawn(|_| {
                    Everything::load_json(
                        &self.fileset,
                        &mut self.database,
                        Item::TerrainMask,
                        TerrainMask::add_json,
                    );
                });
            });

            if is_canceled() {
                return;
            }
            self.database.add_subitems();
            scan_variables!(self);
        });
        if is_canceled() {
            return;
        }
        pdxfile::remove_unused_files();
        localization::remove_unused_files();
        report_unused_inject_annotations();
        report_unused_no_ideology_annotations();
        report_unused_contract_annotations();
    }

    /// Validate everything that can contain script that sets variables.
    fn validate_script<'a>(&'a self, s: &Scope<'a>, selection: Selection) {
        s.spawn(move |_| self.triggers.validate(self, selection));
        s.spawn(move |_| self.effects.validate(self, selection));
        s.spawn(move |_| self.on_actions.validate(self, selection));
        s.spawn(move |_| self.events.validate(self, selection));
        s.spawn(move |_| self.history.validate(self, selection));
        s.spawn(move |_| self.coas.validate(self, selection));
        s.spawn(move |_| self.scripted_lists.validate(self, selection));
        s.spawn(move |_| self.scripted_modifiers.validate(self, selection));
        s.spawn(move |_| self.script_values.validate(self, selection));
        s.spawn(move |_| self.music.validate(self, selection));
        s.spawn(move |_| self.database.validate(self, selection));
    }

    fn validate_non_script<'a>(&'a self, s: &Scope<'a>) {
        s.spawn(|_| self.fileset.validate(self));
        s.spawn(|_| self.defines.validate(self, Selection::All));
        s.spawn(|_| self.assets.validate(self, Selection::All));
        s.spawn(|_| self.gui.validate(self, Selection::All));
        s.spawn(|_| self.dds.validate());
        if std::env::var("TIGER_CHECK_MODIFS").is_ok() {
            for line in std::io::stdin().lines().map_while(Result::ok) {
                if !line.starts_with(' ')
                    && let Some(name) = line.strip_suffix(":")
                {
                    eprintln!("checking modif {name}");
                    let loc: Loc =
                        FileEntry::new("stdin".into(), FileKind::Vanilla, "stdin".into()).into();
                    let name_token = Token::new(name, loc);
                    crate::vic3::tables::modifs::lookup_engine_modif(
                        &name_token,
                        &Lowercase::new(name),
                        self,
                        Some(Severity::Error),
                    );
                }
            }
        }
        s.spawn(|_| self.provinces.validate(self));
        s.spawn(|_| self.data_bindings.validate(self, Selection::All));
        s.spawn(|_| StrategicRegion::crosscheck(self));
        s.spawn(|_| BuyPackage::crosscheck(self));
    }

    /// Forget the results of earlier validation, so that everything can be validated again.
    #[allow(clippy::missing_panics_doc)] // only panics on poisoned mutex
    fn clear_caches(&self) {
        self.triggers.clear_caches();
        self.effects.clear_caches();
        self.events.clear_caches();
        self.scripted_lists.clear_caches();
        self.scripted_modifiers.clear_caches();
        self.script_values.clear_caches();
        self.localization.clear_validated();
        self.warned_defines.write().unwrap().clear();
        self.scope_hints.clear();
        self.references.clear();
        self.script_blocks.clear();
    }

    /// Validate everything that can contain script that sets variables, and determine the scope
    /// types of the values of those variables.
    ///
    /// A type can depend on the types of other variables, so repeat this until nothing new is
    /// learned. Only the reports from the last pass are kept, because the earlier ones were based on
    /// incomplete information. The first pass starts with the types from the previous call, if any.
    /// If those are still right then one pass is enough.
    fn validate_script_and_infer(&self) {
        let earlier_reports = take_reports();
        for pass in 1..=MAX_INFERENCE_PASSES {
            self.clear_caches();
            self.variables.start_pass();
            scope(|s| self.validate_script(s, Selection::All));
            if is_canceled() {
                break;
            }
            if !self.variables.finish_pass() || pass == MAX_INFERENCE_PASSES {
                break;
            }
            take_reports();
        }
        restore_reports(earlier_reports);
    }

    /// Collect the scope types of the script blocks in the mod during validation.
    pub fn enable_scope_hints(&mut self) {
        self.scope_hints.enable();
    }

    /// Collect the references to items and the kinds of script blocks in the mod during validation,
    /// for an [`Index`](crate::Index).
    pub fn enable_references(&mut self) {
        self.references.enable();
        self.script_blocks.enable();
    }

    /// Return the scope types that were collected, by the full path of the file.
    pub fn scope_hints(&self) -> BTreeMap<String, Vec<ScopeHint>> {
        self.scope_hints.by_file()
    }

    /// Return the types of the script variables, for use with [`Self::set_variable_types`].
    pub fn variable_types(&self) -> VariableTypes {
        self.variables.types()
    }

    /// Start validation with variable types that were inferred from an earlier version of the mod.
    /// This saves time if most of them are still right.
    pub fn set_variable_types(&self, types: VariableTypes) {
        self.variables.set_types(types);
    }

    /// Is the file at `fullpath` one of the files of the game and mods?
    pub fn has_file(&self, fullpath: &Path) -> bool {
        self.fileset.find_index(fullpath).is_some()
    }

    /// Validate only the items in the file at `fullpath`, and return the reports as JSON. They include
    /// the ones from loading the mod. Returns `None` if there is no such file.
    ///
    /// This is much faster than [`Self::validate_all`], but it misses problems that depend on how
    /// other files use the items. It has no effect on the results of `validate_all`.
    pub fn preview_file(&self, fullpath: &Path) -> Option<Vec<u8>> {
        if is_canceled() {
            return None;
        }
        let selection = Selection::File(self.fileset.find_index(fullpath)?);
        let earlier_reports = take_reports();
        restore_reports(earlier_reports.clone());
        scope(|s| {
            self.validate_script(s, selection);
            s.spawn(move |_| self.defines.validate(self, selection));
            s.spawn(move |_| self.assets.validate(self, selection));
            s.spawn(move |_| self.gui.validate(self, selection));
            s.spawn(move |_| self.data_bindings.validate(self, selection));
        });
        self.localization.validate_pass2(self, selection);
        let mut reports = Vec::new();
        emit_reports(&mut reports, true, false, false);
        restore_reports(earlier_reports);
        Some(reports)
    }

    /// Validate everything that was loaded. This can be done more than once.
    pub fn validate_all(&self) {
        // If loading was canceled then the databases are not usable
        if is_canceled() {
            return;
        }
        self.validate_script_and_infer();
        if is_canceled() {
            return;
        }
        scope(|s| self.validate_non_script(s));
        self.localization.validate_pass2(self, Selection::All);
        self.variables.report_problems();
        self.variables.report_temporary_globals();
    }

    pub fn check_rivers(&mut self) {
        let mut rivers = Rivers::default();
        self.fileset.handle(&mut rivers, &self.parser);
        rivers.validate(self);
    }

    pub fn check_unused(&mut self) {
        self.localization.check_unused(self);
        self.fileset.check_unused_dds(self);
        self.check_dead_code();
        self.variables.report_unused();
    }

    /// Return the graph of all script, but without the localization.
    pub(crate) fn code_graph(&self) -> CodeGraph<'_> {
        let mut graph = CodeGraph::default();
        self.triggers.add_to_graph(&mut graph);
        self.effects.add_to_graph(&mut graph);
        self.on_actions.add_to_graph(&mut graph);
        self.events.add_to_graph(&mut graph);
        self.history.add_to_graph(&mut graph);
        self.coas.add_to_graph(&mut graph);
        self.scripted_lists.add_to_graph(&mut graph);
        self.scripted_modifiers.add_to_graph(&mut graph);
        self.script_values.add_to_graph(&mut graph);
        self.music.add_to_graph(&mut graph);
        self.database.add_to_graph(&mut graph);
        self.defines.add_to_graph(&mut graph);
        self.gui.add_to_graph(&mut graph);
        self.data_bindings.add_to_graph(&mut graph);
        graph
    }

    /// Warn about script items that can't be reached from anything the game engine uses.
    fn check_dead_code(&self) {
        let mut graph = self.code_graph();
        self.localization.add_to_graph(&mut graph);

        // Problems in macro expansions have already been reported during validation.
        set_muted(true);
        let dead_code = graph.analyze(&self.parser.pdxfile);
        set_muted(false);
        dead_code.report();
    }

    pub(crate) fn item_has_property(&self, itype: Item, key: &str, property: &str) -> bool {
        self.database.has_property(itype, key, property, self)
    }

    pub(crate) fn item_exists(&self, itype: Item, key: &str) -> bool {
        match itype {
            Item::Asset => self.assets.asset_exists(key),
            Item::BlendShape => self.assets.blend_shape_exists(key),
            Item::Define => self.defines.exists(key),
            Item::Entity => self.assets.entity_exists(key),
            Item::Entry => self.fileset.entry_exists(key),
            Item::File => self.fileset.exists(key),
            Item::GuiLayer => self.gui.layer_exists(key),
            Item::GuiTemplate => self.gui.template_exists(key),
            Item::GuiType => self.gui.type_exists(&Lowercase::new(key)),
            Item::Localization => self.localization.exists(key),
            Item::OnAction => self.on_actions.exists(key),
            Item::Pdxmesh => self.assets.mesh_exists(key),
            Item::ScriptedEffect => self.effects.exists(key),
            Item::ScriptedTrigger => self.triggers.exists(key),
            Item::TextFormat => self.gui.textformat_exists(key),
            Item::TextIcon => self.gui.texticon_exists(key),
            Item::TextureFile => self.assets.texture_exists(key),
            Item::WidgetName => self.gui.name_exists(key),
            Item::Directory | Item::Shortcut => true, // TODO
            Item::Approval => APPROVALS.contains(&key),
            Item::Attitude => ATTITUDES.contains(&&*key.to_lowercase()),
            Item::CharacterArchetype => CHARACTER_ARCHETYPES.contains(&key),
            Item::Coa => self.coas.exists(key),
            Item::CoaTemplate => self.coas.template_exists(key),
            Item::CountryTier => COUNTRY_TIERS.contains(&key),
            Item::DlcFeature => DLC_FEATURES.contains(&key),
            Item::Event => self.events.exists(key),
            Item::EventCategory => EVENT_CATEGORIES.contains(&key),
            Item::EventNamespace => self.events.namespace_exists(key),
            Item::GeneAttribute => self.assets.attribute_exists(key),
            Item::InfamyThreshold => INFAMY_THRESHOLDS.contains(&key),
            Item::Level => LEVELS.contains(&key),
            Item::Music => self.music.exists(key),
            Item::RelationsThreshold => RELATIONS.contains(&key),
            Item::ScriptedList => self.scripted_lists.exists(key),
            Item::ScriptedModifier => self.scripted_modifiers.exists(key),
            Item::ScriptValue => self.script_values.exists(key),
            Item::SecretGoal => SECRET_GOALS.contains(&key),
            Item::Sound => self.valid_sound(key),
            Item::Strata => STRATA.contains(&key),
            Item::TerrainKey => TERRAIN_KEYS.contains(&key),
            Item::TransferOfPower => TRANSFER_OF_POWER.contains(&key),
            _ => self.database.exists(itype, key),
        }
    }

    /// Like [`Self::item_exists`], for a `token` that refers to the item if it exists.
    pub(crate) fn refers_to_item(&self, itype: Item, token: &Token) -> bool {
        let exists = self.item_exists(itype, token.as_str());
        if exists {
            self.references.add(Symbol::Item(itype), token.as_str(), token);
        }
        exists
    }

    /// Return true iff the item `key` is found with a case insensitive match.
    /// This function is **incomplete**. It only contains the item types for which case insensitive
    /// matches are needed; this is currently the ones used in modif lookups.
    pub(crate) fn item_exists_lc(&self, itype: Item, key: &Lowercase) -> bool {
        match itype {
            Item::TerrainKey => TERRAIN_KEYS.contains(&key.as_str()),
            _ => self.database.exists_lc(itype, key),
        }
    }

    pub(crate) fn mark_used(&self, itype: Item, key: &str) {
        match itype {
            Item::File => self.fileset.mark_used(key),
            Item::Localization => {
                self.localization.mark_used_return_exists(key);
            }
            _ => (),
        }
    }

    /// This is called when something reads the variable, list or map `name`. Warn if it is never set
    /// anywhere in the mod or vanilla.
    pub(crate) fn verify_variable_exists(&self, kind: VarKind, name: &Token) {
        self.variables.mark_read(kind, name);
        self.verify_variable_is_set(kind, name);
    }

    /// Helper function for [`Self::verify_variable_exists`] and [`Self::verify_variable_update`].
    fn verify_variable_is_set(&self, kind: VarKind, name: &Token) {
        self.variables.record_reference(kind, name);
        self.references.add(Symbol::Variable(kind), name.as_str(), name);
        let script_value = kind == VarKind::Variable
            && self.item_exists(Item::ScriptValue, name.as_str())
            && !self.variables.exists(kind, name.as_str());
        let info = script_value.then_some(
            "there is a script value with that name; script values are used without `var:`, \
             or with `ScriptValue('...')` in localization",
        );
        self.variables.verify_exists(kind, name, info);
    }

    /// Warn if the variable, list or map `name` is never set anywhere in the mod or vanilla, or never
    /// set on the scope types in `owner`, which are those of the scope object it's read from.
    pub(crate) fn verify_variable_read(&self, kind: VarKind, name: &Token, owner: Scopes) {
        self.verify_variable_exists(kind, name);
        self.variables.record_read(kind, name, owner);
    }

    /// Like [`Self::verify_variable_read`], for an effect that changes or removes the variable, list
    /// or map. That does not count as a use of its value.
    pub(crate) fn verify_variable_update(&self, kind: VarKind, name: &Token, owner: Scopes) {
        self.verify_variable_is_set(kind, name);
        self.variables.record_read(kind, name, owner);
    }

    pub(crate) fn verify_exists(&self, itype: Item, token: &Token) {
        self.verify_exists_implied(itype, token.as_str(), token);
    }

    pub(crate) fn verify_exists_max_sev(&self, itype: Item, token: &Token, max_sev: Severity) {
        self.verify_exists_implied_max_sev(itype, token.as_str(), token, max_sev);
    }

    pub(crate) fn verify_exists_implied_max_sev(
        &self,
        itype: Item,
        key: &str,
        token: &Token,
        max_sev: Severity,
    ) {
        self.references.add(Symbol::Item(itype), key, token);
        match itype {
            Item::Entry => self.fileset.verify_entry_exists(key, token, max_sev),
            Item::File => self.fileset.verify_exists_implied(key, token, max_sev),
            Item::Localization => self.localization.verify_exists_implied(key, token, max_sev),
            Item::Music => self.music.verify_exists_implied(key, token, max_sev),
            Item::Province => self.provinces.verify_exists_implied(key, token, max_sev),
            Item::TextureFile => {
                if let Some(entry) = self.assets.get_texture(key) {
                    // TODO: avoid allocating a string here
                    self.fileset.mark_used(&entry.path().to_string_lossy());
                } else {
                    let msg = format!("no texture file {key} anywhere under {}", itype.path());
                    report(ErrorKey::MissingFile, itype.severity().at_most(max_sev))
                        .conf(itype.confidence())
                        .msg(msg)
                        .loc(token)
                        .push();
                }
            }
            _ => {
                if !self.item_exists(itype, key) {
                    let path = itype.path();
                    let msg = if path.is_empty() {
                        format!("unknown {itype} {key}")
                    } else {
                        format!("{itype} {key} not defined in {path}")
                    };
                    report(ErrorKey::MissingItem, itype.severity().at_most(max_sev))
                        .conf(itype.confidence())
                        .msg(msg)
                        .loc(token)
                        .push();
                }
            }
        }
    }

    pub(crate) fn verify_exists_implied(&self, itype: Item, key: &str, token: &Token) {
        self.verify_exists_implied_max_sev(itype, key, token, Severity::Error);
    }

    pub(crate) fn validate_use(&self, itype: Item, key: &Token, block: &Block) {
        self.database.validate_use(itype, key, block, self);
    }

    pub(crate) fn validate_call(
        &self,
        itype: Item,
        key: &Token,
        block: &Block,
        sc: &mut ScopeContext,
    ) {
        self.database.validate_call(itype, key, block, self, sc);
    }

    /// Validate the use of a localization within a specific `ScopeContext`.
    /// This allows validation of the named scopes used within the localization's datafunctions.
    pub(crate) fn validate_localization_sc(&self, key: &str, sc: &mut ScopeContext) {
        self.localization.validate_use(key, self, sc);
    }

    pub(crate) fn get_item<T: DbKind>(
        &self,
        itype: Item,
        key: &str,
    ) -> Option<(&Token, &Block, &T)> {
        self.database.get_item(itype, key)
    }

    pub(crate) fn get_key_block(&self, itype: Item, key: &str) -> Option<(&Token, &Block)> {
        self.database.get_key_block(itype, key)
    }

    pub(crate) fn get_trigger(&self, key: &Token) -> Option<&Trigger> {
        let trigger = self.triggers.get(key.as_str())?;
        self.references.add(Symbol::Item(Item::ScriptedTrigger), key.as_str(), key);
        Some(trigger)
    }

    pub(crate) fn get_effect(&self, key: &Token) -> Option<&Effect> {
        let effect = self.effects.get(key.as_str())?;
        self.references.add(Symbol::Item(Item::ScriptedEffect), key.as_str(), key);
        Some(effect)
    }

    pub(crate) fn get_defined_array(&self, key: &str) -> Option<&Block> {
        self.defines.get_bv(key).and_then(BV::get_block)
    }

    #[allow(clippy::missing_panics_doc)] // only panics on poisoned mutex
    pub(crate) fn get_defined_array_warn(&self, token: &Token, key: &str) -> Option<&Block> {
        let result = self.get_defined_array(key);
        if result.is_none() {
            let mut cache = self.warned_defines.write().unwrap();
            if !cache.contains(key) {
                let msg = format!("{key} not defined in common/defines/");
                err(ErrorKey::MissingItem).msg(msg).loc(token).push();
                cache.insert(key.to_string());
            }
        }
        result
    }

    pub fn iter_keys<'a>(&'a self, itype: Item) -> Box<dyn Iterator<Item = &'a Token> + 'a> {
        match itype {
            Item::Asset => Box::new(self.assets.iter_asset_keys()),
            Item::BlendShape => Box::new(self.assets.iter_blend_shape_keys()),
            Item::Define => Box::new(self.defines.iter_keys()),
            Item::Entity => Box::new(self.assets.iter_entity_keys()),
            Item::File => Box::new(self.fileset.iter_keys()),
            Item::GuiLayer => Box::new(self.gui.iter_layer_keys()),
            Item::GuiTemplate => Box::new(self.gui.iter_template_keys()),
            Item::GuiType => Box::new(self.gui.iter_type_keys()),
            Item::Localization => Box::new(self.localization.iter_keys()),
            Item::OnAction => Box::new(self.on_actions.iter_keys()),
            Item::Pdxmesh => Box::new(self.assets.iter_mesh_keys()),
            Item::ScriptedEffect => Box::new(self.effects.iter_keys()),
            Item::ScriptedTrigger => Box::new(self.triggers.iter_keys()),
            Item::TextFormat => Box::new(self.gui.iter_textformat_keys()),
            Item::TextIcon => Box::new(self.gui.iter_texticon_keys()),
            Item::TextureFile => Box::new(self.assets.iter_texture_keys()),
            Item::WidgetName => Box::new(self.gui.iter_names()),
            Item::Coa => Box::new(self.coas.iter_keys()),
            Item::CoaTemplate => Box::new(self.coas.iter_template_keys()),
            Item::Event => Box::new(self.events.iter_keys()),
            Item::EventNamespace => Box::new(self.events.iter_namespace_keys()),
            Item::Music => Box::new(self.music.iter_keys()),
            Item::GeneAttribute => Box::new(self.assets.iter_attribute_keys()),
            Item::ScriptedList => Box::new(self.scripted_lists.iter_keys()),
            Item::ScriptedModifier => Box::new(self.scripted_modifiers.iter_keys()),
            Item::ScriptValue => Box::new(self.script_values.iter_keys()),
            _ => Box::new(self.database.iter_keys(itype)),
        }
    }

    fn valid_sound(&self, name: &str) -> bool {
        // TODO: verify that file:/ values work
        if let Some(filename) = name.strip_prefix("file:/") {
            self.fileset.exists(filename)
        } else {
            let sounds_set = &crate::vic3::tables::sounds::SOUNDS_SET;
            sounds_set.contains(&Lowercase::new(name))
        }
    }

    /// Return true iff a script value of the given name is defined.
    pub(crate) fn script_value_exists(&self, name: &str) -> bool {
        self.script_values.exists(name)
    }

    pub(crate) fn event_check_scope(&self, id: &Token, sc: &mut ScopeContext) {
        self.events.check_scope(id, sc, self);
    }

    pub(crate) fn event_validate_call(&self, id: &Token, sc: &mut ScopeContext) {
        self.events.validate_call(id, self, sc);
    }
}
