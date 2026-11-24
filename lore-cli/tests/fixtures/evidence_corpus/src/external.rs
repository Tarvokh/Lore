//! A known type with no local method must produce no edge. In particular,
//! `String::len` must never be confused with a local function named `len`.

pub fn len() {}

pub fn external(receiver: String, values: Vec<u8>) {
    receiver.len();
    values.is_empty();
    receiver.clear();
}
