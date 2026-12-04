//! JSON export of Stygian Onslaught battle records.

use std::collections::HashMap;

use anyhow::{Result, anyhow};
use chrono::{DateTime, Local, SecondsFormat};
use serde::Serialize;

use super::{Item, PlayerData};
use crate::good;
use crate::stygian::{AvatarBuild, Battle, CurrentBuilds, Member, Record, StygianHistory};

const FORMAT: &str = "StygianOnslaughtHistory";
const VERSION: u32 = 1;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Export {
    format: &'static str,
    version: u32,
    source: &'static str,
    exported_at: String,
    uid: Option<u32>,
    solo: Vec<ExportRecord>,
    coop: Vec<ExportRecord>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportRecord {
    schedule_id: u32,
    difficulty: u32,
    total_time: u32,
    cleared_at: Option<String>,
    players: Vec<ExportPlayer>,
    battles: Vec<ExportBattle>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportPlayer {
    uid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    nickname: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportBattle {
    battlefield: u32,
    battle_time: u32,
    strongest_single_strike: DamageStat,
    highest_total_damage: DamageStat,
    teams: Vec<ExportTeam>,
    /// Gear the team had equipped that couldn't be tied to one character.
    /// Absent for co-op, which has no gear data.
    #[serde(skip_serializing_if = "Option::is_none")]
    unassigned_gear: Option<UnassignedGear>,
    /// Gear the team had equipped that is no longer in the inventory.
    #[serde(skip_serializing_if = "Option::is_none")]
    missing_gear_count: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DamageStat {
    character: Option<String>,
    avatar_id: u32,
    value: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportTeam {
    uid: u32,
    characters: Vec<ExportCharacter>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportCharacter {
    key: Option<String>,
    avatar_id: u32,
    level: u32,
    constellation: u32,
    element: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    costume_id: Option<u32>,
    /// Only known for the current cycle, from the game's build snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    ascension: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    talent: Option<good::TalentLevel>,
    weapon: Option<GearWeapon>,
    artifacts: Vec<GearArtifact>,
}

/// How a piece of gear was tied to a character.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
enum Attribution {
    /// From the game's build snapshot of the current cycle: exact, with the
    /// stats the item had at the time.
    Snapshot,
    /// The item is currently equipped on this character.
    Equipped,
    /// The only item of its slot left over and the only character missing
    /// that slot.
    Deduced,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GearWeapon {
    key: String,
    level: u32,
    ascension: u32,
    refinement: u32,
    rarity: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    attribution: Option<Attribution>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GearArtifact {
    set_key: String,
    slot_key: String,
    level: u32,
    rarity: u32,
    main_stat_key: String,
    substats: Vec<good::Substat>,
    total_rolls: u32,
    astral_mark: bool,
    elixir_crafted: bool,
    unactivated_substats: Vec<good::Substat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attribution: Option<Attribution>,
}

#[derive(Default, Serialize)]
struct UnassignedGear {
    weapons: Vec<GearWeapon>,
    artifacts: Vec<GearArtifact>,
}

enum Gear {
    Weapon(GearWeapon),
    Artifact(GearArtifact),
}

impl Gear {
    fn slot(&self) -> &str {
        match self {
            Gear::Weapon(_) => "weapon",
            Gear::Artifact(a) => &a.slot_key,
        }
    }
}

fn element_name(element: u32) -> Option<&'static str> {
    match element {
        1 => Some("Pyro"),
        2 => Some("Hydro"),
        3 => Some("Dendro"),
        4 => Some("Electro"),
        5 => Some("Cryo"),
        7 => Some("Anemo"),
        8 => Some("Geo"),
        _ => None,
    }
}

fn timestamp_ms(ms: u64) -> Option<String> {
    let ms = i64::try_from(ms).ok().filter(|ms| *ms > 0)?;
    DateTime::from_timestamp_millis(ms).map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true))
}

impl PlayerData {
    pub fn process_stygian(&mut self, history: StygianHistory) {
        self.stygian = Some(history);
    }

    pub fn export_stygian(&self) -> Result<String> {
        let history = self
            .stygian
            .as_ref()
            .ok_or_else(|| anyhow!("No Stygian Onslaught records captured yet"))?;
        let items: HashMap<u64, &Item> = self.items.iter().map(|i| (i.guid, i)).collect();

        let uid = history
            .solo
            .iter()
            .chain(&history.coop)
            .flat_map(|r| r.battles.iter().flat_map(|b| &b.teams))
            .map(|t| t.uid)
            .find(|uid| *uid != 0);

        let export = Export {
            format: FORMAT,
            version: VERSION,
            source: "Irminsul",
            exported_at: Local::now().to_rfc3339_opts(SecondsFormat::Secs, false),
            uid,
            solo: history
                .solo
                .iter()
                .map(|r| {
                    let builds = history
                        .current_builds
                        .as_ref()
                        .filter(|b| b.schedule_id == r.schedule_id);
                    self.export_record(r, builds, &items)
                })
                .collect(),
            coop: history
                .coop
                .iter()
                .map(|r| self.export_record(r, None, &items))
                .collect(),
        };
        Ok(serde_json::to_string_pretty(&export)?)
    }

    fn export_record(
        &self,
        record: &Record,
        builds: Option<&CurrentBuilds>,
        items: &HashMap<u64, &Item>,
    ) -> ExportRecord {
        ExportRecord {
            schedule_id: record.schedule_id,
            difficulty: record.difficulty,
            total_time: record.battles.iter().map(|b| b.battle_time).sum(),
            cleared_at: timestamp_ms(record.cleared_at_ms),
            players: record
                .players
                .iter()
                .map(|p| ExportPlayer {
                    uid: p.uid,
                    nickname: p.nickname.clone(),
                })
                .collect(),
            battles: record
                .battles
                .iter()
                .map(|battle| {
                    let snapshot = builds
                        .and_then(|b| b.battles.get(battle.battlefield.checked_sub(1)? as usize));
                    self.export_battle(battle, snapshot.map(Vec::as_slice), items)
                })
                .collect(),
        }
    }

    fn export_battle(
        &self,
        battle: &Battle,
        snapshot: Option<&[AvatarBuild]>,
        items: &HashMap<u64, &Item>,
    ) -> ExportBattle {
        let mut teams: Vec<ExportTeam> = battle
            .teams
            .iter()
            .map(|team| ExportTeam {
                uid: team.uid,
                characters: team.members.iter().map(|m| self.export_member(m)).collect(),
            })
            .collect();

        let mut unassigned_gear = None;
        let mut missing_gear_count = None;
        if let Some(snapshot) = snapshot {
            for character in teams.iter_mut().flat_map(|t| &mut t.characters) {
                if let Some(build) = snapshot.iter().find(|b| b.avatar_id == character.avatar_id) {
                    self.apply_snapshot(character, build);
                }
            }
            missing_gear_count = Some(0);
        } else if !battle.gear_guids.is_empty()
            && let Some(team) = teams.first_mut()
        {
            let (unassigned, missing) = self.attribute_gear(battle, &mut team.characters, items);
            unassigned_gear = Some(unassigned);
            missing_gear_count = Some(missing);
        }

        ExportBattle {
            battlefield: battle.battlefield,
            battle_time: battle.battle_time,
            strongest_single_strike: DamageStat {
                character: self.character_key(battle.strongest_strike_avatar_id, None),
                avatar_id: battle.strongest_strike_avatar_id,
                value: battle.strongest_strike,
            },
            highest_total_damage: DamageStat {
                character: self.character_key(battle.highest_total_avatar_id, None),
                avatar_id: battle.highest_total_avatar_id,
                value: battle.highest_total_damage,
            },
            teams,
            unassigned_gear,
            missing_gear_count,
        }
    }

    fn export_member(&self, member: &Member) -> ExportCharacter {
        let element = element_name(member.element);
        ExportCharacter {
            key: self.character_key(member.avatar_id, element),
            avatar_id: member.avatar_id,
            level: member.level,
            constellation: member.constellation,
            element,
            costume_id: member.costume_id,
            ascension: None,
            talent: None,
            weapon: None,
            artifacts: Vec::new(),
        }
    }

    /// GOOD-style character key.  The Traveler gets their element appended,
    /// as in the GOOD export.
    fn character_key(&self, avatar_id: u32, element: Option<&str>) -> Option<String> {
        let name = self.game_data.get_character(avatar_id).ok()?;
        let mut key = good::to_good_key(name);
        if key == good::TRAVELER_KEY
            && let Some(element) = element
        {
            key.push_str(element);
        }
        Some(key)
    }

    fn apply_snapshot(&self, character: &mut ExportCharacter, build: &AvatarBuild) {
        character.ascension = build.ascension;
        character.talent = Some(self.talent_levels(&build.skill_levels));
        character.weapon = build.weapon.as_ref().and_then(|(item_id, weapon)| {
            self.gear_weapon(*item_id, weapon, Some(Attribution::Snapshot))
        });
        character.artifacts = build
            .artifacts
            .iter()
            .filter_map(|(item_id, artifact)| {
                self.gear_artifact(*item_id, artifact, Some(Attribution::Snapshot))
            })
            .collect();
    }

    fn talent_levels(&self, skill_levels: &[(u32, u32)]) -> good::TalentLevel {
        let mut talent = good::TalentLevel {
            auto: 1,
            skill: 1,
            burst: 1,
        };
        for (id, level) in skill_levels {
            match self.game_data.get_skill_type(*id) {
                Ok(anime_game_data::SkillType::Auto) => talent.auto = *level,
                Ok(anime_game_data::SkillType::Skill) => talent.skill = *level,
                Ok(anime_game_data::SkillType::Burst) => talent.burst = *level,
                Err(_) => (),
            }
        }
        talent
    }

    fn gear_weapon(
        &self,
        item_id: u32,
        weapon: &super::Weapon,
        attribution: Option<Attribution>,
    ) -> Option<GearWeapon> {
        let (weapon, rarity) = self.convert_weapon(item_id, weapon)?;
        Some(GearWeapon {
            key: weapon.key,
            level: weapon.level,
            ascension: weapon.ascension,
            refinement: weapon.refinement,
            rarity,
            attribution,
        })
    }

    fn gear_artifact(
        &self,
        item_id: u32,
        artifact: &super::Reliquary,
        attribution: Option<Attribution>,
    ) -> Option<GearArtifact> {
        let a = self.convert_artifact(item_id, artifact)?;
        Some(GearArtifact {
            set_key: a.set_key,
            slot_key: a.slot_key,
            level: a.level,
            rarity: a.rarity,
            main_stat_key: a.main_stat_key,
            substats: a.substats,
            total_rolls: a.total_rolls,
            astral_mark: a.astral_mark,
            elixir_crafted: a.elixir_crafted,
            unactivated_substats: a.unactivated_substats,
            attribution,
        })
    }

    /// Ties the battle's gear GUIDs to team members using what each item is
    /// equipped on now, then by elimination within each slot.  Returns the
    /// gear left over and how many GUIDs are no longer in the inventory.
    fn attribute_gear(
        &self,
        battle: &Battle,
        characters: &mut [ExportCharacter],
        items: &HashMap<u64, &Item>,
    ) -> (UnassignedGear, u32) {
        let mut missing = 0;
        // (current owner, gear)
        let mut pool: Vec<(Option<u32>, Gear)> = Vec::new();
        for guid in &battle.gear_guids {
            let gear = items.get(guid).filter(|i| i.has_equip()).and_then(|item| {
                let equip = item.equip();
                if equip.has_weapon() {
                    self.gear_weapon(item.item_id, equip.weapon(), None)
                        .map(Gear::Weapon)
                } else if equip.has_reliquary() {
                    self.gear_artifact(item.item_id, equip.reliquary(), None)
                        .map(Gear::Artifact)
                } else {
                    None
                }
            });
            match gear {
                Some(gear) => pool.push((self.character_equip_guid_map.get(guid).copied(), gear)),
                None => missing += 1,
            }
        }

        let has_slot = |c: &ExportCharacter, slot: &str| match slot {
            "weapon" => c.weapon.is_some(),
            slot => c.artifacts.iter().any(|a| a.slot_key == slot),
        };
        let give = |c: &mut ExportCharacter, gear: Gear, attribution: Attribution| match gear {
            Gear::Weapon(mut w) => {
                w.attribution = Some(attribution);
                c.weapon = Some(w);
            }
            Gear::Artifact(mut a) => {
                a.attribution = Some(attribution);
                c.artifacts.push(a);
            }
        };

        // Pass 1: the item is still on one of this team's characters.
        let mut leftover = Vec::new();
        for (owner, gear) in pool {
            let target = owner.and_then(|owner| {
                characters
                    .iter()
                    .position(|c| c.avatar_id == owner && !has_slot(c, gear.slot()))
            });
            match target {
                Some(i) => give(&mut characters[i], gear, Attribution::Equipped),
                None => leftover.push(gear),
            }
        }

        // Pass 2: one item of a slot left and one character missing that slot.
        let mut unassigned = UnassignedGear::default();
        let mut by_slot: HashMap<String, Vec<Gear>> = HashMap::new();
        for gear in leftover {
            by_slot
                .entry(gear.slot().to_string())
                .or_default()
                .push(gear);
        }
        for (slot, mut gears) in by_slot {
            let candidates: Vec<usize> = (0..characters.len())
                .filter(|i| !has_slot(&characters[*i], &slot))
                .collect();
            if gears.len() == 1 && candidates.len() == 1 {
                give(
                    &mut characters[candidates[0]],
                    gears.pop().unwrap(),
                    Attribution::Deduced,
                );
                continue;
            }
            for gear in gears {
                match gear {
                    Gear::Weapon(w) => unassigned.weapons.push(w),
                    Gear::Artifact(a) => unassigned.artifacts.push(a),
                }
            }
        }

        for c in characters.iter_mut() {
            c.artifacts.sort_by_key(|a| slot_order(&a.slot_key));
        }
        unassigned
            .artifacts
            .sort_by_key(|a| slot_order(&a.slot_key));
        (unassigned, missing)
    }
}

fn slot_order(slot: &str) -> u8 {
    match slot {
        "flower" => 0,
        "plume" => 1,
        "sands" => 2,
        "goblet" => 3,
        "circlet" => 4,
        _ => 5,
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use flate2::read::GzDecoder;

    use super::*;
    use crate::stygian::parse_stygian_history;

    fn latest(dir: &Path, command_id: u16) -> Vec<u8> {
        let suffix = format!("-{command_id}.bin");
        let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.to_string_lossy().ends_with(&suffix))
            .collect();
        paths.sort();
        std::fs::read(paths.last().expect("packet not found")).unwrap()
    }

    /// Logged packets start with the packet head; try skipping it.
    fn strip_head<T>(data: &[u8], parse: impl Fn(&[u8]) -> Option<T>) -> T {
        (0..64)
            .find_map(|skip| parse(data.get(skip..)?))
            .expect("couldn't parse packet")
    }

    /// Exports from real packets dumped by "Log raw packets" (7.2 command IDs).
    /// `STYGIAN_LOG_DIR=<packet_log dir> STYGIAN_EXPORT_OUT=<file.json>
    ///  cargo test real_export -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_export() {
        let dir = PathBuf::from(std::env::var("STYGIAN_LOG_DIR").expect("STYGIAN_LOG_DIR"));
        static DATABASE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/game_data.gz"));
        let game_data =
            anime_game_data::AnimeGameData::new_from_reader(GzDecoder::new(DATABASE)).unwrap();
        let mut player_data = PlayerData::new(game_data);

        let items = strip_head(&latest(&dir, 20892), |d| {
            auto_artifactarium::matches_items_all_data_notify(d).filter(|i| i.len() > 100)
        });
        let avatars = strip_head(&latest(&dir, 20143), |d| {
            auto_artifactarium::matches_avatars_all_data_notify(d).filter(|a| a.len() > 10)
        });
        player_data.process_items(&items);
        player_data.process_characters(&avatars);
        player_data.process_stygian(parse_stygian_history(&latest(&dir, 21538)).unwrap());

        let json = player_data.export_stygian().unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let mut counts: HashMap<String, usize> = HashMap::new();
        for record in value["solo"].as_array().unwrap() {
            for battle in record["battles"].as_array().unwrap() {
                for c in battle["teams"][0]["characters"].as_array().unwrap() {
                    let gear = c["artifacts"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .chain(c["weapon"].as_object().map(|_| &c["weapon"]));
                    for g in gear {
                        *counts
                            .entry(g["attribution"].as_str().unwrap().to_string())
                            .or_default() += 1;
                    }
                }
                let u = &battle["unassignedGear"];
                if u.is_object() {
                    *counts.entry("unassigned".into()).or_default() +=
                        u["weapons"].as_array().unwrap().len()
                            + u["artifacts"].as_array().unwrap().len();
                }
                *counts.entry("missing".into()).or_default() +=
                    battle["missingGearCount"].as_u64().unwrap_or(0) as usize;
            }
        }
        println!(
            "{} items, {} avatars, gear: {counts:?}",
            items.len(),
            avatars.len()
        );
        if let Ok(out) = std::env::var("STYGIAN_EXPORT_OUT") {
            std::fs::write(out, &json).unwrap();
        }
    }
}
