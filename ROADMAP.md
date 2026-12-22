# BBSBOX roadmap

Updated 2026-12-22. This is the one plan for the project. What is actually done and verified lives in [STATUS](STATUS.md).

## How the docs fit together

| Document | Use it for |
| --- | --- |
| **ROADMAP.md** (this file) | What we build next, in what order, and what "done" means for each milestone |
| [STATUS.md](STATUS.md) | What works today, what has been verified and how, and the next concrete step |
| [Product spec](docs/development/PRODUCT_SPEC.md), [technical decisions](docs/development/DECISIONS.md), [module briefs](docs/development/modules/) and [contracts](docs/development/contracts/) | Design reference: requirements, behavior and interfaces for each module |
| [protocol/](protocol/) and crate READMEs | Exact wire formats and implementation notes |
| [docs/archive/](docs/archive/README.md) | Frozen history: the old locked-roadmap index, work ledger, coverage index, task workflow, ADRs and reviews |

Rules, kept short on purpose:

1. Michael's latest instruction wins over anything written here.
2. To change the plan, edit this file. To change behavior or an interface, edit the brief, contract or spec it lives in, in the same PR as the code.
3. When work lands, update STATUS.md by rewriting it, not appending to it. Git history and PRs are the log.
4. A passing mock or fixture is not integration, and CI is not a device test. STATUS says which kind of evidence each claim rests on.
5. No numeric promises (latency, range, users, battery) until we have measured real hardware.

## Where we are

The local node software for M01–M12 is built and passes CI: offline Debian appliance, storage, identity, signed events, boards and mail, directory, feeds and events, clans, files, the game host, updates and backup. The Windows trusted client reached a signed checkpoint under M13. Nothing has run yet on a physical appliance, a real router or a phone. Two running nodes now exchange shared-board posts over HTTPS on one machine; no exchange has crossed two physical machines yet. The first full game, Deepwell, runs on the game host, and an early operator-only version of Game Passports (M18) moves a character between nodes. The plan below goes after that gap first.

## Milestones

The working order puts a small, real neighborhood alpha ahead of encrypted forums. Module scope and completion criteria are unchanged: a module that is only partly done in an early milestone is finished in a later one.

### 1. Real hardware check (gate G1)

Install the signed release on a physical reused computer behind an isolated Wi-Fi router. Enroll and use it from Android Chrome and iOS Safari. Record the exact equipment, versions and results in STATUS. Fix whatever breaks. This closes G1 for M01–M12.

### 2. Two nodes talk (M15 slices A–B, public only)

Two nodes exchange one selected public forum or feed over a direct offline link, while an unselected forum and all files stay local. Includes resumable and reordered chunks, missing dependencies and mixed versions.

### 3. One Pigeon carries a lump (M16 slices A–B, public only)

A Pigeon carries a signed lump between the two nodes, starting with the file-based export/import workflow. Lump Drop credit waits for M16 slice C.

### 4. Neighborhood alpha checkpoint

Two physical nodes on named hardware, used from real phones, sharing one public forum by direct link and by carried lump. Exchange is limited to test nodes the operator controls, because complaint handling (M14) does not exist yet. Encrypted forums are not advertised. This checkpoint completes no module and replaces no gate.

### 5. Private forums and moderation (gate G2)

Resume M13 from the signed client checkpoint: pinned node TLS and device pairing, then real MLS state and application integration, then the remaining slices. Then M14 complaints and host suppression. Private-client Android/iOS checks happen here, before any private-client release.

### 6. Full exchange and trust (gate G3)

M15 slice C and the rest of M16: encrypted forum and case traffic over links and Pigeons, M14 suppression applied to sync responses, and Lump Drop credit. Then M17 local peer trust and exposure reporting.

### 7. Games across nodes and the pilot (gate G4)

M18 portable characters and Game Passports (operator import exists; owner-signed import, game-master approval and transport between nodes remain), then M19: a real mesh and a neighborhood pilot.

### 8. Optional modules (gate G5)

O01–O12 are approved scope with operator opt-in, built after the pilot in this order unless Michael pulls one forward: search/chat (O01), Post Office (O02), Neighborhood Exchange (O03), newspaper (O04), wiki (O05), Meshcasts (O06), Atlas (O07), relay installation (O08), guest kiosk (O09), cross-node games (O10), business bonuses (O11), recognition extras (O12). Their briefs list prerequisites.

## Module dependencies

A module can be marked Complete only when the modules it depends on are Complete. Early slices may run ahead on fixtures, as milestones 2 and 3 do.

| Module | Depends on | Gate |
| --- | --- | --- |
| [M00](docs/development/modules/M00-foundation-spikes.md) Foundations and feasibility | | G0 |
| [M01](docs/development/modules/M01-offline-appliance.md) Offline appliance and local access | M00, M02, M03, M04 | G1 |
| [M02](docs/development/modules/M02-storage-jobs.md) Storage and bounded jobs | M00 | G1 |
| [M03](docs/development/modules/M03-identity-access.md) Identity, accounts and permissions | M00, M02 | G1 |
| [M04](docs/development/modules/M04-signed-events.md) Signed events and convergence | M02, M03 | G1 |
| [M05](docs/development/modules/M05-interface-themes.md) Browser shell and SysOp themes | M01, M03 | G1 |
| [M06](docs/development/modules/M06-boards-mail.md) Boards and private mail | M04, M05 | G1 |
| [M07](docs/development/modules/M07-directory-profiles.md) Directory and profiles | M03, M05 | G1 |
| [M08](docs/development/modules/M08-friends-events.md) Feeds, gatherings and invitations | M04, M05, M07 | G1 |
| [M09](docs/development/modules/M09-clans-cohorts.md) Clans and cohorts | M03, M05, M07 | G1 |
| [M10](docs/development/modules/M10-local-files.md) Local file library | M02, M03, M05, M12 | G1 |
| [M11](docs/development/modules/M11-local-games.md) Game host and local multiplayer | M02, M03, M05, M07, M09, M12 | G1 |
| [M12](docs/development/modules/M12-maintenance-recovery.md) Updates, backup and recovery | M01, M02, M03, M04 | G1 |
| [M13](docs/development/modules/M13-encrypted-forums.md) Trusted clients and encrypted forums | M00, M04, M05, M06, M08, M12 | G2 |
| [M14](docs/development/modules/M14-complaints-moderation.md) Complaints and host suppression | M06, M13 | G2 |
| [M15](docs/development/modules/M15-selected-federation.md) Selected offline peer exchange | M04, M06, M12, M13, M14 | G3 |
| [M16](docs/development/modules/M16-pigeons-lump-drops.md) Pigeons, lumps and credit | M07, M15 | G3 |
| [M17](docs/development/modules/M17-peer-trust.md) Peer trust and exposure reporting | M14, M15 | G3 |
| [M18](docs/development/modules/M18-game-passports.md) Characters and Game Passports | M11, M15, M16 | G4 |
| [M19](docs/development/modules/M19-neighborhood-pilot.md) Real mesh and neighborhood pilot | M08, M09, M10, M12, M14, M16, M17, M18 | G4 |

## Gates

| Gate | Passes when |
| --- | --- |
| G0 | Desktop HTTPS, durable storage, signed events and isolated-runtime evidence recorded. **Passed (local).** |
| G1 | M01–M12 integrated on a physical appliance and router, with public Android Chrome and iOS Safari access and enrollment. Acceptance AC01–AC03, AC08–AC09, AC15, AC20 and the local parts of AC04/AC10/AC21/AC22. Every distributed release ships its source and license materials (AC17). |
| G2 | M13/M14 and the M08 encrypted-audience adapter: AC11/AC13/AC14/AC19 with independent clients and private Android/iOS checks. |
| G3 | M15–M17: AC04–AC07, AC12/AC18, real courier variants and private/case transport. Restore replay, scoped streams and suppression cannot bypass policy. |
| G4 | M18/M19 core pilot: full AC10/AC22 and the core game/profile parts of AC21. |
| G5 | O01–O12, each with its own acceptance check (AC23–AC34, plus AC16 for O11). |

Acceptance criteria AC01–AC34 are defined in the [product spec](docs/development/PRODUCT_SPEC.md#14-acceptance-criteria).
