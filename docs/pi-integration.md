# Pi integration: decisions and delivery

**Implemented scope.** All six approved stages are in the working tree, including the shared supporting editor features. [Pi decisions](design.md#pi-integration) distinguish agreed targets from proposals. Keep explicit submission, one attached session and Pi-owned history.

## Implementation plan

1. **Pi tab and RPC interactions.** Keep one Pi session attached, scope Pi status to its tab, support notifications and all four question types. Verify a blocking request while editing elsewhere, timeout, cancellation, stale replies and focus restoration.
2. **Shared editing and registers.** Preserve mixed selections of text, annotations and images across yank, put, deletion, undo and register previews. Add the Registers picker and stash action. Verify a round trip across sessions and atomic refusal in plain-text buffers.
3. **Draft composition.** Add expandable quotations, image paste and file attachment, thumbnails and enlarged previews. Extend explicit path completion and file-picker insertion. Check actual Ghostty output, narrow layouts, clipboard errors and what the model receives.
4. **Delivery and context.** Implement [queue ownership](#queue-ownership), retraction into registers, abort, context monitoring, session information and last-in-queue compaction. Test with a gated loopback model: delivery order, new arrivals, abort, rejected or uncertain sends, late responses, pending compaction and session isolation.
5. **Command and session controls.** Integrate command discovery with autocomplete and pickers, model and effort controls, fresh sessions and checkout-scoped resume. Test inline skill text and action selection without accidental submission.
6. **Transcript and tool inspection.** Add history navigation, conversation picker, working-file jumps, stable reading positions, independent thinking visibility and consistent tool folds. Verify streaming, pre-compaction history, unsaved file reuse and return to the live tail.

Use existing editor interactions and standard Pi RPC throughout. Test each stage through public workflows, then run the full project verification and agent PTYs. Review Ghostty stills and recordings during the work. Compare equivalent controls with configured Neovim, including in constrained windows. Use distinct colors for meaningful roles without relying on color alone. The stages describe scope; see the [README](../README.md#coding-agent) for shipped controls.

## Baseline before these changes

Before the six stages, Den launched native Pi via RPC. It had a modal Markdown draft, a navigable read-only transcript, Visual quotes including unsaved edits, live text and thinking, tool summaries and folds, usage and timing, model selection, named sessions, browsing and switching across checkouts, retained drafts and abort. Users could compose while busy, but **Hold until idle** did not queue or steer.

An installed skill, template or extension command could work when typed into a draft and submitted while idle. The earlier integration did not discover these commands, ignored some of their output and canceled interactive requests. Pi's built-in terminal commands are a different category. Sending `/model`, `/tree` or `/compact` as ordinary prompt text does not invoke the terminal UI.

## Pi controls and extension feedback

| Workflow | Interaction |
|---|---|
| 1. Know what Pi did | **Agreed:** show extension notifications in the status area and `:messages`, with persistent extension status in the agent status line. Distinguish a command being handled from the operation succeeding. Surface failures, retries, compaction and completion. |
| 2. Answer Pi | **Agreed:** support RPC `select`, `confirm`, `input` and `editor`. Use a picker for choices, a confirmation dialog for decisions, a modal prompt for short replies and a temporary editable buffer for multiline replies. Preserve the draft. If Pi already has focus, the question can open directly. Otherwise keep a pending indicator in the Pi tab, offer a shortcut to answer and return to the previous editing context. When Pi needs an answer while another tab is active, show one existing Den toast per blocking request without changing focus. Do not repeat it or add a global indicator. Cancel, timeout, disconnect and session switch must not deliver an answer to a different request. |
| 3. Find commands, skills and templates | [Agreed direction and inline skill mentions](#slash-commands-and-skills). |
| 4. Control the next turn | [Model and effort pickers, cycling shortcuts and independent thinking visibility](#model-and-thinking-controls) agreed. |
| 5. Manage context | [Always-visible usage, session information by keymap, manual compaction last](#context-and-compaction). |
| 6. Start fresh or return | Start a new conversation without closing Pi by hand; preserve the old draft under the old identity. Default to the current checkout; show the working directory and allow searching across checkouts. Use `:piname` on the attached session, not a picker rename action. Make a checkout mismatch visible before following paths or acting on files. Never silently change Den's project pin. |

**Agreed extension boundary:** Den implements the general Pi RPC interactions. If a user extension misbehaves outside the native TUI, correct that extension rather than special-casing it in Den. This does not require emulating arbitrary terminal widgets or TUI key handlers.

**Request handling:** `Space Space q` answers a pending request from the current editing context. Den accepts one blocking request at a time; it cancels overlapping questions instead of displacing an open dialog. Replies are matched to the originating Pi process and request. Den supports up to 1,024 options (256 KiB combined) and 64 KiB answers.

For a confirmation, require a fresh yes/no key after drawing the current question and both choices. Ignore repeats and invalidate queued answers on resize, replacement or expiry. Long questions scroll. Esc and `Ctrl-c` can still cancel a hidden confirmation. Text replies, ordinary drafts and Nest submissions finish counted Insert and open-line edits before taking the snapshot. If expansion fails, keep the text editable and do not send a partial answer.

## Correcting the last prompt

**User workflow:** In native Pi the user mainly opens `/tree` to finish an accidentally submitted prompt or add something forgotten. In Den, Enter already inserts a newline. Retract and rewrite a pending message before delivery; use a steer for extra instructions that do not invalidate work in progress.

**Deferred:** Neither `/tree` nor **Edit last prompt** is in the plan. Revisit only if a need remains after using explicit submission, retraction and steering. The narrower action considered was: Return to the point just before that prompt in the same Pi session and restore the prompt for editing, without automatic submission or losing a newer draft. Preserve the old branch in Pi. This changes conversation context, not files, tool side effects or Git state. It is not the rejected shortcut for copying an assistant response.

Pi 1.10.0 exposes tree reading but not navigation over standard RPC. A Pi extension command could use `ctx.navigateTree` while idle; verify actual navigation and recovery of attachments before committing to this route. Never rewrite Pi’s session file from Den.

## Context and compaction

**Implemented:** Use `Space Space S`, not `/session`, for a navigable read-only session information buffer (name, ID, file, actual working directory, model, context, usage, cost and pending work). Use `Ctrl-6` to return to the transcript. Keep context usage continuously visible in the Pi tab without automatic threshold warnings. Pi’s `get_session_stats` can return null context usage immediately after compaction. Prefer a labeled estimate from `estimatedTokensAfter` until fresh usage arrives; never show a stale pre-compaction count as current.

**Compact last (`Space Space C` or `/compact [instructions]`):** The user often queues one or two follow-ups before leaving the desk. Run requested compaction after that work, before the next visit when the provider cache may have expired. This is a scheduling rule for an explicit request, not automatic compaction on every idle transition. Keep Pi’s threshold and overflow handling independent.

**Interaction:** Show one retractable “Compact when idle” row after pending messages. Later messages go before it until compaction starts. Repeating `/compact` updates optional instructions instead of adding a second operation. If already idle with an empty queue, run immediately. Keep it session-local. Show a foldable summary with before and estimated after counts when available. Don’t imply completion on abort or failure.

**Feasibility:** The user’s `queued-compact.ts` intercepts `/compact` only in Pi’s TUI. Den can schedule its own native RPC `compact` operation without depending on that extension. Wait for `agent_settled`, not `agent_end`, account for submissions awaiting acknowledgment and verify idle state and zero pending messages before dispatch. This is not an atomic reservation against extension activity. The extension currently clears a pending request on any intervening compaction.

**Agreed — intervening automatic compaction:** Unlike the extension, keep the request pending through subsequent work. If Pi automatically compacts during the first follow-up and then handles a second, still compact at the end. If a successful automatic compaction was itself the last operation, avoid a redundant second compaction.

## Session management

**Agreed scope:** Keep Pi’s transcript and draft together in a dedicated tab. Display context, activity, queue counts and ongoing extension status there, not in other tabs or the global tab bar. Switching tabs does not stop Pi.

**Implemented:** `Space Space s` / `:pisessions` starts in the current checkout or the working directory outside Git. Toggle all checkouts with `Ctrl-f`; scope applies before the 256-session cap. `*` marks the attached session and `!` marks a checkout mismatch. Filter by name, opening prompt or working directory. Browse while working; switch when idle. `:piname NAME` renames the attached idle session. Use Pi’s reported name for the attached file, including for filtering. Other files use bounded head/tail samples; a missed rename can hide a match. When names are sampled, offer `:pi /absolute/session.jsonl` rather than reading entire sessions during discovery.

Use the same picker for `/resume`. `Space Space n` (`:pinew`) starts a fresh session; `Space Space N` opens `:piname ` to rename the active session. The `/new` and `/name` actions open editable commands for confirmation. Preserve unsent drafts with their originating sessions. Neither starting nor resuming sends a prompt or changes Den’s project pin.

Open Buffers focuses or restores the live transcript and draft in their own Pi tab. Neither can be duplicated by splitting, batch opening or cycling. After closing the tab, `Space Space p` restores it without restarting Pi. The transcript, session info, tool output and saved history share the reading pane above the draft. `Space Space u` uses space in that pane without replacing its contents or moving its caret. Returning through the draft restores the transcript there at its previous position. Switching sessions or starting fresh retires the previous session’s generated snapshots, including from buffer cycling.

Pi’s logical working directory can differ from both the launch directory and the session file’s parent. On resume, read the header of the file Pi actually attached (up to 64 KiB). Use that directory for session info, draft path completion, path insertion and relative transcript references. A fresh session inherits it. If the directory cannot be established, don’t silently resolve Pi paths against Den’s checkout.

## Model and thinking controls

**Controls:** Offer both direct selection and dedicated cycling shortcuts for model and thinking effort. Use Pi’s `cycle_model`, `cycle_thinking_level` and `get_available_thinking_levels` rather than maintaining a second cycling order or hardcoding levels. After changing models, reflect the actual effort Pi reports. Keep the existing status information and never submit the draft to change settings. Independently toggle the thinking text Pi exposes without changing effort or tool folds.

**Normal-mode keys:** Use `Space Space m` for the model picker and `Space Space t` for tool display. Use `Space Space h` for effort, `Space Space M` and `Space Space H` to cycle model and effort respectively, and `Space Space T` for thinking visibility. Keep Insert-mode completion keys free.

## Slash commands and skills

**Interaction:** Use Den’s existing Insert-mode autocomplete for slash commands at the start of a draft and skills anywhere in the draft. Use `Space Space /` for the separate Pi action picker and `Ctrl-f` to request a fresh list. Keep Normal `/` as search. Selecting `/model` or `/resume` opens the corresponding picker. Skills and prompt templates insert editable text, not an immediate submission. Allow optional instructions before explicitly running `/compact`.

**Command sources:** Discover skills, prompt templates and extension commands via `get_commands` on the attached Pi process. It returns names, descriptions when available, and origins, not a general contract for safely executing arbitrary extensions on selection. Den must map supported built-in terminal commands to its own actions or Pi RPC operations. Reuse those actions across shortcuts, pickers and completion. Never forward a terminal-only action as if it were a prompt.

**Observed Pi behavior:** The user may remember a skill halfway through composing a request. In a Pi 1.10.0 RPC session with a disposable skill and loopback model, `/skill:sample inspect this` expanded to the skill instructions plus the request, even on a later turn. The same token mid-sentence or on a later line reached the model as literal text. A mention does not guarantee invocation.

**Agreed — inline skill mentions:** Completing a skill replaces only the partial token with literal `/skill:name` in place. For example, `Use /skill:code-review and then /skill:codebase-design` is sent as written. The user expects the model to recognize these references and accepts that it may not load every skill. Do not move mentions to the front, expand instructions in Den or track them as attachments. Leave native expansion of a leading command to Pi.

## Make the conversation work like the rest of Den

| Workflow | Interaction |
|---|---|
| 7. Move from conversation to code | **Agreed:** `gf` / `gF` on transcript references and tool paths visit the actual file buffer, preserving unsaved changes and the transcript position. Resolve relative paths against **Pi's checkout**, not the editor launch directory. A historical tool result is not the current file. Offer Git comparisons through existing Git actions, not inferred per-agent patches. |
| 8. Bring files into a prompt | [Expandable annotations and general path insertion](#paths-and-annotations). |
| 9. Reuse an exchange | **Decided:** no dedicated edit-last-reply or copy-response action. Navigate to the passage in the transcript, select it and use Visual `Space Space a` for a quotation or ordinary yank and put for editable text. The conversation picker already addresses finding previous exchanges. |
| 10. Inspect work as it happens | **Agreed:** all calls start collapsed by default. No tool-specific exceptions, including edits and Bash. Streaming, completion and failure never open a fold. Show status on the closed row. Keep Enter for individual folds and `Space Space t` for the whole transcript. Inspect available live output and recorded results on demand; `K` opens a navigable read-only result buffer. Distinguish recorded output, clipped output and current file contents. |
| 11. Navigate long conversations | [Transcript motions, conversation picker, stable reading position and access to older history](#transcript-navigation) agreed. |
| 12. Send visual context | [Screenshot attachment and preview in Ghostty](#image-attachments) agreed. |
| 13. Run a command with or without sharing output | **Excluded:** no Pi `!` or `!!` shortcuts. The user only occasionally uses `!!` and prefers Den’s integrated terminal for this. Share selected output explicitly if needed. A leading `!` in the draft does not ask Den to execute a command. |

## Transcript navigation

**Controls:** In the transcript, use `]p` / `[p` for user prompts, `]a` / `[a` for assistant replies, `]t` / `[t` for tool calls and `]e` / `[e` for errors. Keep tool motions local to the transcript: in source buffers `]t` / `[t` still navigate TODOs. Enter toggles the fold under the caret. Preserve the reader’s position through streaming, folding and refresh. `G` jumps to the latest activity and resumes following it. Load older history on demand, including pre-compaction entries. Reading history does not restore model context.

Use `Space Space f` to preview an exchange and jump to it in the current transcript, not to switch sessions or change the next prompt. Search user prompts by default; `Ctrl-f` adds substantive replies, including image placeholders, not tool-only or thinking-only rounds. Count matches against the selected scope. The shared live and saved projection identifies each message’s visible body ranges on the current page. The picker uses those ranges, not heading shapes, colors or blank lines. Generated clipping notices are not replies. Ordinary transcript search remains available.

Summary mode omits empty assistant headings for hidden calls. A closed summary is one tool stop (also an error stop if any call failed). Enter reveals the individual calls, which replace the summary as tool stops. `K` inspects one call, not the group. Fold actions include detail lines, even internal blank lines in literal output, but exclude separators.

Prompt motions count prompts, not pages. At the start of live context, match the first live prompt on the active saved branch by entry ID or, when RPC omits IDs, a unique match on timestamp and full content. Jump strictly before it. If the match is ambiguous or missing, stay put and suggest explicit browsing. Within saved history, skip pages without prompts in either direction. A miss at either end leaves the reader in place.

`Space Space B` / `:pihistory` reads the saved active branch, confirming Pi’s current leaf with a `get_entries` cursor rather than assuming the newest record belongs to that branch. Repeat for older pages, use `:pihistory newer` to go forward or `:pihistory live` to return. The reader bounds the snapshot (512 MiB, 250,000 entries, 32 MiB per record), pages (up to 48 entries, targeting 256 KiB of input with a single larger entry allowed) and message previews. Saved pages use the same fold display as the live transcript. Tool and thinking display choices on a saved page last across pages of that snapshot, independently of live settings. Enter overrides are page-local. Reopening from live starts at the defaults. It does not reconstruct missing history or navigate branches.

## Paths and annotations

**Expandable annotations:** Fold the editable fenced Markdown snapshot from Visual `Space Space a` to a standalone source label. Expand to read or edit the captured text, not the live file. The draft still contains the full quote for registers, undo and submission. See [Pi integration](design.md#pi-integration) for the `K` interaction.

**Plain path insertion:** Use Den’s own autocomplete and file pickers, not a Pi-specific `@` finder. Inserting a path sends no file contents or unsaved edits.

- When the directory is known, extend [path completion](../src/workspace/completion/paths.rs) to support unquoted text and absolute paths. Trigger on `./`, `../` or `/`, not bare `src/`. The user wants to request paths deliberately without competing with other future sources. Previously Insert-mode path completion expected a quoted relative path in a file-backed buffer.
- When only a filename is known, use **Insert path** in a file picker such as `sf`. Return to the originating editable buffer and insert the selected path at the caret without opening the file or submitting anything. A Pi draft needs a path that resolves from Pi’s checkout, which may differ from Den’s project. Do not silently retarget an insertion to another buffer or session. Use `Ctrl-y` for the selected file; clear marks first.

**Shared slash prefix:** In a Pi draft, offer the applicable commands or skills and matching root paths in the same autocomplete menu, with distinct kinds. Once a second slash makes the token a path (`/usr/`), show paths only. Explicit `./` and `../` are always paths.

## Image attachments

**Controls:** Paste screenshots (`Space Space v`) or choose image files (`Space Space o`), preview and remove them before submitting. The user frequently sends screenshots and wants actual thumbnails at the top of the prompt buffer as in T3 Code, alongside expandable labels like source annotations. See [Pi conversation appearance](appearance.md#pi-conversation).

**Interaction:** Snapshot the image on attachment so the preview matches what will be sent. Reuse the [terminal image renderer](../src/terminal_ui/pictures.rs) and rendered Markdown’s `[i` / `]i` motions. Let `K` enlarge the image, Escape return and deleting the label remove the attachment. The label and thumbnail refer to one attachment. Preserve draft contents if a model cannot accept images or a payload is too large.

Pi RPC accepts a text message and a separate ordered image list for prompts, steers and follow-ups, not arbitrary inline image positions. Keep the actual images with their draft or pending message. **Agreed:** images and annotations are [shared buffer and register content](design.md#rich-text-in-buffers-and-registers), not Pi-only metadata. Stashing and retrieving a screenshot must preserve its pixels even when the originating draft is gone.

**Agreed destination rule:** Share rich editing behavior, but keep buffers plain text by default, including ordinary scratch buffers. Allow full rich content in Pi drafts and registers. Refuse incompatible pastes before changing the destination rather than deferring the problem to save. Direct rendered Markdown editing and saving image assets are out of scope.

## Drafts and pending messages

**Interaction:** Keep a draft, steer the current task or follow up afterward. Show pending steers and follow-ups above the prompt. `Space Space u` focuses this separate read-only list. Only follow-ups still held by Den are retractable. To revise a follow-up, retract it, edit it as a draft and explicitly queue it again as a new submission. One stash belongs to the running Den process, independent of Pi sessions. Stash several prompts, switch sessions as with native `/resume`, and choose any stashed draft to restore in the current session. Restoring is not submitting. Switching by itself must not redirect a queued message.

**Implemented — automatic retention and explicit recovery:** Closing with Keep before sending the first prompt, including after `:pinew`, allows `:pi` in the same project to reopen the unsent draft. A prospective JSONL path alone does not establish a saved session. For a saved conversation, check the native file and session ID off the editing thread. Restore only a unique match into an empty prompt. Load text, annotations and images as the undo starting point, not an insertion. Later edits and puts remain undoable.

Inactive drafts appear as `Draft · not queued` in `:piqueue`. Check the selected origin, use `dd` to recover into the delete registers, then Esc and `p` to put it where wanted. This also works for an ambiguous match or a missing file. Recovery removes the inactive copy without changing the active draft or submitting work. Keep up to 64 inactive drafts in this Den process; refuse a handoff needing another slot rather than evicting one. These do not consume delivery slots.

**Agreed — Registers picker:** Extend Den’s [registers](../src/editing/registers.rs) to serve as the stash. Search and preview the contents rather than remembering register letters. Recover rich text, including source annotations and screenshots, but not the original buffer, cursor or undo history. The picker is useful outside Pi too. No separate stash store. Automatic retention of the current draft when switching sessions is unchanged.

**Stash and queue controls:**

- `Space Space z` / `:pistash` stashes the whole Pi draft in the first free named register. If all slots are occupied, keep the draft intact. Use `s"` or `:registers` to preview occupied slots and `Ctrl-d` to clear one. Retrieving content does not consume a register or submit the prompt.
- Show a compact, navigable list of pending messages above the active draft, never part of its outgoing text. Label each by delivery intent, not just its number. Use `Ctrl-g` to steer and `Ctrl-y` to send or follow up, as in Nest. Explicitly distinguish keeping a draft from stashing it. Do not silently convert an unsuccessful steer to a follow-up.

**Agreed — use registers for retraction:** `dd` on a local follow-up retracts it and puts the full contents, including images and annotations, in the usual delete registers. Yank copies without retracting. Leave the current draft alone; use `p` to put the content at the chosen position, then `Ctrl-y` to send or follow up or `Ctrl-g` to steer. If delivery won the race, report that without changing the registers.

**Agreed — independent undo:** Navigate, search, select and yank queue text as in Quickfix. `dd` acts on the whole local follow-up, not a line of editable prose. Retraction is not a draft edit. Neither `u` nor redo may schedule a message; recovery requires a put and explicit submission. The draft keeps its own undo history.

**Agreed — match Pi’s RPC abort:** `Space Space a` sends `abort` alone. Stop the active turn. Pi continues handling steers; Den continues dispatching follow-ups after Pi settles. Do not call `clear_queue`, pause pending work, or move messages back into the draft. This deliberately differs from Escape in Pi’s TUI. Keep requested compaction last, after the remaining work.

**Agreed — no editing state in the queue:** Retraction releases the slot immediately. Other messages continue normally; no reserved position or pause while rewriting. For example, retracting “Fix the tests” leaves “Commit the changes” eligible to run. Requeuing the revised follow-up puts it behind any remaining follow-ups and before pending compaction if it has not started. This supersedes the proposed edit-in-place hold.

## Queue ownership

**User preference:** Prefer standard RPC. Reconsider a Den companion extension if it demonstrably unlocks several major features, not just one small part of one feature. This is separate from supporting the user’s existing extensions.

**Investigation:** Pi 1.10.0’s documented extension interface can check for pending messages and submit new ones, but does not expose removal of a single queued message. Its tree navigation is not a reason to ship a companion while branching is deferred. RPC already covers command discovery, extension dialogs and status, context, model controls and image submission.

**Agreed — standard RPC, no companion:** Den holds its own session-specific follow-ups until Pi settles. Dispatch one at a time; stop offering retraction when dispatch begins. Pi extensions cannot see follow-ups still in Den. Send steers directly to Pi for delivery between model steps. Submitted steers are not retractable, even while pending. Distinguish Pi-owned items from retractable follow-ups in the display and action hints. Never silently retry a submission with uncertain delivery or run queued work in another session. A rejected queued follow-up moves to a recovery row. A disconnected session’s outstanding snapshots remain available for explicit recovery, not for automatic dispatch after reconnect. Den allows 16 pending, in-flight or recovery snapshots in its delivery store; retrieve recovery rows before sending more when full.

**Implemented — acknowledgements:** Each plain or image-bearing prompt, steer or follow-up has one Den submission ID. Keep the snapshot and intent together with the originating draft revision when applicable. Only a matching acknowledgement can clear that revision. RPC wire IDs and the order of acknowledgement and settlement are transport concerns; settling early does not acknowledge the submission or release the next follow-up.

**Protocol constraint:** Pi 1.10.0 RPC documents `queue_update` with the full steering and follow-up queues, but `clear_queue` withdraws both queues together. It does not expose an individual conditional withdrawal by stable ID. A clear-and-resend sequence can reorder or duplicate messages, including ones from extensions. Do not clear and rebuild Pi’s queue. Nest already supports individual withdrawal; share the interaction, not assumptions about transport.

## Session and queue boundaries

| Workflow | Decision |
|---|---|
| 14. Steer or follow up | [Delivery controls](#drafts-and-pending-messages). A steer guides the next model step after current tool calls. A follow-up waits for the task to finish. Neither requires concurrent model runs. See [queue ownership](#queue-ownership). |
| 15. Browse or branch history | **Excluded:** `/fork` and `/clone`. **Deferred:** `/tree` and Edit last prompt. The concrete use case is [correcting the last prompt](#correcting-the-last-prompt). |
| 16. Switch sessions, not parallel conversations | **Decided:** one active Pi conversation per Den process. Use `Space Space s` / `:pisessions` to browse and resume another session when idle. No concurrent Pi conversation per tab. See [earlier experiments](context.md#pi-parallel-side-questions). |
| 17. Run persistent automations | `/goal`, `/loop`, queued reload and queued compaction can involve later work, status, confirmation or session replacement. Den exposes the generic commands, status and questions. The extensions own their lifecycles. Den does not promise atomic arbitration with independently scheduled work. |

**Lower priority / leave in native Pi initially:** provider login and secrets, trust and MCP administration, global settings, themes, custom TUI components, session deletion/import and public sharing. Local export and a way to hand an idle session back to native Pi are useful separately. Sharing can disclose source, prompts and tool output; it is not just copying a reply.

## Interaction rules

- **Choose in a picker; read or edit in a buffer.** A list selects a session, command, model or turn. The destination supports ordinary movement, search, Visual selection and yank. Use existing file buffers for files on disk.
- **Expose one action in several places.** A `:pi…` action, shortcut, contextual Keymaps entry and picker row should agree about availability. Reserve `Space Space …` for frequent actions. Offer equivalents to native shortcuts without taking over Den's editing keys.
- **Separate composing, running and changing context.** Inserting text, submitting a prompt, running an extension, answering a question and moving a session's active branch have different effects. A late reply must not replace a newer draft, move the reader or affect another session.
- **Pi owns the conversation.** Prefer documented RPC and native entries. Keep display state in Den. Share the draft, picker and transcript interactions with Nest where they mean the same thing, not the protocols or capabilities. Revisit a companion only for multiple substantial gains.

## Evidence and limits

Compared Den's [RPC loop](../src/workspace/pi.rs), [draft and session handling](../src/workspace/panes/pi.rs), [transcript](../src/workspace/pi/transcript.rs), [tool display](../src/workspace/pi/tools.rs), [file references](../src/workspace/panes/file_reference.rs) and [PTY tests](../scripts/pi-pty.py) with installed Pi 1.10.0's `usage.md`, `slash-commands.md`, `keybindings.md`, `sessions.md`, `rpc-commands.md`, `rpc-extension-ui.md` and `json.md`. See [visual checks](testing.md#pi-visual-checks) and [native RPC tests](testing.md#pi-conversation). This is a workflow comparison, not a guarantee about older Pi versions or every installed extension.

- An isolated, credential-free Pi 1.10.0 RPC run with just the code-review skill and one extension command returned both in `get_commands`, not built-in terminal actions. `get_available_thinking_levels`, `get_entries` and `get_tree` worked; `navigate_tree` returned “Unknown command”. `get_entries` supports a cursor for *newer* entries, not backward paging. A large initial response can still exceed Den's 16 MiB record limit.
- In a disposable session, an extension command emitted a warning about missing prerequisites, then returned success with disposition `handled`. In the pre-change Den terminal session with the same extension, the draft cleared with no visible explanation. That version canceled the four supported dialogs and ignored `notify`. Pi's RPC UI does not reproduce arbitrary terminal widgets or TUI key handlers.
- Local extension inspection also found notification-based cache warnings and goal status, confirmation for replacing a goal, a TUI-only shortcut to edit the last reply, and separate queued reload/compaction commands. These examples inform the shortlist; they are not requests to hard-code individual extensions. No live conversation or provider account was used in the probes.
