//! No type fact is available for `candidate`, so the only possible rule is
//! the unique bare-name heuristic. It must be labeled, never silent.

pub fn ping() {}

pub fn guess() {
    let candidate = ping;
    candidate.ping();
}
