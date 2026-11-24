//! Written-syntax receiver facts: constructor, return type, clone alias, and
//! `Some(x)` over a written `Option<T>`. No inference beyond written text.

pub struct Widget;

impl Widget {
    pub fn new() -> Self {
        Widget
    }

    pub fn act(&self) {}

    pub fn halt(&self) {}

    pub fn pulse(&self) {}

    pub fn spin(&self) {}

    pub fn twist(&self) {}
}

fn build() -> Widget {
    Widget::new()
}

pub fn constructor_fact() {
    let w = Widget::new();
    w.act();
}

pub fn return_type_fact() {
    let w = build();
    w.halt();
}

pub fn alias_fact() {
    let w = build();
    let w2 = w.clone();
    w2.pulse();
}

pub fn option_pattern_fact(opt: Option<&Widget>) {
    match opt {
        Some(w) => w.spin(),
        None => {}
    }
}

/// `if let Some(x) = &local` is the same written-syntax fact as a `match`,
/// with only the leading `&` reduced to the annotated local.
pub fn if_let_option_fact(opt: Option<&Widget>) {
    if let Some(w) = &opt {
        w.twist();
    }
}
