pub trait UiWaker: Send + Sync + 'static {
    /// Đánh thức GUI event loop khi Engine vừa đẩy EngineEnvelope mới vào channel.
    fn wake(&self);
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoopUiWaker;

impl UiWaker for NoopUiWaker {
    fn wake(&self) {}
}
