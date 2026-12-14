# cpit-hud Agent Guidelines (`AGENTS.md`)

This file defines the non-negotiable architectural invariants, coding standards, and workflow for any AI agent working in this repository.

## Non-Negotiable Architecture & Safety Invariants
1. **Strictly generic, zero game-specific logic**: `cpit-hud`'s Rust codebase must never contain game-specific logic, game names, hardcoded HUD coordinates, unit-text parsers tied to a single title, or per-title workarounds. All game-specific regions, masks, templates, signal names, and controller tuning belong strictly in user YAML configs (and optional `examples/`).
2. **Zero game injection**: Interact with games exclusively via Wayland screen capture (`grim`) and CPit's IPC socket (`cpit.sock`). Never read game memory, inject DLLs/shared libraries, or hook game processes.
3. **Fail-safe closed-loop control**: Every `axis_holds` controller must use bounded CPit deadman TTLs (`ttl_ms`), hard output clamps (`min_output..=max_output`), jump guards, and bad-frame disarming, and must immediately zero its axis offset on signal off, profile switch, daemon disconnect, or safety disarm.
4. **Zero impact on CPit's hot path**: Stay strictly out-of-process over `cpit.sock`; do not poll continuously unless an `axis_hold` signal is actively armed.

## Testing & Verification Standards
- Run `cargo test` and ensure all tests compile and pass with zero warnings before finishing.
- Add unit tests for any new vision/digit parsing, config validation, or closed-loop controller behavior (using synthetic images/dynamics—no live display or game required).

## Commit & Shell Conventions
- Use Conventional Commits (`feat:`, `fix:`, `chore:`, `docs:`, `refactor:`, `test:`).
- Shell scripts must use `#!/usr/bin/env bash` and `set -euo pipefail`.
