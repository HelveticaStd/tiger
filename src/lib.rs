//! This library forms the bulk of `vic3-tiger`, a validator for Victoria 3 mods. The executable is
//! a small wrapper around the functions in this library that start and perform validation.

pub use crate::cancel::{
    allow_canceling, announce_check, is_canceled, postpone_canceling, start_check,
};
pub use crate::config_load::validate_config_file;
pub use crate::everything::Everything;
pub use crate::filecache::set_keep_parsed_files;
pub use crate::fileset::FileKind;
pub use crate::helpers::{TigerHashMap, TigerHashSet};
pub use crate::index::{
    Completion, CompletionContext, Completions, Definition, Highlight, HighlightKind, Index,
    OpenBlock, Script, ScriptBlock, ScriptWord, SymbolInfo,
};
pub use crate::item::Item;
pub use crate::last_check::LastCheck;
pub use crate::launcher_settings::get_version_from_launcher;
pub use crate::mod_metadata::ModMetadata;
pub use crate::report::{
    Confidence, Fix, LogReportMetadata, LogReportPointers, PointedMessage, Severity,
    add_loaded_mod_root, disable_ansi_colors, emit_reports, log, reset_for_reload,
    set_output_style, set_show_loaded_mods, set_show_vanilla, suppress_from_json, take_reports,
};
pub use crate::scope_hints::ScopeHint;
pub use crate::syntax::check_syntax;
pub use crate::token::{Loc, Token};
pub use crate::unsaved::set_unsaved_files;
pub use crate::variables::VariableTypes;

mod vic3;

mod block;
mod cancel;
mod config_load;
mod context;
mod contract;
mod data;
mod datacontext;
mod datatype;
mod date;
mod db;
mod dds;
mod dead_code;
mod defines;
mod desc;
mod effect;
mod effect_validation;
mod everything;
mod filecache;
mod fileset;
mod folders;
mod gui;
mod helpers;
mod index;
mod item;
mod last_check;
mod launcher_settings;
mod lowercase;
mod macros;
mod mod_metadata;
mod modif;
mod on_action;
mod parse;
mod pathtable;
mod pdxfile;
mod place;
mod report;
mod rivers;
mod scope_hints;
mod scopes;
mod script_value;
mod selection;
mod shaders;
mod shared;
mod special_tokens;
mod syntax;
mod text;
mod token;
mod tooltipped;
mod trigger;
mod unsaved;
mod util;
mod validate;
mod validator;
mod variables;
