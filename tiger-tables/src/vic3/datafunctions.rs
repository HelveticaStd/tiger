use crate::datatype::{Arg, Args, Datatype, Vic3Datatype};
use crate::item::Item;

use Arg::*;
use Datatype::*;
use Vic3Datatype::*;

// The include/ files are converted from the game's data_type_* output files.
pub const GLOBAL_PROMOTES_VIC3: &[(&str, Args, Datatype)] =
    include!("include/data_global_promotes.rs");
pub const GLOBAL_FUNCTIONS_VIC3: &[(&str, Args, Datatype)] =
    include!("include/data_global_functions.rs");
pub const PROMOTES_VIC3: &[(&str, Datatype, Args, Datatype)] = include!("include/data_promotes.rs");
pub const FUNCTIONS_VIC3: &[(&str, Datatype, Args, Datatype)] =
    include!("include/data_functions.rs");

// These are tested in the game by `update-scripts/constness_sync.py`. The type is `Unknown` for global
// promotes. Functions that could not be tested are not included.
/// The promotes and functions that don't work on a const object.
pub const NEEDS_MUTABLE_VIC3: &[(&str, Datatype)] = include!("include/data_needs_mutable.rs");
/// The promotes that always return a const object.
pub const RETURNS_CONST_VIC3: &[(&str, Datatype)] = include!("include/data_returns_const.rs");
/// The promotes that return a const object if they are used on one.
pub const KEEPS_CONST_VIC3: &[(&str, Datatype)] = include!("include/data_keeps_const.rs");

// These are extracted from the symbols in the game binary by `update-scripts/arg_types_sync.py`. The
// number is the position of the argument, and the type is `Unknown` for global promotes and functions.
/// The object arguments that must be const.
pub const CONST_ARGS_VIC3: &[(&str, Datatype, usize)] = include!("include/data_const_args.rs");
/// The object arguments that must be mutable.
pub const MUTABLE_ARGS_VIC3: &[(&str, Datatype, usize)] = include!("include/data_mutable_args.rs");

// These are tested in the game by `update-scripts/define_types_sync.py`. Defines without a clear type
// are not included.
/// The types that `GetDefine` returns, by the define's group and name.
pub const DEFINE_TYPES_VIC3: &[(&str, Datatype)] = include!("include/data_define_types.rs");

// These are inferred from the vanilla gui files by `munch-gui-contexts`.
/// The types of the items in a datamodel, by the function that returns it and the type it's a
/// function of. If there is more than one type, it's not known which is right.
pub const ITEM_TYPES_VIC3: &[(&str, Datatype, &[Datatype])] =
    include!("include/data_item_types.rs");
/// The types that the game code supplies to each window, by the window's type and name.
pub const WINDOW_CONTEXTS_VIC3: &[(&str, &[Datatype])] =
    include!("include/data_window_contexts.rs");
