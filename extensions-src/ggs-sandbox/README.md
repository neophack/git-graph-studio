# GGS Sandbox

GPL-3.0 cross-platform OS sandbox helper for Git Graph Studio, powered by [`hanafubuki-agent-sandbox`](https://crates.io/crates/hanafubuki-agent-sandbox) (macOS Seatbelt, Linux Landlock LSM + seccomp, Windows AppContainer / Restricted Token).

Supports granular network policies (`all`, `external` internet only, `internal` LAN/localhost only, `none`) and Global Sandbox directory confinement.

This extension is built and packaged independently as a `.vsix` so the MIT-licensed Git Graph Studio core never links GPL code directly.
