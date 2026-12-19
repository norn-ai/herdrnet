// Red phase: the existing hook-only runtime has no transcript feed.
mod tests;
use serde_json::Value;
#[derive(Default)]
struct Reader {
    events: std::collections::VecDeque<Value>,
    paused: Option<&'static str>,
    candidates: usize,
}
impl Reader {
    fn new(_: &str, _: &str, _: u64) -> Self {
        Self::default()
    }
    fn poll(&mut self, _: impl std::io::BufRead + std::io::Seek, _: bool, _: bool) {}
    fn exit(&mut self) {}
}
