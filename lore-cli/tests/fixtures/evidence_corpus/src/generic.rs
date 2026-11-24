use crate::types::{Config, Engine};

pub fn explicit_type_path(engine: &Engine) {
    Engine::run(engine);
}

pub fn generic_wrapper<T>(value: T, config: Config) -> T {
    config.inner.run();
    value
}
