# Den

Shared vocabulary for Den's editing and workspace experience.

## Language

**Tab**:
A workspace view with its own window layout and set of open items.
_Avoid_: Buffer tab (for a label that just switches items)

**Open item**:
A buffer or persistent tool that belongs to a tab and can be shown in one of its windows. An open item need not be displayed in any window.

**Pane**:
A slot in the tiled workspace layout.
_Avoid_: Window (when referring to the layout slot rather than what occupies it)

**Window**:
A place that shows a buffer or a widget. A **tiled window** occupies a pane; a **floating window** sits above the tiled layout.
_Avoid_: Fixed window (a tiled window can still move or resize)

**Widget**:
Interactive content shown in a window, such as a picker, whose primary purpose is something other than navigating or editing a text buffer.
_Avoid_: Panel (for this meaning)

**Picker**:
A widget for choosing from a list of results. File, branch, and keybinding pickers are kinds of pickers.

**Overlay**:
Content drawn above other content. Floating windows are overlays, but an overlay such as a toast does not have to be a window.

**Viewport**:
The visible portion of a buffer in a window. In a soft-wrapped document buffer, the top of the viewport can be a continuation of a logical line.

**Split**:
A division of the layout into two side-by-side or stacked regions. In casual editing talk, either resulting window can also be called a split.

**Buffer**:
A text target in memory, distinct from any saved file and from the window that shows it.
_Avoid_: File (when referring to in-memory content)

**Document buffer**:
A buffer containing a text document. A scratch buffer has no backing file.

**Generated buffer**:
A buffer that exposes text derived from another source for ordinary text navigation, search, and copying. Quickfix derives its rows from the Quickfix list; the displayed text is not the list itself.

**File buffer**:
The single in-memory buffer for a local file in a Den session. It can be open in more than one tab without creating another editing copy.

**Web document**:
A read-only document buffer holding a snapshot fetched from an HTTP(S) URL, with no backing file.

### Terminals

**Terminal buffer**:
A buffer that presents one terminal session's live and retained output as read-only text. Distinct terminal buffers have distinct sessions; multiple windows can show the same terminal buffer.
_Avoid_: Terminal panel, terminal window (when referring to the buffer)

**Terminal session**:
The shell or other program and its terminal state, including the screen and scrollback. A session can run without being shown in a window, and its retained output can outlive the program.
_Avoid_: Terminal buffer (when referring to the running job)

**Terminal screen**:
The session's current grid of cells, including their text, colors, and styles. It is distinct from the older rows kept in scrollback and from the window showing the buffer.

**Scrollback**:
Older terminal rows retained after they scroll off the terminal screen.
_Avoid_: Shell history (the shell's record of entered commands)

**Terminal Input mode**:
The mode in which keys go to the program rather than to Den's modal commands, except for shortcuts Den reserves.
_Avoid_: Insert mode (which edits a document buffer)

**Terminal inspection**:
Using Den's ordinary Normal and Visual modes on a terminal buffer. Inspection changes where keys go; it is not a separate mode, buffer, or session.
_Avoid_: Terminal Normal (as a separate mode name), scrollback mode

**Outer terminal**:
The terminal application that hosts Den's terminal frontend, such as Ghostty. It is distinct from the embedded emulator that maintains each terminal session's screen and scrollback.

### Nest

**Nest session**:
A root conversation and its forks. `:nest` browses sessions; it does not change the attached branch until a choice is accepted.

**Nest branch**:
One conversation in a Nest session, identified by its stable ID. A Den instance attaches to one branch at a time; sends, steers, and draft/queue commands address that branch. A branch is not a Git branch.

**Fork**:
A new Nest branch that inherits conversation history through a chosen boundary. It shares the source checkout and does not restore files.

**Draft**:
Unsent, editable prompt text owned by one Nest branch. A **Visual annotation** is an editable snapshot of selected text inserted into a draft, not a submission or a live reference.

### Workspace and editing

**Frontend**:
The terminal or graphical interface through which a person interacts with Den.
_Avoid_: Client (which suggests a client–server relationship)

**Project root**:
The directory that defines the scope of project tools such as project search. It can differ from the process working directory and a language server's root.
_Avoid_: Working directory (when referring to project scope)

**Jump**:
A deliberate departure from one document location to another, as distinct from routine cursor movement.

**Jumplist**:
The sequence of buffer locations a window can revisit by going backward and forward through jumps.
_Avoid_: Undo history (which records text changes)

**Symbol occurrence**:
A location in the current buffer that language tooling identifies as the same symbol as the one at the caret. In Rust, the validated occurrences form the `Ctrl-n` / `Ctrl-p` cycle and are the only locations eligible for idle occurrence highlighting.
_Avoid_: Text match (which need not refer to the same symbol)

**Symbol breadcrumbs**:
The trail of enclosing code symbols at a **Window**’s caret, from the outermost scope to the innermost. It describes the current location, not the path through files or past jumps.

**Quickfix list**:
An ordered working list of pinned source locations belonging to a **Tab**. A **Picker** or a dedicated **Widget** can show it; the list itself is not a **Buffer**.
_Avoid_: Jumplist (which records where a window has already navigated)

**Editing command**:
An editing action that can be invoked independently of the keybinding or frontend used to request it.
_Avoid_: Keybinding (when referring to the action itself)

**Edit transaction**:
A group of related document changes treated as one undoable edit.
_Avoid_: Command (when referring to the changes produced rather than the action requested)
