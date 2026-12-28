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

// These are inferred from the vanilla gui files by `munch-gui-contexts`.
/// The types of the items in a datamodel, by the function that returns it and the type it's a
/// function of. If there is more than one type, it's not known which is right.
pub const ITEM_TYPES_VIC3: &[(&str, Datatype, &[Datatype])] =
    include!("include/data_item_types.rs");
/// The types that the game code supplies to each window, by the window's type and name.
pub const WINDOW_CONTEXTS_VIC3: &[(&str, &[Datatype])] =
    include!("include/data_window_contexts.rs");
