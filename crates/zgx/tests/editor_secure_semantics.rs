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
