# Stygian Onslaught history: packet notes

Reverse-engineered from a capture on game version 7.2 (2026-12-04) and checked
against the in-game "Battle Records Review" screen. All 13 records decoded and
their battle times sum to the totals shown in-game.

Updated for 7.3 (2026-12-24). That patch renumbered the fields *inside* the
records as well, so the parser now has one `Layout` table per game version in
`src/stygian.rs`. The sections below describe 7.2 unless marked otherwise; see
[Field numbers by version](#field-numbers-by-version) for 7.3.

## Commands (IDs change every patch)

| Direction | 7.2 ID | 7.3 ID | Size | Meaning |
|---|---|---|---|---|
| client → server | `4986` | not looked up | 0 bytes | request, sent when the history screen is opened |
| server → client | `21538` | `77` | ~20 KB | full history: all solo cycles, co-op records, current cycle builds |

The history is only sent when the player opens the screen, not at login.
Clicking between cycles in the UI sends nothing further.

### Other players' records (friends)

Opening another player's Stygian records from their profile sends `20075`
(7.2). Its history has the same Record/Battle shape as the player's own, so
shape matching alone accepts it. It must never replace the player's own
history. Checked against 7 friends on 2026-12-10:

```
Body
  9:  History  { 2: CurrentCycleBuilds, 8: repeated Eminence (only if they cleared Dire),
                 11: repeated SoloRecord }      (no co-op records, no scalars)
  11: { 6: 1, 7: repeated {..}, 12: uid }
  15: profile card { 1: uid, 2: nickname, 6: signature, ... }
```

The player's own `21538` has no message next to the history; the only other
top-level fields are head varints. Irminsul treats a packet as someone
else's when a message next to the history contains a UID that also appears
in the records (`parse_stygian_packet` in `src/stygian.rs`), and logs
"Ignored another player's Stygian Onslaught records".

Irminsul's `proto_data` is the packet head followed by the body, so field 6
(`sent_ms`) and similar head fields appear next to the body fields when it's
parsed as one message.

## Body layout (7.2)

The field marked † is the outer wrapper. It moves between patches, and the
parser finds it by content. The numbers inside it can move too, as in 7.3.

```
Body
  9†: StygianData
    3:  repeated CoopRecord          (same shape as SoloRecord, two players)
    4:  CurrentCycleBuilds
          4:  schedule_id
          12: repeated (one per battlefield)
                3: repeated full AvatarInfo-like build (props, talents, weapon, artifacts)
    6:  1  (?)
    7:  6  (highest difficulty unlocked?)
    9:  21 (?)
    12: current schedule_id (e.g. 5269013)
    13: repeated SoloRecord           (one per cycle; 13 in this capture)
    14: 6  (?)
    15: repeated Eminence             (one per cycle)

Eminence  ("Challenger 'Eminence' Details" popup)
  1:  repeated { 1: 1 (?), 8: avatar_id, 13: 1 (?) }
  13: schedule_id
  Every character the player has cleared that cycle's Dire difficulty with,
  across all runs, so it can list more than the 12 in the best record
  (13 for 2026/11, matching the popup).  The popup's "Exalted Ones" count
  (9 of 13) is not in this list; every entry has the same 1/13 values.

SoloRecord
  6:  fixed64  clear time, unix milliseconds (when the best run was set, not the cycle start)
  7:  Player { 5: {3: ?, 4: ?}, 11: nickname (co-op only), 13: uid, 14: ? }
  10: repeated Battle (3)
  11: schedule_id   (5269001 = 2025/6 … 5269013 = 2026/11, consecutive)
  15: difficulty    (6 = Dire)

Battle
  1:  1 (?)
  3:  battle time in seconds
  4:  Best { 3: strongest-single-strike avatar_id, 8: highest-total-damage avatar_id,
             10: highest total damage, 12: strongest single strike }
  9:  Team { 6: repeated Member, 13: uid }   (co-op battles have one Team per player)
  13: packed 24 × u64 (? possibly equipment GUIDs, 4 chars × 6)
  15: battlefield index (1..3)

Member
  1: avatar_id   2: level   3: costume_id (optional)   4: constellation (omitted = 0)
  5: element (1 Pyro, 2 Hydro, 3 Dendro, 4 Electro, 5 Cryo, 7 Anemo, 8 Geo)
```

## Field numbers by version

| Message | Field | 7.2 | 7.3 |
|---|---|---|---|
| Body | StygianData | 9 | 5 |
| StygianData | co-op records | 3 | 4 |
| StygianData | current cycle builds | 4 | 3 |
| StygianData | current schedule_id | 12 | 15 |
| StygianData | solo records | 13 | 8 |
| StygianData | eminence | 15 | 12 |
| Record | players | 7 | 5 |
| Record | battles | 10 | 11 |
| Record | schedule_id | 11 | 14 |
| Record | difficulty | 15 | 10 |
| Record | clear time | 6 | 9 |
| Player | uid | 13 | 6 |
| Player | nickname | 11 | 2 |
| Battle | battlefield index | 15 | 4 |
| Battle | battle time | 3 | 7 |
| Battle | best | 4 | 6 |
| Battle | teams | 9 | 12 |
| Battle | gear GUIDs | 13 | 11 |
| Best | strongest strike avatar_id | 3 | 8 |
| Best | strongest strike | 12 | 5 |
| Best | highest total avatar_id | 8 | 9 |
| Best | highest total damage | 10 | 1 |
| Team | members | 6 | 2 |
| Team | uid | 13 | 11 |
| Eminence | entries | 1 | 10 |
| Eminence | schedule_id | 13 | 12 |
| Eminence entry | avatar_id | 8 | 11 |
| CurrentCycleBuilds | battlefields | 12 | 7 |
| CurrentCycleBuilds | schedule_id | 4 | 8 |
| CurrentCycleBuilds battlefield | builds | 3 | 13 |

`Member` and the character builds kept their numbers.

The 7.3 numbers were checked by decoding the same account's 7.2 and 7.3
captures: all 13 solo records, 3 co-op records and 13 Eminence lists present in
both are identical. Friends' records have not been captured on 7.3 yet.

### When a patch breaks it again

1. Turn on "Log raw packets", open Battle Records Review, and look for a
   ~20 KB packet logged at that moment that is full of avatar and schedule IDs.
   Closed cycles don't change, so an old capture has the same values.
2. Match the fields by value against an old capture and add a `Layout`.
   Strongest strike and highest total are both avatar IDs and usually equal;
   use a battle where they differ (schedules 5269006 and 5269013 here) to tell
   them apart.
3. Run the `real_packet` test on both captures and diff the output.

## Not in the packet

- Boss names: the packet has no monster IDs; bosses come from the schedule's
  game data (schedule_id + battlefield index).
- The cycle's month label ("2026/11"): derive from schedule data, not from the
  clear timestamp (e.g. the 2026/1 cycle was cleared 2026-02-10).
