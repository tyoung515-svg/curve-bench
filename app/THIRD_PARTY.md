# Third-party software in the app

Curve Bench itself is GPL-3.0-or-later. These are bundled or linked by `app/`:

## Fonts (bundled into the app, no runtime network)

| Font | Source | Licence | Licence file |
|---|---|---|---|
| Inter | `@fontsource/inter` 5.x (Inter by Rasmus Andersson, latin subset, weights 400/500/600/700) | SIL OFL 1.1 | `licenses/Inter-OFL.txt` |
| JetBrains Mono | `@fontsource/jetbrains-mono` 5.x (JetBrains Mono Project Authors, latin subset, weights 400/600/700) | SIL OFL 1.1 | `licenses/JetBrainsMono-OFL.txt` |

The `.woff2`/`.woff` files are copied into `dist/assets` at build time by Vite and loaded from the app itself.

## JavaScript (npm, see `package.json` / `package-lock.json`)

React and React DOM (MIT), `@tauri-apps/api` and `@tauri-apps/cli` (MIT or Apache-2.0), Vite, `@vitejs/plugin-react`, Vitest and TypeScript (MIT / Apache-2.0). Dev tools are not shipped in the installer; React and `@tauri-apps/api` end up in the bundled JS.

## Rust (crates.io, see the workspace `Cargo.lock`)

`tauri`, `tauri-build` (MIT or Apache-2.0), `tokio` (MIT), `serde`, `serde_json` (MIT or Apache-2.0), plus their dependency trees. Windows builds link the WebView2 runtime that Windows provides; nothing from it is redistributed.

The app icon (`app-icon.svg` and the generated `src-tauri/icons/*`) is original to this project.
