![Screenshot](docs/src/images/main-window.webp)

# About this fork: Stygian Onslaught export

This is an unofficial fork of [Irminsul](https://github.com/konkers/irminsul). It adds an export of your **Stygian Onslaught battle records**. HoYoLAB only shows the two most recent cycles, but the game client receives every cycle in your Battle Records Review, and this fork captures them all.

Please report problems with the Stygian export here, not to upstream Irminsul or its Discord.

## What gets exported

A JSON file with every solo cycle and co-op record the game sends:

- Each cycle: schedule ID, difficulty, total time and when the best run was set.
- Each battlefield: battle time, strongest single strike and highest total damage (with the character), and the team: character, level, constellation, element and outfit.
- Co-op records also include the other player's UID and nickname.
- Each solo cycle's **Eminence** list (`eminence`): every character you have cleared that cycle's Dire difficulty with, across all your runs. It can be longer than the 12 characters in the best record.
- **Gear** (weapon and artifacts) for every solo battle, in the same format as the GOOD export:
  - **Current cycle:** exact gear and talent levels from the game's own snapshot, with the stats the items had at the time.
  - **Older cycles:** the game only stores the team's gear as one unsorted list, so each item is tied to a character either because that character is wearing it now (`"attribution": "equipped"`) or because it is the only possible match (`"deduced"`). Gear that can't be tied to one character is listed under the battle's `unassignedGear`. Items you no longer own are counted in `missingGearCount`.
- **Characters** (`characters`): every character you own, with the date you got the first copy (`obtainedAt`, in UTC). The list is read at login, so log in again to include a character you just pulled.

Boss names and cycle month labels aren't in the game's data, so cycles are identified by `scheduleId`.

## How to use it

1. Start Irminsul and start capture **before** launching Genshin, as usual.
2. In game, open Stygian Onslaught's **Battle Records Review**. The "Stygian Onslaught" row under Packet Capture gets a checkmark.
3. In the **Stygian Onslaught** section, save the JSON to a file or copy it to the clipboard.

Items and characters are captured at login, so starting capture before the game is all it takes to include gear.

## Signed exports

Builds made with a signing key add a `signed` block to each export: an Ed25519-signed copy of the data, so a website accepting exports can reject files that were edited after export. It deters casual editing only, because the key ships inside the program. See [tools/SIGNED_EXPORTS.md](tools/SIGNED_EXPORTS.md) for how to make signed builds and verify exports on a backend.

---

The rest of this README is upstream Irminsul's.

# Resources

- [Docs](https://konkers.github.io/irminsul)
- [Discord](https://discord.gg/aQqdZPHEpP)

# Introduction

Irminsul is a utility to extract data from Genshin Impact and export it for use with [Genshin Optimizer](https://frzyc.github.io/genshin-optimizer/) and web sites, applications, and utilities that use the [GOOD](https://frzyc.github.io/genshin-optimizer/#/doc) data format.

Irminsul utilizes packet capture instead of the common optical character recognition (OCR) that other [scanners](https://frzyc.github.io/genshin-optimizer/#/scanner) use. This allows it to be much quicker in exchange for 1. needing to run with admin/root privaleges (for the packet capture) and 2. needing to be run when genshin starts to observe the handshake with the server.

## Dependencies

To use the `pcap` capture backend, make sure to install a Pcap library (Npcap/WinPcap on Windows, libpcap on Linux). The released Linux binary has libpcap linked into it, so this only applies there when building Irminsul yourself.

## Command line options

Irminsul accepts a handful of command line options for advanced use cases:

- `--capture-backend <pktmon|pcap>`: chooses which capture backend to use. On Windows both `pktmon` (default) and `pcap` are available. On other platforms only `pcap` is available.
- `--no-admin`: skips the automatic elevation prompt. This can be useful when you prefer to launch the application without requesting higher privileges up front.
- `--console`: opens a debug console window with the live log. See [Troubleshooting capture](#troubleshooting-capture).

## Troubleshooting capture

If no checkmarks appear under Packet Capture, open the debug console: click the bug icon at the bottom right and tick **Show debug console** (or start Irminsul with `--console`). The setting is remembered, so the console opens again on the next launch. Don't close the console window itself, because that closes Irminsul too. Untick the box instead.

The console shows:

- At startup: the Irminsul version, whether it runs as administrator, the Windows build and the capture backend.
- Whether capture started at all. If it couldn't start, the error is also shown in red under Packet Capture.
- Every 10 seconds while capturing: how many packets were captured, how many game logins were seen, and how many game messages were decrypted and recognised.
- After 30 seconds without progress: a hint about the likely cause, such as no game traffic captured, capture started after the game connected, or decryption keys that don't match the game version. The hint is also shown under Packet Capture, naming any connected VPN or game booster (Tailscale, ExitLag, WireGuard...) when one may be rerouting or interfering with the game's traffic.

Everything shown in the console is also written to the log file (Bug Report → Open log directory), except some lower-level detail.

### Packets too large to capture

Some network adapters (wired ones especially, such as Realtek 2.5GbE) merge incoming game packets with Receive Segment Coalescing (RSC). pktmon can't capture the merged packets, so data goes missing: checkmarks that never appear, or only some of them. The console then shows `Packet monitor stream warning reason: 122, packet length: 9064` followed by many `missed reading packets` lines. See [upstream issue #163](https://github.com/konkers/irminsul/issues/163).

When this happens Irminsul shows a notice under Packet Capture with a **Turn off RSC** button. It turns RSC off on the physical network adapters that have it on, which briefly drops the network connection. Restart the game afterwards. Irminsul turns RSC back on when it closes, or on its next start if it didn't close cleanly; what to restore is kept in `rsc_restore.json` in Irminsul's data folder.

## Features

In it's current state Irminsul supports:

- Incredibly fast capture of all Genshin Optimizer supported data
  - Artifacts including "unactivated" rolls and reporting of initial values for rolls
  - Weapons
  - Materials
  - Characters
- Simple, clean UI
- Export settings to filter which data gets exported
- Exports data either to the clipboard or saved to a file

Planned features include:

- Achievement export
- Wish history export
- Real time data updates while game is running

## Thanks

Irmunsil is built upon the work of many others.

- [PJK136](https://github.com/PJK136) whose work on a [fork of `stardb-exporter`](https://github.com/PJK136/stardb-exporter) provided the main inspiration for Irminsul's development.
- [juliuskreutz](https://github.com/juliuskreutz) whose [`stardb-exporter`](https://github.com/juliuskreutz/stardb-exporter) provided the foundation for PJK136's work as well as providing some examples for how to wrangle [`egui`](https://github.com/emilk/egui).
- [hashblen](https://github.com/hashblen) whose [`auto-artifactarioum`](https://github.com/hashblen/auto-artifactarium) is used to interpret the network packets from Genshin.
- [IceDynamix](https://github.com/IceDynamix/) whose work on Honkai Star Rail network scanning is at the root of many of the Genshin and HSR network scanning utilities.
- [emmachase](https://github.com/emmachase) who wrote the packet capture library [`pktmon`](https://github.com/emmachase/pktmon) which Irminsul uses to allow packet capture without having to install a npcap driver as well as their contributions to some of the above projects.
- [Genshin Optimizer](https://frzyc.github.io/genshin-optimizer/) without which there would be no point in exporting data.
- [Inventory Kamera](https://github.com/Andrewthe13th/Inventory_Kamera) which was my introduction into artifact and character scanning and whose discord provided a collaboration environment that spawned Irminsul.
