//! What effects change in the game state, as far as [`ScopeContext`](crate::context::ScopeContext)
//! keeps track of it.

use std::sync::LazyLock;

use crate::block::BV;
use crate::helpers::TigerHashMap;
use crate::lowercase::Lowercase;

/// One thing that an effect changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The link from the current scope leads somewhere.
    SetLink(&'static str),
    /// The link from the current scope may lead nowhere.
    ClearLink(&'static str),
    /// The link may lead nowhere, if it led to the current scope before.
    ClearLinkToThis(&'static str),
    /// The country tag in the argument, such as `c:GBR`, may lead nowhere.
    ClearArgumentTag,
    /// The current scope becomes the country with the tag in the argument, such as `GBR`.
    SetTag,
    /// The current scope has the modifier that is named in the argument.
    SetModifier,
    /// The current scope is dead.
    KillThis,
    /// The object in the argument is dead.
    KillArgument,
}

/// The arguments for which an effect makes a [`Change`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Always,
    /// The argument is anything but `no`.
    NotNo,
    /// The argument is `no`.
    No,
    /// The argument is a character role that commanders have.
    CommanderRole,
}

impl When {
    fn applies(self, bv: &BV) -> bool {
        let is_any = |names: &[&str]| {
            bv.get_value().is_some_and(|token| names.iter().any(|name| token.lowercase_is(name)))
        };
        match self {
            When::Always => true,
            When::NotNo => !is_any(&["no"]),
            When::No => is_any(&["no"]),
            When::CommanderRole => {
                is_any(&["general", "admiral", "character_role_general", "character_role_admiral"])
            }
        }
    }
}

/// Return the changes that the effect `name` makes with argument `bv`, in the order in which they
/// must be applied. `None` means that the effect is not in the table, so it may change anything.
pub fn changes_by_effect(name: &str, bv: &BV) -> Option<impl Iterator<Item = Change>> {
    let changes = FOOTPRINTS_MAP.get(Lowercase::new(name).as_str())?;
    Some(changes.iter().filter(move |(when, _)| when.applies(bv)).map(|&(_, change)| change))
}

type Footprint = &'static [(When, Change)];

static FOOTPRINTS_MAP: LazyLock<TigerHashMap<&'static str, Footprint>> =
    LazyLock::new(|| FOOTPRINTS.iter().copied().collect());

/// In a game test, the country was dead right after each of the annexing effects. That its tag leads
/// nowhere was only tested for `annex`.
///
/// A death must come after the changes to the links that led to the object.
const ANNEXES_ARGUMENT: Footprint =
    &[(When::Always, Change::ClearArgumentTag), (When::Always, Change::KillArgument)];

/// LAST UPDATED VIC3 VERSION 1.15.3
/// The cleared links were tested in the game.
const FOOTPRINTS: &[(&str, Footprint)] = &[
    ("add_modifier", &[(When::Always, Change::SetModifier)]),
    ("annex", ANNEXES_ARGUMENT),
    ("annex_as_civil_war", ANNEXES_ARGUMENT),
    ("annex_with_incorporation", ANNEXES_ARGUMENT),
    ("cancel_enactment", &[(When::NotNo, Change::ClearLink("currently_enacting_law"))]),
    ("change_tag", &[(When::Always, Change::SetTag)]),
    ("create_power_bloc", &[(When::Always, Change::SetLink("power_bloc"))]),
    ("destroy_power_bloc", &[(When::NotNo, Change::ClearLinkToThis("power_bloc"))]),
    ("disband_party", &[(When::NotNo, Change::ClearLinkToThis("party"))]),
    (
        "kill_character",
        &[
            (When::NotNo, Change::ClearLinkToThis("commander")),
            (When::NotNo, Change::ClearLinkToThis("heir")),
            (When::NotNo, Change::KillThis),
        ],
    ),
    ("kill_ship", &[(When::NotNo, Change::ClearLinkToThis("flagship"))]),
    ("leave_power_bloc", &[(When::NotNo, Change::ClearLink("power_bloc"))]),
    (
        "remove_character_role",
        &[(When::CommanderRole, Change::ClearLink("commander_military_formation"))],
    ),
    // `set_as_flagship = no` is the one that unassigns the ship
    ("set_as_flagship", &[(When::No, Change::ClearLinkToThis("flagship"))]),
    ("start_enactment", &[(When::Always, Change::SetLink("currently_enacting_law"))]),
    (
        "unassign_from_formation",
        &[(When::NotNo, Change::ClearLink("commander_military_formation"))],
    ),
];
