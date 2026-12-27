//! Victoria 3 specific [`Item`] functions

use crate::item::Item;

/// Returns whether an item type uses the REPLACE/INJECT/CREATE prefixes.
pub fn injectable(itype: Item) -> bool {
    matches!(
        itype,
        Item::AcceptanceStatus
                | Item::Achievement
                | Item::AiStrategy
                | Item::AlertGroup
                | Item::Alert
                | Item::Amendment
                | Item::BattleCondition
                | Item::BuildingGroup
                | Item::BuildingType
                | Item::BuyPackage
                | Item::CharacterInteraction
                | Item::CharacterRole
                | Item::CharacterTemplate
                | Item::CharacterTrait
                | Item::CohesionLevel
                | Item::CombatUnitExperienceLevel
                | Item::CombatUnitGroup
                | Item::CombatUnit
                | Item::CommanderOrder
                | Item::CommanderRank
                | Item::CompanyCharterType
                | Item::CompanyType
                | Item::CountryCreation
                | Item::Country
                | Item::CountryFormation
                | Item::CountryRank
                | Item::CountryType
                | Item::CultureGraphics
                | Item::Culture
                | Item::Decision
                | Item::Decree
                | Item::DiplomaticAction
                | Item::DiplomaticCatalystCategory
                | Item::DiplomaticCatalyst
                | Item::DiplomaticPlay
                | Item::DiscriminationTraitGroup
                | Item::DiscriminationTrait
                | Item::Dna
                | Item::DynamicCompanyName
                | Item::DynamicCountryMapColor
                | Item::DynamicCountryName
                | Item::DynamicTreatyName
                | Item::Ethnicity
                | Item::FlagDefinition
                | Item::GameConcept
                | Item::GeneCategory
                | Item::GeographicRegion
                | Item::Goods
                | Item::GovernmentType
                | Item::HarvestConditionType
                | Item::Ideology
                | Item::Institution
                | Item::InterestGroupTrait
                | Item::InterestGroup
                | Item::JournalEntry
                | Item::JournalEntryGroup
                | Item::TerrainLabel
                | Item::LawGroup
                | Item::LawType
                | Item::LegitimacyLevel
                | Item::LibertyDesireLevel
                | Item::MilitaryFormationFlag
                | Item::MobilizationOptionGroup
                | Item::MobilizationOption
                | Item::ModifierTypeDefinition
                | Item::ObjectiveSubgoalCategory
                | Item::ObjectiveSubgoal
                | Item::Objective
                | Item::Party
                | Item::PoliticalLobby
                | Item::PoliticalLobbyAppeasement
                | Item::PoliticalMovement
                | Item::PoliticalMovementCategory
                | Item::PoliticalMovementPopSupport
                | Item::PopNeed
                | Item::PopType
                | Item::PowerBlocCoaPiece
                | Item::PowerBlocIdentity
                | Item::PowerBlocMapTexture
                | Item::PowerBlocName
                | Item::PrincipleGroup
                | Item::Principle
                | Item::PrestigeGoods
                | Item::ProductionMethodGroup
                | Item::ProductionMethod
                | Item::ProposalType
                | Item::Religion
                | Item::ScriptValue
                | Item::ScriptedButton
                | Item::ScriptedEffect
                | Item::ScriptedGui
                | Item::ScriptedList
                | Item::ScriptedModifier
                | Item::ScriptedProgressBar
                | Item::ScriptedRule
                | Item::ScriptedTrigger
                | Item::SocialClass
                | Item::SocialHierarchy
                | Item::StateTrait
                | Item::StrategicRegion
                | Item::SubjectType
                | Item::Technology
                | Item::Terrain
                | Item::TerrainManipulator
                | Item::Theme
                | Item::TreatyArticle
                | Item::TutorialLessonChain
                | Item::TutorialLesson
                | Item::WarGoalType
                | Item::ArmyDiorama
                | Item::CityBuildingVfx
                | Item::FleetDiorama
                | Item::Accessory
                | Item::PortraitModifierGroup
                | Item::Music
                | Item::MusicPlayerCategory
                // undocumented, but accepted by the game
                | Item::AiRegionalObjectiveType
                | Item::AiShipCategory
                | Item::AiStrategicRegionStanceType
                | Item::AirGraphics
                | Item::CityCenterpiece
                | Item::CityGraphicsType
                | Item::CityVfx
                | Item::CustomLocalization
                | Item::EffectLocalization
                | Item::FleetEntity
                | Item::FrontGraphics
                | Item::GameRule
                | Item::GradientBorderSettings
                | Item::InterestTierType
                | Item::MapInteractionType
                | Item::MapMode
                | Item::MapModeDefault
                | Item::MapNotificationType
                | Item::MediaAlias
                | Item::Message
                | Item::Modifier
                | Item::NavalBattleCondition
                | Item::NavalMissionType
                | Item::PortraitAnimation
                | Item::PortraitCamera
                | Item::PortraitEnvironment
                | Item::RegionalExilePool
                | Item::ShipGroup
                | Item::ShipModification
                | Item::ShipModificationSlot
                | Item::ShipNameDefinition
                | Item::ShipType
                | Item::ShipVeterancyLevel
                | Item::StraitDefinition
                | Item::TechnologyEra
                | Item::TriggerLocalization
    )
}

const TAX_MODIFIERS: [&[&str]; 5] = [
    &["tax_modifier_very_low"],
    &["tax_modifier_low"],
    &["tax_modifier_medium"],
    &["tax_modifier_high"],
    &["tax_modifier_very_high"],
];

/// Returns the paths to the modifier blocks of an injectable item type, for checking the values
/// that an `INJECT:` sums. Each path is a sequence of field names leading from the item's block to
/// a modifier block. The empty path means the item's block is itself a modifier block.
///
/// These are the modifier blocks that the item validators accept multiple times
/// (`multi_field_validated_block`), because injecting adds another instance of the field.
pub fn modifier_block_paths(itype: Item) -> &'static [&'static [&'static str]] {
    match itype {
        Item::Modifier => &[&[]],
        Item::Amendment => &[
            &["modifier"],
            &["sponsor_modifier"],
            TAX_MODIFIERS[0],
            TAX_MODIFIERS[1],
            TAX_MODIFIERS[2],
            TAX_MODIFIERS[3],
            TAX_MODIFIERS[4],
            &["institution_modifier"],
        ],
        Item::BattleCondition
        | Item::CohesionLevel
        | Item::CountryRank
        | Item::Decree
        | Item::HarvestConditionType
        | Item::Institution
        | Item::InterestGroupTrait
        | Item::LegitimacyLevel
        | Item::LibertyDesireLevel
        | Item::StateTrait
        | Item::Technology
        | Item::TerrainLabel => &[&["modifier"]],
        Item::BuildingType => &[&["construction_modifier"]],
        Item::CharacterRole => &[&["character_modifier"]],
        Item::CharacterTrait => &[
            &["character_modifier"],
            &["command_modifier"],
            &["country_modifier"],
            &["agitator_modifier"],
            &["interest_group_modifier"],
            &["executive_modifier"],
        ],
        Item::CombatUnit => &[&["battle_modifier"], &["upkeep_modifier"], &["formation_modifier"]],
        Item::CombatUnitExperienceLevel => &[&["unit_modifier"]],
        Item::CommanderRank => &[
            &["character_modifier"],
            &["general_modifier"],
            &["admiral_modifier"],
            &["country_modifier"],
            &["interest_group_modifier"],
        ],
        Item::CompanyType => &[&["prosperity_modifier"]],
        Item::DiplomaticAction => &[
            &["pact", "first_modifier"],
            &["pact", "second_modifier"],
            &["pact", "first_foreign_pro_country_lobby_member_modifier"],
            &["pact", "first_foreign_anti_country_lobby_member_modifier"],
            &["pact", "second_foreign_pro_country_lobby_member_modifier"],
            &["pact", "second_foreign_anti_country_lobby_member_modifier"],
        ],
        Item::LawType => &[
            &["modifier"],
            &["acceptance_modifier"],
            &["institution_modifier"],
            TAX_MODIFIERS[0],
            TAX_MODIFIERS[1],
            TAX_MODIFIERS[2],
            TAX_MODIFIERS[3],
            TAX_MODIFIERS[4],
        ],
        Item::MobilizationOption => {
            &[&["upkeep_modifier"], &["upkeep_modifier_unscaled"], &["unit_modifier"]]
        }
        Item::PowerBlocIdentity => &[
            &["power_bloc_modifier"],
            &["member_modifier"],
            &["leader_modifier"],
            &["non_leader_modifier"],
        ],
        Item::Principle => &[
            &["power_bloc_modifier"],
            &["member_modifier"],
            &["leader_modifier"],
            &["non_leader_modifier"],
            &["institution_modifier"],
        ],
        Item::ProductionMethod => &[
            &["country_modifiers", "workforce_scaled"],
            &["country_modifiers", "level_scaled"],
            &["country_modifiers", "throughput_scaled"],
            &["country_modifiers", "unscaled"],
            &["state_modifiers", "workforce_scaled"],
            &["state_modifiers", "level_scaled"],
            &["state_modifiers", "throughput_scaled"],
            &["state_modifiers", "unscaled"],
            &["building_modifiers", "workforce_scaled"],
            &["building_modifiers", "level_scaled"],
            &["building_modifiers", "throughput_scaled"],
            &["building_modifiers", "unscaled"],
        ],
        Item::TreatyArticle => &[&["source_modifier"], &["target_modifier"], &["mutual_modifier"]],
        _ => &[],
    }
}
