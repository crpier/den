# Working on Den

Before changing code or architecture, read `README.md` for agreed requirements, selected technology, current prototype limitations, and validation commands; read `GLOSSARY.md` for canonical terminology. Keep target requirements distinct from implemented behavior.

Read `docs/design.md` when discussing product direction or changing behavior; it indexes requirements, decisions, and open proposals. Read `docs/appearance.md` before changing terminal presentation and `docs/context.md` when discussing workflow evidence or prior art. Follow [visual comparison and evidence](docs/testing.md#visual-comparison-and-evidence) for Neovim parity, including when to capture and share offscreen Ghostty screenshots and video.

## Collaboration

- The user often dictates prompts, including technical names. Infer clear transcription errors; ask when ambiguity affects a decision.
- Keep replies short and discuss one decision at a time, especially when asking questions.
- Challenge assumptions and flag trade-offs rather than treating every suggestion as settled.
- Before ending a design discussion, record each newly expressed want, preference, and decision in the relevant project document, even if no code changes. Keep the behavior, its reason or example workflow, and its status (implemented, agreed target, preference, open proposal, or deferred). When a choice changes, update the current specification and note what it replaced in `docs/design.md`. Update `GLOSSARY.md` when terminology is resolved.

## Continuing implementation

- Inspect the live source, tests, and Git status before extending the prototype. Preserve existing work and staged changes.
- **Verify every change.** For prose-only edits, review the diff, run `git diff --check`, and check any links or references you changed. For changes to code, tests, build configuration, or executable examples, run `./scripts/verify.sh` after the final edit. Report failures and blocked checks. Distinguish targeted checks from a full local pass, and local results from macOS and MSRV CI results.
- **Rust changes and reviews:** Apply [Den’s BeautifulRust guidance](docs/rust-quality.md) to new and existing code.
- Preserve the shared-core/frontend separation. Add facilities as concrete features need them rather than building speculative extension, server, or general panel frameworks.
