# Third-party code in benchd

Nothing is vendored: no third-party source or binary is copied into this repository by benchd. benchd links these crates from crates.io (licences read from `cargo metadata` on 2026-12-01; each is compatible with GPL-3.0-or-later):

| Crate | Version | Licence | Used for |
|---|---|---|---|
| tokio | 1.54.1 | MIT | async runtime, named pipe, process supervision |
| serde, serde_json | 1.0.229, 1.0.154 | MIT OR Apache-2.0 | wire types |
| async-trait | 0.1.92 | MIT OR Apache-2.0 | the `HwBridge` trait |
| chrono | 0.4.45 | MIT OR Apache-2.0 | RFC 3339 timestamps with offset |
| sha2, hex | 0.10.9, 0.4.3 | MIT OR Apache-2.0 | recipe hash |
| windows-service | 0.8.1 | MIT OR Apache-2.0 | Windows service shell (Windows only) |
| windows-sys | 0.61.2 | MIT OR Apache-2.0 | pipe ACL, token SID, registry read (Windows only) |
| tempfile | 3.27.0 | MIT OR Apache-2.0 | tests only |

Linked from this repository (`cb-bios`, `cb-events`, `cb-ledger`, all GPL-3.0-or-later, this repository). Their own dependencies end up inside `benchd.exe`:

| Crate | Version | Licence | Used for |
|---|---|---|---|
| rusqlite | 0.40.2 | MIT | the ledger database (`cb-ledger`) |
| libsqlite3-sys (with the bundled SQLite source) | 0.38.2 | MIT; SQLite itself is public domain | SQLite compiled into `benchd.exe` (no system install) |
| hashlink, fallible-iterator, fallible-streaming-iterator, smallvec, bitflags | 0.12.2, 0.3.0, 0.1.9, 1.16.6, 2.13.2 | MIT or MIT OR Apache-2.0 | rusqlite's dependencies |
| cc, pkg-config, vcpkg | 1.12.0, 0.3.34, 0.2.15 | MIT OR Apache-2.0 | build-time only (compile SQLite) |
| roxmltree | 0.20.0 | MIT OR Apache-2.0 | Windows event XML (`cb-events`) |
| windows, windows-core | 0.62.2 | MIT OR Apache-2.0 | EvtQuery / EvtSubscribe (`cb-events`, Windows only) |

Linked with the bench runner (`cb-bench`, GPL-3.0-or-later, this repository; its own `crates/bench` has no vendored code either). Its dependencies end up inside `benchd.exe`; `sha2` and `chrono` are listed above:

| Crate | Version | Licence | Used for |
|---|---|---|---|
| regex, regex-automata, regex-syntax | 1.13.2, 0.4.19, 0.8.12 | MIT OR Apache-2.0 | recipe `done` / `fail` / `result` patterns |
| aho-corasick, memchr | 1.1.5, 2.8.3 | Unlicense OR MIT | regex's dependencies |
| glob | 0.3.4 | MIT OR Apache-2.0 | a recipe's `done.log_glob` |

The packaging notes on PawnIO (a separate program that is not bundled) are in `packaging/PAWNIO.md`.
