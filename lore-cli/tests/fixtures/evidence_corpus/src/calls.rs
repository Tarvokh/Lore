use crate::types::{Config, Engine, Mode, Other};

impl Engine {
    pub fn run(&self) {}

    pub fn stop(&self) {}

    pub fn name(&self) -> String {
        String::new()
    }

    pub fn restart(&self) {
        self.run();
        self.stop();
    }
}

impl Other {
    pub fn run(&self) {}

    pub fn only_here(&self) {}
}

pub fn annotated(cfg: Config) {
    let engine: Engine = cfg.inner;
    engine.run();
    engine.stop();
    engine.missing();
    cfg.inner.run();
    cfg.flag.run();
}

pub fn parameter(receiver: Other, mode: Mode) {
    receiver.run();
    receiver.only_here();
    receiver.stop();
    let _ = mode;
}

pub fn self_calls() {
    let engine: Engine = Engine;
    engine.run();
}

pub fn conflicting(x: Config, y: Engine) {
    let value: Engine = y;
    value.run();
    let _ = x;
}
