**revisa** is a directory diff review tool, mostly meant to be used as a git difftool. It targets Linux only and runs as a native GUI app using egui/eframe.

## Core Tenets

- Separation of UI vs domain concerns
- Avoid unnecessary dependency bloat — use dependencies for core concerns, implement trivial functions instead of pulling in crates
- Test coverage: domain logic must be well tested
- Code quality: run "mise run lint" after changes and fix issues to improve quality
- When doing performance work, read BENCH.md to review the current setup.
- Keep SETTINGS.md in sync when adding or changing settings.

## Build System

Prefer `mise run build` / `mise run test` over direct `cargo` commands. Build logs are clean (no warnings) — no need to trim output.

## egui gotchas

- To reset a persisted `Area` size (e.g. when reopening a widget), use `Area::sizing_pass(true)` on the first frame.
- `ScrollArea::State` only persists offset and bar visibility, NOT visual size — `auto_shrink` evaluates every frame.
- kittest (`src/ui/ui_tests.rs`): set visuals in `with_context_setup`; `set_visuals` after build re-enables caret blinking and frames never settle.
- kittest can't see painter-drawn rows (search panel galleys) via AccessKit; keep interaction tests to widget-based panels.
- Under egui's embedded fonts the Nerd Font icons panic, so tests use the ASCII icon path.
- For a pixel-sensitive refactor, use a throwaway snapshot: kittest's `snapshot`/`wgpu` features render headless on lavapipe, deterministically. Bless on the pre-change tree with `threshold = 0`, compare after, don't commit it.
