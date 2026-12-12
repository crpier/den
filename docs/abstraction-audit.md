# Where Den’s abstractions diverge from the editor

Architecture review of `9f68e93`, a Rust 2024 application (MSRV 1.90). **Historical findings.** Locations refer to that revision. The follow-ups now cover all eight numbered items and the five smaller changes. The findings and proposed proofs below refer to the original code, not outstanding work. This is a review of selected workflows across the shared core and terminal frontend, not a line-by-line correctness audit.

**Start with pickers.** Den has two kinds of list interaction that look like the same thing but disagree on when Enter is safe. Elsewhere, the opposite happens: a prompt needs modal text editing and gets an entire workspace. The aim is to give each shared rule one owner, not to give every window the same implementation.

I used the [glossary](../GLOSSARY.md), [workflow requirements](design.md#what-makes-it-den) and [Rust guidance](rust-quality.md) as the standard. For each proposal, ask: **what does the next feature stop having to know?** A smaller file, fewer matches or more traits wouldn't, by themselves, count as an improvement.

## Observed discrepancies

I exercised `target/debug/den` in isolated Linux PTYs with disposable files and private state. These are reproducible observations, not inferences from the size of the code.

1. **Enter can exclude an invisible result.** In a two-file Git project, start a project exploration, open `Space xe`, then shrink to 40 columns × 2 rows. Only the filter and status remain. Enter excluded `file.txt` and the total fell from two files to one. The same resize in `sf` kept the picker open and reported `Resize to view results`. This affected exploration membership, **not** files on disk. Reset/delete already have a separate visibility guard.
2. **The same exit key has different meanings.** At normal size, Esc then `Q` closes `sf`. In `Space xx`, the same sequence leaves Explorations open. Esc then `sk` also failed to open contextual Keymaps there. This conflicts with the [window convention](design.md#what-a-window-can-show), not a request for all lists to support every action.
3. **Help promises actions the picker rejects.** With an empty private Pi session directory, `:pisessions`, Esc, `sk`, then filtering for `pin` or `split` advertised `Ctrl-q`, `Ctrl-s` and `Ctrl-v`. The dispatcher rules those actions out for this source regardless of result count. No agent was started. This is a separate issue from whether an empty list temporarily has a selection.

## First refactor: the picker contract

**Implemented after the audit:** `src/workspace/picker/actions.rs` defines the bindings and actions supported by each source. Contextual Keymaps and the dispatcher now consult the same rules. Exploration supplies ordered choices to `Picker` and retains its compact layout, revision prompt and reset/delete confirmations. Both layouts report result capacity through `Picker::layout_results`.

The running editor exposed another reason to share acceptance: Enter followed by `dd` in the same terminal write used to exclude the selected file **and** delete the first line in the underlying editor. Exploration now uses the ordinary picker handoff and ignores that trailing input. A later, deliberate command still reaches the editor.

### 1. Make action availability authoritative

**Rule:** The [contextual keymap picker](design.md#contextual-keymap-picker) should describe usable commands. `src/workspace/picker.rs:152–182` defines marking and pinning, `:586–597` reduces Pi and Nest sources to generic Picker, and `:2078–2093,2226–2242` gates actions again. `src/workspace/keybindings.rs:81–109,461–476` infers supported actions from context and display strings. Changing one list doesn't change the others.

**Proposal:** Give each source one description of its supported actions. Have key handling, contextual help and hints ask it the same question. Separate *supported* from *currently ready*: an empty file picker still supports opening a split; a Pi session picker never does. Preserve the difference between Quickfix marking and pinning, and between editing a query and acting on its results. Do not generate the modal parser from help text.

**Proof:** Exercise each source through the picker, comparing offered actions with actual dispatch. Include Pi sessions, branches, Quickfix, Keymaps, files and live grep. Start with the concrete wrong-help case above. Existing coverage: `tests/picker.rs:704–885`.

### 2. Share selection and visibility, not every picker feature

**Rule:** A picker chooses a visible result and owns input until it closes. `src/workspace/picker.rs:286–314,810–812,1951–2025,2183–2206` and `src/workspace/coverage/menu.rs:184–209,360–468` each own a query, matches, selection and acceptance. The ordinary picker checks `results_visible`. The exploration renderer computes a visible count in `src/terminal_ui/coverage.rs:88–109` but the list doesn't receive it. Its Enter handler directly selects a row. The terminal frontend also checks for both pickers separately for cursor style, mode, recording and pending keys (`src/terminal_ui/mod.rs:247–264,459–465,517–550,872–880`).

**Proposal:** First fix invisible acceptance. Then share the list interaction: query editing, movement, dismissal, contextual help and acceptance of a visible, current selection. The renderer reports which rows fit; the list decides whether an action may run. Move `Space xf` and `Space xe` first. Keep progress ordering, exclusions and review creation in exploration. Revision input is a prompt and reset/delete are confirmations, not lists. Keep asynchronous ranking, marks and previews optional; don't make a five-row menu initialize every grep feature.

**Proof:** Use the same key sequences and resize cases against `sf`, `Space xf` and `Space xe`, including filtering after resize. Retain the normal picker's queued-accept and stale-reply tests (`tests/picker.rs:275,614–678`) and exploration's ordering and navigation cases (`src/workspace/coverage/menu/tests.rs:151,251`).

## Structural changes with the most leverage

### 3. Give focus one owner

**Implemented after the audit:** `src/workspace/focus.rs` derives the input owner from existing state. The dispatcher uses it to route keys. The terminal reads the focused mode, pending keys, recording and rejection state from that same decision. Git, Pi, Nest and prompt handlers use named routing outcomes. Background operations still check their own origins and revisions: finishing a search calculation for a Quickfix list is different from accepting a queued file open while a prompt owns input.

**Rule:** The window that owns input should also supply its mode and determine which background interactions are allowed. `Workspace::handle_input` chooses by precedence (`src/workspace/mod.rs:353–525`). The renderer repeats parts of that precedence. `coverage_focused` (`src/workspace/coverage.rs:642–669`), `editor_navigation_focused` (`src/workspace/lookups.rs:54–68`) and `refactor_is_current` (`src/workspace/refactor.rs:249–258`) maintain different exception lists. For example, exploration's menu blocks coverage sampling but isn't checked by the latter two. That is a stale-result risk, not a demonstrated wrong edit.

**Proposal:** Derive the current input owner from existing state, once, without another independently mutable focus flag. Start with a prompt, a picker over that prompt and the underlying editor. Expose that owner's mode, pending keys and target identity. Each operation still decides what it can do there: a focused hunk reader can count for exploration without qualifying for a Rust lookup. Use a named routing outcome for “pass through”, “handled” and “handled with work” instead of making callers decode `Option<Option<Effect>>` in Git, Pi, Nest and prompts.

**Proof:** Open Keymaps over a search, close it, then finish the search. Assert which text receives each key and which mode is shown. Deliver a late lookup while the exploration picker owns input. Keep focus changes distinct from caret moves.

### 4. Separate the editing target from the workspace

**Implemented after the audit:** `src/workspace/modal_target.rs` defines a borrowed `Editor` for both document and temporary text. `ModalTarget` owns the temporary text and local editing state for prompt fields and Quickfix. `EditSession` lends registers, completed macro slots and usage counts. The workspace handles its own commands and passes text operations to the shared interpreter. Quickfix restricts which operations can run on generated text; it no longer has to move a workspace out of the list and rescue its search state after `dd`.

**Rule:** [One modal editing language](design.md#what-makes-it-den) does not imply one whole workspace per text field. Each `PromptEditor` owns a `Box<Workspace>` and swaps registers and macro slots for each key (`src/workspace/prompt.rs:51–85,146–161`). A regular picker allocates three such editors for its mode drafts (`src/workspace/picker.rs:286–324`, `src/workspace/search/matching.rs:27`). The parent command executor then excludes dozens of workspace commands inside prompts (`src/workspace/mod.rs:2324–2435`). Quickfix also uses a nested workspace and separately moves registers, translates clipboard effects and rescues search state after `dd` (`src/workspace/panes/quickfix.rs:252,288–394,432–510`).

**Proposal:** Extract the smallest modal text target needed by prompts first: document, view, pending modal state, local undo and repeat. Borrow the session's registers and completed macro slots. Dispatch only target-level commands there; leave save, split and tool commands with the outer workspace. Then use that same target for Quickfix navigation and copying, while the tab's list owns location identity, Enter and `dd`. Don't rewrite the motion engine or sacrifice independently edited search drafts.

**Proof:** `tests/modal_prompts.rs` and `tests/project_search.rs`: prompt undo does not edit the file, a rejected insert consumes its body, Quickfix yanks reach the editor, and deleting an entry preserves its search without changing source text.

### 5. Hide where a buffer is stored from operations on it

**Implemented after the audit:** `src/workspace/panes/buffers.rs` resolves a buffer’s text, cursor and pending I/O together. Ordinary writes, close review and group rename prepare snapshots by ID. Group rename can prepare every request before reserving any members. Explorer and refactor checks consult the affected buffers. Changing windows still moves the active storage; the callers no longer need to reconstruct it. The layout follow-up in `src/workspace/panes/tabs.rs` gives the active and parked tabs the same `Layout`. A tab switch parks the outgoing editor view and exchanges whole layouts, rather than copying a list of fields. Each window owns its remembered half-page distance, wrap and spell overrides, alternate position and Markdown anchors. Closing a window drops that memory without dropping a shared file.

**Rule:** A [file buffer](../GLOSSARY.md#language) remains the same resource across windows and tabs. Focus currently swaps `document`, `view` and `saving` into the workspace (`src/workspace/panes.rs:889–976`). `document_by_id` hides this for reads, but saving a hidden file, checking an Explorer plan and validating a rename each reconstruct the active/parked distinction (`src/workspace/panes/tabs.rs:489–494`, `src/workspace/panes/explorer.rs:762–778`, `src/workspace/rename.rs:43–55,211–217`). A new operation can accidentally check the focused buffer's save state instead of the target's.

**Proposal:** Start with a by-ID operation that returns the target's document and I/O state together, and a by-ID save preparation operation that records the intended cursor and revision. Migrate rename and close review before changing storage. Separately, `src/workspace/panes/tabs.rs:15–34,264–306` swaps eight layout fields and clears window state from multiple maps. Keep one current `Layout` like the parked layouts; move genuinely window-local state with the window. Keep shared text and undo outside it.

**Proof:** Start a save, switch tabs, edit a second view, then deliver success or conflict. Test hidden targets and a shared file with different window cursors (`tests/panes.rs:331–396,1015–1119`, `tests/save_workflows.rs:116,256–334`). No need to replace every active-document access in one change.

### 6. Separate buffer identity from window behavior

**Git follow-up implemented:** An unstaged comparison is a view of the existing file buffer, including in an exploration. Changes, snapshot patches and focused hunk readers lend generated text to the same modal editor as Quickfix. They keep separate carets and search state, share registers, and refuse text changes. A snapshot’s `gf` visits the working file rather than making the patch writable. That step addressed the Git case first.

**Implemented after the audit:** `src/workspace/panes/open_item.rs` derives an item’s label, editing rules and write destination by ID. Explorer no longer names unrelated items, and close review can distinguish an unnamed draft from scratch without reconstructing the list of exceptions. `src/workspace/document_commands.rs` resolves what a command addresses behind a prompt and owns the read-only command rules formerly in the terminal module. Search-history sharing no longer decides substitution eligibility. Terminal input, Explorer review, and generated text commands stay with their respective workflows.

**Placement follow-up:** A staged review exposed an empty, editable `Git diff` through Open Buffers. Asking whether the selected item was writable was too late: the new split had already lost the review text. Placement now answers a different question: can another window show the item, or must Den focus its existing window? This distinction also governs alternate buffers, jump destinations, batch opens and fallback choices. Removing the last window of a comparison retires its internal entry; a stale result cannot bring it back. Ordinary files still share text and undo across windows.

**Rule:** What the user can do depends on both what is open and how it is shown. `Document` has Pi/Nest draft flags, URL and Markdown state (`src/document/mod.rs:120–145`). Terminals and Explorer live in other maps; a read-only diff may allocate a scratch placeholder (`src/workspace/panes/git_diff.rs:1215–1221`). Explorer's `item_label` knows about terminals, both drafts and Git (`src/workspace/panes/explorer.rs:218–237`). `route_read_only_command` in `terminals.rs:470–533` also knows about web documents and Markdown. Substitution eligibility even depends on whether a view shares search history (`src/workspace/search/substitute.rs:332–339`, `src/workspace/search.rs:315–326`).

**Proposal:** Give the workspace one way to describe an open item by ID, and separately resolve what the focused window allows. Start with label, ordinary text edits, substitution and write destination. A draft accepts edits but isn't an unnamed save target. Explorer's `:w` reviews operations. A live diff may edit an existing file; a snapshot never can. Don't put a single `read_only` flag or a giant `Panel` trait in charge of all four questions. Align the older “panel” wording in `README.md:321–328` with the glossary when documenting this change.

**Proof:** Test the same actions on scratch, file, web, rendered Markdown, draft, Explorer, terminal, editable comparison and historical comparison. Preserve the special save guards in `src/workspace/panes/writes.rs:45–66`.

### 7. Make comparison layout own row identity and visibility

**Implemented after the audit:** `PatchText` maps generated lines to hunk rows and changed-row ordinals. Snapshot and reader painting, motion and exploration use the same text viewport. For the editable side, [Git layout](../src/workspace/panes/git_diff/layout.rs) indexes changes in patch order and maps the editor’s prepared rows to the displayed comparison. Painting, screen-relative motions and exploration consult this projection. Deleted rows can count as seen without becoming editable lines. Exploration still owns the dwell rule, fingerprints and transfer of visits.

**Rule:** Exploration counts only changed rows the user could see. The Git renderer imports `WorkingRow`, `working_rows` and `display_changes` from exploration (`src/terminal_ui/git_diff.rs:1–7,241,845`), while ordinary viewer movement uses its own `visible_lines` (`src/workspace/panes/git_diff.rs:489–535`). The reader knows its scroll offset (`src/workspace/preview.rs:48–75`), but sampling reconstructs a conservative range across *all possible* scroll offsets (`src/workspace/coverage/diff.rs:277–302`). This can leave visible neighboring rows uncredited.

**Proposal:** The comparison module should produce the visible rows and the mapping between a changed row and its displayed position. Rendering, movement and coverage should consume that mapping. Keep fingerprints and visit transfer in exploration, styles in the frontend. The existing shared working-row calculation is a good starting point; move it rather than introducing a third calculation.

**Proof:** For a large deletion, compare painted, navigable and credited rows after scrolling and resizing in unified, side-by-side and focused-reader views. Keep context out of the denominator. See `tests/git_diff.rs:1131–1268` and `src/workspace/coverage/diff.rs:697–758`.

### 8. Separate confirmation policy from terminal event delivery

**Implemented after the audit:** The [confirmation module](../src/workspace/confirmation.rs) identifies the decision, classifies keys and checks that an approval still matches the visible target. The terminal reports what fit and when queued input has drained. A resize invalidates the previous draw. Replacing a decision, even with one of the same kind, invalidates the earlier approval. Operation-specific safeguards such as Git plan revalidation remain in place.

**Rule:** The frontend delivers input; Den decides whether an action may apply. `src/main.rs:811–852,875–902` knows the keys that approve staging, Explorer and close choices, which repeats to ignore and when to drain buffered input. Git and Explorer independently estimate whether choices fit (`src/workspace/git/project_stage.rs:100–120`, `src/workspace/panes/explorer.rs:731–758`). Close and exploration track drawing differently (`src/workspace/panes.rs:1046–1059`, `src/workspace/coverage/menu.rs:220–222,365–375`).

**Proposal:** Let the core identify the current decision and the input handoff it requires. Let the frontend report which decision and actions were drawn and when older input has drained. Reject stale acknowledgements after a resize or target change. Keep disk revalidation, staging plans and deferred discard in their existing owners. Don't impose a confirmation pause on ordinary picker acceptance or every `y` during substitution.

**Proof:** A held key, an earlier burst and an acknowledgement for a replaced decision must not authorize the new action. Recheck `tests/panes.rs:47`, `tests/git_diff.rs:1295–1364` and actual PTY input ordering.

## Smaller changes and single-use code

**Implemented after the audit:**

- `ExplorationProgress` carries counts and a unit. The picker, command and status row format those values without parsing each other’s output.
- Exploration calls `show_review_diff` directly. `show_document_for_diff` still deliberately preserves the comparison during a document switch.
- [Draft composition](../src/workspace/panes/agent_draft.rs) uses one byte budget for preview and append, including the separator. Pi inserts rich content as an undoable edit; Nest keeps plain text for the branch. Neither borrows the other’s delivery protocol.
- [Project facts](../src/workspace/project.rs) distinguish a pin, Explorer, a comparison, the source file and its checkout, a project terminal, the launch directory and Pi’s working directory. Callers ask for the scope of a specific operation. A resumed picker uses its captured scope.
- [Private state](../src/state_file.rs) provides bounded reads and a lock held through temporary-file replacement. The six stores below own their limits, validation and merge rules. This is not a document-saving interface.

**Original findings:**

- **Stop parsing presentation as data.** `src/workspace/coverage/menu.rs:224–233` calculates totals, asks for a formatted status (calculating totals again), then splits it on ` · ` to recover one part. Return named progress values and a unit (lines or changed rows) once. Format the command response and status widths separately. Changing punctuation should not change behavior.
- **Delete a pass-through, keep an intentional distinction.** `open_coverage_diff` (`src/workspace/coverage/diff.rs:202–209`) forwards the same three arguments to `show_review_diff`. Call the latter directly or make the former resolve the active scope. Conversely `show_document_for_diff` (`src/workspace/panes.rs:2724–2739`) has one caller but deliberately avoids retiring the comparison. Preserve that intent in the name or an explicit switch operation.
- **Share draft composition, not agent protocols.** `src/workspace/panes/pi.rs:504–524` and `src/workspace/panes/nest.rs:472–486` each rebuild the draft, insert the same separator and check capacity. Put that rule beside `agent_draft.rs:24–40,106` so preview and append agree on bytes. Keep Pi submission acknowledgement and Nest steering separate.
- **Collect project facts once, not one universal root.** Compare `src/workspace/picker.rs:1474–1514`, `src/workspace/coverage/menu.rs:257–279`, `src/workspace/git/project_stage.rs:49–69` and `src/workspace/resume.rs:82–92`. A pin, checkout, comparison root and launch directory aren't interchangeable. Share the facts and name the choice per operation. Preserve foreign-checkout refusal and a resumed picker's original scope.
- **Share private file replacement, not merge semantics.** Six stores repeat locking, bounded reads, temporary writes, sync and persist around `src/state_file.rs:12–25` (see `src/coverage_store.rs:15–58`, `src/usage_store.rs:19–64`, `src/command_history_store.rs:13–52`, plus bookmark, jump and file-position stores). Deepen `state_file` around safe replacement. Keep usage addition, history ordering, deletion and format validation local. Don't reuse this for user file saves, which have different conflict rules.

## Original recommendations on sequencing

- The transaction interface earns its keep. `:s` submits a batch (`src/workspace/search/substitute.rs:642–654`); undo and view mapping don't need a substitution-specific path (`src/workspace/mod.rs:570–628`, `src/document/mod.rs:814`).
- Quickfix's structured list and its generated text really are different things. So are a running terminal session and the buffer used to inspect it. Share interaction, not ownership.
- Start with **one picker change**: demonstrate the three discrepancies above, unify action support and visible acceptance, and use exploration as the second caller. Defer the nested-editor and storage migrations until their contracts are separately tested. Do not start by dividing `Workspace` into more files; that alone leaves the same decisions scattered.

## Validation and limits of the original audit

`cargo fmt --all -- --check` and `cargo test --locked` passed locally on Linux (845 tests). `cargo clippy --locked --all-targets --message-format=short -- -W clippy::pedantic` completed with warnings. I used the long-function and boolean-state warnings to choose code to inspect, not as findings by themselves. The PTY checks above used the existing debug binary, not a modified build. That inspection did not change editor code, run macOS or MSRV checks, or benchmark the proposals. For the later implementation checks, see [architecture follow-up checks](testing.md#architecture-follow-up-checks).
