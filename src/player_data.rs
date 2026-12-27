use std::collections::HashMap;

use anime_game_data::{AnimeGameData, Property, SkillType};
use anyhow::Result;
pub use auto_artifactarium::Achievement;
pub use auto_artifactarium::r#gen::protos::{AvatarInfo, Item, Reliquary, Weapon};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::good::{self, fake_uninitialized_4th_line};
use crate::stygian::StygianHistory;

mod stygian_export;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ExportSettings {
    pub include_characters: bool,
    pub include_artifacts: bool,
    pub include_weapons: bool,
    pub include_materials: bool,
    pub fake_initialize_4th_line: bool,

    pub min_character_level: u32,
    pub min_character_ascension: u32,
    pub min_character_constellation: u32,

    pub min_artifact_level: u32,
    pub min_artifact_rarity: u32,

    pub min_weapon_level: u32,
    pub min_weapon_refinement: u32,
    pub min_weapon_ascension: u32,
    pub min_weapon_rarity: u32,
}

pub struct PlayerData {
    game_data: AnimeGameData,
    achievements: Vec<Achievement>,
    characters: Vec<AvatarInfo>,
    items: Vec<Item>,
    stygian: Option<StygianHistory>,

    character_equip_guid_map: HashMap<u64, u32>,
}

impl PlayerData {
    pub fn new(game_data: AnimeGameData) -> Self {
        Self {
            game_data,
            achievements: Vec::new(),
            characters: Vec::new(),
            items: Vec::new(),
            stygian: None,
            character_equip_guid_map: HashMap::new(),
        }
    }

    pub fn process_achievements(&mut self, achievements: &[Achievement]) {
        self.achievements = achievements.into();
    }

    pub fn process_characters(&mut self, avatars: &[AvatarInfo]) {
        self.character_equip_guid_map.clear();
        for avatar in avatars {
            for guid in &avatar.equip_guid_list {
                self.character_equip_guid_map
                    .insert(*guid, avatar.avatar_id);
            }
        }
        self.characters = avatars.into();
    }

    pub fn process_items(&mut self, items: &[Item]) {
        self.items = items.into();
    }

    pub fn export_genshin_optimizer(&self, settings: &ExportSettings) -> Result<String> {
        let mut good = good::Good {
            format: "GOOD".to_string(),
            version: 3,
            source: "Irminsul".to_string(),
            characters: Vec::new(),
            artifacts: Vec::new(),
            weapons: Vec::new(),
            materials: HashMap::new(),
        };

        if settings.include_characters {
            good.characters = self.export_genshin_optimizer_characters(settings);
        }

        if settings.include_artifacts {
            good.artifacts = if settings.fake_initialize_4th_line {
                let artifacts = self.export_genshin_optimizer_artifacts(settings);
                fake_uninitialized_4th_line(artifacts)
            } else {
                self.export_genshin_optimizer_artifacts(settings)
            };
        }

        if settings.include_weapons {
            good.weapons = self.export_genshin_optimizer_weapons(settings);
        }

        if settings.include_materials {
            good.materials = self.export_genshin_optimizer_materials();
        }

        let json = serde_json::to_string(&good)?;
        tracing::trace!("{json}");
        Ok(json)
    }

    /// The player's own characters, without trial copies and TPS avatars.
    fn owned_characters(&self) -> impl Iterator<Item = &AvatarInfo> {
        // TPS avatars are not normal characters and are excluded from export.
        let tps_avatar_ids: Vec<u32> = [
            self.game_data.get_tps_avatar_id_female(),
            self.game_data.get_tps_avatar_id_male(),
        ]
        .into_iter()
        .filter_map(Result::ok)
        .collect();

        self.characters.iter().filter(move |character| {
            character.avatar_type == 1 && !tps_avatar_ids.contains(&character.avatar_id)
        })
    }

    pub fn export_genshin_optimizer_characters(
        &self,
        settings: &ExportSettings,
    ) -> Vec<good::Character> {
        self.owned_characters()
            .filter_map(|character| {
                let name = self.game_data.get_character(character.avatar_id).ok()?;
                let level = character.prop_map.get(&4001).map(|prop| prop.val as u32)?;
                let ascension = character.prop_map.get(&1002).map(|prop| prop.val as u32)?;
                let constellation = character.talent_id_list.len() as u32;

                let mut auto = 1;
                let mut skill = 1;
                let mut burst = 1;
                let mut element = None;

                for (id, level) in &character.skill_level_map {
                    let Some(ty) = self.game_data.get_skill_type(*id).ok() else {
                        continue;
                    };
                    match ty {
                        SkillType::Auto => auto = *level,
                        SkillType::Skill => skill = *level,
                        SkillType::Burst => {
                            burst = *level;
                            element = self.game_data.get_skill_element(*id).ok().copied();
                        }
                    }
                }

                if level < settings.min_character_level
                    || ascension < settings.min_character_ascension
                    || constellation < settings.min_character_constellation
                {
                    return None;
                }

                // The Traveler is the only character that can change elements.
                // The GOOD format lets you optionally suffix the Traveler's
                // name with their element (e.g. `TravelerCryo`).
                let mut key = good::to_good_key(name);
                if key == good::TRAVELER_KEY
                    && let Some(element) = element
                {
                    key.push_str(element.as_ref());
                }

                Some(good::Character {
                    key,
                    level,
                    constellation,
                    ascension,
                    talent: good::TalentLevel { auto, skill, burst },
                })
            })
            .collect()
    }

    pub fn round(property: Property, value: f32) -> f32 {
        // The game rounds percentages to 0.1 and non percentages to whole numbers.
        if property.is_percentage() {
            (value * 10.).round() / 10.
        } else {
            value.round()
        }
    }

    pub fn export_genshin_optimizer_artifacts(
        &self,
        settings: &ExportSettings,
    ) -> Vec<good::Artifact> {
        self.items
            .iter()
            .filter_map(|item| {
                if !item.has_equip() {
                    return None;
                }
                let equip = item.equip();
                if !equip.has_reliquary() {
                    return None;
                }
                let artifact = self.convert_artifact(item.item_id, equip.reliquary())?;

                if artifact.level < settings.min_artifact_level
                    || artifact.rarity < settings.min_artifact_rarity
                {
                    return None;
                }

                Some(good::Artifact {
                    location: self.equipped_by_key(item.guid),
                    lock: equip.is_locked,
                    ..artifact
                })
            })
            .collect()
    }

    /// GOOD key of the character that currently has `guid` equipped, or an
    /// empty string.
    fn equipped_by_key(&self, guid: u64) -> String {
        self.character_equip_guid_map
            .get(&guid)
            .and_then(|id| {
                self.game_data
                    .get_character(*id)
                    .ok()
                    .map(|location| good::to_good_key(location).to_string())
            })
            .unwrap_or_default()
    }

    /// Converts an artifact to GOOD form, with an empty `location` and
    /// `lock` unset.
    pub(crate) fn convert_artifact(
        &self,
        item_id: u32,
        artifact: &Reliquary,
    ) -> Option<good::Artifact> {
        let artifact_data = self.game_data.get_artifact(item_id).ok()?;
        let mut substats: IndexMap<Property, (f32, f32)> = IndexMap::new();
        for substat_id in artifact.append_prop_id_list.iter() {
            let Some(substat) = self.game_data.get_affix(*substat_id).ok() else {
                continue;
            };
            let entry = substats
                .entry(substat.property)
                .or_insert((0., substat.value as f32));
            entry.0 += substat.value as f32;
        }
        let substats = substats
            .into_iter()
            .map(|(property, (value, initial_value))| good::Substat {
                key: property.good_name().to_string(),
                value: Self::round(property, value),
                initial_value: Self::round(property, initial_value),
            })
            .collect();
        let unactivated_substats = artifact
            .unactivated_prop_id_list
            .iter()
            .filter_map(|substat_id| {
                let substat = self.game_data.get_affix(*substat_id).ok()?;
                Some(good::Substat {
                    key: substat.property.good_name().to_string(),
                    value: Self::round(substat.property, substat.value as f32),
                    initial_value: Self::round(substat.property, substat.value as f32),
                })
            })
            .collect();
        let main_stat_key = self
            .game_data
            .get_property(artifact.main_prop_id)
            .ok()?
            .good_name()
            .to_string();

        Some(good::Artifact {
            set_key: good::to_good_key(&artifact_data.set),
            slot_key: artifact_data.slot.good_name().to_string(),
            level: artifact.level.saturating_sub(1),
            rarity: artifact_data.rarity,
            main_stat_key,
            location: String::new(),
            lock: false,
            substats,
            total_rolls: artifact.append_prop_id_list.len() as u32,
            astral_mark: artifact.starred,
            elixir_crafted: !artifact.elixer_choices.is_empty(),
            unactivated_substats,
        })
    }

    pub fn export_genshin_optimizer_weapons(&self, settings: &ExportSettings) -> Vec<good::Weapon> {
        self.items
            .iter()
            .filter_map(|item| {
                if !item.has_equip() {
                    return None;
                }
                let equip = item.equip();
                if !equip.has_weapon() {
                    return None;
                }
                let (weapon, rarity) = self.convert_weapon(item.item_id, equip.weapon())?;

                if weapon.level < settings.min_weapon_level
                    || weapon.refinement < settings.min_weapon_refinement
                    || weapon.ascension < settings.min_weapon_ascension
                    || rarity < settings.min_weapon_rarity
                {
                    return None;
                }

                Some(good::Weapon {
                    location: self.equipped_by_key(item.guid),
                    lock: equip.is_locked,
                    ..weapon
                })
            })
            .collect()
    }

    /// Converts a weapon to GOOD form, with an empty `location` and `lock`
    /// unset.  Also returns the weapon's rarity.
    pub(crate) fn convert_weapon(
        &self,
        item_id: u32,
        weapon: &Weapon,
    ) -> Option<(good::Weapon, u32)> {
        let weapon_data = self.game_data.get_weapon(item_id).ok()?;
        let refinement = weapon
            .affix_map
            .values()
            .cloned()
            .next()
            .unwrap_or_default()
            + 1;

        Some((
            good::Weapon {
                key: good::to_good_key(&weapon_data.name),
                level: weapon.level,
                ascension: weapon.promote_level,
                refinement,
                location: String::new(),
                lock: false,
            },
            weapon_data.rarity,
        ))
    }

    pub fn export_genshin_optimizer_materials(&self) -> HashMap<String, u32> {
        self.items
            .iter()
            .filter_map(|item| {
                if !item.has_material() {
                    return None;
                }
                let material = item.material();
                let name = self.game_data.get_material(item.item_id).ok()?;

                Some((good::to_good_key(name), material.count))
            })
            .collect()
    }
}
