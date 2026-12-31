use serde::{Deserialize, Serialize};
use strum_macros::{Display, EnumString};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Display, EnumString, Hash, Serialize, Deserialize)]
#[strum(use_phf)]
#[strum(serialize_all = "kebab-case")]
#[serde(rename_all = "kebab-case")]
pub enum ErrorKey {
    Config,
    ReadError,
    ParseError,
    BraceError,
    BracePlacement,
    ReaderDirectives,
    Packaging,
    Validation,
    Structure,
    Filename,
    Encoding,
    Localization,
    Markup,
    DuplicateItem,
    ExactDuplicateItem,
    DuplicateField,
    DuplicateCharacter,
    NameConflict,
    EventNamespace,
    MissingLocalization,
    SuggestLocalization,
    MissingFile,
    MissingSound,
    MissingItem,
    MissingPerspective,
    ExtraFile,
    WrongGender,
    Conflict,
    ImageFormat,
    ImageSize,
    Unneeded,
    Scopes,
    /// This seems like it solves the same problem that `Confidence` solves.
    StrictScopes,
    Crash,
    Range,
    Tooltip,
    IfElse,
    Rivers,
    Modifiers,
    Macro,
    History,
    Logic,
    /// Valid script that goes against recommended content design.
    Design,
    Bugs,
    Datafunctions,
    Removed,
    FieldMissing,
    UnknownField,
    TitleTier,
    Colors,
    UnusedLocalization,
    LocalizationKeyCollision,
    UnusedFile,
    UnusedItem,
    UnknownList,
    UnknownVariable,
    /// Comparing a variable to a flag that it is never set to.
    UnknownFlag,
    Choice,
    UseOfThis,
    CharacterId,
    Loop,
    Bookmarks,
    WrongGame,
    Gui,
    Performance,
    Overflow,
    Deprecated,
    Variables,
    DefinitionName,
    Prefixes,
    InjectedValue,
    WrongUse,
    TemporaryScope,
    /// Using a scope link that can lead nowhere, without checking it first.
    NullScope,
    /// Storing a scope link that can lead nowhere in a variable, list or map, without checking it first.
    NullStored,
    /// Using or storing a country or character after the script annexed or killed it.
    DeadObject,
    /// Showing the removal of a modifier in a tooltip, without checking that the object has it.
    MissingModifier,
    /// Using a named scope that was saved in an iterator that may not have matched anything.
    UnsetScope,
    /// Using a named scope or local variable after a scripted effect saved something else in it.
    OverwrittenName,
    /// Using a global variable where a local variable would do.
    TemporaryGlobal,
    /// Script does not do what a `tiger-requires` or `tiger-ensures` annotation says.
    Contract,

    PrincesOfDarkness,

    Internal,
}
