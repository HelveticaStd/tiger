//! Types and functions related to `.gui` file processing

pub use self::block::{GuiBlock, GuiBlockFrom};
pub use self::builtins::BuiltinWidget;
pub use self::categories::GuiCategories;
pub use self::context::validate_contexts;
pub use self::properties::{GuiValidation, PropertyContainer, WidgetProperty};
pub use self::validate::validate_datatype_field;

mod block;
mod builtins;
mod categories;
mod context;
mod properties;
mod structure;
mod validate;
