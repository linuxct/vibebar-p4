use gtk4::prelude::*;
use gtk4::{Button, Label};

pub fn button(label: &str) -> Button {
    let button = Button::builder().label(label).build();
    button.add_css_class("btn");
    button
}

pub fn empty_button() -> Button {
    let button = Button::new();
    button.add_css_class("btn");
    button
}

pub fn label_button(label_text: &str) -> (Button, Label) {
    let label = Label::builder().label(label_text).build();
    label.set_overflow(gtk4::Overflow::Visible);

    let button = empty_button();
    button.set_overflow(gtk4::Overflow::Visible);
    button.set_child(Some(&label));

    (button, label)
}

pub fn icon_label_button(icon_text: &str, label_text: &str) -> (Button, Label, Label) {
    let icon = Label::new(Some(icon_text));
    icon.add_css_class("module-icon");
    let label = Label::new(Some(label_text));
    let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    content.add_css_class("module-content");
    content.append(&icon);
    content.append(&label);

    let button = empty_button();
    button.set_child(Some(&content));
    (button, icon, label)
}

pub fn set_button_label(button: &Button, cache: &mut String, text: String) {
    if text != *cache {
        button.set_label(&text);
        *cache = text;
    }
}

pub fn set_label(label: &Label, cache: &mut String, text: String) {
    if text != *cache {
        label.set_label(&text);
        *cache = text;
    }
}
