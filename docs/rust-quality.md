# Rust code quality

Den uses [BeautifulRust](https://github.com/morganlinton/BeautifulRust/tree/b9718436d77ee7bcf17cdcb6aa27628feb95d97a) as a writing and review reference, not a runtime dependency. Den is an application with a shared core, not a published general-purpose library. Keep its Rust 1.90 minimum and the core/frontend boundary; resist library ceremony and speculative abstractions.

## Writing and refactoring

- Make choices readable at the call site: use named variants for modes, `Option` for absence, and `Result` for failures a caller can handle. Borrow when reading; take ownership when keeping the value. Keep cheap snapshots where background work needs them.
- Handle malformed input, I/O failures, and stale async results explicitly. Reserve panics for internal invariants and say what the invariant is. Test fixtures may unwrap to fail fast. Keep unsafe code in the existing bounded adapter; state the invariant at each unsafe operation.
- Keep behavior and observable output unchanged in a refactor. Prioritize correctness, error context, and simpler data flow over stylistic churn. Keep existing regression tests and add coverage when the contract isn't already pinned.
- Use upstream [writing guidance](https://github.com/morganlinton/BeautifulRust/blob/b9718436d77ee7bcf17cdcb6aa27628feb95d97a/skills/rust-best-practices/SKILL.md) for deeper questions and its [review checklist](https://github.com/morganlinton/BeautifulRust/blob/b9718436d77ee7bcf17cdcb6aa27628feb95d97a/skills/rust-review/SKILL.md) for audits. Review by module or diff; rank findings by actual consequences, not lint count.

## Enforcement

`Cargo.toml` selects checks for unsafe comments, explained suppressions, panics in fallible functions, redundant clones, and leftover debugging or placeholder code. `./scripts/verify.sh` enforces these alongside the existing checks. Run pedantic Clippy for audits, not as a blanket CI gate: test fixtures, palette literals, and internal application APIs produced substantial noise in the first pass. Add more gates when they catch a concrete problem without requiring broad suppressions.
