use super::*;
use crate::{
    document::{Document, rendered_markdown::render_local},
    editing::Input,
    workspace::Effect,
};

fn ex(w: &mut Workspace, command: &str) -> Option<Effect> {
    assert!(w.handle(Input::Char(':')).is_none());
    assert!(w.handle(Input::Paste(command.into())).is_none());
    w.handle(Input::Enter)
}

fn refuse_substitution(w: &mut Workspace) {
    let before = w.document.revision();
    assert!(ex(w, "%s/old/new/g").is_none());
    assert_eq!(
        w.substitution_feedback().as_deref(),
        Some("Substitute needs an editable document")
    );
    assert_eq!(w.document.revision(), before);
    assert!(w.handle(Input::Control('c')).is_none());
}

#[test]
fn editable_agent_drafts_cannot_be_substituted_exported_or_written_with_quit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("not-a-draft.txt");
    for (doc, label) in [
        (Document::from_pi_draft("old"), "Pi prompt"),
        (Document::from_nest_draft("old"), "Nest prompt"),
    ] {
        let mut w = Workspace::new(doc);
        let id = w.active_document_id();
        w.layout_panes(80, 20);
        for input in [Input::Char('i'), Input::Char('X'), Input::Escape] {
            assert!(w.handle(input).is_none());
        }
        assert_eq!(w.document.snapshot().to_string(), "Xold");
        assert_eq!(w.item_label(id).as_deref(), Some(label));
        refuse_substitution(&mut w);
        for command in ["w", "wq"] {
            assert!(ex(&mut w, command).is_none());
            assert_eq!(w.message, "Draft kept in memory only; nothing sent");
            assert!(w.prompt().is_none() && !w.should_quit);
        }
        assert!(ex(&mut w, &format!("w {}", path.display())).is_none());
        assert_eq!(w.message, "Focus a writable document to save");
        assert_eq!(w.document.snapshot().to_string(), "Xold");
        assert!(w.prompt().is_none() && !path.exists());

        // The draft stays an editable, non-writable item even with a normal
        // scratch window focused elsewhere.
        assert!(ex(&mut w, "new").is_none());
        assert_ne!(w.active_document_id(), id);
        let draft = w.open_item(id).unwrap();
        assert_eq!(draft.label(), label);
        assert!(matches!(draft.editing(), Editing::Ordinary));
        assert!(draft.write_destination().is_none());
        assert!(ex(&mut w, "w").is_none());
        assert!(w.choosing_save_path());
    }
}

#[test]
fn reader_documents_and_terminal_inspection_refuse_substitution_and_explicit_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unexpected.txt");
    let read_only = [
        (
            Document::from_web("old", "https://example.invalid/fixture".parse().unwrap()),
            "Web documents are read-only",
        ),
        (
            render_local("old".into(), dir.path().join("fixture.md")).unwrap(),
            "Rendered Markdown is read-only",
        ),
    ];
    for (doc, reason) in read_only {
        let mut w = Workspace::new(doc);
        refuse_substitution(&mut w);
        assert!(ex(&mut w, "w").is_none());
        assert_eq!(w.message, reason);
        assert!(ex(&mut w, &format!("w {}", path.display())).is_none());
        assert_eq!(w.message, "Focus a writable document to save");
        assert!(!w.document.is_dirty());
        assert!(!path.exists());
    }

    let mut w = Workspace::new(Document::from_text("source"));
    assert!(ex(&mut w, "term").is_none()); // No terminal effect is run.
    let id = w.active_document_id();
    assert!(w.terminal_input_mode());
    assert!(w.handle(Input::Control('/')).is_none());
    refuse_substitution(&mut w);
    assert!(ex(&mut w, "w").is_none());
    assert_eq!(w.message, "Terminal output is read-only");
    assert!(ex(&mut w, &format!("w {}", path.display())).is_none());
    assert_eq!(w.message, "Focus a writable document to save");
    assert!(!path.exists());
    assert!(w.handle(Input::Char('i')).is_none());
    assert!(matches!(
        w.handle(Input::Char('x')),
        Some(Effect::Terminal { document, keys }) if document == id && keys == [Input::Char('x')]
    ));
}
