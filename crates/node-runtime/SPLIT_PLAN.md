# Plan: split `bbsbox-node-runtime`

Status: proposal. Nothing below is implemented yet beyond step 0.

## Why

`bbsbox-node-runtime` is about 10,000 lines of Rust. It mixes five concerns that change for different reasons:

| Concern | Files today | Lines |
| --- | --- | --- |
| Process, config, TLS, HTTP policy, serve loop | `lib.rs`, `main.rs`, `cli.rs` | ~680 |
| Offline operator commands (backup, restore, migrate, release signing) | `operator.rs`, `release_operator.rs` | ~1,180 |
| Game host bridge (separate HTTPS origin, worker process) | `games.rs` | ~610 |
| Session API and browser-session plumbing | `session.rs` | ~340 |
| Server-rendered pages for every feature | `session/pages.rs`, `session/pages/**` | ~5,900 |

Consequences today:

- Every page change rebuilds and relinks the operator commands, and every backup test compiles Axum, Maud and all feature crates.
- Pages reach into a private `Sessions` struct with 15 fields. Each new feature (M14 onward) adds a field there and a module under `session/pages/`, so the file keeps growing.
- `super::super::failure`, `crate::asset` and `crate::session::pages::command_nonce` are cross-module reach-ins that a crate boundary would make explicit.

## Target layout

```text
crates/
  node-runtime/      bbsbox-node-runtime   binary, Config, Runtime, app(), serve(); composes the crates below
  node-operator/     bbsbox-node-operator  backup/restore/migrate/keygen + release signing/registration (no Axum)
  node-web/          bbsbox-node-web       request context, origin/CSRF/cookie helpers, session API, page shell + Maud helpers
  node-pages/        bbsbox-node-pages     feature page routers: discussions, mail, directory, feeds, events, groups, files, settings
  game-gateway/      bbsbox-game-gateway   games.rs: game-origin router, tickets, worker supervision
```

Dependency direction: `node-runtime` → (`node-operator`, `node-pages`, `game-gateway`) → `node-web` → domain crates (`identity`, `storage`, `discussions`, ...). Nothing depends back on `node-runtime`.

### The one new abstraction: `PageContext`

Pages currently take `State<Sessions>`. Move that struct into `bbsbox-node-web` as a public `NodeContext` with private fields and accessor methods (`auth()`, `writer()`, `read()`, `write()`, `signer()`, `site()`, `theme()`, `node_name()`, `games_enabled()`). Feature services (`Boards`, `Mailbox`, `Social`, `Gatherings`, profile providers) go into a typed extension map or a `Services` struct built by `node-runtime`. `node-pages` then needs no `pub(crate)` access to runtime internals.

Game launch is the only page that needs the game service. Pass it as an optional trait object (`dyn GameLauncher`) so `node-pages` does not depend on `game-gateway`.

## Steps (each one leaves `cargo test --workspace` and both smoke scripts green)

0. **Done in this branch:** page fragments use Maud `Markup`; `template()` takes typed slots; the ad-hoc `escape()` helper is gone. This removed the main reason pages had to share private helpers.
1. **Extract `bbsbox-node-operator`.** Move `operator.rs` and `release_operator.rs` plus `tests/operator.rs` and `tests/release_operator.rs`. Move `Config` parsing and `migrations()` into it too, since both the operator and the server need them; `node-runtime` re-exports them so `cli.rs` and existing tests keep compiling. Lowest risk: no HTTP code moves.
2. **Introduce `NodeContext` inside node-runtime first.** Rename `Sessions` and replace direct field access in `session/pages/**` with accessor methods. This is a mechanical, reviewable diff with no crate move.
3. **Extract `bbsbox-node-web`.** Move `session.rs` (minus `router()` composition), `pages.rs` helpers (`template`, `navigation`, `form`, `text`, `trusted`, `html`, `event_id`, `event_key`, `command_nonce`), `failure()` and `asset()`. Make them `pub`. Keep `include_str!` paths for `web/shell/compiled` working (relative paths change by one level).
4. **Extract `bbsbox-node-pages`.** Move `session/pages/*` modules. Expose `pub fn routes() -> Router<NodeContext>` and the two `profile_provider()` constructors.
5. **Extract `bbsbox-game-gateway`.** Move `games.rs` and the `Backend` and appliance helpers. `node-runtime` keeps only wiring.
6. **Trim `bbsbox-node-runtime`** to `main.rs`, `cli.rs`, `lib.rs` (policy middleware, TLS, `serve*`). Update `crates/node-runtime/README.md`, the release profile test and the workflow path filters.

## Things to keep stable

- Binary name `bbsbox-node`, CLI flags and JSON output (tools and deploy scripts call them).
- `release_profile()` output, which is frozen into release evidence. Re-run `tests/release_profile.rs` after every step.
- The `web/shell/compiled` slot contract checked by `web/shell/templates.mjs`.
- Release materials: new crates need no license supplements (they are workspace path crates), but re-run `tools/release_materials.py build` once at the end.

## Estimate

Steps 1 and 2 are about half a day each. Steps 3 to 5 are a day together, mostly moving files and fixing visibility. Step 6 is cleanup. Do it before M14 adds more pages, so new features land in `node-pages` from the start.
