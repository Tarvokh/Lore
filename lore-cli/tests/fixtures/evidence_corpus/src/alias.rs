use crate::reexport::real::item as renamed_item;
use crate::types::Engine as RenamedEngine;

pub fn through_renamed_function() {
    renamed_item();
}

pub fn through_renamed_type() {
    let engine: RenamedEngine = RenamedEngine;
    engine.run();
}

pub fn glob_export() {
    crate::reexport::glob_api::item();
}
