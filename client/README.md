# Client crates

Everything that runs on a member's device lives here. The node (appliance) side lives under `crates/`.

| Path | Package | Cargo workspace | What it is |
| --- | --- | --- | --- |
| `identity/` | `bbsbox-client-identity` | root | Person root and device keys, recovery engine. |
| `vault/` | `bbsbox-client-vault` | root | Passphrase-encrypted local SQLite vault. |
| `mls/` | `bbsbox-client-mls` | own `Cargo.lock` | OpenMLS private-forum fixtures (from M00). The future client MLS adapter goes here. |
| `native/` | `bbsbox-native-probe` | own `Cargo.lock` | Tauri 2 Windows desktop client (from M00). |

`mls/` and `native/` moved here from `spikes/m00/`. They are no longer spikes: later work builds on them. They stay out of the root Cargo workspace for now, for two reasons:

- **`native/`**: Tauri needs the platform webview (WebView2 on Windows, WebKitGTK on Linux), so it cannot join `cargo test --workspace` on the Linux CI image. The signed Windows release materials (`tools/client_materials.py`) also pin this crate's own `Cargo.lock` as a separate build input.
- **`mls/`**: OpenMLS 0.9.2's RustCrypto provider requires `kem 0.3.0`. The pinned `age 0.12.1` in the root lock uses `ml-kem 0.2.3`, which needs `kem 0.3.0-pre.0`. With one shared lock, Cargo would downgrade the backup encryption dependency to `ml-kem 0.2.1`. Keep the lockfiles separate until `age` or OpenMLS moves to a compatible `kem`.

Build and test each one from the repository root:

```sh
cargo test --locked --manifest-path client/mls/Cargo.toml
cargo build --locked --manifest-path client/native/Cargo.toml   # Windows, see native/README.md
```

To fold one of these into the root workspace later, add it to `members`, remove its `[workspace]` table and `Cargo.lock`, and check that the root lock keeps the same `ml-kem`/`age` versions. For `native/`, also update `NATIVE_LOCK` and the build instructions in `tools/client_materials.py`, then define a new client-materials format version.
