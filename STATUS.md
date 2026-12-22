# BBSBOX status

Updated 2026-12-22 · `main` with PRs #9 and #10 merged · Current milestone: **1. Real hardware check** in the [roadmap](ROADMAP.md).

Rewrite this file when work lands; don't append. History is in git and PRs, and the frozen [work ledger](docs/archive/process-2026-11/WORK_LEDGER.md) holds the detailed record through 2026-11-08.

## Health

- **CI:** both workflows passed on PR #9 (`1917a66`) and PR #10 (`1b03dac`) separately, and run again on the PR that combined them.
- **Local:** with both combined, `cargo test --workspace --locked` passes on Linux, 275 tests, and clippy is clean (checked 2026-12-22).
- **Never tested yet:** a physical appliance, a real router or radio, any phone, two physical nodes exchanging data (two processes on one machine do), a real Pigeon trip.
- **Landed 2026-12-22:** PRs #9 (live node-to-node exchange over HTTPS) and #10 (Deepwell door game, early Game Passports). PR #8 (terminal-style web theme) landed 2026-12-08.

## Modules

"Done in CI" means the module's slices pass automated tests, including signed Debian installs in containers. It does not mean device-tested.

| Module | State | Evidence | Open |
| --- | --- | --- | --- |
| M00 Foundations | In progress | G0 passed locally; Windows signed client install, rebuild and recovery pass CI; emulated phone rehearsal fixes and CA welcome page landed | Phone checks at G1/G2 |
| M01 Appliance | Done in CI | Offline Debian install, network, TLS renewal, reboot, fresh media | Physical router/radio/phone (G1) |
| M02 Storage | Done in CI | Writer, jobs, blobs, disk admission, restore | |
| M03 Identity | Done in CI | Accounts, credentials v2, recovery, independent vectors | |
| M04 Signed events | Done in CI | Codec, inbox, all 120 arrival orders converge | Cross-node use in M15/M16 |
| M05 Shell and themes | Done in CI | Local HTTPS, Edge, settings restore | Visual review, G1 devices |
| M06 Boards and mail | Done in CI | Signed discussions, participant-only mail | G1 devices; complaints (M14) |
| M07 Directory | Done in CI | Directory, profile privacy | |
| M08 Feeds and events | Done in CI | Feeds, friendships, events, invitations, calendar | G1 devices |
| M09 Clans | Done in CI | Roster privacy, consent, handover | |
| M10 Files | Done in CI | Permissions, streaming, quota, restore | Exchange in M15/M16 |
| M11 Games | Done in CI | Deepwell door game (persistent delvers, daily oil, shared Drowned Bell, news and leaderboard) replaces the three-chamber demo; worker protocol v2 relays game-owned verbs and state; signed game/core update and rollback | G1 devices; an appliance save made by the old demo needs a migration provider before a signed update (no appliance has one yet) |
| M12 Maintenance | Done in CI | Signed install/update/rollback, recovery, scheduled backup | G1 physical |
| M13 Encrypted forums | Paused at checkpoint | Slice A admission passes; Windows client persistence and signed install pass | Pinned TLS and pairing, real MLS, slices B–E |
| M14 Complaints | Not started | | |
| M15 Peer exchange | In progress | Public A–B: pinned peers, per-peer subscriptions, signed replay-safe sessions, resumable inventory/want exchange, mixed versions. Live HTTPS exchange between running nodes (`POST /api/v1/sync`, scheduled dialing from `peers` in node.json); [`tools/peer_demo.py`](tools/peer_demo.py) passes with two real processes | Shared-board web pages; first exchange between two physical machines; slice C after M13/M14 |
| M16 Pigeons | In progress | Public A–B: signed lump files, truncated/damaged copies resume, stamp reuse refused, signed receipts, `bbsbox-pigeon inspect`; 4 tests plus a two-node operator round trip | Shared-board web pages; credit (C) and multi-hop (E) |
| M17 Peer trust | Not started | | |
| M18 Passports | In progress (early) | Slice A start: Deepwell passport schema 1 adapter (export, inspect, copy-branch import, duplicate import, unsupported schema, destination gold cap); node-signed `bbsbox.game-passport/v1` envelopes; operator `game-passport-inspect`/`game-passport-import`; two-node `tools/passport_smoke.py` | Owner-signed import intent and GM approval UI (slice B), appliance-layout import, transport over M15/M16 |
| M19 Pilot | Not started | | |
| O01–O12 | Not started | Approved, after the pilot | |

## Next step

Milestone 1: pick the reused computer, router and two phones; install the signed release and follow the [G1 field-test runbook](deploy/G1_FIELD_TEST.md); record what happens here. In parallel: the shared-board web pages, so people can read and post to boards that now sync live between running nodes.
