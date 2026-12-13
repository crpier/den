# Architecture review: what happens when the view changes?

Review of `3dfcc5d` (Rust 2024 application, MSRV 1.90), after the [first audit](abstraction-audit.md). **All nine findings addressed in six workstreams.** The reproductions, proposals and line numbers below describe that revision. See [implementation and verification](#implementation-and-verification) for the outcome. This is a workflow review, not a review of every Rust module or of the last commit alone. Key sequences in this historical review predate the [keymap changes](design.md#space-as-leader).

The main problem was that **an operation could mean something different depending on how you reached it**. Pi could keep a draft when starting another conversation but strand it on close. A question could accept an answer while asking the user to resize. Three unrelated editor commands each calculated which line a byte range ended on, and each could crash Den.

The work started with the three must-fix items below, following the existing [editing and window rules](../README.md#architectural-decisions), [Pi agreement](pi-integration.md#interaction-rules) and [Rust guidance](rust-quality.md). Keep the core responsible for decisions and the terminal responsible for reporting what was actually drawn. No new framework or Pi extension is needed.

## Must fix

### 1. Make the document answer which lines a range touches

**Reproduced:** Each of these independently panicked in `Document::line_of` (`src/document/mod.rs:811–819`). The same operations with ASCII endings succeeded.

| Starting state | Keys | Caller |
| --- | --- | --- |
| Python file containing `def echo(café):` and an indented `return café`, caret on the definition | `vaf` | `src/editing/objects/python.rs:112` → `src/editing/objects.rs:91` |
| `1é` with the caret on `1` | `vl` then `Ctrl-a` | `src/workspace/numbers.rs:34–39` |
| `1é` with the caret on `1` | `Aé` then Esc, `>p` | `src/workspace/extras.rs:147–149` → `src/document/mod.rs:1081` |

**Why:** A valid exclusive byte end minus one may point into a UTF-8 scalar. `saturating_sub` prevents integer underflow, not an invalid offset. The Pi/Nest annotation fix at `src/workspace/panes/agent_draft.rs:233–235` already handles this case locally. Every command should not have to rediscover it.

**Proposal:** Give `Document` a small range-to-lines operation. For a nonempty half-open range, count the last included character, not the next line when the range ends at its start. Specify the empty case for deletions separately. Keep the strict offset invariant in `line_of`; do not round arbitrary invalid positions there. Use the operation for selections, syntax ranges, annotations and edit spans; keep opening-break indentation rules with indentation.

**Proof:** Exercise all three commands through editor input with accented letters, combining marks, emoji, LF, CRLF and no final newline. Check selected lines, resulting text, undo and empty deletions, not only absence of a panic.

### 2. Require a visible Pi confirmation before sending an answer

**Reproduced with native Pi:** Open an extension confirmation at 108×30, shrink to 18×2, wait for the redraw and press `y`. The question area said only `Resize · Esc`. The extension received `confirmed: true` and advanced to the next question. This was an ordinary new keypress, not a timing race.

**Why:** `src/terminal_ui/pi.rs:92–118` knows there are zero rows for the question but reports a scroll limit. `src/workspace/panes/pi/questions.rs:320–335` accepts yes/no without knowing what fit. The existing sequence fence handles a change of input owner, not the visibility of the same question. `src/workspace/confirmation.rs:95–137` does not include Pi extension confirmations.

**Proposal:** Add this decision to the existing confirmation policy, identified by attachment generation and question sequence. Have the renderer report whether the question and actions are usable. Allow scrolling long questions, not answering an invisible one. Keep cancellation, timeout, answer encoding and delivery in the Pi interaction module. Do not gate every `y` in the editor.

**Proof:** Use the extension in `scripts/pi-pty.py:554–582`. Check no answer for hidden, repeated or stale input; check Esc still cancels when hidden, and a fresh visible `y` or `n` replies exactly once. Cover replacement and timeout between draw and dispatch.

### 3. Give every kept draft a reachable destination

**Reproduced with native Pi:** From a saved conversation, run `:pinew`, type a unique draft without sending, `:piclose`, choose `k`, then run `:pi` in the same project. The prompt was empty, `:piqueue` reported no pending work, and `:qa` still refused because of an unsent draft. Switching from an unsent fresh session to another saved conversation also stranded the draft. Session info showed a prospective JSONL path; there was no corresponding file to select. Starting directly with `:pi` instead of `:pinew` restored the draft on reopen. This demonstrates inaccessible text through the documented routes, not deletion on disk.

**Why:** [`:piclose` promises recovery before the first prompt](../README.md#coding-agent). `src/workspace/panes/pi.rs:323–342,544–575` protects `DraftKey::New` during first attachment. In-process fresh sessions instead clear the key (`src/workspace/panes/pi/controls.rs:93–117`), then adopt the next reported path. `saved_session_file` (`src/workspace/pi.rs:1143–1148`) checks whether a path is absolute, not whether one can resume it. Only the next `:pinew` transition explicitly checks the previous file and offers recovery (`src/workspace/pi.rs:872–878`).

**Proposal:** One draft-retention module should decide what to do when leaving a conversation via close, switch, fresh session or disconnect. Keep distinct the running RPC process, the conversation, and a file known to be resumable. Preserve the same-project pre-first-prompt return rule. If the draft cannot be uniquely restored, offer explicit recovery with origin context. Never overwrite another draft, seed a different conversation or automatically send recovered work. Keep filesystem checks off the editing thread.

**Proof:** Cross both ways of starting a conversation with each way of leaving it, before and after the first persisted prompt. Verify real recovery rather than just a nonempty map. Include two unsent sessions in the same checkout, resume by ID versus path, a failed switch, rich attachments and edits during close. After explicitly clearing all drafts, ordinary quit must succeed.

## Other reproduced inconsistencies

### 4. Finish modal edits before taking a reply snapshot

In the native extension's multiline editor with `Fixture prefill`, press Esc, `3iX`, then `Ctrl-y`. The extension received `XFixture prefill`. Adding Esc before `Ctrl-y` delivered `XXXFixture prefill`. The ordinary Pi draft already handles counted Insert (`src/workspace/panes/pi/delivery.rs:232–253,348–363`); the reply reads the snapshot directly (`src/workspace/panes/pi/questions.rs:351–369`). Nest exits Insert separately (`src/workspace/panes/nest.rs:217–235`).

**Proposal:** The modal editor should know whether finishing an edit expands text and whether it succeeded. Let each explicit submission use that result before validating or extracting its payload. The caller should not inspect the first command in `pending_recipe` or infer failure from a nonempty feedback string. Keep protocol limits and send keys local. Verify counted Insert and open-line edits, including overflow: no partial reply and no loss of the editable text. Keep ordinary refused submissions editable.

### 5. Treat restoring a rich draft as loading, not typing

Type `ORIGINAL`, append a source quote with Visual `Space pa`, switch to a different saved session and back. `u` removed **both** the original text and the quote; `Ctrl-r` restored both. With only `ORIGINAL`, `u` reported `Already at oldest change`. This is not undo reaching into another conversation.

`draft_document` (`src/workspace/panes/pi/delivery.rs:175–185`) loads plain text directly but builds rich content by performing an undoable replacement into an empty document (`src/document/mod.rs:889–905`). The queue projection repeats that construction (`src/workspace/panes/pi/queue.rs:176–188`).

**Proposal:** Initialize a document from validated rich content with a clean history root. Use it when materializing a snapshot. Actual quote insertion, stash retrieval by put and edits must remain undoable. Verify that only the first real edit after restoration is undone, for plain, quoted, image-only and mixed drafts. Persisting per-session undo trees is a separate decision and is not required.

### 6. Make the Pi tab own placement and the reading pane own queue space

**Two reproductions:**

- Open Pi, return to a source tab, `:buffers`, select `Pi prompt` and press Enter. Both tabs now show `Pi prompt`. The extra view is editable, lacks the Pi status and refuses `Space p/` with `Open the Pi transcript or draft…` even though it is the draft. `Space pp` returns to the original tab.
- At 108×30 with a recovery row visible, open session info (`Space pS`), then `Space pu`. Den moves focus to the draft but says `Make room above the Pi draft to focus the queue`. `Ctrl-c` to restore the transcript followed by `Space pu` works at the identical size.

**Why:** `src/workspace/panes/open_item.rs:122–133` treats Pi documents as reusable. Input checks the document (`src/workspace/panes/pi.rs:629–645`) but commands also check the tab (`src/workspace/panes/pi/commands.rs:179–194`). Meanwhile `sync_pi_queue_layout` selects a host by live transcript ID (`src/workspace/panes/pi/queue.rs:285–333`), although the same reading pane can show session info, saved history or a tool snapshot.

**Proposal:** Honor the [dedicated Pi tab](pi-integration.md#session-management) at open time. Prefer focusing or restoring its appropriate window over creating another live control surface. Keep generated snapshots distinct from the editable prompt and real working files. Do not blindly reuse Git's window-only rule: hiding Pi must not retire the session or draft. For the queue, use the actual reading pane above the draft, preserving its current buffer and caret. Distinguish missing host from insufficient height. Check Enter, splits, batch open, cycling, a closed Pi tab, `gf`, each reader and genuinely tiny terminals.

### 7. Separate draft recovery capacity from pending delivery

**Reproduced:** Start fresh, then type a different unsent draft and run `:pinew` seventeen times. The queue showed `Queue 17` with recovery rows 1 through 17. Sending an ordinary new draft then reported `Pi delivery storage is full; draft kept`. No seventeenth prompt was sent. The [delivery agreement](pi-integration.md#queue-ownership) describes 16 pending, in-flight or recovery snapshots.

**Why:** `src/workspace/panes/pi/controls.rs:26–33,90–103` admits unsaved drafts against the 64-draft limit but inserts them into delivery recovery. `src/workspace/panes/pi/delivery.rs:54–93,122–125,306–309` counts those same entries against 16 when sending. A retained draft and an uncertain submission are both recoverable, but only one has a delivery history.

**Proposal:** Resolve together with item 3. Keep unsent draft recovery in draft storage; show it alongside delivery recovery in the queue without silently consuming delivery slots. If a single quota is preferred, enforce it before committing a switch, not after. Keep the recovery path for uncertain submissions even at capacity. Prove behavior at 15, 16 and 17, including a failed submission and `dd` recovery, with no silent eviction or retry.

## Design risks, not additional reproduced bugs

### 8. Give every Pi submission one identity through acknowledgement

`src/workspace/panes/pi/delivery.rs:320–346,550–606` creates a row ID but sends an ordinary initial text prompt as `Send` without that ID. Images and follow-ups use `Deliver`. `src/workspace/pi.rs:778–787,945–947` translates the same native prompt operation into two acknowledgement shapes. `src/workspace/panes/pi.rs:81–87,720–757` and `src/pi_runtime.rs:80–91` carry the distinction through state and dispatch failure. The serial gate protects today's unnumbered prompts; I did not see duplicate sends.

**Proposal:** Carry a Den submission ID for plain prompts too. Keep the snapshot, its origin revision and the intended delivery together until acknowledgement. Let the RPC module own wire IDs and protocol order, and delivery own which draft may be cleared or recovered. Preserve the distinct semantics of steer, follow-up, rejection, disconnect and `agent_settled`. A new attachment type should not require another acknowledgement path. Test the same event sequences for text and images, especially edits before acknowledgement, refusal before dispatch, settlement before acknowledgement and disconnect.

### 9. Stop reconstructing conversation meaning from presentation

`src/workspace/pi/transcript/projection.rs:408–461` knows about message bodies, thinking and truncation. `src/workspace/picker/pi_conversation.rs:101–165` reconstructs them from headings, block positions, blank lines and `PiTone::Muted`. `src/workspace/panes/pi.rs:1197–1283` separately maps positions across renderings. The existing picker tests cover important cases; I did not observe a new search failure. Changing the appearance of a notice should not change what counts as a reply.

**Proposal:** Have the transcript projection expose searchable passage ranges and stable message identities alongside the existing entry and fold information. Preserve the visible content and current-page limits rather than retaining a second history. The picker should only rank, filter, preview and select passages. Keep the existing shared live/saved renderer. Check that changing heading style, truncation notices, separators or thinking visibility leaves the same substantive replies searchable in both modes.

## What to preserve

- The first audit's separation of input owner, command target and open item. The Pi examples need those rules applied consistently, not a universal window trait.
- Git's working-row projection and exploration's independent visit accounting. The same kind of separation is useful for transcript meaning versus picker presentation.
- Shared editor operations, registers and rich snapshots, with separate Pi and Nest protocols. A draft is not a queued message; a recovery row is not permission to send.
- Operation-specific project scope and the distinction between private-state replacement and writing user files. Neither needs to become a general application framework.

## Baseline evidence and limits

On Linux, `cargo fmt --all -- --check` and `cargo test --locked` passed (1,092 tests, none ignored). Pedantic Clippy ran across all targets with warnings; the ranking above reflects consequences, not warning counts. I exercised the verified debug binary in isolated terminal sessions with disposable files, fresh state, native Pi 1.10.0, synthetic JSONL conversations, a loopback-only model configuration and the existing questions fixture. The confirmation and multiline results came from the extension's recorded answers, not just screen text. The three crashes were separate processes with backtraces and ASCII controls.

These were manual reproductions at the reviewed revision. Findings 8–9 identified design risks, not observed delivery failures or false matches.

## Implementation and verification

1. **Document ranges (1).** `Document::lines_touched` maps a half-open range to inclusive logical lines. An empty span uses its own line; ending at the next line’s start excludes that line. `line_of` still requires a valid offset. The three failing inputs and their ASCII controls now complete in real terminals. Tests also check resulting text, selections, undo, CRLF and unterminated lines.
2. **Visible decisions (2).** [Confirmation policy](../src/workspace/confirmation.rs) now checks the attachment, question sequence and actual draw. At 18×2, `y` left the question pending. After restoring 108×30, a fresh `n` reached the extension as `false`. [Regression tests](../tests/confirmation.rs) also cover repeats, cancellation, replacement and timeout.
3. **Draft lifecycle (3, 5, 7).** [Draft retention](../src/workspace/panes/pi/drafts.rs) distinguishes a fresh conversation from a verified file and session ID. The same-project reopen restored the unsent draft. `dd` recovered a different draft without replacing the active one. Undo after switching back kept the original rich draft intact. With 17 drafts retained, a new prompt reached the isolated model endpoint instead of hitting the 16-slot delivery limit. That endpoint refused the connection; the separate loopback suites verify successful delivery.
4. **Modal submission (4).** The [shared editor](../src/workspace/modal_target/commands.rs) finishes the edit and reports refusal before Pi, a question or Nest takes its snapshot. The native extension recorded `XXXFixture prefill` from `3iX Ctrl-y` without an intervening Esc. Tests cover counted open lines and failed expansion without partial submission.
5. **Pi windows (6).** [Pi placement](../src/workspace/panes/pi/windows.rs) focuses or restores live controls in the Pi tab. Open Buffers returned to the original caret with `Space p/` available. After closing the whole tab, `Space pp` restored it. `Space pu` worked over session info and saved history. [Lifecycle tests](../src/workspace/panes/pi/lifecycle_tests.rs) also exercise tool output, missing readers, insufficient height, split and batch refusal, and ordinary working files.
6. **Delivery and conversation search (8, 9).** Plain and image prompts now follow the same [identified delivery path](../src/workspace/panes/pi/delivery.rs). Tests exercise stale replies, failure, disconnect and early settlement. The [transcript projection](../src/workspace/pi/transcript/projection.rs) supplies message identities and visible passages to the picker. Changing tool display still exposed the same prose and excluded tool-only rounds. No separate history store was added.

Local Linux verification passed: `./scripts/verify.sh` (1,128 Rust tests, none failed or ignored, formatting, strict Clippy, build, smoke, LSP, replay and whitespace checks) and the separate Pi, rich Pi, Nest, coverage and Git review PTY suites. See [testing notes](testing.md) for the isolated fixtures and Ghostty workflow. No macOS or Rust 1.90 CI result is implied.
