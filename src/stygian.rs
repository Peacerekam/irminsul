//! Stygian Onslaught battle records.
//!
//! The game sends the whole history in one response when the player opens
//! the "Battle Records Review" screen.  Command IDs and the outermost field
//! numbers are reshuffled every patch, so the packet is recognised by the shape
//! of its contents instead.  The inner field numbers used below were stable
//! when this was written; see `tools/STYGIAN_PROTOCOL.md` for the layout.

use auto_artifactarium::GameCommand;
pub use auto_artifactarium::r#gen::protos::{Reliquary, Weapon};

/// Character IDs are 10000002..10000NNN.  Leave room for new characters.
const AVATAR_ID_RANGE: std::ops::RangeInclusive<u64> = 10_000_000..=10_009_999;

/// Commands smaller than this can't hold even one record.
const MIN_PACKET_LEN: usize = 200;

#[derive(Clone, Debug, Default)]
pub struct StygianHistory {
    pub solo: Vec<Record>,
    pub coop: Vec<Record>,
    /// Full builds of the characters used in the current cycle's best solo
    /// run, as they were when it was set.
    pub current_builds: Option<CurrentBuilds>,
    /// Per cycle, the characters granted "Eminence": every character the
    /// player has cleared that cycle's Dire difficulty with, across all runs.
    pub eminence: Vec<Eminence>,
}

#[derive(Clone, Debug, Default)]
pub struct Eminence {
    pub schedule_id: u32,
    pub avatar_ids: Vec<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct Record {
    pub schedule_id: u32,
    pub difficulty: u32,
    /// When the best run was set, in Unix milliseconds.
    pub cleared_at_ms: u64,
    pub players: Vec<Player>,
    pub battles: Vec<Battle>,
}

#[derive(Clone, Debug, Default)]
pub struct Player {
    pub uid: u32,
    pub nickname: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Battle {
    pub battlefield: u32,
    pub battle_time: u32,
    pub strongest_strike_avatar_id: u32,
    pub strongest_strike: u64,
    pub highest_total_avatar_id: u32,
    pub highest_total_damage: u64,
    /// One team per player: one in solo, two in co-op.
    pub teams: Vec<Team>,
    /// GUIDs of the weapons and artifacts the team had equipped, sorted by
    /// GUID, so they don't say which character wore what.  Solo only.
    pub gear_guids: Vec<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct Team {
    pub uid: u32,
    pub members: Vec<Member>,
}

#[derive(Clone, Debug, Default)]
pub struct Member {
    pub avatar_id: u32,
    pub level: u32,
    pub constellation: u32,
    /// Game element ID: 1 Pyro, 2 Hydro, 3 Dendro, 4 Electro, 5 Cryo, 7 Anemo, 8 Geo.
    pub element: u32,
    pub costume_id: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct CurrentBuilds {
    pub schedule_id: u32,
    /// One entry per battlefield, in battlefield order.
    pub battles: Vec<Vec<AvatarBuild>>,
}

#[derive(Clone, Debug, Default)]
pub struct AvatarBuild {
    pub avatar_id: u32,
    pub ascension: Option<u32>,
    /// Skill ID to base talent level.
    pub skill_levels: Vec<(u32, u32)>,
    pub artifacts: Vec<(u32, Reliquary)>,
    pub weapon: Option<(u32, Weapon)>,
}

/// A packet holding Stygian Onslaught records.
#[derive(Clone, Debug)]
pub enum StygianPacket {
    /// The player's own history, from their "Battle Records Review" screen.
    Own(StygianHistory),
    /// Another player's records, opened from their profile (e.g. a friend's).
    /// The records have the same shape as the player's own, so they must
    /// never replace them.
    Other { uid: u32 },
}

/// Returns the Stygian Onslaught records if `command` carries them.
pub fn matches_stygian_packet(command: &GameCommand) -> Option<StygianPacket> {
    // `proto_data` is the packet head followed by the body.
    let body = command
        .proto_data
        .get(command.header_len as usize..)
        .unwrap_or(&command.proto_data);
    parse_stygian_packet(body)
}

pub fn parse_stygian_packet(data: &[u8]) -> Option<StygianPacket> {
    if data.len() < MIN_PACKET_LEN {
        return None;
    }
    let top = Msg::parse(data)?;
    let (container_index, history) = top.fields.iter().enumerate().find_map(|(i, f)| {
        let history = parse_history_container(&f.as_message()?)?;
        Some((i, history))
    })?;

    // Another player's records come with their profile card next to the
    // history, which names them by UID.  The player's own history never
    // names its owner outside the records, so a sibling message carrying a
    // UID from the records means these are someone else's.
    let record_uids = history.record_uids();
    let viewed_uid = top
        .fields
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != container_index)
        .filter_map(|(_, f)| f.as_message())
        .find_map(|sibling| {
            sibling.fields.iter().find_map(|f| match f.value {
                Value::Varint(v) => u32::try_from(v)
                    .ok()
                    .filter(|uid| record_uids.contains(uid)),
                _ => None,
            })
        });

    Some(match viewed_uid {
        Some(uid) => StygianPacket::Other { uid },
        None => StygianPacket::Own(history),
    })
}

impl StygianHistory {
    /// Every non-zero UID named by the records' players and teams.
    fn record_uids(&self) -> std::collections::HashSet<u32> {
        self.solo
            .iter()
            .chain(&self.coop)
            .flat_map(|r| {
                r.players
                    .iter()
                    .map(|p| p.uid)
                    .chain(r.battles.iter().flat_map(|b| b.teams.iter().map(|t| t.uid)))
            })
            .filter(|uid| *uid != 0)
            .collect()
    }
}

fn parse_history_container(container: &Msg) -> Option<StygianHistory> {
    let mut history = StygianHistory::default();
    for child in container.fields.iter().filter_map(|f| f.as_message()) {
        if let Some(record) = parse_record(&child) {
            if record.battles.iter().any(|b| b.teams.len() > 1) || record.players.len() > 1 {
                history.coop.push(record);
            } else {
                history.solo.push(record);
            }
        } else if let Some(eminence) = parse_eminence(&child) {
            history.eminence.push(eminence);
        } else if history.current_builds.is_none() {
            history.current_builds = parse_current_builds(&child);
        }
    }

    if history.solo.is_empty() && history.coop.is_empty() {
        return None;
    }
    history
        .solo
        .sort_by_key(|r| std::cmp::Reverse(r.schedule_id));
    history
        .coop
        .sort_by_key(|r| std::cmp::Reverse(r.schedule_id));
    history
        .eminence
        .sort_by_key(|e| std::cmp::Reverse(e.schedule_id));
    Some(history)
}

fn parse_record(m: &Msg) -> Option<Record> {
    let schedule_id = m.varint(11)? as u32;
    let battle_msgs = m.messages(10);
    if battle_msgs.is_empty() || battle_msgs.len() > 3 {
        return None;
    }
    let mut battles = battle_msgs
        .iter()
        .map(parse_battle)
        .collect::<Option<Vec<_>>>()?;
    battles.sort_by_key(|b| b.battlefield);

    let players = m
        .messages(7)
        .iter()
        .filter_map(|p| {
            Some(Player {
                uid: p.varint(13)? as u32,
                nickname: p.string(11),
            })
        })
        .collect();

    Some(Record {
        schedule_id,
        difficulty: m.varint(15).unwrap_or(0) as u32,
        cleared_at_ms: m.fixed64(6).unwrap_or(0),
        players,
        battles,
    })
}

fn parse_battle(b: &Msg) -> Option<Battle> {
    let battlefield = b.varint(15)?;
    let battle_time = b.varint(3)?;
    if !(1..=3).contains(&battlefield) || !(1..=10_000).contains(&battle_time) {
        return None;
    }

    let best = b.message(4)?;
    let strongest_strike_avatar_id = avatar_id(best.varint(3)?)?;
    let highest_total_avatar_id = avatar_id(best.varint(8)?)?;

    let teams = b
        .messages(9)
        .iter()
        .map(|t| {
            let members = t
                .messages(6)
                .iter()
                .map(parse_member)
                .collect::<Option<Vec<_>>>()?;
            Some(Team {
                uid: t.varint(13).unwrap_or(0) as u32,
                members,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    if teams.iter().all(|t| t.members.is_empty()) {
        return None;
    }

    Some(Battle {
        battlefield: battlefield as u32,
        battle_time: battle_time as u32,
        strongest_strike_avatar_id,
        strongest_strike: best.varint(12).unwrap_or(0),
        highest_total_avatar_id,
        highest_total_damage: best.varint(10).unwrap_or(0),
        teams,
        gear_guids: b.packed_varints(13),
    })
}

fn parse_member(m: &Msg) -> Option<Member> {
    Some(Member {
        avatar_id: avatar_id(m.varint(1)?)?,
        level: m.varint(2).unwrap_or(0) as u32,
        constellation: m.varint(4).unwrap_or(0) as u32,
        element: m.varint(5).unwrap_or(0) as u32,
        costume_id: m.varint(3).map(|v| v as u32),
    })
}

/// `{ 1: repeated { 1: ?, 8: avatar_id, 13: ? }, 13: schedule_id }`.
fn parse_eminence(m: &Msg) -> Option<Eminence> {
    let schedule_id = m.varint(13)? as u32;
    let entries = m.messages(1);
    if entries.is_empty() || m.with_number(1).count() != entries.len() {
        return None;
    }
    let mut avatar_ids = entries
        .iter()
        .map(|e| avatar_id(e.varint(8)?))
        .collect::<Option<Vec<_>>>()?;
    avatar_ids.sort_unstable();
    avatar_ids.dedup();
    Some(Eminence {
        schedule_id,
        avatar_ids,
    })
}

fn parse_current_builds(m: &Msg) -> Option<CurrentBuilds> {
    let schedule_id = m.varint(4)? as u32;
    let battles = m
        .messages(12)
        .iter()
        .map(|battle| battle.messages(3).iter().map(parse_avatar_build).collect())
        .collect::<Option<Vec<Vec<_>>>>()?;
    if battles.is_empty() || battles.iter().any(|b| b.is_empty()) {
        return None;
    }
    Some(CurrentBuilds {
        schedule_id,
        battles,
    })
}

fn parse_avatar_build(m: &Msg) -> Option<AvatarBuild> {
    let avatar_id = avatar_id(m.varint(1)?)?;

    // Property map entries: { 1: property type, 2: PropValue { 1: type, 2: ival, 4: val } }.
    let prop = |ty: u64| {
        m.messages(2).iter().find_map(|entry| {
            if entry.varint(1)? != ty {
                return None;
            }
            let value = entry.message(2)?;
            Some(value.varint(4).or_else(|| value.varint(2)).unwrap_or(0) as u32)
        })
    };

    let skill_levels = m
        .messages(8)
        .iter()
        .filter_map(|e| Some((e.varint(1)? as u32, e.varint(2).unwrap_or(0) as u32)))
        .collect();

    let mut artifacts = Vec::new();
    let mut weapon = None;
    for equip in m.messages(10) {
        let Some(item_id) = equip.varint(1) else {
            continue;
        };
        if let Some(r) = equip.message(2) {
            artifacts.push((item_id as u32, parse_reliquary(&r)));
        } else if let Some(w) = equip.message(3) {
            weapon = Some((item_id as u32, parse_weapon(&w)));
        }
    }

    Some(AvatarBuild {
        avatar_id,
        ascension: prop(1002),
        skill_levels,
        artifacts,
        weapon,
    })
}

fn parse_reliquary(m: &Msg) -> Reliquary {
    let mut r = Reliquary::new();
    r.level = m.varint(1).unwrap_or(0) as u32;
    r.exp = m.varint(2).unwrap_or(0) as u32;
    r.promote_level = m.varint(3).unwrap_or(0) as u32;
    r.main_prop_id = m.varint(4).unwrap_or(0) as u32;
    r.append_prop_id_list = m.packed_varints(5).into_iter().map(|v| v as u32).collect();
    r.starred = m.varint(6).unwrap_or(0) != 0;
    r.elixer_choices = m.packed_varints(7).into_iter().map(|v| v as u32).collect();
    r.unactivated_prop_id_list = m.packed_varints(8).into_iter().map(|v| v as u32).collect();
    r
}

fn parse_weapon(m: &Msg) -> Weapon {
    let mut w = Weapon::new();
    w.level = m.varint(1).unwrap_or(0) as u32;
    w.exp = m.varint(2).unwrap_or(0) as u32;
    w.promote_level = m.varint(3).unwrap_or(0) as u32;
    for entry in m.messages(4) {
        if let Some(key) = entry.varint(1) {
            w.affix_map
                .insert(key as u32, entry.varint(2).unwrap_or(0) as u32);
        }
    }
    w
}

fn avatar_id(value: u64) -> Option<u32> {
    AVATAR_ID_RANGE.contains(&value).then_some(value as u32)
}

// ---------------------------------------------------------------------------
// Minimal schema-less protobuf reader.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Value<'a> {
    Varint(u64),
    Fixed64(u64),
    Fixed32,
    Bytes(&'a [u8]),
}

#[derive(Clone, Copy, Debug)]
struct Field<'a> {
    number: u32,
    value: Value<'a>,
}

impl<'a> Field<'a> {
    fn as_message(&self) -> Option<Msg<'a>> {
        match self.value {
            Value::Bytes(bytes) => Msg::parse(bytes),
            _ => None,
        }
    }
}

/// One level of a protobuf message.  Nested messages are parsed on demand.
#[derive(Clone, Debug)]
struct Msg<'a> {
    fields: Vec<Field<'a>>,
}

impl<'a> Msg<'a> {
    /// Parses `buf` as a message, or returns `None` if it isn't valid protobuf.
    fn parse(buf: &'a [u8]) -> Option<Self> {
        let mut fields = Vec::new();
        let mut pos = 0;
        while pos < buf.len() {
            let key = read_varint(buf, &mut pos)?;
            let number = u32::try_from(key >> 3).ok()?;
            if number == 0 || number > (1 << 29) - 1 {
                return None;
            }
            let value = match key & 7 {
                0 => Value::Varint(read_varint(buf, &mut pos)?),
                1 => {
                    let bytes = buf.get(pos..pos + 8)?;
                    pos += 8;
                    Value::Fixed64(u64::from_le_bytes(bytes.try_into().ok()?))
                }
                2 => {
                    let len = usize::try_from(read_varint(buf, &mut pos)?).ok()?;
                    let bytes = buf.get(pos..pos.checked_add(len)?)?;
                    pos += len;
                    Value::Bytes(bytes)
                }
                5 => {
                    buf.get(pos..pos + 4)?;
                    pos += 4;
                    Value::Fixed32
                }
                _ => return None,
            };
            fields.push(Field { number, value });
        }
        Some(Self { fields })
    }

    fn with_number(&self, number: u32) -> impl Iterator<Item = &Field<'a>> {
        self.fields.iter().filter(move |f| f.number == number)
    }

    /// The last varint with this field number, as protobuf merges scalars.
    fn varint(&self, number: u32) -> Option<u64> {
        self.with_number(number)
            .filter_map(|f| match f.value {
                Value::Varint(v) => Some(v),
                _ => None,
            })
            .last()
    }

    fn fixed64(&self, number: u32) -> Option<u64> {
        self.with_number(number)
            .filter_map(|f| match f.value {
                Value::Fixed64(v) => Some(v),
                _ => None,
            })
            .last()
    }

    fn string(&self, number: u32) -> Option<String> {
        self.with_number(number)
            .filter_map(|f| match f.value {
                Value::Bytes(b) => std::str::from_utf8(b).ok().map(str::to_string),
                _ => None,
            })
            .last()
    }

    fn message(&self, number: u32) -> Option<Msg<'a>> {
        self.with_number(number)
            .filter_map(Field::as_message)
            .last()
    }

    fn messages(&self, number: u32) -> Vec<Msg<'a>> {
        self.with_number(number)
            .filter_map(Field::as_message)
            .collect()
    }

    /// A repeated integer field, either packed or one value per field.
    fn packed_varints(&self, number: u32) -> Vec<u64> {
        let mut out = Vec::new();
        for f in self.with_number(number) {
            match f.value {
                Value::Varint(v) => out.push(v),
                Value::Bytes(bytes) => {
                    let mut pos = 0;
                    while pos < bytes.len() {
                        match read_varint(bytes, &mut pos) {
                            Some(v) => out.push(v),
                            None => break,
                        }
                    }
                }
                _ => (),
            }
        }
        out
    }
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut result = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *buf.get(*pos)?;
        *pos += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(result);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }

    fn vfield(number: u32, v: u64) -> Vec<u8> {
        let mut out = varint(u64::from(number) << 3);
        out.extend(varint(v));
        out
    }

    fn mfield(number: u32, data: &[u8]) -> Vec<u8> {
        let mut out = varint(u64::from(number) << 3 | 2);
        out.extend(varint(data.len() as u64));
        out.extend_from_slice(data);
        out
    }

    fn member(avatar_id: u64, constellation: u64) -> Vec<u8> {
        [
            vfield(1, avatar_id),
            vfield(2, 90),
            vfield(4, constellation),
            vfield(5, 5),
        ]
        .concat()
    }

    fn battle(index: u64, time: u64, uids: &[u64]) -> Vec<u8> {
        let best = [
            vfield(3, 10000114),
            vfield(8, 10000114),
            vfield(10, 18579802),
            vfield(12, 352033),
        ]
        .concat();
        let mut out = [vfield(1, 1), vfield(3, time), mfield(4, &best)].concat();
        for uid in uids {
            let team = [
                mfield(6, &member(10000114, 2)),
                mfield(6, &member(10000089, 2)),
                vfield(13, *uid),
            ]
            .concat();
            out.extend(mfield(9, &team));
        }
        let guids: Vec<u8> = [3, 1, 2].iter().flat_map(|g| varint(*g)).collect();
        out.extend(mfield(13, &guids));
        out.extend(vfield(15, index));
        out
    }

    fn record(schedule_id: u64, uids: &[u64]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(varint(6 << 3 | 1));
        out.extend(1_762_950_000_000u64.to_le_bytes());
        for uid in uids {
            out.extend(mfield(7, &vfield(13, *uid)));
        }
        for (index, time) in [(2, 105), (1, 107), (3, 119)] {
            out.extend(mfield(10, &battle(index, time, uids)));
        }
        out.extend(vfield(11, schedule_id));
        out.extend(vfield(15, 6));
        out
    }

    fn own(body: &[u8]) -> StygianHistory {
        match parse_stygian_packet(body) {
            Some(StygianPacket::Own(history)) => history,
            other => panic!("expected the player's own history, got {other:?}"),
        }
    }

    fn eminence(schedule_id: u64, avatar_ids: &[u64]) -> Vec<u8> {
        let mut out = Vec::new();
        for id in avatar_ids {
            out.extend(mfield(
                1,
                &[vfield(1, 1), vfield(8, *id), vfield(13, 1)].concat(),
            ));
        }
        out.extend(vfield(13, schedule_id));
        out
    }

    #[test]
    fn parses_solo_and_coop_records() {
        let container = [
            mfield(3, &record(5269004, &[1, 2])),
            vfield(6, 1),
            mfield(13, &record(5269001, &[1])),
            mfield(13, &record(5269013, &[1])),
            mfield(15, &eminence(5269001, &[10000002, 10000023])),
            mfield(15, &eminence(5269013, &[10000114, 10000036, 10000089])),
        ]
        .concat();
        let body = mfield(9, &container);

        let history = own(&body);
        assert_eq!(history.solo.len(), 2);
        assert_eq!(history.coop.len(), 1);
        // Newest first.
        assert_eq!(history.solo[0].schedule_id, 5269013);

        let record = &history.solo[0];
        assert_eq!(record.difficulty, 6);
        assert_eq!(record.cleared_at_ms, 1_762_950_000_000);
        let times: Vec<u32> = record.battles.iter().map(|b| b.battle_time).collect();
        assert_eq!(times, vec![107, 105, 119]);

        let battle = &record.battles[0];
        assert_eq!(battle.strongest_strike, 352033);
        assert_eq!(battle.highest_total_damage, 18579802);
        assert_eq!(battle.teams[0].members[0].avatar_id, 10000114);
        assert_eq!(battle.teams[0].members[0].constellation, 2);
        assert_eq!(battle.gear_guids, vec![3, 1, 2]);

        assert_eq!(history.coop[0].battles[0].teams.len(), 2);

        assert_eq!(history.eminence.len(), 2);
        assert_eq!(history.eminence[0].schedule_id, 5269013);
        assert_eq!(
            history.eminence[0].avatar_ids,
            vec![10000036, 10000089, 10000114]
        );
    }

    #[test]
    fn ignores_unrelated_packets() {
        let unrelated = mfield(6, &[vfield(1, 10000114), vfield(2, 90)].concat()).repeat(50);
        assert!(parse_stygian_packet(&unrelated).is_none());
        assert!(parse_stygian_packet(&[0xff; 400]).is_none());
    }

    /// Opening a friend's records sends a packet whose history has the same
    /// shape as the player's own, with the friend's profile card next to it.
    #[test]
    fn recognises_another_players_records() {
        const FRIEND: u64 = 720186291;
        let container = [
            mfield(11, &record(5269013, &[FRIEND])),
            mfield(11, &record(5269012, &[FRIEND])),
        ]
        .concat();
        let profile = [vfield(1, FRIEND), mfield(2, b"Friend"), vfield(3, 60)].concat();
        let body = [
            mfield(9, &container),
            mfield(11, &[vfield(6, 1), vfield(12, FRIEND)].concat()),
            mfield(15, &profile),
        ]
        .concat();

        match parse_stygian_packet(&body) {
            Some(StygianPacket::Other { uid }) => assert_eq!(uid, FRIEND as u32),
            other => panic!("expected another player's records, got {other:?}"),
        }
    }

    /// A message next to the player's own history that names no record UID
    /// (such as the packet head) doesn't make it someone else's.
    #[test]
    fn own_history_with_unrelated_siblings() {
        let container = [mfield(13, &record(5269013, &[1]))].concat();
        let body = [
            vfield(3, 216),
            mfield(5, &[vfield(1, 7), vfield(2, 99)].concat()),
            mfield(9, &container),
        ]
        .concat();
        assert_eq!(own(&body).solo.len(), 1);
    }

    /// Decodes a real packet dumped by "Log raw packets".  Run with
    /// `STYGIAN_PACKET=<path to .bin> cargo test real_packet -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_packet() {
        let path = std::env::var("STYGIAN_PACKET").expect("STYGIAN_PACKET not set");
        let data = std::fs::read(path).unwrap();
        // Logged packets include the packet head, which the parser skips over
        // because head fields don't look like records.
        let history = match parse_stygian_packet(&data).expect("no Stygian records found") {
            StygianPacket::Own(history) => history,
            StygianPacket::Other { uid } => {
                println!("another player's records (UID {uid}), ignored");
                return;
            }
        };
        for r in &history.solo {
            let total: u32 = r.battles.iter().map(|b| b.battle_time).sum();
            println!(
                "solo {} difficulty {} total {total}s gear {:?}",
                r.schedule_id,
                r.difficulty,
                r.battles
                    .iter()
                    .map(|b| b.gear_guids.len())
                    .collect::<Vec<_>>()
            );
        }
        println!("{} co-op records", history.coop.len());
        for e in &history.eminence {
            println!("eminence {}: {:?}", e.schedule_id, e.avatar_ids);
        }
        if let Some(builds) = &history.current_builds {
            println!(
                "builds for {}: {:?}",
                builds.schedule_id,
                builds
                    .battles
                    .iter()
                    .map(|b| b.iter().map(|a| a.avatar_id).collect::<Vec<_>>())
                    .collect::<Vec<_>>()
            );
        }
        assert!(!history.solo.is_empty());
    }
}
