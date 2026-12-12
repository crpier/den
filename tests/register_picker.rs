use den::{
    document::{Document, ImageReference, RichText},
    editing::{
        Input,
        registers::{RegisterKind, RegisterName, RegisterValue},
    },
    terminal_ui,
    theme::Theme,
    workspace::{Effect, Workspace},
};
use ratatui::{Terminal, backend::TestBackend, style::Color};
use std::sync::Arc;

fn input(workspace: &mut Workspace, input: Input) {
    let mut effect = workspace.handle(input);
    while let Some(pending) = effect {
        let Effect::Picker(request) = pending else {
            panic!("expected only picker work");
        };
        effect = workspace.finish_picker(request.run());
    }
}

fn keys(workspace: &mut Workspace, keys: &str) {
    for key in keys.chars() {
        input(workspace, Input::Char(key));
    }
}

fn write(workspace: &mut Workspace, letter: char, text: &str, kind: RegisterKind) {
    workspace.registers.write(
        RegisterName::parse(letter),
        RegisterValue::new(text, kind),
        true,
    );
}

#[test]
fn searches_content_beyond_the_excerpt_and_puts_using_the_register_shape() {
    let mut w = Workspace::new(Document::from_text("top\norigin\nbottom\n"));
    let saved = format!("{}\nfinal marker\n", "word ".repeat(110));
    write(&mut w, 'a', &saved, RegisterKind::Linewise);
    write(&mut w, 'b', "unrelated", RegisterKind::Characterwise);
    keys(&mut w, "js\"");
    assert_eq!(w.picker().unwrap().title(), "Registers");
    assert_eq!(w.picker().unwrap().len(), 3); // unnamed plus a, b
    input(&mut w, Input::Paste("final marker".into()));
    let picker = w.picker().unwrap();
    assert_eq!(picker.len(), 1);
    assert!(picker.label(0).unwrap().starts_with("[a] "));
    assert!(!picker.label(0).unwrap().contains("final marker"));
    assert!(w.picker_accepts_synchronously(&Input::Enter));
    input(&mut w, Input::Enter);
    assert!(w.picker().is_none());
    assert_eq!(
        w.document.snapshot().to_string(),
        format!("top\norigin\n{saved}bottom\n")
    );
    assert_eq!(
        w.registers.get(RegisterName::parse('a')).unwrap().text(),
        saved
    );
    keys(&mut w, "u");
    assert_eq!(w.document.snapshot().to_string(), "top\norigin\nbottom\n");
}

#[test]
fn clear_is_contextual_and_removes_only_the_selected_slot() {
    let mut w = Workspace::new(Document::from_text("origin"));
    write(&mut w, 'a', "quoted text", RegisterKind::Characterwise);
    keys(&mut w, ":reg");
    input(&mut w, Input::Enter);
    input(&mut w, Input::Down);
    input(&mut w, Input::Escape);
    keys(&mut w, "sk");
    let help = w.picker().unwrap();
    assert_eq!(help.title(), "Keybindings");
    assert!(
        (0..help.len())
            .filter_map(|row| help.keymap(row))
            .any(|binding| {
                binding.context.label() == "Registers" && binding.mapping == "Ctrl-d"
            })
    );
    input(&mut w, Input::Control('c'));
    assert_eq!(w.picker().unwrap().label(1), Some("[a] quoted text"));
    assert!(!w.picker_accepts_synchronously(&Input::Control('d')));
    input(&mut w, Input::Control('d'));
    assert_eq!(w.picker().unwrap().len(), 1);
    assert!(w.registers.get(RegisterName::parse('a')).is_none());
    assert_eq!(w.registers.get(None).unwrap().text(), "quoted text");
    assert!(w.registers.get(RegisterName::parse('+')).is_none());
    assert_eq!(w.document.snapshot().to_string(), "origin");
}

#[test]
fn neither_clear_nor_put_acts_on_a_register_replaced_behind_the_picker() {
    let mut w = Workspace::new(Document::from_text("origin"));
    write(&mut w, 'a', "old value", RegisterKind::Characterwise);
    keys(&mut w, "s\"");
    input(&mut w, Input::Down);
    write(&mut w, 'a', "new value", RegisterKind::Characterwise);
    input(&mut w, Input::Control('d'));
    assert!(w.picker().unwrap().status().unwrap().contains("changed"));
    input(&mut w, Input::Enter);
    assert!(w.message.contains("Register changed"));
    assert_eq!(w.document.snapshot().to_string(), "origin");
    assert_eq!(
        w.registers.get(RegisterName::parse('a')).unwrap().text(),
        "new value"
    );
}

#[test]
fn choosing_a_rich_register_does_not_flatten_it_into_a_plain_buffer() {
    let mut w = Workspace::new(Document::from_text("keep this text"));
    let image = RichText::image(ImageReference {
        label: "Screenshot".into(),
        bytes: Arc::from([1, 2, 3]),
        mime_type: "image/png".into(),
        filename: None,
        pixel_size: None,
    })
    .unwrap();
    let value = RegisterValue::from_content(image, RegisterKind::Characterwise);
    let name = RegisterName::parse('a');
    w.registers.write(name, value.clone(), true);
    let revision = w.document.revision();
    keys(&mut w, "s\"");
    input(&mut w, Input::Down);
    input(&mut w, Input::Enter);
    assert!(w.picker().is_some());
    assert!(!w.message.is_empty());
    assert_eq!(w.document.snapshot().to_string(), "keep this text");
    assert_eq!(w.document.revision(), revision);
    assert_eq!(w.registers.get(name), Some(&value));
}

#[test]
fn register_letters_and_numbered_preview_remain_readable_in_a_narrow_picker() {
    let mut w = Workspace::new(Document::from_text("origin"));
    write(
        &mut w,
        'a',
        "first line\nfollow-up",
        RegisterKind::Characterwise,
    );
    keys(&mut w, ":registers");
    input(&mut w, Input::Enter);
    input(&mut w, Input::Down);
    let request = w.next_picker_preview().unwrap();
    w.finish_picker_preview(request.run());
    let (width, height) = (33, 22);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let theme = Theme::default();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let lines = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    let (y, x) = lines
        .iter()
        .enumerate()
        .find_map(|(y, line)| {
            line.find("[a]")
                .map(|at| (y, line[..at].chars().count() + 1))
        })
        .unwrap();
    let cell = &buffer[(x as u16, y as u16)];
    assert_eq!(cell.fg, Color::from(theme.syntax.literal));
    assert_eq!(cell.bg, Color::from(theme.picker_selection));
    assert!(lines.iter().any(|line| line.contains("Ctrl-d clear")));
    assert!(lines.iter().any(|line| line.contains("2   follow-up")));
}
