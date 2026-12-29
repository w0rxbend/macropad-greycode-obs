# ADR-0005: Strict `./obs/` Subtree Isolation for Upstream Compatibility

## Status
Accepted

## Date
2026-12-29

## Context
`macropad-greycode-obs` is maintained as a downstream fork of `macropad-greycode`, which continues
to evolve its Rev 1/Rev N PCB files (`pcb/`), CNC and FDM enclosure CAD (`cad/`), stock QMK/Vial
firmware (`firmware/`), desktop daemon (`host/`), and shared hardware contract (`board.toml`).

Touching upstream root files (`README.md`, `justfile`, `.gitignore`, `board.toml`, or any directory
outside `./obs/`) creates recurring merge conflicts every time upstream hardware or documentation
updates are pulled.

## Decision
Isolate 100% of `greycode-obs` code, crates, firmware, configuration examples, Linux packaging,
tooling, documentation, ADRs, `.gitignore`, and `justfile` inside `./obs/`.

- **Zero diffs outside `./obs/`:** No upstream file is created, edited, or deleted.
- **Read-only hardware contract:** `../board.toml` remains the single source of truth for RP2040
  GPIO pins and LED counts.
- **Automated CI enforcement:**
  - `just -f obs/justfile check-isolation` inspects both the working tree (`git status --porcelain -- ':!obs/'`)
    and branch history against `upstream/main` (`git diff --name-only upstream/main...HEAD -- ':!obs/'`),
    failing if any file outside `./obs/` is touched.
  - `just -f obs/justfile check-pins` runs `obs/tools/check_obs_pins.py` to assert every GPIO and
    count constant in `obs/firmware/src/board.rs` and `obs/protocol/src/types.rs` matches
    `../board.toml`.
  - `just -f obs/justfile sync-upstream` merges `upstream/main` and runs both checks automatically.

## Alternatives Considered

### Standalone repository with a copied `board.toml`
- **Pros:** Smaller git history and root-level `Cargo.toml` / `README.md`.
- **Cons:** Duplicates `board.toml`, loses direct access to the matching PCB/CAD/fab files for the
  hardware the firmware targets, and allows hardware pin definitions to silently drift from
  upstream revisions.
- **Rejected:** Loses atomic hardware-to-firmware traceability.

### Integrate directly into root `justfile`, `README.md`, and workspace
- **Pros:** Shorter commands (`just obs-test` instead of `just -f obs/justfile test`).
- **Cons:** Guaranteed merge conflicts whenever upstream updates root `README.md`, `justfile`, or
  `.gitignore`.
- **Rejected:** Convenience of omitting `-f obs/justfile` does not justify perpetual merge friction.

## Consequences
- **Permanently conflict-free upstream merges:** `git merge upstream/main` applies cleanly with
  zero manual conflict resolution as upstream PCB, CAD, and stock firmware evolve.
- **Automatic hardware drift detection:** Any upstream pin change in `board.toml` is caught
  immediately by `check-pins` during `sync-upstream`.
- **Invocation convention:** Commands from the repository root use `just -f obs/justfile <recipe>`
  (or `just <recipe>` from inside `obs/`).
- **Revisit trigger:** Only if a future hardware revision forks the PCB layout itself and diverges
  from upstream `board.toml`.
