use zgx::{compose::prelude::*, widgets::Ui};

#[test]
fn a_password_field_tells_assistive_technology_bullets_and_never_its_text() {
    let mut ui = Ui::new(400., 200.);
    let value = ui.signal(String::from("hunter2é"));
    let mounted = ui.mount(
        column().child(
            text_input("Password", value.clone())
                .secure(true)
                .id("field")
                .w(240.),
        ),
    );
    ui.prepare_frame();
    let field = mounted.find("field").unwrap();
    assert!(ui.input.focus(&ui.scene, Some(field)));
    ui.prepare_frame();

    let semantics = ui.semantics.borrow();
    let node = semantics.get(field).unwrap();
    let bullets: String = std::iter::repeat_n('\u{2022}', 8).collect();
    assert_eq!(node.value.as_deref(), Some(bullets.as_str()));
    assert_eq!(node.text_selection, Some((24, 24)));
}

#[test]
fn a_password_fields_placeholder_shows_as_text_and_its_value_as_bullets() {
    use zgx::scene::{NodeId, NodeKind};

    let mut ui = Ui::new(400., 200.);
    let value = ui.signal(String::new());
    let mounted = ui.mount(
        column().child(
            text_input("Password", value.clone())
                .secure(true)
                .placeholder("Paste your API key")
                .id("field")
                .w(240.),
        ),
    );
    ui.prepare_frame();
    let field = mounted.find("field").unwrap();

    let painted = |ui: &Ui| -> (String, bool) {
        let scene = ui.scene.borrow();
        let mut nodes: Vec<NodeId> = vec![field];
        let mut cursor = 0;
        while cursor < nodes.len() {
            nodes.extend_from_slice(scene.children(nodes[cursor]));
            cursor += 1;
        }
        nodes
            .into_iter()
            .find_map(|id| match scene.kind(id) {
                NodeKind::Text { text, .. } => Some((text.to_string(), scene.font(id).masked)),
                _ => None,
            })
            .unwrap()
    };

    assert_eq!(painted(&ui), ("Paste your API key".into(), false));
    value.set("hunter2".into());
    ui.prepare_frame();
    assert_eq!(painted(&ui), ("hunter2".into(), true));
    value.set(String::new());
    ui.prepare_frame();
    assert_eq!(painted(&ui), ("Paste your API key".into(), false));
}
