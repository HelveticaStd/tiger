//! Track all the files (vanilla and mods) that are relevant to the current validation.

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fmt::{Display, Formatter};
use std::path::{Path, PathBuf};
use std::string::ToString;
use std::sync::RwLock;

use anyhow::{Result, bail};
use rayon::prelude::*;
use walkdir::WalkDir;

use crate::block::Block;
use crate::cancel::is_canceled;
use crate::everything::{Everything, FilesError};
use crate::folders::find_files;
use crate::helpers::{TigerHashMap, TigerHashSet};
use crate::item::{Item, ItemExt};
use crate::mod_metadata::ModMetadata;
use crate::parse::ParserMemory;
use crate::pathtable::{PathTable, PathTableIndex};
use crate::report::{
    ErrorKey, Severity, add_loaded_dlc_root, add_loaded_mod_root, err, fatal, report, untidy,
};
use crate::token::Token;
use crate::unsaved;
use crate::util::fix_slashes_for_target_platform;

/// Note that ordering of these enum values matters.
/// Files later in the order will override files of the same name before them,
/// and the warnings about duplicates take that into account.
// TODO: verify the relative order of `Clausewitz` and `Jomini`
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FileKind {
    /// `Internal` is for parsing tiger's own data. The user should not see warnings from this.
    Internal,
    /// `Clausewitz` and `Jomini` are directories bundled with the base game.
    Clausewitz,
    Jomini,
    /// The base game files.
    Vanilla,
    /// Downloadable content present on the user's system.
    Dlc(u8),
    /// Other mods loaded as directed by the config file. 0-based indexing.
    LoadedMod(u8),
    /// The mod under scrutiny. Usually, warnings are not emitted unless they touch `Mod` files.
    Mod,
}

impl FileKind {
    pub fn counts_as_vanilla(&self) -> bool {
        match self {
            FileKind::Clausewitz | FileKind::Jomini | FileKind::Vanilla | FileKind::Dlc(_) => true,
            FileKind::Internal | FileKind::LoadedMod(_) | FileKind::Mod => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    /// Pathname components below the mod directory or the vanilla game dir
    /// Must not be empty.
    path: PathBuf,
    /// Whether it's a vanilla or mod file
    kind: FileKind,
    /// Index into the `PathTable`. Used to initialize `Loc`, which doesn't carry a copy of the pathbuf.
    /// A `FileEntry` might not have this index, because `FileEntry` needs to be usable before the (ordered)
    /// path table is created.
    idx: Option<PathTableIndex>,
    /// The full filesystem path of this entry. Not used for ordering or equality.
    fullpath: PathBuf,
}

impl FileEntry {
    pub fn new(path: PathBuf, kind: FileKind, fullpath: PathBuf) -> Self {
        assert!(path.file_name().is_some());
        Self { path, kind, idx: None, fullpath }
    }

    pub fn kind(&self) -> FileKind {
        self.kind
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn fullpath(&self) -> &Path {
        &self.fullpath
    }

    /// Convenience function
    /// Won't panic because `FileEntry` with empty filename is not allowed.
    #[allow(clippy::missing_panics_doc)]
    pub fn filename(&self) -> &OsStr {
        self.path.file_name().unwrap()
    }

    /// Only for use without a `Fileset`.
    pub(crate) fn store_in_pathtable(&mut self) {
        assert!(self.idx.is_none());
        let idx = PathTable::store(self.kind, &self.path, &self.fullpath);
        self.idx = Some(idx);
    }

    pub fn path_idx(&self) -> Option<PathTableIndex> {
        self.idx
    }
}

impl Display for FileEntry {
    fn fmt(&self, fmt: &mut Formatter) -> Result<(), std::fmt::Error> {
        write!(fmt, "{}", self.path.display())
    }
}

impl PartialOrd for FileEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FileEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Compare idx if available (for speed), otherwise compare the paths.
        // TODO: the unnecessary unwrap can be fixed after msrv is high enough to use multiple `let` in one if.
        #[allow(clippy::unnecessary_unwrap)]
        let ord = if self.idx.is_some() && other.idx.is_some() {
            self.idx.unwrap().cmp(&other.idx.unwrap())
        } else {
            self.path.cmp(&other.path)
        };

        // For same paths, the later [`FileKind`] wins.
        if ord == Ordering::Equal { self.kind.cmp(&other.kind) } else { ord }
    }
}

/// A trait for a submodule that can process files.
pub trait FileHandler<T: Send>: Sync + Send {
    /// The `FileHandler` can read settings it needs from the vic3-tiger config.
    fn config(&mut self, _config: &Block) {}

    /// Which files this handler is interested in.
    /// This is a directory prefix of files it wants to handle,
    /// relative to the mod or vanilla root.
    fn subpath(&self) -> PathBuf;

    /// This is called for each matching file, in arbitrary order.
    /// If a `T` is returned, it will be passed to `handle_file` later.
    /// Since `load_file` is executed multi-threaded while `handle_file`
    /// is single-threaded, try to do the heavy work in this function.
    fn load_file(&self, entry: &FileEntry, parser: &ParserMemory) -> Option<T>;

    /// This is called for each matching file in turn, in lexical order.
    /// That's the order in which the game engine loads them too.
    fn handle_file(&mut self, entry: &FileEntry, loaded: T);

    /// This is called after all files have been handled.
    /// The `FileHandler` can generate indexes, perform full-data checks, etc.
    fn finalize(&mut self) {}
}

#[derive(Clone, Debug)]
pub struct LoadedMod {
    /// The `FileKind` to use for file entries from this mod.
    kind: FileKind,

    /// The location of this mod in the filesystem.
    root: PathBuf,

    /// A list of directories that should not be read from vanilla or previous mods.
    replace_paths: Vec<PathBuf>,
}

impl LoadedMod {
    fn new_main_mod(root: PathBuf, replace_paths: Vec<PathBuf>) -> Self {
        Self { kind: FileKind::Mod, root, replace_paths }
    }

    fn new(kind: FileKind, root: PathBuf, replace_paths: Vec<PathBuf>) -> Self {
        Self { kind, root, replace_paths }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn kind(&self) -> FileKind {
        self.kind
    }

    pub fn should_replace(&self, path: &Path) -> bool {
        self.replace_paths.iter().any(|p| p == path)
    }
}

#[derive(Debug)]
pub struct Fileset {
    /// The vanilla `game` directory.
    vanilla_root: Option<PathBuf>,

    /// The `clausewitz` directory, loaded before vanilla.
    clausewitz_root: Option<PathBuf>,

    /// The `jomini` directory, loaded before vanilla.
    jomini_root: Option<PathBuf>,

    /// The mod being analyzed, or `None` when analyzing the base game itself.
    the_mod: Option<LoadedMod>,

    /// Other mods to be loaded before `mod`, in order.
    pub loaded_mods: Vec<LoadedMod>,

    /// DLC directories to be loaded after vanilla, in order.
    loaded_dlcs: Vec<LoadedMod>,

    /// The vic3-tiger config.
    config: Option<Block>,

    /// The vanilla and mod files in arbitrary order (will be empty after `finalize`).
    files: Vec<FileEntry>,

    /// The vanilla and mod files in the order the game would load them.
    ordered_files: Vec<FileEntry>,

    /// Filename Tokens for the files in `ordered_files`.
    /// Used for [`Fileset::iter_keys()`].
    filename_tokens: Vec<Token>,

    /// All filenames from `ordered_files`, for quick lookup.
    filenames: TigerHashSet<PathBuf>,

    /// All directories that have been looked up, for quick lookup.
    directories: RwLock<TigerHashSet<PathBuf>>,

    /// Filenames that have been looked up during validation. Used to filter the --unused output.
    used: RwLock<TigerHashSet<String>>,

    /// Mod files that replace a vanilla file, mapped to the full path of the vanilla file they replace.
    shadowed_vanilla: TigerHashMap<PathBuf, PathBuf>,

    /// The value of [`PathTable::renumbered`] when the files got their indexes.
    renumbered: u32,
}

impl Fileset {
    pub fn new(
        vanilla_dir: Option<&Path>,
        mod_root: Option<PathBuf>,
        replace_paths: Vec<PathBuf>,
    ) -> Self {
        let vanilla_root = vanilla_dir.map(|dir| dir.join("game"));
        let clausewitz_root = vanilla_dir.map(|dir| dir.join("clausewitz"));
        let jomini_root = vanilla_dir.map(|dir| dir.join("jomini"));

        Fileset {
            vanilla_root,
            clausewitz_root,
            jomini_root,
            the_mod: mod_root.map(|root| LoadedMod::new_main_mod(root, replace_paths)),
            loaded_mods: Vec::new(),
            loaded_dlcs: Vec::new(),
            config: None,
            files: Vec::new(),
            ordered_files: Vec::new(),
            filename_tokens: Vec::new(),
            filenames: TigerHashSet::default(),
            directories: RwLock::new(TigerHashSet::default()),
            used: RwLock::new(TigerHashSet::default()),
            shadowed_vanilla: TigerHashMap::default(),
            renumbered: 0,
        }
    }

    pub fn config(&mut self, config: Block, workshop_dir: Option<&Path>) -> Result<()> {
        let config_path = config.loc.fullpath();
        for block in config.get_field_blocks("load_mod") {
            let mod_idx;
            if let Ok(idx) = u8::try_from(self.loaded_mods.len()) {
                mod_idx = idx;
            } else {
                bail!("too many loaded mods, cannot process more");
            }

            let default_label = || format!("MOD{mod_idx}");
            let label =
                block.get_field_value("label").map_or_else(default_label, ToString::to_string);

            if let Some(pathdir) = get_mod(&label, &config_path, block, workshop_dir) {
                match ModMetadata::read(&pathdir) {
                    Ok(metadata) => {
                        eprintln!(
                            "Loading secondary mod {label} from: {}{}",
                            pathdir.display(),
                            metadata
                                .display_name()
                                .map_or_else(String::new, |name| format!(" \"{name}\"")),
                        );
                        let kind = FileKind::LoadedMod(mod_idx);
                        let loaded_mod = LoadedMod::new(kind, pathdir, metadata.replace_paths());
                        add_loaded_mod_root(label);
                        self.loaded_mods.push(loaded_mod);
                    }
                    Err(e) => {
                        eprintln!(
                            "could not load secondary mod {label} from: {}",
                            pathdir.display()
                        );
                        eprintln!("  because: {e}");
                    }
                }
            } else {
                bail!(
                    "could not load secondary mod from config; missing valid `mod` or `workshop_id` field"
                );
            }
        }
        self.config = Some(config);
        Ok(())
    }

    fn should_replace(&self, path: &Path, kind: FileKind) -> bool {
        if kind == FileKind::Mod {
            return false;
        }
        if kind < FileKind::Mod && self.the_mod.as_ref().is_some_and(|m| m.should_replace(path)) {
            return true;
        }
        for loaded_mod in &self.loaded_mods {
            if kind < loaded_mod.kind && loaded_mod.should_replace(path) {
                return true;
            }
        }
        false
    }

    fn scan(&mut self, path: &Path, kind: FileKind) -> std::io::Result<()> {
        for inner_path in find_files(path)? {
            let inner_dir = inner_path.parent().unwrap_or_else(|| Path::new(""));
            if self.should_replace(inner_dir, kind) {
                continue;
            }
            let fullpath = path.join(&inner_path);
            self.files.push(FileEntry::new(inner_path, kind, fullpath));
        }
        Ok(())
    }

    pub fn scan_all(&mut self) -> Result<(), FilesError> {
        if let Some(path) = self.clausewitz_root.clone() {
            self.scan(&path, FileKind::Clausewitz)
                .map_err(|e| FilesError::VanillaUnreadable { path: path.clone(), source: e })?;
        }
        if let Some(path) = self.jomini_root.clone() {
            self.scan(&path, FileKind::Jomini)
                .map_err(|e| FilesError::VanillaUnreadable { path: path.clone(), source: e })?;
        }
        if let Some(path) = self.vanilla_root.clone() {
            self.scan(&path, FileKind::Vanilla)
                .map_err(|e| FilesError::VanillaUnreadable { path: path.clone(), source: e })?;
            self.load_dlcs(&path.join("dlc"))?;
        }
        // loaded_mods is cloned here for the borrow checker
        for loaded_mod in &self.loaded_mods.clone() {
            let path = loaded_mod.root();
            self.scan(path, loaded_mod.kind())
                .map_err(|e| FilesError::ModUnreadable { path: path.to_path_buf(), source: e })?;
        }
        if let Some(path) = self.the_mod.as_ref().map(|m| m.root().to_path_buf()) {
            self.scan(&path, FileKind::Mod)
                .map_err(|e| FilesError::ModUnreadable { path: path.clone(), source: e })?;
        }
        Ok(())
    }

    pub fn load_dlcs(&mut self, dlc_root: &Path) -> Result<(), FilesError> {
        for entry in WalkDir::new(dlc_root).max_depth(1).sort_by_file_name().into_iter().flatten() {
            if entry.depth() == 1 && entry.file_type().is_dir() {
                let label = entry.file_name().to_string_lossy().to_string();
                let idx =
                    u8::try_from(self.loaded_dlcs.len()).expect("more than 256 DLCs installed");
                let dlc =
                    LoadedMod::new(FileKind::Dlc(idx), entry.path().to_path_buf(), Vec::new());
                self.scan(dlc.root(), dlc.kind()).map_err(|e| FilesError::VanillaUnreadable {
                    path: dlc.root().to_path_buf(),
                    source: e,
                })?;
                self.loaded_dlcs.push(dlc);
                add_loaded_dlc_root(label);
            }
        }
        Ok(())
    }

    pub fn finalize(&mut self) {
        // This sorts by pathname but where pathnames are equal it places `Mod` entries after `Vanilla` entries
        // and `LoadedMod` entries between them in order.
        // `par_sort` is a stable sort, so the result is the same as with `sort`.
        self.files.par_sort();

        // When there are identical paths, only keep the last entry of them.
        for entry in self.files.drain(..) {
            if let Some(prev) = self.ordered_files.last_mut() {
                if entry.path == prev.path {
                    if prev.kind.counts_as_vanilla() && !entry.kind.counts_as_vanilla() {
                        self.shadowed_vanilla.insert(entry.path.clone(), prev.fullpath.clone());
                    } else {
                        self.shadowed_vanilla.remove(&entry.path);
                    }
                    *prev = entry;
                } else {
                    self.ordered_files.push(entry);
                }
            } else {
                self.ordered_files.push(entry);
            }
        }

        let paths = self.ordered_files.iter().map(|e| (e.kind, e.path(), e.fullpath()));
        let indexes = PathTable::store_all(paths);
        self.renumbered = PathTable::renumbered();
        for (entry, idx) in self.ordered_files.iter_mut().zip(indexes) {
            // Do this first, so that the token's loc uses the same index.
            entry.idx = Some(idx);
            let token = Token::new(&entry.filename().to_string_lossy(), (&*entry).into());
            self.filename_tokens.push(token);
            self.filenames.insert(entry.path.clone());
        }
    }

    pub fn get_files_under<'a>(&'a self, subpath: &'a Path) -> &'a [FileEntry] {
        let start = self.ordered_files.partition_point(|entry| entry.path < subpath);
        let end = start
            + self.ordered_files[start..].partition_point(|entry| entry.path.starts_with(subpath));
        &self.ordered_files[start..end]
    }

    pub fn filter_map_under<F, T>(&self, subpath: &Path, f: F) -> Vec<T>
    where
        F: Fn(&FileEntry) -> Option<T> + Sync + Send,
        T: Send,
    {
        let f = |entry| if is_canceled() { None } else { f(entry) };
        self.get_files_under(subpath).par_iter().filter_map(f).collect()
    }

    pub fn handle<T: Send, H: FileHandler<T>>(&self, handler: &mut H, parser: &ParserMemory) {
        if let Some(config) = &self.config {
            handler.config(config);
        }
        let subpath = handler.subpath();
        let entries = self.filter_map_under(&subpath, |entry| {
            handler.load_file(entry, parser).map(|loaded| (entry.clone(), loaded))
        });
        if is_canceled() {
            return;
        }
        for (entry, loaded) in entries {
            handler.handle_file(&entry, loaded);
        }
        handler.finalize();
    }

    pub fn mark_used(&self, file: &str) {
        let file = file.strip_prefix('/').unwrap_or(file);
        self.used.write().unwrap().insert(file.to_string());
    }

    /// Return the vanilla and mod files in the order the game would load them.
    pub fn ordered_files(&self) -> &[FileEntry] {
        &self.ordered_files
    }

    /// Return the path table index of the file, if it was loaded.
    pub fn find_index(&self, fullpath: &Path) -> Option<PathTableIndex> {
        self.find_entry(fullpath)?.idx
    }

    pub fn find_entry(&self, fullpath: &Path) -> Option<&FileEntry> {
        self.ordered_files.iter().find(|entry| entry.fullpath == fullpath)
    }

    /// Can the path table indexes of the files still be used?
    pub fn has_valid_indexes(&self) -> bool {
        self.renumbered == PathTable::renumbered()
    }

    pub fn exists(&self, key: &str) -> bool {
        let key = key.strip_prefix('/').unwrap_or(key);
        let filepath = PathBuf::from(key);
        self.filenames.contains(&filepath)
    }

    pub fn iter_keys(&self) -> impl Iterator<Item = &Token> {
        self.filename_tokens.iter()
    }

    pub fn entry_exists(&self, key: &str) -> bool {
        // file exists
        if self.exists(key) {
            return true;
        }

        // directory lookup - check if there are any files within the directory
        let dir = key.strip_prefix('/').unwrap_or(key);
        let dirpath = Path::new(dir);

        if self.directories.read().unwrap().contains(dirpath) {
            return true;
        }

        match self.ordered_files.binary_search_by_key(&dirpath, |fe| fe.path.as_path()) {
            // should be handled in `exists` already; something must be wrong
            Ok(_) => unreachable!(),
            Err(idx) => {
                // there exists a file in the given directory
                if self.ordered_files[idx].path.starts_with(dirpath) {
                    self.directories.write().unwrap().insert(dirpath.to_path_buf());
                    return true;
                }
            }
        }
        false
    }

    pub fn verify_entry_exists(&self, entry: &str, token: &Token, max_sev: Severity) {
        self.mark_used(&entry.replace("//", "/"));
        if !self.entry_exists(entry) {
            let msg = format!("file or directory {entry} does not exist");
            report(ErrorKey::MissingFile, Item::File.severity().at_most(max_sev))
                .msg(msg)
                .loc(token)
                .push();
        }
    }

    pub fn verify_exists_implied(&self, file: &str, t: &Token, max_sev: Severity) {
        self.mark_used(&file.replace("//", "/"));
        if !self.exists(file) {
            let msg = format!("file {file} does not exist");
            report(ErrorKey::MissingFile, Item::File.severity().at_most(max_sev))
                .msg(msg)
                .loc(t)
                .push();
        }
    }

    pub fn verify_exists_implied_crashes(&self, file: &str, t: &Token) {
        self.mark_used(&file.replace("//", "/"));
        if !self.exists(file) {
            let msg = format!("file {file} does not exist");
            fatal(ErrorKey::Crash).msg(msg).loc(t).push();
        }
    }

    pub fn validate(&self, _data: &Everything) {
        // Check for mod files that replace a vanilla file with an identical copy
        for entry in &self.ordered_files {
            if let Some(vanilla) = self.shadowed_vanilla.get(&entry.path)
                && let (Ok(ours), Ok(theirs)) =
                    (unsaved::read(&entry.fullpath), unsaved::read(vanilla))
                && ours == theirs
            {
                let msg = "file is identical to the vanilla file it overrides";
                untidy(ErrorKey::ExactDuplicateItem)
                    .msg(msg)
                    .info("it can be removed")
                    .loc(entry)
                    .push();
            }
        }

        let common_dirs = crate::vic3::tables::misc::COMMON_DIRS;
        let common_subdirs_ok = crate::vic3::tables::misc::COMMON_SUBDIRS_OK;
        // Check the files in directories in common/ to make sure they are in known directories
        let mut warned: Vec<&Path> = Vec::new();
        'outer: for entry in &self.ordered_files {
            if !entry.path.to_string_lossy().ends_with(".txt") {
                continue;
            }
            if entry.path == OsStr::new("common/achievement_groups.txt") {
                continue;
            }
            let dirname = entry.path.parent().unwrap();
            if warned.contains(&dirname) {
                continue;
            }
            if !entry.path.starts_with("common") {
                // Check if the modder forgot the common/ part
                let joined = Path::new("common").join(&entry.path);
                for valid in common_dirs {
                    if joined.starts_with(valid) {
                        let msg = format!("file in unexpected directory {}", dirname.display());
                        let info = format!("did you mean common/{} ?", dirname.display());
                        err(ErrorKey::Filename).msg(msg).info(info).loc(entry).push();
                        warned.push(dirname);
                        continue 'outer;
                    }
                }
                continue;
            }

            for valid in common_subdirs_ok {
                if entry.path.starts_with(valid) {
                    continue 'outer;
                }
            }

            for valid in common_dirs {
                if <&str as AsRef<Path>>::as_ref(valid) == dirname {
                    continue 'outer;
                }
            }

            if entry.path.starts_with("common/scripted_values") {
                let msg = "file should be in common/script_values/";
                err(ErrorKey::Filename).msg(msg).loc(entry).push();
            } else if entry.path.starts_with("common/on_action") {
                let msg = "file should be in common/on_actions/";
                err(ErrorKey::Filename).msg(msg).loc(entry).push();
            } else if entry.path.starts_with("common/modifiers") {
                let msg = "file should be in common/static_modifiers since 1.7";
                err(ErrorKey::Filename).msg(msg).loc(entry).push();
            } else if entry.path.starts_with("common/canals") {
                let msg = "common/canals/ was merged into common/strait_definitions/";
                err(ErrorKey::Filename).msg(msg).loc(entry).push();
            } else {
                let msg = format!("file in unexpected directory `{}`", dirname.display());
                err(ErrorKey::Filename).msg(msg).loc(entry).push();
            }
            warned.push(dirname);
        }
    }

    pub fn check_unused_dds(&self, _data: &Everything) {
        let mut vec = Vec::new();
        for entry in &self.ordered_files {
            let pathname = entry.path.to_string_lossy();
            if entry.path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dds"))
                && !entry.path.starts_with("gfx/interface/illustrations/loading_screens")
                && !self.used.read().unwrap().contains(pathname.as_ref())
            {
                vec.push(entry);
            }
        }
        for entry in vec {
            report(ErrorKey::UnusedFile, Severity::Untidy)
                .msg("Unused DDS files")
                .abbreviated(entry)
                .push();
        }
    }
}

fn get_mod(
    label: &String,
    config_path: &Path,
    block: &Block,
    workshop_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut path: Option<PathBuf> = None;
    if let Some(modfile) = block.get_field_value("mod") {
        let mod_path = fix_slashes_for_target_platform(
            config_path
                .parent()
                .unwrap() // SAFETY: known to be for a file in a directory
                .join(modfile.as_str()),
        );
        if mod_path.exists() {
            path = Some(mod_path);
        } else {
            eprintln!("Could not find mod {label} at: {}", mod_path.display());
        }
    }
    if path.is_none()
        && let Some(workshop_id) = block.get_field_value("workshop_id")
    {
        match workshop_dir {
            Some(w) => {
                path = Some(fix_slashes_for_target_platform(w.join(workshop_id.as_str())));
            }
            None => eprintln!("workshop_id defined, but could not find workshop"),
        }
    }
    path
}
