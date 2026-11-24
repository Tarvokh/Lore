pub mod api {
    pub use crate::reexport::real::item;
}

pub mod real {
    pub fn item() {}
}

pub fn through() {
    api::item();
}

pub mod glob_api {
    pub use crate::reexport::real::*;
}

pub fn through_glob() {
    glob_api::item();
}
