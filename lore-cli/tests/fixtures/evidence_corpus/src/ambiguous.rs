pub fn duplicate() {}

pub mod inner {
    pub fn duplicate() {}
}

pub fn call_bare() {
    duplicate();
}

pub fn call_scoped() {
    inner::duplicate();
}
