pub struct Config {
    pub inner: Engine,
    pub name: String,
    pub flag: bool,
}

pub struct Engine;

pub struct Other;

pub enum Mode {
    Fast,
    Slow,
}
