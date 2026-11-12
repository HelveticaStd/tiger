use crate::block::Block;
use crate::db::{Db, DbKind};
use crate::everything::Everything;
use crate::game::GameFlags;
use crate::item::{Item, ItemLoader};
use crate::token::Token;
use crate::validator::Validator;

#[derive(Clone, Debug)]
pub struct MapModeDefault {}

inventory::submit! {
    ItemLoader::Normal(GameFlags::Vic3, Item::MapModeDefault, MapModeDefault::add)
}

impl MapModeDefault {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::MapModeDefault, key, block, Box::new(Self {}));
    }
}

/// The panels whose map mode dropdown can start on a given map mode.
/// Taken from `common/map_mode_defaults/map_mode_defaults.md`.
const MAP_MODE_LISTS: &[&str] = &[
    "budget",
    "buildings",
    "country",
    "goods",
    "market",
    "military",
    "power_bloc",
    "diplomacy",
    "society",
    "population",
    "strategic_region",
];

/// The lens tabs that can show a given map mode while open.
/// Taken from `common/map_mode_defaults/map_mode_defaults.md`.
const LENS_TABS: &[&str] = &[
    "decrees",
    "state_actions",
    "development",
    "agriculture",
    "resources",
    "urban",
    "interests",
    "diplomatic_plays",
    "diplomatic_actions",
    "diplomatic_overlord_actions",
    "diplomatic_subjects_actions",
    "treaty_articles",
    "military",
];

impl DbKind for MapModeDefault {
    fn validate(&self, _key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);

        vd.req_field("map_mode");
        vd.field_item("map_mode", Item::MapMode);
        vd.field_list_choice("map_mode_lists", MAP_MODE_LISTS);
        vd.field_list_choice("lens_tabs", LENS_TABS);
    }
}
