#!/usr/bin/env python3
"""Schema-less analyzer for Irminsul raw packet logs.

Irminsul's "Power Tools -> Log raw packets" option writes the decrypted
protobuf payload of every game command to

    %APPDATA%\\Irminsul\\data\\packet_log\\<timestamp>-<command_id>.bin

Command IDs and protobuf field numbers are reshuffled by the game every
patch, so we can't rely on a published schema. This tool decodes payloads
without a schema (like `protoc --decode_raw`) and helps locate the packet
that carries a given feature's data by searching for values you already
know (clear times, character IDs, timestamps, ...).

Subcommands:

  scan DIR      Rank every logged command by how much it looks like
                team/character data and optionally filter by known values.
  dump FILE     Print a decoded tree of a single payload.
  summary DIR   Count commands per command ID (optionally after a time),
                useful for spotting what was sent when a menu was opened.

Only the Python standard library is used.
"""

from __future__ import annotations

import argparse
import re
import struct
import sys
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path

# Playable character IDs are 10000002..10000NNN. Leave headroom for new ones.
AVATAR_ID_MIN = 10000002
AVATAR_ID_MAX = 10000999
# Unix timestamps between 2020-01-01 and 2035-01-01.
TS_MIN = 1577836800
TS_MAX = 2051222400

MAX_FIELD_NUMBER = (1 << 29) - 1
FILENAME_RE = re.compile(
    r"^(?P<date>\d{4}-\d{2}-\d{2})_(?P<time>\d{2}-\d{2}-\d{2})(?P<frac>\.\d+)?-(?P<cmd>\d+)\.bin$"
)


# --------------------------------------------------------------------------
# Raw protobuf decoding
# --------------------------------------------------------------------------


class DecodeError(Exception):
    pass


def read_varint(buf: bytes, pos: int) -> tuple[int, int]:
    result = 0
    shift = 0
    while True:
        if pos >= len(buf):
            raise DecodeError("truncated varint")
        b = buf[pos]
        pos += 1
        result |= (b & 0x7F) << shift
        if not b & 0x80:
            return result, pos
        shift += 7
        if shift >= 70:
            raise DecodeError("varint too long")


@dataclass
class Field:
    number: int
    wire_type: int
    # Varint / fixed values are ints. Length-delimited is bytes plus optional
    # alternative interpretations.
    value: int | bytes
    message: list["Field"] | None = None
    packed: list[int] | None = None
    text: str | None = None


def parse_message(buf: bytes, depth: int = 0) -> list[Field]:
    """Parse `buf` as a protobuf message. Raises DecodeError if it isn't one."""
    if depth > 32:
        raise DecodeError("too deep")
    fields: list[Field] = []
    pos = 0
    while pos < len(buf):
        key, pos = read_varint(buf, pos)
        number, wire_type = key >> 3, key & 7
        if number == 0 or number > MAX_FIELD_NUMBER:
            raise DecodeError("bad field number")
        if wire_type == 0:
            value, pos = read_varint(buf, pos)
            fields.append(Field(number, 0, value))
        elif wire_type == 1:
            if pos + 8 > len(buf):
                raise DecodeError("truncated fixed64")
            fields.append(Field(number, 1, struct.unpack_from("<Q", buf, pos)[0]))
            pos += 8
        elif wire_type == 5:
            if pos + 4 > len(buf):
                raise DecodeError("truncated fixed32")
            fields.append(Field(number, 5, struct.unpack_from("<I", buf, pos)[0]))
            pos += 4
        elif wire_type == 2:
            length, pos = read_varint(buf, pos)
            if pos + length > len(buf):
                raise DecodeError("truncated bytes")
            data = buf[pos : pos + length]
            pos += length
            fields.append(interpret_bytes(number, data, depth))
        else:
            raise DecodeError(f"unsupported wire type {wire_type}")
    return fields


def parse_packed_varints(buf: bytes) -> list[int] | None:
    out = []
    pos = 0
    try:
        while pos < len(buf):
            v, pos = read_varint(buf, pos)
            out.append(v)
    except DecodeError:
        return None
    return out


def interpret_bytes(number: int, data: bytes, depth: int) -> Field:
    """Length-delimited fields are ambiguous; keep every plausible reading."""
    f = Field(number, 2, data)
    if data:
        try:
            f.message = parse_message(data, depth + 1)
        except DecodeError:
            f.message = None
        f.packed = parse_packed_varints(data)
        try:
            s = data.decode("utf-8")
            if s.isprintable():
                f.text = s
        except UnicodeDecodeError:
            pass
    return f


# --------------------------------------------------------------------------
# Analysis helpers
# --------------------------------------------------------------------------


def is_avatar_id(v: int) -> bool:
    return AVATAR_ID_MIN <= v <= AVATAR_ID_MAX


def is_timestamp(v: int) -> bool:
    return TS_MIN <= v <= TS_MAX


def as_float(v: int) -> float:
    return struct.unpack("<f", struct.pack("<I", v & 0xFFFFFFFF))[0]


@dataclass
class Stats:
    avatar_ids: set[int] = field(default_factory=set)
    avatar_refs: int = 0
    # Small groups (1..4) of avatar IDs, i.e. something that looks like a team.
    team_like_groups: int = 0
    timestamps: int = 0
    # value -> list of field paths where it was found
    hits: dict[int, list[str]] = field(default_factory=dict)


def walk(fields: list[Field], path: str, stats: Stats, wanted: set[int]) -> None:
    for f in fields:
        p = f"{path}.{f.number}" if path else str(f.number)
        if f.wire_type in (0, 1, 5):
            values = [f.value]
            if f.wire_type == 5:
                # Also allow matching float-encoded values, rounded.
                fl = as_float(f.value)
                if fl == fl and abs(fl) < 1e9:
                    values.append(round(fl))
            record_values(values, p, stats, wanted)
            continue

        # Length-delimited. A message reading and a packed reading can both be
        # valid; count avatar IDs from whichever finds more, search both.
        sub = Stats()
        if f.message:
            walk(f.message, p, sub, wanted)
        packed_sub = Stats()
        if f.packed:
            record_values(f.packed, p + "[packed]", packed_sub, wanted)
            group = [v for v in f.packed if is_avatar_id(v)]
            if 1 <= len(group) <= 4 and len(group) == len(f.packed):
                packed_sub.team_like_groups += 1
        best = sub if sub.avatar_refs >= packed_sub.avatar_refs else packed_sub
        stats.avatar_ids |= best.avatar_ids
        stats.avatar_refs += best.avatar_refs
        stats.team_like_groups += best.team_like_groups
        stats.timestamps += max(sub.timestamps, packed_sub.timestamps)
        for v, paths in sub.hits.items():
            stats.hits.setdefault(v, []).extend(paths)
        # Only report packed-reading hits the message reading didn't explain.
        for v, paths in packed_sub.hits.items():
            if v not in sub.hits:
                stats.hits.setdefault(v, []).extend(paths)

        # A sub-message with 1..4 avatar IDs directly in it also looks like a team.
        if f.message:
            direct = [x.value for x in f.message if x.wire_type == 0 and is_avatar_id(x.value)]
            if 1 <= len(direct) <= 4:
                stats.team_like_groups += 1


def record_values(values: list[int], path: str, stats: Stats, wanted: set[int]) -> None:
    for v in values:
        if is_avatar_id(v):
            stats.avatar_ids.add(v)
            stats.avatar_refs += 1
        if is_timestamp(v):
            stats.timestamps += 1
        if v in wanted:
            stats.hits.setdefault(v, []).append(path)


def parse_log_name(path: Path) -> tuple[datetime | None, int | None]:
    m = FILENAME_RE.match(path.name)
    if not m:
        return None, None
    ts = datetime.strptime(f"{m['date']} {m['time']}", "%Y-%m-%d %H-%M-%S")
    if m["frac"]:
        ts = ts.replace(microsecond=int(float(m["frac"]) * 1_000_000))
    return ts, int(m["cmd"])


def iter_logs(directory: Path, since: str | None):
    since_time = datetime.strptime(since, "%H:%M:%S").time() if since else None
    for path in sorted(directory.glob("*.bin")):
        ts, cmd = parse_log_name(path)
        if since_time and ts and ts.time() < since_time:
            continue
        yield path, ts, cmd


# --------------------------------------------------------------------------
# Subcommands
# --------------------------------------------------------------------------


def cmd_scan(args: argparse.Namespace) -> int:
    wanted = set(args.find or [])
    rows = []
    for path, ts, cmd in iter_logs(args.dir, args.since):
        data = path.read_bytes()
        try:
            fields = parse_message(data)
        except DecodeError:
            continue
        stats = Stats()
        walk(fields, "", stats, wanted)
        if wanted and not wanted.issubset(stats.hits):
            continue
        if not wanted and len(stats.avatar_ids) < args.min_avatars:
            continue
        rows.append((path, cmd, len(data), stats))

    rows.sort(key=lambda r: (len(r[3].hits), r[3].team_like_groups, len(r[3].avatar_ids)), reverse=True)
    if not rows:
        print("No matching packets.")
        return 1

    print(f"{'file':<48} {'cmd':>6} {'bytes':>9} {'avatars':>7} {'refs':>6} {'teams':>6} {'ts':>5}")
    for path, cmd, size, s in rows[: args.limit]:
        print(
            f"{path.name:<48} {cmd if cmd is not None else '?':>6} {size:>9} "
            f"{len(s.avatar_ids):>7} {s.avatar_refs:>6} {s.team_like_groups:>6} {s.timestamps:>5}"
        )
        for v in sorted(s.hits):
            paths = sorted(set(s.hits[v]))
            shown = ", ".join(paths[:6]) + (" ..." if len(paths) > 6 else "")
            print(f"    {v} found at field path(s): {shown}")
    return 0


def cmd_summary(args: argparse.Namespace) -> int:
    counts: dict[int, list[int]] = {}
    for path, _ts, cmd in iter_logs(args.dir, args.since):
        if cmd is None:
            continue
        counts.setdefault(cmd, []).append(path.stat().st_size)
    print(f"{'cmd':>6} {'count':>6} {'max bytes':>10}")
    for cmd, sizes in sorted(counts.items(), key=lambda kv: max(kv[1]), reverse=True):
        print(f"{cmd:>6} {len(sizes):>6} {max(sizes):>10}")
    return 0


def format_scalar(f: Field) -> str:
    v = f.value
    notes = []
    if is_avatar_id(v):
        notes.append("avatar id?")
    if is_timestamp(v):
        notes.append(datetime.fromtimestamp(v).strftime("%Y-%m-%d %H:%M:%S") + "?")
    if f.wire_type == 5:
        fl = as_float(v)
        if fl == fl and 1e-6 < abs(fl) < 1e9:
            notes.append(f"float {fl:g}?")
    kind = {0: "varint", 1: "fixed64", 5: "fixed32"}[f.wire_type]
    return f"{kind} {v}" + (f"   <- {', '.join(notes)}" if notes else "")


def dump(fields: list[Field], indent: int, max_depth: int, max_repeat: int) -> None:
    pad = "  " * indent
    seen: dict[int, int] = {}
    for f in fields:
        seen[f.number] = seen.get(f.number, 0) + 1
        if seen[f.number] == max_repeat + 1:
            total = sum(1 for x in fields if x.number == f.number)
            print(f"{pad}{f.number}: ... ({total - max_repeat} more repeats)")
        if seen[f.number] > max_repeat:
            continue
        if f.wire_type != 2:
            print(f"{pad}{f.number}: {format_scalar(f)}")
            continue
        data = f.value
        if f.text is not None and (f.message is None or len(data) < 64):
            print(f"{pad}{f.number}: string {f.text!r}")
        elif f.message and indent < max_depth:
            print(f"{pad}{f.number} {{   # {len(data)} bytes")
            dump(f.message, indent + 1, max_depth, max_repeat)
            print(f"{pad}}}")
        elif f.packed:
            preview = f.packed[:16]
            more = f" ... (+{len(f.packed) - 16})" if len(f.packed) > 16 else ""
            print(f"{pad}{f.number}: packed {preview}{more}")
        else:
            print(f"{pad}{f.number}: bytes[{len(data)}] {data[:32].hex()}")
        # Show the packed reading too if it looks meaningful.
        if (
            f.message
            and f.packed
            and any(is_avatar_id(v) for v in f.packed)
            and not any(x.wire_type == 0 and is_avatar_id(x.value) for x in f.message)
            and not any(x.message or x.packed for x in f.message)
        ):
            print(f"{pad}  # also valid as packed varints: {f.packed[:16]}")


def cmd_dump(args: argparse.Namespace) -> int:
    data = args.file.read_bytes()
    try:
        fields = parse_message(data)
    except DecodeError as e:
        print(f"Not a protobuf message: {e}", file=sys.stderr)
        return 1
    _ts, cmd = parse_log_name(args.file)
    print(f"# {args.file.name}  command_id={cmd}  {len(data)} bytes")
    dump(fields, 0, args.max_depth, args.max_repeat)
    return 0


def main() -> int:
    # Nicknames can contain any script; don't crash on legacy console encodings.
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("scan", help="rank logged commands, optionally by known values")
    p.add_argument("dir", type=Path)
    p.add_argument("--find", type=int, nargs="+", help="values that must all appear (e.g. clear times in seconds)")
    p.add_argument("--min-avatars", type=int, default=3, help="minimum distinct avatar IDs (default 3)")
    p.add_argument("--since", help="only files logged at or after HH:MM:SS (local time)")
    p.add_argument("--limit", type=int, default=25)
    p.set_defaults(func=cmd_scan)

    p = sub.add_parser("dump", help="print a decoded tree of one payload")
    p.add_argument("file", type=Path)
    p.add_argument("--max-depth", type=int, default=12)
    p.add_argument("--max-repeat", type=int, default=5, help="show at most N repeats of a field")
    p.set_defaults(func=cmd_dump)

    p = sub.add_parser("summary", help="count commands per command ID")
    p.add_argument("dir", type=Path)
    p.add_argument("--since", help="only files logged at or after HH:MM:SS (local time)")
    p.set_defaults(func=cmd_summary)

    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
