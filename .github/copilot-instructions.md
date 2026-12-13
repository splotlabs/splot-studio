# Repository instructions

Read [AGENTS.md](../AGENTS.md); it is the canonical policy. For any user-visible
UX or UI change (including Rust state, copy, assets, OS integrations, and `.slint`),
follow the design review workflow in [AGENTS.md](../AGENTS.md) and [DESIGN.md](../DESIGN.md).

Splot Studio is a Rust/Slint desktop app. Keep codec and FFmpeg work outside the UI
thread and isolated in the engine. Reuse pinned Splot APIs; no copied codec logic.
Initial output is video-only IVF/AV2 Annex B, with explicit nonvideo omissions.
Both 8/10-bit paths need tests. Preserve source files, bound memory/IPC, report real
progress, and never invent successful verification. Do not publish a
release without permission.
